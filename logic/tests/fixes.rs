//! What this app does better than the original. Each test fails with the original's behavior.
use read_logic::{
    ai, call, db,
    feedparse::{self, decode},
    feeds, library, settings,
};
use rusqlite::Connection;
use serde_json::{Value, json};

fn new() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db::prepare(&db).unwrap();
    db
}

fn ask(db: &Connection, channel: &str, args: Value) -> Result<Value, String> {
    call(db, channel, args.as_array().unwrap()).unwrap()
}

fn article(db: &Connection, url: &str, title: &str, author: &str) -> String {
    let id = library::start_article(db, url, None).unwrap();
    library::save_extracted(
        db,
        &id,
        &json!({"title": title, "author": author, "contentHtml": "<p>text</p>", "contentText": "text", "images": []}),
    )
    .unwrap();
    id
}

fn titles(list: &Value) -> Vec<&str> {
    list.as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap()).collect()
}

const RSS: &str =
    "<rss version='2.0'><channel><title>T</title><item><title>a</title><link>https://x.example/1</link><pubDate>PUB</pubDate></item></channel></rss>";

#[test]
fn search_finds_authors_and_takes_signs_literally() {
    let db = new();
    article(&db, "https://a.example/1", "100% Rust", "Ann Smith");
    article(&db, "https://a.example/2", "Other_one", "Bo");
    let find = |q: &str| ask(&db, "article:list", json!([{"query": q}])).unwrap();
    assert_eq!(titles(&find("smith")), ["100% Rust"]);
    assert_eq!(titles(&find("%")), ["100% Rust"]);
    assert_eq!(titles(&find("_")), ["Other_one"]);
}

#[test]
fn a_failed_refresh_keeps_the_text() {
    let db = new();
    let id = article(&db, "https://a.example/1", "T", "A");
    let after = library::save_failure(&db, &id, "offline").unwrap();
    assert_eq!((after["extractionStatus"].as_str(), after["contentText"].as_str()), (Some("ok"), Some("text")));
}

#[test]
fn an_interrupted_save_can_be_retried() {
    let db = new();
    let id = library::start_article(&db, "https://a.example/1", None).unwrap();
    library::fail_interrupted(&db).unwrap();
    assert_eq!(library::article(&db, &id).unwrap()["extractionStatus"], "failed");
}

#[test]
fn a_feed_entry_is_saved_once() {
    let db = new();
    let feed = feeds::subscribe(&db, "https://x.example/feed", feedparse::parse(RSS, "https://x.example/feed").unwrap()).unwrap();
    let items = feeds::list_items(&db, feed["id"].as_str().unwrap()).unwrap();
    let item = items[0]["id"].as_str().unwrap();
    let id = article(&db, "https://x.example/1", "T", "A");
    let (_, found) = feeds::start_saving(&db, item, None).unwrap();
    assert_eq!(found.unwrap_err()["id"], id.as_str());
    assert_eq!(library::counts(&db).unwrap()["all"], 1);
}

#[test]
fn categories_need_a_name() {
    assert!(ask(&new(), "category:create", json!(["  "])).is_err());
}

#[test]
fn feeds_with_small_mistakes_still_work() {
    // A date nobody can read: the entry stays, whatever the age limit.
    let db = new();
    let feed = feedparse::parse(&RSS.replace("PUB", "sometime"), "https://x.example/feed").unwrap();
    assert_eq!(feeds::limit(feed.items, 30.0, 50.0, read_logic::js::now_ms()).len(), 1);
    let _ = db;
    // Spaces around a link, a link only in the guid, an HTML name in XML, a bad date in Atom.
    let one = |xml: &str| feedparse::parse(xml, "https://x.example/feed").unwrap().items.remove(0);
    assert_eq!(
        one(&RSS.replace("https://x.example/1", "\n https://x.example/1 \n")).link,
        "https://x.example/1"
    );
    assert_eq!(
        one("<rss version='2.0'><channel><item><link></link><guid>https://x.example/g</guid></item></channel></rss>").link,
        "https://x.example/g"
    );
    assert_eq!(
        one("<rss version='2.0'><channel><item><title>a&nbsp;b & c</title><link>https://x.example/1</link></item></channel></rss>")
            .title
            .unwrap(),
        "a b & c"
    );
    let atom = "<feed><entry><title type='xhtml'><div><b>Bold</b> title</div></title><link href='https://x.example/1'/><updated>soon</updated></entry></feed>";
    assert!(one(atom).title.unwrap().contains("Bold"));
    assert_eq!(
        decode(b"<?xml version='1.0' encoding='ISO-8859-1'?><a>\xe9</a>", ""),
        "<?xml version='1.0' encoding='ISO-8859-1'?><a>\u{e9}</a>"
    );
}

#[test]
fn names_written_as_html_are_readable() {
    let db = new();
    let xml = RSS.replace("<title>T</title>", "<title>Nick&amp;#39;s &amp;amp; Co</title>");
    let feed = feeds::subscribe(&db, "https://x.example/feed", feedparse::parse(&xml, "https://x.example/feed").unwrap()).unwrap();
    assert_eq!(feed["title"], "Nick's & Co");
    assert_eq!(feeds::list(&db).unwrap()[0]["title"], "Nick's & Co");
    assert_eq!(ask(&db, "feed:listAllItems", json!([])).unwrap()[0]["feedTitle"], "Nick's & Co");
}

#[test]
fn a_limit_below_one_keeps_nothing() {
    let entries = |max| feeds::limit(feedparse::parse(RSS, "https://x.example/feed").unwrap().items, 0.0, max, 0).len();
    assert_eq!((entries(0.3), entries(1.5), entries(0.0)), (0, 1, 1));
}

#[test]
fn settings_never_show_keys_and_take_only_settings() {
    let db = new();
    db.execute_batch("INSERT INTO settings (key, value) VALUES ('ai.geminiApiKeyEncrypted', '\"sealed\"')")
        .unwrap();
    assert!(!settings::get(&db).unwrap().to_string().contains("sealed"));
    assert!(settings::import(&db, r#"{"something":1}"#).is_err());
    let after = settings::import(&db, r#"{"theme":"dark","readerFontSize":"big","ai.model":"x"}"#).unwrap();
    assert_eq!((after["theme"].as_str(), after["readerFontSize"].as_i64()), (Some("dark"), Some(18)));
}

#[test]
fn a_failed_index_run_keeps_the_old_index() {
    let db = new();
    let id = article(&db, "https://a.example/1", "T", "A");
    ai::index_article(&db, &id, &mut |_| Ok(vec![1.0; ai::DIMS])).unwrap();
    assert!(ai::index_article(&db, &id, &mut |_| Err("no model".into())).is_err());
    assert_eq!(db::count(&db, "SELECT COUNT(*) FROM article_chunks", &[]).unwrap(), 1);
}

#[test]
fn backups_of_the_original_app_are_never_deleted() {
    let dir = std::env::temp_dir().join(format!("read-backup-{}", db::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = new();
    settings::update(&db, &json!({"backupFolderPath": dir.to_string_lossy()})).unwrap();
    let foreign = dir.join("original.db");
    std::fs::write(&foreign, "x").unwrap();
    db::run(
        &db,
        "INSERT INTO backups (id, file_path, created_at) VALUES ('o', ?, '2020-01-01 00:00:00')",
        &[&foreign.to_string_lossy()],
    )
    .unwrap();
    let list = [foreign.to_string_lossy().into_owned()];
    let first = settings::back_up(&db, &list).unwrap();
    for _ in 0..5 {
        settings::back_up(&db, &list).unwrap();
    }
    assert!(foreign.exists());
    assert!(!std::path::Path::new(first["filePath"].as_str().unwrap()).exists());
    assert_eq!(settings::list_backups(&db).unwrap().as_array().unwrap().len(), 5);
    std::fs::remove_dir_all(dir).unwrap();
}
