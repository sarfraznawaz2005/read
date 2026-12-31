//! The database file: the same tables as the original, so its file can be used as it is.
use super::{Res, err};
use rusqlite::{Connection, OpenFlags, Row, ToSql, types::ValueRef};
use serde_json::{Map, Value};
use std::{path::Path, time::Duration};

const MIGRATIONS: &[(i64, &str, &str)] = &[
    (
        1,
        "init_categories_and_articles",
        "
CREATE TABLE categories (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  is_default INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE articles (
  id TEXT PRIMARY KEY,
  category_id TEXT NOT NULL REFERENCES categories(id),
  url TEXT NOT NULL,
  title TEXT,
  author TEXT,
  content_html TEXT,
  content_text TEXT,
  images_json TEXT NOT NULL DEFAULT '[]',
  source_domain TEXT,
  is_read INTEGER NOT NULL DEFAULT 0,
  is_favorite INTEGER NOT NULL DEFAULT 0,
  is_archived INTEGER NOT NULL DEFAULT 0,
  extraction_status TEXT NOT NULL DEFAULT 'pending',
  extraction_error TEXT,
  saved_at TEXT NOT NULL DEFAULT (datetime('now')),
  last_opened_at TEXT
);

CREATE INDEX idx_articles_category_id ON articles(category_id);
CREATE INDEX idx_articles_saved_at ON articles(saved_at);

INSERT INTO categories (id, name, is_default) VALUES ('default', 'Default', 1);",
    ),
    (
        2,
        "highlights_and_comments",
        "
CREATE TABLE highlights (
  id TEXT PRIMARY KEY,
  article_id TEXT NOT NULL REFERENCES articles(id) ON DELETE CASCADE,
  color TEXT NOT NULL,
  anchor_data TEXT NOT NULL,
  selected_text TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE comments (
  id TEXT PRIMARY KEY,
  highlight_id TEXT NOT NULL UNIQUE REFERENCES highlights(id) ON DELETE CASCADE,
  text TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX idx_highlights_article_id ON highlights(article_id);",
    ),
    (
        3,
        "feeds_and_feed_items",
        "
CREATE TABLE feeds (
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  feed_url TEXT NOT NULL UNIQUE,
  site_url TEXT,
  added_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE feed_items (
  id TEXT PRIMARY KEY,
  feed_id TEXT NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
  title TEXT,
  link TEXT NOT NULL,
  summary TEXT,
  published_at TEXT,
  fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
  saved_article_id TEXT REFERENCES articles(id)
);

CREATE INDEX idx_feed_items_feed_id ON feed_items(feed_id);
CREATE UNIQUE INDEX idx_feed_items_feed_link ON feed_items(feed_id, link);",
    ),
    (
        4,
        "settings_and_backups",
        "
CREATE TABLE settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE backups (
  id TEXT PRIMARY KEY,
  file_path TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (datetime('now'))
);",
    ),
    (
        5,
        "articles_read_at",
        "
ALTER TABLE articles ADD COLUMN read_at TEXT;",
    ),
    (
        6,
        "feed_state_and_read_status",
        "
ALTER TABLE feeds ADD COLUMN last_checked_at TEXT;
ALTER TABLE feeds ADD COLUMN last_error TEXT;
ALTER TABLE feeds ADD COLUMN failure_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE feed_items ADD COLUMN is_read INTEGER NOT NULL DEFAULT 0;
ALTER TABLE feed_items ADD COLUMN read_at TEXT;
CREATE INDEX idx_feed_items_unread ON feed_items(feed_id, is_read);",
    ),
    (
        7,
        "feed_item_soft_pruning",
        "
ALTER TABLE feed_items ADD COLUMN is_pruned INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_feed_items_pruned ON feed_items(is_pruned);",
    ),
    (
        8,
        "article_chunks",
        "
CREATE TABLE article_chunks (
  id TEXT PRIMARY KEY,
  article_id TEXT NOT NULL REFERENCES articles(id) ON DELETE CASCADE,
  chunk_index INTEGER NOT NULL,
  chunk_text TEXT NOT NULL,
  embedding BLOB,
  embedding_model TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX idx_article_chunks_article_id ON article_chunks(article_id);",
    ),
];

pub fn open(path: &Path) -> Res<Connection> {
    let db = Connection::open(path).map_err(err)?;
    db.busy_timeout(Duration::from_secs(10)).map_err(err)?;
    prepare(&db)?;
    Ok(db)
}

/// For a thread that only reads.
pub fn open_reader(path: &Path) -> Res<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    db.busy_timeout(Duration::from_secs(10)).map_err(err)?;
    Ok(db)
}

pub fn prepare(db: &Connection) -> Res<()> {
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS _migrations (
           id INTEGER PRIMARY KEY,
           name TEXT NOT NULL,
           applied_at TEXT NOT NULL DEFAULT (datetime('now'))
         )",
    )
    .map_err(err)?;
    for (id, name, sql) in MIGRATIONS {
        let done: bool = db
            .query_row("SELECT EXISTS(SELECT 1 FROM _migrations WHERE id = ?)", [id], |r| r.get(0))
            .map_err(err)?;
        if !done {
            transaction(db, || {
                db.execute_batch(sql).map_err(err)?;
                run(db, "INSERT INTO _migrations (id, name) VALUES (?, ?)", &[id, name]).map(drop)
            })?;
        }
    }
    Ok(())
}

pub fn transaction<T>(db: &Connection, f: impl FnOnce() -> Res<T>) -> Res<T> {
    db.execute_batch("BEGIN IMMEDIATE").map_err(err)?;
    let result = f().and_then(|v| db.execute_batch("COMMIT").map_err(err).map(|()| v));
    if result.is_err() {
        let _ = db.execute_batch("ROLLBACK");
    }
    result
}

pub fn run(db: &Connection, sql: &str, args: &[&dyn ToSql]) -> Res<usize> {
    db.prepare_cached(sql).and_then(|mut q| q.execute(args)).map_err(err)
}

pub fn all<T>(db: &Connection, sql: &str, args: &[&dyn ToSql], f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Res<Vec<T>> {
    let mut q = db.prepare_cached(sql).map_err(err)?;
    q.query_map(args, f).and_then(Iterator::collect).map_err(err)
}

pub fn one<T>(db: &Connection, sql: &str, args: &[&dyn ToSql], f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Res<Option<T>> {
    Ok(all(db, sql, args, f)?.into_iter().next())
}

pub fn count(db: &Connection, sql: &str, args: &[&dyn ToSql]) -> Res<i64> {
    Ok(one(db, sql, args, |r| r.get::<_, Option<i64>>(0))?.flatten().unwrap_or(0))
}

/// How a column reaches the pages.
#[derive(Clone, Copy, PartialEq)]
pub enum As {
    Plain,
    /// 0 or 1 in the database, true or false for the pages.
    Bool,
    /// JSON text in the database.
    Json,
    /// Some feeds write their name as HTML inside XML ("Nick&amp;#39;s Blog"). Saved as it came, shown as text.
    Html,
}

/// A row as an object: (name for the pages, column, kind).
pub fn object(row: &Row, columns: &[(&str, &str, As)]) -> rusqlite::Result<Value> {
    let mut out = Map::new();
    for (name, column, kind) in columns {
        let value = match row.get_ref(*column)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) if *kind == As::Bool => (n == 1).into(),
            ValueRef::Integer(n) => n.into(),
            ValueRef::Real(n) => n.into(),
            ValueRef::Text(t) if *kind == As::Json => serde_json::from_slice(t).unwrap_or_default(),
            ValueRef::Text(t) if *kind == As::Html && t.contains(&b'&') => super::feedparse::strip_html(Some(&String::from_utf8_lossy(t))).into(),
            ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
            ValueRef::Blob(_) => Value::Null,
        };
        out.insert((*name).to_string(), value);
    }
    Ok(out.into())
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
