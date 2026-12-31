//! Subscriptions as an OPML file.
use super::{Res, feedparse, feeds, library::normalize_url};
use rusqlite::Connection;
use serde_json::Value;

/// Returns (added, skipped).
pub fn import(db: &Connection, xml: &str) -> Res<(usize, usize)> {
    let (mut added, mut skipped) = (0, 0);
    for (title, url, site) in feedparse::opml(xml)? {
        let url = normalize_url(&url);
        if feeds::by_url(db, &url)?.is_some() {
            skipped += 1;
            continue;
        }
        feeds::insert(db, if title.is_empty() { &url } else { &title }, &url, site.as_deref())?;
        added += 1;
    }
    Ok((added, skipped))
}

pub fn export(db: &Connection) -> Res<String> {
    let esc = |v: &Value| {
        v.as_str()
            .unwrap_or("")
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n  <head>\n    <title>Read! Subscriptions</title>\n  </head>\n  <body>",
    );
    let list = feeds::list(db)?;
    let list = list.as_array().map_or(&[][..], Vec::as_slice);
    if !list.is_empty() {
        out.push('\n');
    }
    for f in list {
        let title = esc(&f["title"]);
        out += &format!(
            "    <outline text=\"{title}\" title=\"{title}\" type=\"rss\" xmlUrl=\"{}\" htmlUrl=\"{}\"></outline>\n",
            esc(&f["feedUrl"]),
            esc(&f["siteUrl"])
        );
    }
    Ok(out + if list.is_empty() { "" } else { "  " } + "</body>\n</opml>\n")
}
