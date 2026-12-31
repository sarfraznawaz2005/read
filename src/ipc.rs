//! Answers the requests of the app's page. The channel names are those of the original app.
use crate::{app::app, chat, embed, net, notes, sites, win};
use readapp::logic::{
    self, Res, db, err, feeds,
    library::{self, normalize_url},
    opml, settings,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fs,
};

pub type Reply = Box<dyn FnOnce(Res<Value>)>;

/// Pages that are being turned into articles, by number.
#[derive(Default)]
pub struct Jobs {
    next: Cell<i64>,
    open: RefCell<HashMap<i64, Box<dyn FnOnce(Res<Value>)>>>,
}

impl Jobs {
    fn finish(&self, job: i64, result: Res<Value>) {
        let done = self.open.borrow_mut().remove(&job);
        if let Some(done) = done {
            done(result);
        }
    }
}

const JSON: &[(&str, &str)] = &[("JSON", "*.json")];
const OPML: &[(&str, &str)] = &[("OPML", "*.opml;*.xml")];

pub fn handle(channel: &str, args: &[Value], reply: Reply) {
    let app = app();
    if let ("ai:chat:abort" | "ai:chat:clear", Some(id)) = (channel, args.first().and_then(Value::as_str)) {
        return reply(Ok(if channel.ends_with("clear") { app.chat.clear(id) } else { app.chat.abort(id) }));
    }
    let interval = app.setting("feedScanIntervalMinutes");
    if let Some(result) = logic::call(&app.db, channel, args) {
        if channel == "settings:update" {
            settings_changed(&interval);
        } else if channel.starts_with("feed:") && !channel.starts_with("feed:list") {
            app.refresh_tray();
        }
        return reply(result);
    }
    let text = |i: usize| args.get(i).and_then(Value::as_str).unwrap_or("").to_string();
    let category = args.get(1).and_then(Value::as_str);
    match channel {
        "article:add" => add_article(&text(0), category, reply),
        "article:retryExtraction" => {
            let id = text(0);
            match library::article(&app.db, &id) {
                Ok(a) if a.is_object() => {
                    let had_text = a["contentHtml"].is_string();
                    extract(&id, a["url"].as_str().unwrap_or(""), move |result| {
                        // The old text is still there, so the article itself does not show the problem.
                        reply(match result {
                            Ok((_, Some(problem))) if had_text => Err(format!("The article could not be refreshed: {problem}\n\nThe saved text was kept.")),
                            other => other.map(|(a, _)| a),
                        });
                    });
                }
                Ok(_) => reply(Err(format!("Article {id} not found"))),
                Err(e) => reply(Err(e)),
            }
        }
        "extract:done" => {
            let result = args
                .get(2)
                .and_then(Value::as_str)
                .map_or_else(|| Ok(args.get(1).cloned().unwrap_or_default()), |e| Err(e.to_string()));
            app.jobs.finish(args.first().and_then(Value::as_i64).unwrap_or(0), result);
        }
        "feed:add" => add_feed(&text(0), reply),
        "feed:refresh" => {
            let (id, file) = (text(0), app.db_file.clone());
            win::background(
                move || db::open(&file).and_then(|db| feeds::refresh(&db, &id, &mut |url| net::feed(url))),
                move |n| {
                    crate::app::app().refresh_tray();
                    reply(n.map(Value::from));
                },
            );
        }
        "feed:refreshAll" => app.scan.start(reply),
        "feed:saveItemToLibrary" => save_item(&text(0), category, reply),

        "opml:import" => reply(pick_text("Import OPML", OPML).and_then(|t| {
            let Some(t) = t else { return Ok(Value::Null) };
            let (added, skipped) = opml::import(&app.db, &t)?;
            let text = format!("Imported {added} feed{}, skipped {skipped}", if added == 1 { "" } else { "s" });
            notes::show("OPML import complete", &text, open_feeds);
            Ok(json!({"added": added, "skipped": skipped}))
        })),
        "opml:export" => reply(opml::export(&app.db).and_then(|t| save_text("Export OPML", "read-feeds.opml", OPML, &t))),
        "settings:import" => reply(pick_text("Import Settings", JSON).and_then(|t| {
            let Some(t) = t else { return Ok(Value::Null) };
            let settings = settings::import(&app.db, &t)?;
            settings_changed(&interval);
            Ok(settings)
        })),
        "settings:export" => reply(settings::get(&app.db).and_then(|s| save_text("Export Settings", "read-settings.json", JSON, &format!("{s:#}")))),
        "settings:pickBackupFolder" => {
            let folder = win::pick(app.hwnd, "Choose Backup Folder", win::Pick::Folder, &[]);
            reply(folder.map_or(Ok(Value::Null), |f| {
                settings::update(&app.db, &json!({"backupFolderPath": f.to_string_lossy()}))
            }));
        }
        "backup:now" => reply(settings::back_up(&app.db, &settings::foreign_backups(&app.data))),

        "ai:updateSettings" => reply(settings::update_ai(&app.db, &app.vault, args.first().unwrap_or(&Value::Null))),
        "ai:listModels" | "ai:testConnection" => chat::ask_provider(channel, args, reply),
        "ai:embeddingModel:getStatus" => reply(app.chat.model_status()),
        "ai:embeddingModel:isReady" => reply(Ok(embed::ready(&app.data).into())),
        "ai:embeddingModel:download" => app.chat.download_model(reply),
        "ai:embeddingModel:reindexAll" => app.chat.index_all(reply),
        "ai:chat:send" => reply(app.chat.send(args.first().unwrap_or(&Value::Null))),

        "browser:open" => reply(done(|| sites::open_browser(&text(0)))),
        "browser:openExternal" => reply(done(|| sites::open_external(&text(0)))),
        "embed:show" => reply(done(|| app.embed.show(&text(0)))),
        "embed:destroy" => reply(done(|| app.embed.destroy())),
        "embed:openInWindow" => reply(done(|| sites::open_browser(&app.embed.url()))),
        "embed:setBounds" => {
            let n = |key: &str| args.first().and_then(|b| b[key].as_f64()).unwrap_or(0.0).max(0.0);
            app.embed.set_bounds([n("x"), n("y"), n("width"), n("height")]);
        }
        "embed:setVisible" => app.embed.set_visible(args.first() == Some(&json!(true))),
        "embed:copyLink" => win::copy_text(&app.embed.url()),
        "embed:back" | "embed:forward" | "embed:reload" => app.embed.act(&channel[6..]),
        _ => reply(Err(format!("There is no request named {channel}"))),
    }
}

/// What a click on a notification about feeds does.
pub fn open_feeds() {
    let app = app();
    app.show_window();
    app.send("app:openFeeds", Value::Null);
}

fn done(f: impl FnOnce()) -> Res<Value> {
    f();
    Ok(Value::Null)
}

fn settings_changed(old_interval: &Value) {
    let app = app();
    notes::start_with_windows(app.setting("startWithWindows") == true);
    if app.setting("feedScanIntervalMinutes") != *old_interval {
        app.scan.plan();
    }
}

fn pick_text(title: &str, kinds: &[(&str, &str)]) -> Res<Option<String>> {
    win::pick(app().hwnd, title, win::Pick::Open, kinds)
        .map(|p| fs::read(p).map(|b| logic::feedparse::decode(&b, "")).map_err(err))
        .transpose()
}

fn save_text(title: &str, name: &str, kinds: &[(&str, &str)], text: &str) -> Res<Value> {
    let Some(path) = win::pick(app().hwnd, title, win::Pick::Save(name), kinds) else {
        return Ok(Value::Null);
    };
    fs::write(&path, text).map_err(err)?;
    Ok(path.to_string_lossy().into())
}

// ---- articles ----

/// Downloads and reads an article. `finish` gets the article, and what went wrong if it has no new text.
fn extract(id: &str, url: &str, finish: impl FnOnce(Res<(Value, Option<String>)>) + 'static) {
    let id = id.to_string();
    let save = move |result: Res<Value>| {
        let app = app();
        let (article, problem) = match result {
            Ok(content) => (library::save_extracted(&app.db, &id, &content), None),
            Err(e) => (library::save_failure(&app.db, &id, &e), Some(e)),
        };
        if problem.is_none() {
            app.chat.index_soon(&id);
        }
        finish(article.and_then(|a| {
            if a.is_null() {
                Err("The article was deleted.".into())
            } else {
                Ok((a, problem))
            }
        }));
    };
    let address = url.to_string();
    chat::fetch_page(url.to_string(), move |html| match html {
        Err(e) => save(Err(e)),
        Ok(html) => {
            let app = app();
            let job = app.jobs.next.get() + 1;
            app.jobs.next.set(job);
            app.jobs.open.borrow_mut().insert(job, Box::new(save));
            app.send("extract", json!({"job": job, "url": address, "html": html}));
            win::after(60_000, move || {
                crate::app::app().jobs.finish(job, Err("Reading this page took too long.".into()))
            });
        }
    });
}

fn add_article(url: &str, category: Option<&str>, reply: Reply) {
    let app = app();
    let url = normalize_url(url);
    match library::start_article(&app.db, &url, category) {
        Ok(id) => extract(&id, &url, |r| reply(r.map(|(a, _)| a))),
        Err(e) => reply(Err(e)),
    }
}

/// Saves a feed entry. An article that is in the library already is used instead of a second copy.
fn save_item(item: &str, category: Option<&str>, reply: Reply) {
    let app = app();
    let item = item.to_string();
    match feeds::start_saving(&app.db, &item, category) {
        Err(e) => reply(Err(e)),
        Ok((_, Err(article))) => reply(Ok(article)),
        Ok((url, Ok(id))) => extract(&id.clone(), &url, move |r| {
            reply(r.and_then(|(a, _)| feeds::mark_saved(&crate::app::app().db, &item, &id).map(|_| a)));
        }),
    }
}

fn add_feed(url: &str, reply: Reply) {
    let url = normalize_url(url);
    match feeds::by_url(&app().db, &url) {
        Ok(Some(feed)) => return reply(Ok(feed)),
        Err(e) => return reply(Err(e)),
        Ok(None) => {}
    }
    let address = url.clone();
    win::background(
        move || net::feed(&address),
        move |found| {
            let app = app();
            let feed = found.and_then(|f| feeds::subscribe(&app.db, &url, f));
            app.refresh_tray();
            reply(feed);
        },
    );
}
