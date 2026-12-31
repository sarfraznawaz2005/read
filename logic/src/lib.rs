pub mod ai;
pub mod analytics;
pub mod db;
pub mod feedparse;
pub mod feeds;
pub mod js;
pub mod library;
pub mod opml;
pub mod settings;
pub mod vault;

use rusqlite::Connection;
use serde_json::{Value, json};

pub type Res<T> = Result<T, String>;

pub fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Answers one request of the pages that needs only the database. None: not one of those.
pub fn call(db: &Connection, channel: &str, args: &[Value]) -> Option<Res<Value>> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    let text = |i: usize| arg(i).as_str().unwrap_or("");
    let opt = |i: usize| arg(i).as_str().filter(|s| !s.is_empty());
    let none = |r: Res<()>| r.map(|()| Value::Null);
    Some(match channel {
        "article:list" => library::list_articles(db, arg(0)),
        "article:counts" => library::counts(db),
        "article:markOpened" => library::mark_opened(db, text(0)),
        "article:delete" => none(library::delete_article(db, text(0))),
        "article:updateStatus" => library::update_status(db, text(0), arg(1)),
        "category:list" => library::list_categories(db),
        "category:create" => library::create_category(db, text(0)),
        "category:rename" => library::rename_category(db, text(0), text(1)),
        "category:delete" => none(library::delete_category(db, text(0), opt(1))),
        "highlight:listByArticle" => library::list_highlights(db, text(0)),
        "highlight:add" => library::add_highlight(db, text(0), arg(1), text(2), text(3)),
        "highlight:update" => library::recolor_highlight(db, text(0), text(1)),
        "highlight:delete" => none(library::delete_highlight(db, text(0))),
        "comment:upsert" => library::upsert_comment(db, text(0), text(1)),
        "comment:delete" => library::delete_comment(db, text(0)),
        "feed:list" => feeds::list(db),
        "feed:listItems" => feeds::list_items(db, text(0)),
        "feed:listAllItems" => feeds::list_all_items(db),
        "feed:markItemRead" => feeds::mark_item(db, text(0), true),
        "feed:markItemUnread" => feeds::mark_item(db, text(0), false),
        "feed:markAllRead" => none(feeds::mark_all_read(db, opt(0))),
        "feed:delete" => none(feeds::delete(db, &[text(0)])),
        "feed:deleteMany" => none(feeds::delete(
            db,
            &arg(0).as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>(),
        )),
        "feed:rename" => feeds::rename(db, text(0), text(1)),
        "settings:get" => settings::get(db),
        "settings:update" => settings::update(db, arg(0)),
        "backup:list" => settings::list_backups(db),
        "analytics:get" => analytics::get(db),
        "ai:getSettings" => settings::ai(db),
        "ai:chat:abort" | "ai:chat:clear" => Ok(json!({"success": true})),
        _ => return None,
    })
}
