//! The app's own pages, built from `ui/` with `npm run build` and kept inside the program.
use std::borrow::Cow;

#[rustfmt::skip]
static UI: &[(&str, &[u8])] = &[
    ("/assets/bridge.js", include_bytes!("../ui/dist/assets/bridge.js")),
    ("/assets/browserChrome.js", include_bytes!("../ui/dist/assets/browserChrome.js")),
    ("/assets/extractArticle.js", include_bytes!("../ui/dist/assets/extractArticle.js")),
    ("/assets/index.css", include_bytes!("../ui/dist/assets/index.css")),
    ("/assets/index.js", include_bytes!("../ui/dist/assets/index.js")),
    ("/browser-chrome.html", include_bytes!("../ui/dist/browser-chrome.html")),
    ("/index.html", include_bytes!("../ui/dist/index.html")),
];

pub fn get(path: &str) -> Option<(Cow<'static, [u8]>, &'static str)> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let (name, bytes) = UI.iter().find(|(name, _)| *name == path)?;
    let mime = match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        _ => "application/octet-stream",
    };
    Some((Cow::Borrowed(bytes), mime))
}
