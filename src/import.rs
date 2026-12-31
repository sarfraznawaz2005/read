//! One-time copy of everything from the original (Electron) app. It only reads the original's files.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use readapp::logic::{Res, db, err, settings, vault::Vault};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use windows::Win32::{
    Foundation::{HLOCAL, LocalFree},
    Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData},
};

/// Reads what this Windows account protected. Used once, to get the API keys out: nothing is ever protected this way again.
fn windows_unprotect(bytes: &mut [u8]) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_mut_ptr(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&input, None, None, None, None, 0, &mut out).ok()?;
        let plain = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Some(plain)
    }
}

fn electron_key(from: &Path) -> Option<[u8; 32]> {
    let state: Value = serde_json::from_str(&fs::read_to_string(from.join("Local State")).ok()?).ok()?;
    let mut key = B64.decode(state["os_crypt"]["encrypted_key"].as_str()?).ok()?;
    windows_unprotect(key.get_mut(5..)?)?.try_into().ok()
}

/// Opens Chromium's "v10" form: mark, 12 bytes nonce, sealed text.
fn open(key: &[u8; 32], bytes: &[u8]) -> Option<Vec<u8>> {
    use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
    let (nonce, body) = bytes.strip_prefix(b"v10")?.split_at_checked(12)?;
    Aes256Gcm::new_from_slice(key).ok()?.decrypt(Nonce::from_slice(nonce), body).ok()
}

/// Copies everything. Prints counts, never contents.
pub fn run(from: &Path, to: &Path) -> Res<()> {
    let target = to.join("read.db");
    if target.exists() {
        return Err(format!(
            "{} exists already. Import needs an empty data folder, so nothing is overwritten.",
            target.display()
        ));
    }
    fs::create_dir_all(to).map_err(err)?;
    // Under another name until all is well: a failed import can simply run again.
    let part = to.join("read.db.part");
    let _ = fs::remove_file(&part);
    copy_database(&from.join("read.db"), &part)?;
    {
        let new = db::open(&part)?;
        settings::note_foreign_backups(&new, to)?;
        move_keys(&new, from, to)?;
        // The original starts with Windows. This copy must not.
        settings::update(&new, &json!({"startWithWindows": false}))?;
        for table in [
            "articles",
            "categories",
            "highlights",
            "comments",
            "feeds",
            "feed_items",
            "article_chunks",
            "backups",
            "settings",
        ] {
            println!("{table}: {}", db::count(&new, &format!("SELECT COUNT(*) FROM {table}"), &[])?);
        }
        new.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
            .map_err(err)?;
    }
    fs::rename(&part, &target).map_err(err)?;
    for name in ["window-state.json", "browser-window-state.json"] {
        let _ = fs::copy(from.join(name), to.join(name));
    }
    if from.join("ai").exists() {
        copy_folder(&from.join("ai"), &to.join("ai")).map_err(err)?;
    }
    match ui_state(from, to) {
        Ok(n) => println!("reading and view choices: {n}"),
        Err(e) => println!("reading and view choices were not copied: {e}"),
    }
    sites(from, to)
}

/// SQLite's own online copy: complete and safe, also while the original app runs.
fn copy_database(from: &Path, to: &Path) -> Res<()> {
    let old = Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("{}: {e}", from.display()))?;
    old.busy_timeout(Duration::from_secs(10)).map_err(err)?;
    let mut new = Connection::open(to).map_err(err)?;
    rusqlite::backup::Backup::new(&old, &mut new)
        .and_then(|b| b.run_to_completion(1000, Duration::ZERO, None))
        .map_err(err)
}

/// The API keys were tied to this Windows account. Here they get a key file in the data folder.
fn move_keys(new: &Connection, from: &Path, to: &Path) -> Res<()> {
    let vault = Vault::new(to);
    let mut patch = json!({});
    let mut lost = 0;
    for (name, row) in [
        ("geminiApiKey", "ai.geminiApiKeyEncrypted"),
        ("openRouterApiKey", "ai.openRouterApiKeyEncrypted"),
    ] {
        let Some(sealed) = db::one(new, "SELECT value FROM settings WHERE key = ?", &[&row], |r| r.get::<_, String>(0))? else {
            continue;
        };
        let bytes = serde_json::from_str::<String>(&sealed)
            .ok()
            .and_then(|t| B64.decode(t).ok())
            .unwrap_or_default();
        let plain = electron_key(from).and_then(|key| open(&key, &bytes)).and_then(|b| String::from_utf8(b).ok());
        db::run(new, "DELETE FROM settings WHERE key = ?", &[&row])?;
        match plain {
            Some(plain) => patch[name] = plain.into(),
            None => lost += 1,
        }
    }
    let moved = patch.as_object().map_or(0, serde_json::Map::len);
    settings::update_ai(new, &vault, &patch)?;
    println!(
        "API keys: {moved}{}",
        if lost > 0 {
            format!(", {lost} could not be read on this Windows account")
        } else {
            String::new()
        }
    );
    Ok(())
}

fn copy_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else if entry.file_name() != "LOCK" {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// The page's own choices (font, view mode, ...) live in Chromium's storage, a LevelDB folder.
fn ui_state(from: &Path, to: &Path) -> Res<usize> {
    let copy = to.join("storage-copy");
    let _ = fs::remove_dir_all(&copy);
    copy_folder(&from.join("Local Storage").join("leveldb"), &copy).map_err(err)?;
    let mut out = serde_json::Map::new();
    let read = || -> Res<Vec<(Vec<u8>, Vec<u8>)>> {
        use rusty_leveldb::{DB, LdbIterator, Options};
        let mut db = DB::open(
            &copy,
            Options {
                create_if_missing: false,
                ..Options::default()
            },
        )
        .map_err(err)?;
        let mut rows = db.new_iter().map_err(err)?;
        Ok(std::iter::from_fn(move || rows.next().map(|(k, v)| (k.to_vec(), v.to_vec()))).collect())
    };
    let rows = read();
    let _ = fs::remove_dir_all(&copy);
    // The first byte tells the form: 0 is UTF-16, 1 is Latin-1.
    let text = |b: &[u8]| match b.split_first() {
        Some((0, rest)) => String::from_utf16_lossy(&rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()),
        Some((_, rest)) => rest.iter().map(|b| char::from(*b)).collect(),
        None => String::new(),
    };
    for (key, value) in rows? {
        if let Some(name) = key.strip_prefix(b"_file://\0").map(text).filter(|n| n.starts_with("read:")) {
            out.insert(name, text(&value).into());
        }
    }
    fs::write(to.join("ui-state.json"), Value::from(out.clone()).to_string()).map_err(err)?;
    Ok(out.len())
}

/// Where the original keeps a kind of page, and the profile it becomes here.
fn profiles(from: &Path) -> [(&'static str, PathBuf); 2] {
    [("feedweb", from.join("Partitions").join("feedweb")), ("browser", from.to_path_buf())]
}

/// Sign-ins and site data of the pages opened in the app. Can run again later, when files were in use.
pub fn sites(from: &Path, to: &Path) -> Res<()> {
    let folder = to.join("cookies-to-add");
    fs::create_dir_all(&folder).map_err(err)?;
    let key = electron_key(from);
    for (profile, source) in profiles(from) {
        let copy = folder.join("copy.db");
        let network = source.join("Network");
        let result = fs::copy(network.join("Cookies"), &copy).map_err(err).and_then(|_| {
            let _ = fs::copy(network.join("Cookies-journal"), folder.join("copy.db-journal"));
            cookies(&copy, key.as_ref())
        });
        let _ = fs::remove_file(&copy);
        let _ = fs::remove_file(folder.join("copy.db-journal"));
        match result {
            Ok((good, lost)) => {
                println!(
                    "{profile}: cookies {}{}",
                    good.len(),
                    if lost > 0 { format!(", {lost} could not be read") } else { String::new() }
                );
                fs::write(folder.join(format!("{profile}.json")), Value::from(good).to_string()).map_err(err)?;
            }
            Err(e) => println!("{profile}: cookies were not copied: {e}"),
        }
        // What sites keep outside cookies. Both engines are Chromium and use the same files.
        let target = to.join("WebView2").join("EBWebView").join(format!("WV2Profile_{profile}"));
        for name in ["Local Storage", "IndexedDB"] {
            if !source.join(name).exists() || target.join(name).exists() {
                continue;
            }
            match copy_folder(&source.join(name), &target.join(name)) {
                Ok(()) => println!("{profile}: {name} copied"),
                Err(e) => {
                    // Half a database is worse than none.
                    let _ = fs::remove_dir_all(target.join(name));
                    println!("{profile}: {name} was not copied: {e}");
                }
            }
        }
    }
    Ok(())
}

/// Cookies in the form the browser engine takes them, and how many could not be opened.
fn cookies(file: &Path, key: Option<&[u8; 32]>) -> Res<(Vec<Value>, usize)> {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    let sql = "SELECT host_key, name, value, path, expires_utc, is_secure, is_httponly, samesite, top_frame_site_key, has_cross_site_ancestor, source_scheme, source_port, encrypted_value, priority FROM cookies";
    let rows = db::all(&db, sql, &[], |r| {
        let host: String = r.get(0)?;
        let secure: bool = r.get(5)?;
        let (mut value, sealed): (String, Vec<u8>) = (r.get(2)?, r.get(12)?);
        if value.is_empty() && !sealed.is_empty() {
            let Some(plain) = key.and_then(|k| open(k, &sealed)) else { return Ok(None) };
            // Newer engines put a hash of the host, 32 bytes, before the value.
            let plain = plain.strip_prefix(sha256(host.as_bytes()).as_slice()).map(<[u8]>::to_vec).unwrap_or(plain);
            let Ok(plain) = String::from_utf8(plain) else { return Ok(None) };
            value = plain;
        }
        let mut c = json!({"name": r.get::<_, String>(1)?, "value": value, "path": r.get::<_, String>(3)?, "secure": secure, "httpOnly": r.get::<_, bool>(6)?});
        // Without a leading dot a cookie belongs to that exact host: it is set by address, not by domain.
        if host.starts_with('.') {
            c["domain"] = host.into();
        } else {
            c["url"] = format!("{}://{host}/", if secure { "https" } else { "http" }).into();
        }
        let expires: i64 = r.get(4)?;
        if expires > 0 {
            c["expires"] = (expires as f64 / 1e6 - 11_644_473_600.0).into();
        }
        if let Some(same) = match r.get::<_, i64>(7)? {
            0 => Some("None"),
            1 => Some("Lax"),
            2 => Some("Strict"),
            _ => None,
        } {
            c["sameSite"] = same.into();
        }
        c["priority"] = match r.get::<_, i64>(13)? {
            0 => "Low",
            2 => "High",
            _ => "Medium",
        }
        .into();
        let top: String = r.get(8)?;
        if !top.is_empty() {
            c["partitionKey"] = json!({"topLevelSite": top, "hasCrossSiteAncestor": r.get::<_, bool>(9)?});
        }
        c["sourceScheme"] = match r.get::<_, i64>(10)? {
            1 => "NonSecure",
            2 => "Secure",
            _ => "Unset",
        }
        .into();
        c["sourcePort"] = r.get::<_, i64>(11)?.into();
        Ok(Some(c))
    })?;
    let all = rows.len();
    let good: Vec<Value> = rows.into_iter().flatten().collect();
    let lost = all - good.len();
    Ok((good, lost))
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).into()
}

/// The cookies waiting for a profile. The file is deleted once they are in the browser.
pub fn waiting(data: &Path, profile: &str) -> Option<(PathBuf, Value)> {
    let file = data.join("cookies-to-add").join(format!("{profile}.json"));
    let cookies = serde_json::from_str(&fs::read_to_string(&file).ok()?).ok()?;
    Some((file, cookies))
}
