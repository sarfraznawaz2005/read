//! Saved articles, their categories and highlights.
use super::{
    Res,
    db::{self, As::*, all, count, new_id, one, run, transaction},
};
use rusqlite::{Connection, ToSql};
use serde_json::{Map, Value, json};

const ARTICLE: &[(&str, &str, db::As)] = &[
    ("id", "id", Plain),
    ("categoryId", "category_id", Plain),
    ("url", "url", Plain),
    ("title", "title", Plain),
    ("author", "author", Plain),
    ("contentHtml", "content_html", Plain),
    ("contentText", "content_text", Plain),
    ("images", "images_json", Json),
    ("sourceDomain", "source_domain", Plain),
    ("isRead", "is_read", Bool),
    ("isFavorite", "is_favorite", Bool),
    ("isArchived", "is_archived", Bool),
    ("extractionStatus", "extraction_status", Plain),
    ("extractionError", "extraction_error", Plain),
    ("savedAt", "saved_at", Plain),
    ("lastOpenedAt", "last_opened_at", Plain),
];
const CATEGORY: &[(&str, &str, db::As)] = &[
    ("id", "id", Plain),
    ("name", "name", Plain),
    ("isDefault", "is_default", Bool),
    ("createdAt", "created_at", Plain),
];
const HIGHLIGHT: &[(&str, &str, db::As)] = &[
    ("id", "id", Plain),
    ("articleId", "article_id", Plain),
    ("color", "color", Plain),
    ("anchor", "anchor_data", Json),
    ("selectedText", "selected_text", Plain),
    ("comment", "comment_text", Plain),
    ("createdAt", "created_at", Plain),
    ("updatedAt", "updated_at", Plain),
];

/// Without a last slash and "#part", so the same page is recognized. Capitals are compared separately.
pub fn normalize_url(raw: &str) -> String {
    let text = super::js::trim(raw);
    let Ok(mut url) = url::Url::parse(text) else {
        return text.trim_end_matches('/').to_string();
    };
    url.set_fragment(None);
    let path = url.path().to_string();
    if path.len() > 1 && path.ends_with('/') && !url.cannot_be_a_base() {
        url.set_path(&path[..path.len() - 1]);
    }
    url.into()
}

pub fn article(db: &Connection, id: &str) -> Res<Value> {
    Ok(one(db, "SELECT * FROM articles WHERE id = ?", &[&id], |r| db::object(r, ARTICLE))?.unwrap_or_default())
}

pub fn article_by_url(db: &Connection, url: &str) -> Res<Option<Value>> {
    let target = normalize_url(url);
    if let Some(found) = one(db, "SELECT * FROM articles WHERE url = ? COLLATE NOCASE", &[&target], |r| {
        db::object(r, ARTICLE)
    })? {
        return Ok(Some(found));
    }
    // Articles saved before addresses were cleaned.
    let target = target.to_lowercase();
    let old = all(db, "SELECT id, url FROM articles", &[], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    match old.into_iter().find(|(_, u)| normalize_url(u).to_lowercase() == target) {
        Some((id, _)) => article(db, &id).map(Some),
        None => Ok(None),
    }
}

/// Starts saving a link the user typed. Returns the new article's id.
pub fn start_article(db: &Connection, url: &str, category: Option<&str>) -> Res<String> {
    if article_by_url(db, url)?.is_some() {
        return Err("This link has already been saved.".into());
    }
    insert_pending(db, url, category)
}

pub fn insert_pending(db: &Connection, url: &str, category: Option<&str>) -> Res<String> {
    let id = new_id();
    let category = match category {
        Some(c) => c.to_string(),
        None => default_category(db)?,
    };
    // Same text as JavaScript's `hostname`, which is "" for an address without a host.
    let host = url::Url::parse(url).ok().map(|u| u.host_str().unwrap_or("").to_string());
    run(
        db,
        "INSERT INTO articles (id, category_id, url, source_domain, extraction_status) VALUES (?, ?, ?, ?, 'pending')",
        &[&id, &category, &url, &host],
    )?;
    Ok(id)
}

/// `result`: title, author, contentHtml, contentText, images.
pub fn save_extracted(db: &Connection, id: &str, result: &Value) -> Res<Value> {
    let text = |key: &str| result[key].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    run(
        db,
        "UPDATE articles SET title = ?, author = ?, content_html = ?, content_text = ?, images_json = ?, extraction_status = 'ok', extraction_error = NULL WHERE id = ?",
        &[
            &text("title"),
            &text("author"),
            &text("contentHtml"),
            &text("contentText"),
            &result["images"].to_string(),
            &id,
        ],
    )?;
    article(db, id)
}

/// A failed refresh of an article that has its text keeps that text readable.
pub fn save_failure(db: &Connection, id: &str, message: &str) -> Res<Value> {
    run(
        db,
        "UPDATE articles SET extraction_status = 'failed', extraction_error = ? WHERE id = ? AND content_html IS NULL",
        &[&message, &id],
    )?;
    article(db, id)
}

/// The app was closed while it saved these. As "failed" they get a Retry button.
pub fn fail_interrupted(db: &Connection) -> Res<usize> {
    run(
        db,
        "UPDATE articles SET extraction_status = 'failed', extraction_error = 'Saving was interrupted. Press Retry.' WHERE extraction_status = 'pending'",
        &[],
    )
}

pub fn mark_opened(db: &Connection, id: &str) -> Res<Value> {
    run(db, "UPDATE articles SET last_opened_at = datetime('now') WHERE id = ?", &[&id])?;
    article(db, id)
}

pub fn delete_article(db: &Connection, id: &str) -> Res<()> {
    transaction(db, || {
        run(db, "UPDATE feed_items SET saved_article_id = NULL WHERE saved_article_id = ?", &[&id])?;
        run(db, "DELETE FROM articles WHERE id = ?", &[&id]).map(drop)
    })
}

pub fn list_articles(db: &Connection, filter: &Value) -> Res<Value> {
    let (mut clauses, mut args): (Vec<&str>, Vec<String>) = (Vec::new(), Vec::new());
    let category = filter["categoryId"].as_str().filter(|c| !c.is_empty());
    if let Some(c) = category {
        clauses.push("category_id = ?");
        args.push(c.into());
    }
    match filter["status"].as_str() {
        Some("unread") => clauses.push("is_read = 0 AND is_archived = 0"),
        Some("read") => clauses.push("is_read = 1"),
        Some("favorite") => clauses.push("is_favorite = 1"),
        Some("archived") => clauses.push("is_archived = 1"),
        _ if category.is_none() => clauses.push("is_archived = 0"),
        _ => {}
    }
    if let Some(q) = filter["query"].as_str().filter(|q| !q.is_empty()) {
        clauses.push(r"(title LIKE ? ESCAPE '\' OR author LIKE ? ESCAPE '\' OR content_text LIKE ? ESCAPE '\')");
        // "%" and "_" are wildcards in SQL, but plain characters to the person who types them.
        let like = format!("%{}%", q.replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_"));
        args.extend([like.clone(), like.clone(), like]);
    }
    let order = match filter["sort"].as_str() {
        Some("date_asc") => "saved_at ASC",
        Some("title_asc") => "title COLLATE NOCASE ASC",
        Some("read_status") => "is_read ASC, saved_at DESC",
        _ => "saved_at DESC",
    };
    let filter = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let args: Vec<&dyn ToSql> = args.iter().map(|a| a as &dyn ToSql).collect();
    all(db, &format!("SELECT * FROM articles {filter} ORDER BY {order}"), &args, |r| {
        db::object(r, ARTICLE)
    })
    .map(Value::from)
}

pub fn counts(db: &Connection) -> Res<Value> {
    let n = |filter: &str| count(db, &format!("SELECT COUNT(*) FROM articles WHERE {filter}"), &[]);
    let by: Map<String, Value> = all(db, "SELECT category_id, COUNT(*) FROM articles GROUP BY category_id", &[], |r| {
        Ok((r.get(0)?, r.get::<_, i64>(1)?.into()))
    })?
    .into_iter()
    .collect();
    Ok(json!({
        "all": n("is_archived = 0")?,
        "unread": n("is_archived = 0 AND is_read = 0")?,
        "favorite": n("is_favorite = 1")?,
        "archived": n("is_archived = 1")?,
        "byCategory": by,
    }))
}

pub fn update_status(db: &Connection, id: &str, patch: &Value) -> Res<Value> {
    for (key, column) in [("isRead", "is_read"), ("isFavorite", "is_favorite"), ("isArchived", "is_archived")] {
        if let Some(on) = patch[key].as_bool() {
            run(db, &format!("UPDATE articles SET {column} = ? WHERE id = ?"), &[&on, &id])?;
            if key == "isRead" {
                run(
                    db,
                    "UPDATE articles SET read_at = CASE WHEN is_read = 1 THEN datetime('now') END WHERE id = ?",
                    &[&id],
                )?;
            }
        }
    }
    if let Some(category) = patch["categoryId"].as_str() {
        run(db, "UPDATE articles SET category_id = ? WHERE id = ?", &[&category, &id])?;
    }
    article(db, id)
}

// ---- categories ----

pub fn list_categories(db: &Connection) -> Res<Value> {
    all(db, "SELECT * FROM categories ORDER BY is_default DESC, name ASC", &[], |r| {
        db::object(r, CATEGORY)
    })
    .map(Value::from)
}

pub fn default_category(db: &Connection) -> Res<String> {
    Ok(one(db, "SELECT id FROM categories WHERE is_default = 1 LIMIT 1", &[], |r| r.get(0))?.unwrap_or_else(|| "default".into()))
}

fn category(db: &Connection, id: &str) -> Res<Value> {
    Ok(one(db, "SELECT * FROM categories WHERE id = ?", &[&id], |r| db::object(r, CATEGORY))?.unwrap_or_default())
}

fn free_name<'a>(db: &Connection, name: &'a str, except: &str) -> Res<&'a str> {
    let name = super::js::trim(name);
    if name.is_empty() {
        return Err("Enter a category name.".into());
    }
    if count(
        db,
        "SELECT COUNT(*) FROM categories WHERE name = ? COLLATE NOCASE AND id != ?",
        &[&name, &except],
    )? > 0
    {
        return Err(format!("A category named \"{name}\" already exists."));
    }
    Ok(name)
}

pub fn create_category(db: &Connection, name: &str) -> Res<Value> {
    let (name, id) = (free_name(db, name, "")?, new_id());
    run(db, "INSERT INTO categories (id, name, is_default) VALUES (?, ?, 0)", &[&id, &name])?;
    category(db, &id)
}

pub fn rename_category(db: &Connection, id: &str, name: &str) -> Res<Value> {
    let name = free_name(db, name, id)?;
    run(db, "UPDATE categories SET name = ? WHERE id = ?", &[&name, &id])?;
    category(db, id)
}

pub fn delete_category(db: &Connection, id: &str, move_to: Option<&str>) -> Res<()> {
    let old = category(db, id)?;
    if old.is_null() {
        return Err(format!("Category {id} not found"));
    }
    if old["isDefault"] == true {
        return Err("Cannot delete the Default category".into());
    }
    let target = match move_to {
        Some(t) => t.to_string(),
        None => default_category(db)?,
    };
    transaction(db, || {
        run(db, "UPDATE articles SET category_id = ? WHERE category_id = ?", &[&target, &id])?;
        run(db, "DELETE FROM categories WHERE id = ?", &[&id]).map(drop)
    })
}

// ---- highlights ----

const WITH_COMMENT: &str = "SELECT h.*, c.text AS comment_text FROM highlights h LEFT JOIN comments c ON c.highlight_id = h.id";

fn highlight(db: &Connection, id: &str) -> Res<Value> {
    Ok(one(db, &format!("{WITH_COMMENT} WHERE h.id = ?"), &[&id], |r| db::object(r, HIGHLIGHT))?.unwrap_or_default())
}

pub fn list_highlights(db: &Connection, article: &str) -> Res<Value> {
    all(
        db,
        &format!("{WITH_COMMENT} WHERE h.article_id = ? ORDER BY h.created_at ASC"),
        &[&article],
        |r| db::object(r, HIGHLIGHT),
    )
    .map(Value::from)
}

pub fn add_highlight(db: &Connection, article: &str, anchor: &Value, color: &str, text: &str) -> Res<Value> {
    let id = new_id();
    run(
        db,
        "INSERT INTO highlights (id, article_id, color, anchor_data, selected_text) VALUES (?, ?, ?, ?, ?)",
        &[&id, &article, &color, &anchor.to_string(), &text],
    )?;
    highlight(db, &id)
}

pub fn recolor_highlight(db: &Connection, id: &str, color: &str) -> Res<Value> {
    run(db, "UPDATE highlights SET color = ?, updated_at = datetime('now') WHERE id = ?", &[&color, &id])?;
    highlight(db, id)
}

pub fn delete_highlight(db: &Connection, id: &str) -> Res<()> {
    run(db, "DELETE FROM highlights WHERE id = ?", &[&id]).map(drop)
}

pub fn upsert_comment(db: &Connection, id: &str, text: &str) -> Res<Value> {
    run(
        db,
        "INSERT INTO comments (id, highlight_id, text) VALUES (?, ?, ?) ON CONFLICT(highlight_id) DO UPDATE SET text = excluded.text, updated_at = datetime('now')",
        &[&new_id(), &id, &text],
    )?;
    highlight(db, id)
}

pub fn delete_comment(db: &Connection, id: &str) -> Res<Value> {
    run(db, "DELETE FROM comments WHERE highlight_id = ?", &[&id])?;
    highlight(db, id)
}
