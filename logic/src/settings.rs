//! Settings, the AI keys and the list of backups.
use super::{
    Res,
    db::{self, As::*, all, new_id, one, run, transaction},
    err,
    vault::Vault,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::path::Path;

pub fn defaults() -> Value {
    json!({
        "theme": "light",
        "startWithWindows": false,
        "startMinimized": false,
        "minimizeToTray": false,
        "closeToTray": false,
        "backupFolderPath": null,
        "readerFontFamily": "Georgia, \"Times New Roman\", serif",
        "readerFontSize": 18,
        "readerBackground": "Paper White",
        "feedScanIntervalMinutes": 60,
        "feedMaxEntriesPerFeed": 50,
        "feedMaxAgeDays": 30,
        "feedMaxTotalEntries": 100,
    })
}

/// Is this a value the setting can have? A damaged import must not break the app.
fn valid(key: &str, value: &Value) -> bool {
    match (&defaults()[key], key) {
        (_, "backupFolderPath") => value.is_null() || value.is_string(),
        (_, "theme") => value == "light" || value == "dark",
        (Value::Bool(_), _) => value.is_boolean(),
        (Value::Number(_), _) => value.as_f64().is_some_and(|n| (0.0..=1e9).contains(&n)),
        (Value::String(_), _) => value.is_string(),
        _ => false,
    }
}

/// The settings for the pages and for export. AI keys are kept in the same table, but never leave it this way.
pub fn get(db: &Connection) -> Res<Value> {
    let mut out = defaults();
    for (key, value) in all(db, "SELECT key, value FROM settings", &[], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        if let Ok(value) = serde_json::from_str::<Value>(&value)
            && valid(&key, &value)
        {
            out[key] = value;
        }
    }
    Ok(out)
}

fn write(db: &Connection, key: &str, value: &Value) -> Res<()> {
    run(
        db,
        "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        &[&key, &value.to_string()],
    )
    .map(drop)
}

pub fn update(db: &Connection, patch: &Value) -> Res<Value> {
    let patch = patch.as_object().cloned().unwrap_or_default();
    transaction(db, || patch.iter().filter(|(k, v)| valid(k, v)).try_for_each(|(k, v)| write(db, k, v)))?;
    get(db)
}

/// Settings from a file.
pub fn import(db: &Connection, text: &str) -> Res<Value> {
    let patch: Map<String, Value> = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| "This file does not hold settings.")?;
    if !patch.iter().any(|(k, v)| valid(k, v)) {
        return Err("This file does not hold settings.".into());
    }
    update(db, &patch.into())
}

// ---- AI ----

const GEMINI: &str = "ai.geminiApiKeyEncrypted";
const OPENROUTER: &str = "ai.openRouterApiKeyEncrypted";

fn raw(db: &Connection, key: &str) -> Res<Option<String>> {
    let text = one(db, "SELECT value FROM settings WHERE key = ?", &[&key], |r| r.get::<_, String>(0))?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
}

pub fn ai(db: &Connection) -> Res<Value> {
    Ok(json!({
        "provider": raw(db, "ai.provider")?.unwrap_or_else(|| "opencode".into()),
        "model": raw(db, "ai.model")?,
        "hasGeminiApiKey": raw(db, GEMINI)?.is_some(),
        "hasOpenRouterApiKey": raw(db, OPENROUTER)?.is_some(),
    }))
}

pub fn update_ai(db: &Connection, vault: &Vault, patch: &Value) -> Res<Value> {
    for (name, key) in [
        ("provider", "ai.provider"),
        ("model", "ai.model"),
        ("geminiApiKey", GEMINI),
        ("openRouterApiKey", OPENROUTER),
    ] {
        match &patch[name] {
            Value::String(v) if key.ends_with("Encrypted") && !v.is_empty() => {
                let other = if key == GEMINI { OPENROUTER } else { GEMINI };
                write(db, key, &vault.seal(v, raw(db, other)?.is_some())?.into())?;
            }
            Value::String(v) if !v.is_empty() => write(db, key, &v.as_str().into())?,
            _ if patch.get(name).is_some() => drop(run(db, "DELETE FROM settings WHERE key = ?", &[&key])?),
            _ => {}
        }
    }
    ai(db)
}

/// The plain key, only for talking to that provider. "" when there is none.
pub fn api_key(db: &Connection, vault: &Vault, provider: &str) -> Res<String> {
    let key = match provider {
        "gemini" => GEMINI,
        "openrouter" => OPENROUTER,
        _ => return Ok(String::new()),
    };
    let Some(sealed) = raw(db, key)? else { return Ok(String::new()) };
    vault.open(&sealed).ok_or_else(|| {
        "The saved API key cannot be opened: keys.key in the data folder is missing or was replaced. Put it back, or enter the API key again.".into()
    })
}

// ---- backups ----

const BACKUP: &[(&str, &str, db::As)] = &[("id", "id", Plain), ("filePath", "file_path", Plain), ("createdAt", "created_at", Plain)];
const KEEP: usize = 5;

pub fn list_backups(db: &Connection) -> Res<Value> {
    all(db, "SELECT * FROM backups ORDER BY created_at DESC, rowid DESC", &[], |r| db::object(r, BACKUP)).map(Value::from)
}

/// Copies the database into the backup folder and keeps the newest five. `foreign`: files the original app made,
/// which leave the list here but are never deleted. Null when no folder is set.
pub fn back_up(db: &Connection, foreign: &[String]) -> Res<Value> {
    let settings = get(db)?;
    let Some(folder) = settings["backupFolderPath"].as_str() else {
        return Ok(Value::Null);
    };
    let id = new_id();
    let name = format!("read_backup_{}_{}.db", chrono::Local::now().format("%Y-%m-%d_%H%M%S"), &id[..6]);
    let path = Path::new(folder).join(name);
    let copy = || -> rusqlite::Result<()> {
        let mut to = Connection::open(&path)?;
        rusqlite::backup::Backup::new(db, &mut to)?.run_to_completion(1000, std::time::Duration::ZERO, None)
    };
    if let Err(e) = copy() {
        let _ = std::fs::remove_file(&path);
        return Err(format!("The backup in {folder} failed: {e}"));
    }
    run(db, "INSERT INTO backups (id, file_path) VALUES (?, ?)", &[&id, &path.to_string_lossy()])?;
    for old in all(db, "SELECT id, file_path FROM backups ORDER BY created_at DESC, rowid DESC", &[], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?
    .into_iter()
    .skip(KEEP)
    {
        run(db, "DELETE FROM backups WHERE id = ?", &[&old.0])?;
        if !foreign.contains(&old.1) {
            let _ = std::fs::remove_file(&old.1);
        }
    }
    one(db, "SELECT * FROM backups WHERE id = ?", &[&id], |r| db::object(r, BACKUP)).map(Option::unwrap_or_default)
}

/// Written by the import: backup files that belong to the original app.
pub fn foreign_backups(data: &Path) -> Vec<String> {
    std::fs::read_to_string(data.join("original-backups.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn note_foreign_backups(db: &Connection, data: &Path) -> Res<()> {
    let files = all(db, "SELECT file_path FROM backups", &[], |r| r.get::<_, String>(0))?;
    std::fs::write(data.join("original-backups.json"), json!(files).to_string()).map_err(err)
}
