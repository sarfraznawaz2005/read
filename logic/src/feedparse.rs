//! Reads RSS 0.9, 1.0, 2.0 and Atom, the way the original's rss-parser did.
use super::{Res, feeds::Entry, js};
use indexmap::IndexMap;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Default, Debug)]
struct Node {
    attrs: IndexMap<String, String>,
    text: String,
    cdata: bool,
    children: IndexMap<String, Vec<Node>>,
}

pub struct Feed {
    pub title: String,
    pub site: Option<String>,
    pub items: Vec<Entry>,
}

/// The text of a downloaded feed: byte order mark, then the server's charset, then the one in the XML declaration.
pub fn decode(bytes: &[u8], content_type: &str) -> String {
    static CHARSET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)(?:charset|encoding)\s*=\s*["']?([\w.:-]+)"#).expect("valid"));
    let start = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned();
    let declared = start
        .trim_start()
        .starts_with("<?xml")
        .then(|| start.split("?>").next().unwrap_or("").to_string());
    let find = |text: &str| CHARSET.captures(text).and_then(|c| encoding_rs::Encoding::for_label(c[1].as_bytes()));
    let encoding = find(content_type).or_else(|| find(&declared.unwrap_or_default())).unwrap_or(encoding_rs::UTF_8);
    encoding.decode(bytes).0.into_owned()
}

fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out += &rest[..at];
        rest = &rest[at..];
        let end = rest.find(';').filter(|e| *e <= 12);
        let decoded = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32),
            n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        });
        match (decoded, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            // Not an XML name, such as "&nbsp;": it stays, and is decoded with the HTML.
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

fn parse_xml(xml: &str) -> Res<(String, Node)> {
    static ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([^\s=/"'<>]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("valid"));
    let mut stack: Vec<(String, Node)> = Vec::new();
    let mut rest = xml.trim_start_matches('\u{feff}');
    let bad = |what: &str| Err(format!("The feed is not valid XML: {what}"));
    loop {
        let Some(at) = rest.find('<') else {
            return bad(if stack.is_empty() { "no content" } else { "it ends too early" });
        };
        if let Some((_, top)) = stack.last_mut() {
            top.text += &unescape(&rest[..at]);
        }
        rest = &rest[at..];
        // Sections that end with their own mark.
        let special = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")]
            .into_iter()
            .find(|(open, _)| rest.starts_with(open));
        if let Some((open, close)) = special {
            let Some(end) = rest[open.len()..].find(close) else {
                return bad("an unclosed section");
            };
            if let (true, Some((_, top))) = (open == "<![CDATA[", stack.last_mut()) {
                top.text += &rest[open.len()..open.len() + end];
                top.cdata = true;
            }
            rest = &rest[open.len() + end + close.len()..];
            continue;
        }
        if rest.starts_with("<!") {
            // DOCTYPE, with an optional [ ... ] part.
            let end = match (rest.find('['), rest.find('>')) {
                (Some(b), Some(g)) if b < g => rest.find("]>").map(|e| e + 1),
                (_, g) => g,
            };
            let Some(end) = end else { return bad("an unclosed section") };
            rest = &rest[end + 1..];
            continue;
        }
        // The end of the tag, past any ">" inside an attribute value.
        let mut quote = None;
        let end = rest.char_indices().skip(1).find_map(|(i, c)| match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                None
            }
            (Some(q), c) if q == c => {
                quote = None;
                None
            }
            (None, '>') => Some(i),
            _ => None,
        });
        let Some(end) = end else { return bad("an unclosed tag") };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closed = if let Some(name) = tag.strip_prefix('/') {
            let Some((open, node)) = stack.pop() else {
                return bad("an unexpected closing tag");
            };
            if open != name.trim() {
                return bad(&format!("<{open}> is closed as </{}>", name.trim()));
            }
            Some((open, node))
        } else {
            let body = tag.strip_suffix('/').unwrap_or(tag);
            let name = body.split(|c: char| c.is_whitespace()).next().unwrap_or("").to_string();
            let attrs = ATTR
                .captures_iter(&body[name.len()..])
                .map(|c| (c[1].to_string(), unescape(c.get(2).or(c.get(3)).map_or("", |m| m.as_str()))))
                .collect();
            let node = Node { attrs, ..Node::default() };
            if tag.ends_with('/') {
                Some((name, node))
            } else {
                stack.push((name, node));
                None
            }
        };
        if let Some((name, mut node)) = closed {
            if !node.cdata && node.text.chars().all(js::is_space) && !(node.attrs.is_empty() && node.children.is_empty()) {
                node.text.clear();
            }
            match stack.last_mut() {
                Some((_, parent)) => parent.children.entry(name).or_default().push(node),
                None => return Ok((name, node)),
            }
        }
    }
}

impl Node {
    fn first(&self, name: &str) -> Option<&Node> {
        self.children.get(name)?.first()
    }

    fn text_of(&self, name: &str) -> Option<String> {
        self.first(name).map(Node::inner)
    }

    /// The node's text, or for XHTML content its markup.
    fn inner(&self) -> String {
        if self.children.is_empty() || !self.text.is_empty() {
            return self.text.clone();
        }
        let mut out = String::from("<div>");
        self.write(&mut out);
        out + "</div>"
    }

    fn write(&self, out: &mut String) {
        *out += &self.text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        for (name, nodes) in &self.children {
            for node in nodes {
                *out += &format!("<{name}>");
                node.write(out);
                *out += &format!("</{name}>");
            }
        }
    }

    /// The `rel` link, or the first one.
    fn link(&self, rel: &str) -> Option<String> {
        let links = self.children.get("link")?;
        links
            .iter()
            .find(|l| l.attrs.get("rel").is_some_and(|r| r == rel))
            .or(links.first())?
            .attrs
            .get("href")
            .cloned()
    }
}

/// Like the browser's `textContent`: what is inside a <template> does not belong to the page.
fn text_of_html(html: &str) -> String {
    let page = scraper::Html::parse_fragment(html);
    let shown = |n: &ego_tree::NodeRef<scraper::Node>| !n.ancestors().any(|a| a.value().as_element().is_some_and(|e| e.name() == "template"));
    page.root_element()
        .descendants()
        .filter(shown)
        .filter_map(|n| n.value().as_text().map(|t| t.to_string()))
        .collect()
}

/// Text of an HTML piece: tags removed, "&#39;" decoded, white space joined. None when nothing is left.
pub fn strip_html(html: Option<&str>) -> Option<String> {
    let html = html.filter(|h| !h.is_empty())?;
    let text: String = if html.contains(['<', '&']) { text_of_html(html) } else { html.to_string() };
    let text = js::words(&text).collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// rss-parser's "snippet": tags out, with a line break where a block starts or ends.
fn snippet(html: &str) -> String {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"([^\n])</?(?:h|br|p|ul|ol|li|blockquote|section|table|tr|div)(?s-u:.)*?>([^\n])"
                .replace("(?s-u:.)", r"[^\r\u{2028}\u{2029}]")
                .as_str(),
        )
        .expect("valid")
    });
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^\r\u{2028}\u{2029}]*?>").expect("valid"));
    let text = BLOCK.replace_all(html, "$1\n$2");
    let text = TAG.replace_all(&text, "");
    if !text.contains('&') {
        return text.into_owned();
    }
    text_of_html(&text.replace('<', "&lt;"))
}

fn iso(text: &str) -> Option<String> {
    js::parse_date(text).map(js::iso)
}

/// `address` is where the feed came from: its name when it has no title, and the base of relative links.
pub fn parse(xml: &str, address: &str) -> Res<Feed> {
    if js::trim(xml).is_empty() {
        return Err("Unable to parse XML.".into());
    }
    let (name, root) = parse_xml(xml)?;
    let version = root.attrs.get("version").map_or("", String::as_str);
    let base = url::Url::parse(address).ok();
    let absolute = |link: String| match (&base, url::Url::parse(&link)) {
        (Some(base), Err(_)) if !link.is_empty() => base.join(&link).map_or(link, Into::into),
        _ => link,
    };
    let (title, site, items) = if name == "feed" {
        let entries = root.children.get("entry").map_or(&[][..], Vec::as_slice);
        (
            root.text_of("title"),
            root.link("alternate"),
            entries.iter().map(atom_entry).collect::<Vec<_>>(),
        )
    } else {
        let rdf = name == "rdf:RDF";
        if !rdf && !(name == "rss" && (version.starts_with('2') || version.contains("0.9"))) {
            return Err("Feed not recognized as RSS 1 or 2.".into());
        }
        let channel = root.first("channel").ok_or("The feed has no channel.")?;
        let items = if rdf { &root } else { channel }.children.get("item").map_or(&[][..], Vec::as_slice);
        (
            channel.text_of("title").or_else(|| channel.text_of("dc:title")),
            channel.text_of("link"),
            items.iter().map(rss_item).collect(),
        )
    };
    Ok(Feed {
        title: strip_html(title.as_deref()).unwrap_or_else(|| address.to_string()),
        site: site.map(|s| absolute(s.trim().to_string())),
        items: items
            .into_iter()
            .filter(|i| !i.link.is_empty())
            .map(|i| Entry { link: absolute(i.link), ..i })
            .collect(),
    })
}

fn rss_item(item: &Node) -> Entry {
    // An empty <link/> is common. The guid is then the address, if it is one.
    let guid = || item.text_of("guid").filter(|g| g.trim().starts_with("http"));
    let link = item
        .text_of("link")
        .filter(|l| !js::trim(l).is_empty())
        .or_else(guid)
        .or_else(|| item.text_of("guid"))
        .unwrap_or_default();
    let date = item.text_of("pubDate").filter(|d| !d.is_empty()).or_else(|| item.text_of("dc:date"));
    let summary = item.text_of("description").map(|d| snippet(&d)).or_else(|| item.text_of("summary"));
    Entry {
        title: strip_html(item.text_of("title").or_else(|| item.text_of("dc:title")).as_deref()),
        link: js::trim(&link).to_string(),
        summary: strip_html(summary.as_deref()),
        published_at: date.as_deref().and_then(iso).or_else(|| item.text_of("pubDate").filter(|d| !d.is_empty())),
    }
}

fn atom_entry(entry: &Node) -> Entry {
    let date = ["published", "updated"].iter().find_map(|n| entry.text_of(n).as_deref().and_then(iso));
    let summary = entry.text_of("content").map(|c| snippet(&c)).or_else(|| entry.text_of("summary"));
    Entry {
        title: strip_html(entry.text_of("title").as_deref()),
        link: entry.link("alternate").map(|l| js::trim(&l).to_string()).unwrap_or_default(),
        summary: strip_html(summary.as_deref()),
        published_at: date,
    }
}

/// Reads an OPML file's subscriptions: (title, address, site).
pub fn opml(xml: &str) -> Res<Vec<(String, String, Option<String>)>> {
    fn collect(node: &Node, out: &mut Vec<(String, String, Option<String>)>) {
        for outline in node.children.get("outline").into_iter().flatten() {
            let attr = |n: &str| outline.attrs.get(n).filter(|v| !v.is_empty()).cloned();
            if let Some(url) = attr("xmlUrl") {
                out.push((attr("title").or_else(|| attr("text")).unwrap_or_default(), url, attr("htmlUrl")));
            }
            collect(outline, out);
        }
    }
    let (name, root) = parse_xml(xml)?;
    let body = root.first("body").filter(|_| name == "opml").ok_or("This is not an OPML file.")?;
    let mut out = Vec::new();
    collect(body, &mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_and_atom() {
        let f = parse("<?xml version='1.0'?><rss version=\"2.0\"><channel><title>A &amp;amp; B</title><link>https://x.example/</link><item><title><![CDATA[Josh&#39;s <b>post</b>]]></title><link/><guid>https://x.example/1</guid><pubDate>Tue, 05 Mar 2024 10:00:00 GMT</pubDate><description>&lt;p&gt;One&lt;/p&gt;&lt;p&gt;Two&lt;/p&gt;</description></item></channel></rss>", "https://x.example/feed").unwrap();
        assert_eq!(f.title, "A & B");
        assert_eq!(
            f.items,
            [Entry {
                title: Some("Josh's post".into()),
                link: "https://x.example/1".into(),
                summary: Some("One Two".into()),
                published_at: Some("2024-03-05T10:00:00.000Z".into())
            }]
        );
        let f = parse("<feed xmlns='http://www.w3.org/2005/Atom'><title>T</title><entry><title type='html'>x &amp;lt; y</title><link rel='self' href='/no'/><link rel='alternate' href='/yes'/><updated>2024-03-05T10:00:00+01:00</updated></entry></feed>", "https://x.example/feed").unwrap();
        assert_eq!(
            f.items,
            [Entry {
                title: Some("x < y".into()),
                link: "https://x.example/yes".into(),
                summary: None,
                published_at: Some("2024-03-05T09:00:00.000Z".into())
            }]
        );
        assert!(parse("<html><body/></html>", "x").is_err());
    }

    #[test]
    fn old_charsets() {
        assert_eq!(
            decode(b"<?xml version='1.0' encoding='windows-1252'?><a>\x93</a>", "text/xml"),
            "<?xml version='1.0' encoding='windows-1252'?><a>\u{201c}</a>"
        );
    }
}
