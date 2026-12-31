//! Reading statistics. Days are the user's own days, not UTC days.
use super::{
    Res,
    db::{all, count, one},
    js,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;

const WORDS_PER_MINUTE: f64 = 200.0;

pub fn get(db: &Connection) -> Res<Value> {
    let total = count(db, "SELECT COUNT(*) FROM articles", &[])?;
    let read = count(db, "SELECT SUM(is_read) FROM articles", &[])?;
    let day = |ago: i64| -> Res<String> { Ok(one(db, "SELECT date('now', 'localtime', ?)", &[&format!("-{ago} days")], |r| r.get(0))?.unwrap_or_default()) };
    let days: HashSet<String> = all(
        db,
        "SELECT DISTINCT date(read_at, 'localtime') FROM articles WHERE read_at IS NOT NULL",
        &[],
        |r| r.get::<_, Option<String>>(0),
    )?
    .into_iter()
    .flatten()
    .collect();
    // Nothing read yet today does not end a streak.
    let mut ago = i64::from(!days.contains(&day(0)?));
    let mut streak = 0;
    while days.contains(&day(ago)?) {
        streak += 1;
        ago += 1;
    }
    let mut per_day = Vec::new();
    for ago in (0..14).rev() {
        let date = day(ago)?;
        per_day.push(json!({"date": date, "count": count(db, "SELECT COUNT(*) FROM articles WHERE date(read_at, 'localtime') = ?", &[&date])?}));
    }
    let per_category = all(
        db,
        "SELECT c.id, c.name, COUNT(a.id), COALESCE(SUM(a.is_read), 0) FROM categories c LEFT JOIN articles a ON a.category_id = c.id GROUP BY c.id ORDER BY c.name COLLATE NOCASE ASC",
        &[],
        |r| {
            Ok(json!({"categoryId": r.get::<_, String>(0)?, "categoryName": r.get::<_, String>(1)?, "total": r.get::<_, i64>(2)?, "read": r.get::<_, i64>(3)?}))
        },
    )?;
    let words: usize = all(db, "SELECT content_text FROM articles WHERE content_text IS NOT NULL", &[], |r| {
        Ok(js::words(&r.get::<_, String>(0)?).count())
    })?
    .into_iter()
    .sum();
    Ok(json!({
        "totalArticles": total,
        "readArticles": read,
        "readPercent": if total > 0 { (read as f64 / total as f64 * 100.0 + 0.5).floor() as i64 } else { 0 },
        "streakDays": streak,
        "perDay": per_day,
        "perCategory": per_category,
        "estReadingTimeMinutes": (words as f64 / WORDS_PER_MINUTE + 0.5).floor() as i64,
        "totalHighlights": count(db, "SELECT COUNT(*) FROM highlights", &[])?,
    }))
}
