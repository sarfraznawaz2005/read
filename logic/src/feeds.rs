//! Subscriptions and their entries.
use super::{
    Res,
    db::{self, As::*, all, count, new_id, one, run, transaction},
    feedparse::Feed,
    js,
    library::{self, normalize_url},
    settings,
};
use rusqlite::{Connection, ToSql};
use serde_json::{Value, json};

const FEED: &[(&str, &str, db::As)] = &[
    ("id", "id", Plain),
    ("title", "title", Html),
    ("feedUrl", "feed_url", Plain),
    ("siteUrl", "site_url", Plain),
    ("addedAt", "added_at", Plain),
    ("itemCount", "item_count", Plain),
    ("unreadCount", "unread_count", Plain),
    ("lastCheckedAt", "last_checked_at", Plain),
    ("lastError", "last_error", Plain),
    ("failureCount", "failure_count", Plain),
];
const ITEM: &[(&str, &str, db::As)] = &[
    ("id", "id", Plain),
    ("feedId", "feed_id", Plain),
    ("feedTitle", "feed_title", Html),
    ("title", "title", Plain),
    ("link", "link", Plain),
    ("summary", "summary", Plain),
    ("publishedAt", "published_at", Plain),
    ("fetchedAt", "fetched_at", Plain),
    ("savedArticleId", "saved_article_id", Plain),
    ("isRead", "is_read", Bool),
    ("readAt", "read_at", Plain),
];
const FEEDS: &str = "SELECT f.*,
    (SELECT COUNT(*) FROM feed_items fi WHERE fi.feed_id = f.id AND fi.is_pruned = 0) AS item_count,
    (SELECT COUNT(*) FROM feed_items fi WHERE fi.feed_id = f.id AND fi.is_pruned = 0 AND fi.is_read = 0) AS unread_count
  FROM feeds f";
const ITEMS: &str = "SELECT fi.*, f.title AS feed_title FROM feed_items fi JOIN feeds f ON f.id = fi.feed_id";
/// Newest first. A publish date later than the fetch is an event in the future, so the fetch time counts instead.
const NEWEST: &str = "COALESCE(MIN(datetime(published_at), datetime(fetched_at)), datetime(fetched_at)) DESC, datetime(fetched_at) DESC";

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub title: Option<String>,
    pub link: String,
    pub summary: Option<String>,
    pub published_at: Option<String>,
}

pub fn list(db: &Connection) -> Res<Value> {
    all(db, &format!("{FEEDS} ORDER BY unread_count DESC, f.title COLLATE NOCASE ASC"), &[], |r| {
        db::object(r, FEED)
    })
    .map(Value::from)
}

pub fn feed(db: &Connection, id: &str) -> Res<Value> {
    Ok(one(db, &format!("{FEEDS} WHERE f.id = ?"), &[&id], |r| db::object(r, FEED))?.unwrap_or_default())
}

pub fn by_url(db: &Connection, url: &str) -> Res<Option<Value>> {
    let target = normalize_url(url);
    let found = all(db, "SELECT id, feed_url FROM feeds", &[], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let id = found
        .iter()
        .find(|(_, u)| *u == target)
        .or_else(|| found.iter().find(|(_, u)| normalize_url(u) == target));
    id.map(|(id, _)| feed(db, id)).transpose()
}

pub fn insert(db: &Connection, title: &str, url: &str, site: Option<&str>) -> Res<String> {
    let id = new_id();
    run(
        db,
        "INSERT INTO feeds (id, title, feed_url, site_url) VALUES (?, ?, ?, ?)",
        &[&id, &title, &url, &site],
    )?;
    Ok(id)
}

pub fn rename(db: &Connection, id: &str, title: &str) -> Res<Value> {
    run(db, "UPDATE feeds SET title = ? WHERE id = ?", &[&title, &id])?;
    feed(db, id)
}

pub fn delete(db: &Connection, ids: &[&str]) -> Res<()> {
    transaction(db, || ids.iter().try_for_each(|id| run(db, "DELETE FROM feeds WHERE id = ?", &[id]).map(drop)))
}

pub fn mark_ok(db: &Connection, id: &str) -> Res<usize> {
    run(
        db,
        "UPDATE feeds SET last_checked_at = datetime('now'), last_error = NULL, failure_count = 0 WHERE id = ?",
        &[&id],
    )
}

pub fn mark_failed(db: &Connection, id: &str, message: &str) -> Res<usize> {
    run(
        db,
        "UPDATE feeds SET last_checked_at = datetime('now'), last_error = ?, failure_count = failure_count + 1 WHERE id = ?",
        &[&message, &id],
    )
}

pub fn add_items(db: &Connection, feed: &str, items: &[Entry]) -> Res<usize> {
    transaction(db, || {
        items.iter().try_fold(0, |n, i| {
            let args: [&dyn ToSql; 6] = [&new_id(), &feed, &i.title, &i.link, &i.summary, &i.published_at];
            Ok(n + run(
                db,
                "INSERT INTO feed_items (id, feed_id, title, link, summary, published_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(feed_id, link) DO NOTHING",
                &args,
            )?)
        })
    })
}

pub fn list_items(db: &Connection, feed: &str) -> Res<Value> {
    // Without the feed's name: the page shows it only in the list of all feeds.
    let columns: Vec<_> = ITEM.iter().copied().filter(|c| c.0 != "feedTitle").collect();
    all(
        db,
        &format!("{ITEMS} WHERE fi.feed_id = ? AND fi.is_pruned = 0 ORDER BY {NEWEST}"),
        &[&feed],
        |r| db::object(r, &columns),
    )
    .map(Value::from)
}

pub fn list_all_items(db: &Connection) -> Res<Value> {
    all(db, &format!("{ITEMS} WHERE fi.is_pruned = 0 ORDER BY {NEWEST} LIMIT 500"), &[], |r| {
        db::object(r, ITEM)
    })
    .map(Value::from)
}

pub fn item(db: &Connection, id: &str) -> Res<Value> {
    Ok(one(db, &format!("{ITEMS} WHERE fi.id = ?"), &[&id], |r| db::object(r, ITEM))?.unwrap_or_default())
}

pub fn mark_saved(db: &Connection, item: &str, article: &str) -> Res<usize> {
    run(db, "UPDATE feed_items SET saved_article_id = ? WHERE id = ?", &[&article, &item])
}

pub fn mark_item(db: &Connection, id: &str, read: bool) -> Res<Value> {
    run(
        db,
        "UPDATE feed_items SET is_read = ?1, read_at = CASE WHEN ?1 THEN datetime('now') END WHERE id = ?2",
        &[&read, &id],
    )?;
    item(db, id)
}

pub fn mark_all_read(db: &Connection, feed: Option<&str>) -> Res<()> {
    run(
        db,
        "UPDATE feed_items SET is_read = 1, read_at = datetime('now') WHERE is_read = 0 AND (?1 IS NULL OR feed_id = ?1)",
        &[&feed],
    )
    .map(drop)
}

pub fn unread_total(db: &Connection) -> i64 {
    count(db, "SELECT COUNT(*) FROM feed_items WHERE is_read = 0 AND is_pruned = 0", &[]).unwrap_or(0)
}

/// Entries over the limit stay as empty, hidden rows. A deleted row would come back as unread with the next scan.
pub fn prune_old(db: &Connection, max: i64) -> Res<usize> {
    run(
        db,
        &format!(
            "UPDATE feed_items SET is_pruned = 1, title = NULL, summary = NULL WHERE is_pruned = 0 AND id NOT IN (SELECT id FROM feed_items WHERE is_pruned = 0 ORDER BY {NEWEST} LIMIT ?)"
        ),
        &[&max],
    )
}

/// Only read entries grow too old: an unread one is never lost to its age.
pub fn prune_expired(db: &Connection, max_days: f64, now: i64) -> Res<usize> {
    let cutoff = now as f64 - max_days * 86_400_000.0;
    let rows = all(
        db,
        "SELECT id, published_at, fetched_at FROM feed_items WHERE is_pruned = 0 AND is_read = 1",
        &[],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?)),
    )?;
    let old: Vec<String> = rows
        .into_iter()
        .filter(|(_, published, fetched)| {
            let fetched = js::parse_date(&format!("{}Z", fetched.replacen(' ', "T", 1)));
            let published = published.as_deref().and_then(js::parse_date);
            published
                .into_iter()
                .chain(fetched)
                .min()
                .filter(|_| fetched.is_some())
                .is_some_and(|t| (t as f64) < cutoff)
        })
        .map(|(id, ..)| id)
        .collect();
    transaction(db, || {
        old.iter().try_fold(0, |n, id| {
            Ok(n + run(db, "UPDATE feed_items SET is_pruned = 1, title = NULL, summary = NULL WHERE id = ?", &[id])?)
        })
    })
}

fn limited(db: &Connection, items: Vec<Entry>) -> Res<Vec<Entry>> {
    let s = settings::get(db)?;
    let n = |key: &str| s[key].as_f64().unwrap_or(0.0);
    Ok(limit(items, n("feedMaxAgeDays"), n("feedMaxEntriesPerFeed"), js::now_ms()))
}

/// Subscribes to a feed that was just read.
pub fn subscribe(db: &Connection, url: &str, found: Feed) -> Res<Value> {
    // Added twice while it was loading.
    if let Some(feed) = by_url(db, url)? {
        return Ok(feed);
    }
    let id = insert(db, &found.title, url, found.site.as_deref())?;
    add_items(db, &id, &limited(db, found.items)?)?;
    feed(db, &id)
}

/// Reads one feed again. Returns the number of new entries.
pub fn refresh(db: &Connection, id: &str, read: &mut dyn FnMut(&str) -> Res<Feed>) -> Res<usize> {
    let feed = feed(db, id)?;
    let url = feed["feedUrl"].as_str().ok_or_else(|| format!("Feed {id} not found"))?;
    let done = read(url).and_then(|f| add_items(db, id, &limited(db, f.items)?));
    match &done {
        Ok(_) => mark_ok(db, id)?,
        Err(e) => mark_failed(db, id, e)?,
    };
    done
}

/// Reads every feed, one after the other, then removes what is over the limits.
pub fn scan(db: &Connection, read: &mut dyn FnMut(&str) -> Res<Feed>) -> Res<Value> {
    let list = list(db)?;
    let ids: Vec<&str> = list.as_array().into_iter().flatten().filter_map(|f| f["id"].as_str()).collect();
    let (mut new, mut failed) = (0, 0);
    for id in &ids {
        match refresh(db, id, read) {
            Ok(n) => new += n,
            Err(_) => failed += 1,
        }
    }
    let s = settings::get(db)?;
    if let Some(max) = s["feedMaxTotalEntries"].as_f64().filter(|n| *n > 0.0) {
        prune_old(db, max as i64)?;
    }
    if let Some(days) = s["feedMaxAgeDays"].as_f64().filter(|n| *n > 0.0) {
        prune_expired(db, days, js::now_ms())?;
    }
    Ok(json!({"newItems": new, "feedsScanned": ids.len(), "feedsFailed": failed}))
}

/// The article of a feed entry: Ok(new pending article's id) or Err(the article it is in the library already), with its address.
pub fn start_saving(db: &Connection, id: &str, category: Option<&str>) -> Res<(String, Result<String, Value>)> {
    let entry = item(db, id)?;
    let url = normalize_url(entry["link"].as_str().ok_or_else(|| format!("Feed item {id} not found"))?);
    if let Some(article) = library::article_by_url(db, &url)? {
        mark_saved(db, id, article["id"].as_str().unwrap_or(""))?;
        return Ok((url, Err(article)));
    }
    let article = library::insert_pending(db, &url, category)?;
    Ok((url, Ok(article)))
}

/// The user's limits for one feed: age first, then the newest `max_entries`. An entry without a usable date is never too old.
pub fn limit(items: Vec<Entry>, max_days: f64, max_entries: f64, now: i64) -> Vec<Entry> {
    let time = |i: &Entry| i.published_at.as_deref().and_then(js::parse_date);
    let cutoff = now as f64 - max_days * 86_400_000.0;
    let mut items: Vec<Entry> = items
        .into_iter()
        .filter(|i| max_days <= 0.0 || time(i).is_none_or(|t| t as f64 >= cutoff))
        .collect();
    if max_entries > 0.0 {
        items.sort_by_key(|i| std::cmp::Reverse(time(i).unwrap_or(0)));
        items.truncate(max_entries as usize);
    }
    items
}
