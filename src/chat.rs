//! The AI chat and the search index, on threads.
use crate::{
    app::app,
    embed,
    ipc::Reply,
    net::{self, Provider},
    win,
};
use readapp::logic::{Res, ai, db, library, settings};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
struct Session {
    history: Vec<Value>,
    /// Set while an answer is being written. True stops it.
    stop: Option<Arc<AtomicBool>>,
}

#[derive(Default)]
pub struct Chat {
    sessions: RefCell<HashMap<String, Session>>,
    timers: RefCell<HashMap<String, usize>>,
    download: Cell<Option<u32>>,
    waiting: RefCell<Vec<Reply>>,
    error: RefCell<Option<String>>,
}

struct Question {
    file: PathBuf,
    data: PathBuf,
    provider: Provider,
    history: Vec<Value>,
    article: Option<String>,
    stop: Arc<AtomicBool>,
}

/// Returns the answer and the articles it used.
fn answer(q: &Question, token: &mut dyn FnMut(String)) -> Res<(String, Vec<Value>)> {
    let db = db::open_reader(&q.file)?;
    let mut used = Vec::new();
    if let Some(id) = &q.article {
        let article = library::article(&db, id)?;
        if article.is_null() {
            return Err("Article not found.".into());
        }
        used.push(json!({"articleId": id, "title": article["title"].as_str().unwrap_or("Untitled")}));
        let text = q
            .provider
            .chat(&ai::article_prompt(&article), &q.history, &[], &q.stop, token, &mut |_, _| Ok(String::new()))?;
        return Ok((text, used));
    }
    let mut vectors = embed::lazy(q.data.clone());
    let tools = ai::tools(embed::ready(&q.data));
    let text = q.provider.chat(ai::LIBRARY_PROMPT, &q.history, &tools, &q.stop, token, &mut |name, args| {
        ai::call_tool(&db, name, args, &mut used, &mut vectors)
    })?;
    Ok((text, used))
}

pub fn provider(name: Option<&str>, key: Option<&str>, model: Option<&str>) -> Res<Provider> {
    let app = app();
    let saved = settings::ai(&app.db)?;
    let (name, model) = match name {
        Some(name) => (name.to_string(), model.map(str::to_string)),
        None => (
            saved["provider"].as_str().unwrap_or("").to_string(),
            saved["model"].as_str().map(str::to_string),
        ),
    };
    let key = key.map_or_else(|| settings::api_key(&app.db, &app.vault, &name), |k| Ok(k.to_string()))?;
    Ok(Provider { name, key, model })
}

fn index(file: &Path, data: &Path, ids: &[String]) -> Res<usize> {
    let db = db::open(file)?;
    let mut vectors = embed::lazy(data.to_path_buf());
    let mut done = 0;
    for id in ids {
        match ai::index_article(&db, id, &mut vectors) {
            Ok(()) => done += 1,
            Err(e) => crate::errlog::write("SEARCH INDEX", &e),
        }
    }
    Ok(done)
}

impl Chat {
    pub fn send(&self, params: &Value) -> Res<Value> {
        let session = params["sessionId"].as_str().unwrap_or("").to_string();
        self.abort(&session);
        let provider = provider(None, None, None)?;
        let stop = Arc::new(AtomicBool::new(false));
        let question = json!({"role": "user", "content": params["content"]});
        let mut sessions = self.sessions.borrow_mut();
        let s = sessions.entry(session.clone()).or_default();
        s.stop = Some(stop.clone());
        let history: Vec<Value> = s.history.iter().cloned().chain([question.clone()]).collect();
        let app = app();
        let q = Question {
            file: app.db_file.clone(),
            data: app.data.clone(),
            provider,
            history,
            article: params["scope"]["articleId"].as_str().map(str::to_string),
            stop: stop.clone(),
        };
        let message = db::new_id();
        let (id, own) = (message.clone(), stop.clone());
        let to = session.clone();
        win::background(
            move || {
                answer(&q, &mut |token| {
                    let (session, id, stop) = (to.clone(), id.clone(), own.clone());
                    win::on_ui(move || {
                        if !stop.load(Ordering::Relaxed) {
                            crate::app::app().send("ai:chatChunk", json!({"sessionId": session, "messageId": id, "token": token}));
                        }
                    });
                })
            },
            {
                let message = message.clone();
                move |result| {
                    // Stopped or cleared: this answer belongs to nothing any more.
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let app = crate::app::app();
                    if let Some(s) = app.chat.sessions.borrow_mut().get_mut(&session) {
                        s.stop = None;
                        // A failed question does not stay, or the next one would be sent with it.
                        if let Ok((text, _)) = &result {
                            s.history.extend([question, json!({"role": "assistant", "content": text})]);
                        }
                    }
                    match result {
                        Ok((text, used)) => app.send(
                            "ai:chatComplete",
                            json!({"sessionId": session, "messageId": message, "content": text, "citations": used}),
                        ),
                        Err(e) => app.send("ai:chatError", json!({"sessionId": session, "error": e})),
                    }
                }
            },
        );
        Ok(json!({"messageId": message}))
    }

    pub fn abort(&self, session: &str) -> Value {
        let stop = self.sessions.borrow_mut().get_mut(session).and_then(|s| s.stop.take());
        if let Some(stop) = &stop {
            stop.store(true, Ordering::Relaxed);
        }
        json!({"success": stop.is_some()})
    }

    pub fn clear(&self, session: &str) -> Value {
        self.abort(session);
        self.sessions.borrow_mut().remove(session);
        json!({"success": true})
    }

    pub fn stop_all(&self) {
        self.sessions
            .borrow()
            .values()
            .filter_map(|s| s.stop.as_ref())
            .for_each(|s| s.store(true, Ordering::Relaxed));
    }

    // ---- search index ----

    /// Updates an article's part of the index soon after it was saved.
    pub fn index_soon(&self, id: &str) {
        if !embed::ready(&app().data) {
            return;
        }
        let key = id.to_string();
        let timer = win::after(1500, move || {
            let app = app();
            app.chat.timers.borrow_mut().remove(&key);
            let (file, data) = (app.db_file.clone(), app.data.clone());
            win::background(move || index(&file, &data, &[key]), |_| {});
        });
        if let Some(old) = self.timers.borrow_mut().insert(id.to_string(), timer) {
            win::cancel(old);
        }
    }

    pub fn index_all(&self, reply: Reply) {
        let app = app();
        if !embed::ready(&app.data) {
            return reply(Ok(json!({"success": false, "indexed": 0})));
        }
        let ids = db::all(&app.db, "SELECT id FROM articles WHERE extraction_status = 'ok'", &[], |r| {
            r.get::<_, String>(0)
        });
        let (file, data) = (app.db_file.clone(), app.data.clone());
        win::background(
            move || ids.and_then(|ids| index(&file, &data, &ids)),
            move |n| reply(n.map(|n| json!({"success": true, "indexed": n}))),
        );
    }

    pub fn model_status(&self) -> Res<Value> {
        let app = app();
        let count = |sql: &str| db::count(&app.db, sql, &[]);
        let ready = embed::ready(&app.data);
        let error = self.error.borrow().clone();
        let status = match (self.download.get(), ready, &error) {
            (Some(_), ..) => "downloading",
            (_, true, _) => "ready",
            (_, _, Some(_)) => "error",
            _ => "not_downloaded",
        };
        let indexed = count("SELECT COUNT(DISTINCT article_id) FROM article_chunks WHERE embedding IS NOT NULL")?;
        let mut out = json!({
            "status": status,
            "progress": self.download.get(),
            "sizeMb": if status == "ready" { embed::size_mb(&app.data) } else { 90 },
            "indexedArticles": indexed,
            "totalArticles": count("SELECT COUNT(*) FROM articles WHERE extraction_status = 'ok'")?.max(indexed),
        });
        if let (Some(e), "error") = (error, status) {
            out["message"] = e.into();
        }
        Ok(out)
    }

    pub fn download_model(&self, reply: Reply) {
        self.waiting.borrow_mut().push(reply);
        if self.download.get().is_some() {
            return;
        }
        fn progress(n: u32, text: String) {
            let app = app();
            app.chat.download.set(Some(n));
            app.send("ai:embeddingModelStatus", json!({"status": "downloading", "progress": n, "message": text}));
        }
        *self.error.borrow_mut() = None;
        progress(0, "Starting download…".into());
        let data = app().data.clone();
        win::background(
            move || embed::download(&data, |n| win::on_ui(move || progress(n, format!("Downloading model… {n}%")))),
            |result| {
                let app = app();
                app.chat.download.set(None);
                app.send(
                    "ai:embeddingModelStatus",
                    match &result {
                        Ok(()) => json!({"status": "ready", "progress": 100, "message": "Ready"}),
                        Err(e) => json!({"status": "error", "message": e}),
                    },
                );
                let ok = result.is_ok();
                *app.chat.error.borrow_mut() = result.err();
                app.chat.waiting.take().into_iter().for_each(|f| f(Ok(json!({"success": ok}))));
            },
        );
    }
}

/// The two questions the settings page asks a provider.
pub fn ask_provider(channel: &str, args: &[Value], reply: Reply) {
    let text = |i: usize| args.get(i).and_then(Value::as_str);
    let test = channel == "ai:testConnection";
    match provider(text(0), text(1), if test { text(2) } else { None }) {
        Ok(p) => win::background(move || if test { p.test() } else { p.models() }, move |v| reply(Ok(v))),
        Err(e) if test => reply(Ok(json!({"success": false, "error": e}))),
        Err(e) => reply(Err(e)),
    }
}

/// Downloads a page for an article.
pub fn fetch_page(url: String, done: impl FnOnce(Res<String>) + 'static) {
    win::background(move || net::page(&url), done);
}
