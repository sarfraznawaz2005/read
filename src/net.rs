//! Everything that comes from the internet: pages, feeds, AI answers and the search model. Runs on threads.
use readapp::logic::{
    Res, ai,
    feedparse::{self, Feed},
    js,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use ureq::{Agent, Body, http::Response};

/// A normal browser's name, so sites do not refuse the app as a bot.
static BROWSER: OnceLock<String> = OnceLock::new();

pub fn init(engine: &str) {
    let major = engine.split('.').next().unwrap_or("140");
    let _ = BROWSER.set(format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    ));
}

fn agent(seconds: u64) -> Agent {
    Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(seconds)))
        .max_redirects(5)
        .http_status_as_error(false)
        .build()
        .into()
}

fn problem(e: ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => "The server did not answer in time.".into(),
        ureq::Error::HostNotFound => "The server was not found. Check the address and your connection.".into(),
        ureq::Error::TooManyRedirects => "Too many redirects".into(),
        e => e.to_string(),
    }
}

fn bytes(mut r: Response<Body>) -> Res<Vec<u8>> {
    r.body_mut().with_config().limit(50 * 1024 * 1024).read_to_vec().map_err(problem)
}

fn header<'a>(r: &'a Response<Body>, name: &str) -> &'a str {
    r.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// Downloads an article's page: (final address, html).
pub fn page(url: &str) -> Res<String> {
    let r = agent(20)
        .get(url)
        .header("User-Agent", BROWSER.get().map_or("Mozilla/5.0", String::as_str))
        .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
        .header("Accept-Language", "en-US,en;q=0.9")
        .call()
        .map_err(problem)?;
    if !r.status().is_success() {
        return Err(format!(
            "Fetch failed with status {} {}",
            r.status().as_u16(),
            r.status().canonical_reason().unwrap_or("")
        )
        .trim()
        .into());
    }
    let kind = header(&r, "content-type").to_ascii_lowercase();
    if !(kind.is_empty() || kind.contains("html") || kind.contains("xml") || kind.contains("text/")) {
        return Err(format!("This link is not a web page ({}).", kind.split(';').next().unwrap_or("")));
    }
    Ok(html_text(&bytes(r)?, &kind))
}

/// The charset comes from the server, or from the page's own <meta>.
fn html_text(body: &[u8], kind: &str) -> String {
    let start = String::from_utf8_lossy(&body[..body.len().min(4096)]).to_ascii_lowercase();
    let label = |text: &str| {
        let after = &text[text.find("charset=")? + 8..];
        let name: String = after
            .trim_start_matches(['"', '\'', ' '])
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || "-_:.".contains(*c))
            .collect();
        encoding_rs::Encoding::for_label(name.as_bytes())
    };
    label(kind).or_else(|| label(&start)).unwrap_or(encoding_rs::UTF_8).decode(body).0.into_owned()
}

pub fn feed(url: &str) -> Res<Feed> {
    let r = agent(60)
        .get(url)
        .header("User-Agent", "rss-parser")
        .header("Accept", "application/rss+xml")
        .call()
        .map_err(problem)?;
    if r.status().as_u16() >= 300 {
        return Err(format!("Status code {}", r.status().as_u16()));
    }
    let kind = header(&r, "content-type").to_string();
    feedparse::parse(&feedparse::decode(&bytes(r)?, &kind), url)
}

// ---- AI ----

pub struct Provider {
    pub name: String,
    pub key: String,
    pub model: Option<String>,
}

fn get_json(url: &str, seconds: u64, headers: &[(&str, String)]) -> Res<(u16, Value)> {
    let mut q = agent(seconds).get(url);
    for (k, v) in headers {
        q = q.header(*k, v);
    }
    let r = q.call().map_err(problem)?;
    let status = r.status().as_u16();
    Ok((status, serde_json::from_slice(&bytes(r)?).unwrap_or_default()))
}

/// OpenCode gives requests without these a much lower limit.
fn opencode_headers(session: &str) -> Vec<(&'static str, String)> {
    vec![
        ("x-opencode-client", "cli".into()),
        ("x-opencode-session", session.into()),
        ("x-opencode-project", "global".into()),
        ("x-opencode-request", format!("msg_{}", uuid::Uuid::new_v4())),
    ]
}

impl Provider {
    fn list(&self) -> Res<Vec<String>> {
        let late = "showing a default list that may be out of date.";
        let (status, body) = match self.name.as_str() {
            "gemini" => get_json(
                "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000",
                10,
                &[("x-goog-api-key", self.key.clone())],
            )
            .map_err(|e| format!("{e} — {late}"))?,
            "openrouter" => get_json("https://openrouter.ai/api/v1/models", 10, &[]).map_err(|e| format!("{e} — {late}"))?,
            _ => return free_models().ok_or_else(|| "Could not reach OpenCode — check your connection and try again.".into()),
        };
        let gemini = self.name == "gemini";
        if status != 200 {
            return Err(match status {
                400 | 401 | 403 if gemini => format!("Could not verify your Gemini API key — {late}"),
                _ => format!("{} returned an error (HTTP {status}) — {late}", if gemini { "Google" } else { "OpenRouter" }),
            });
        }
        let models = ai::model_names(&self.name, &body);
        if models.is_empty() {
            return Err(if gemini {
                "Google returned no Gemini models for this key — showing a default list."
            } else {
                "OpenRouter returned an empty catalog — showing a default list."
            }
            .into());
        }
        Ok(models)
    }

    pub fn models(&self) -> Value {
        match self.list() {
            Ok(models) => json!({"models": models, "isFallback": false}),
            Err(why) => json!({"models": ai::fallback_models(&self.name), "isFallback": true, "fallbackReason": why}),
        }
    }

    pub fn model_id(&self) -> Res<String> {
        if let Some(m) = self.model.clone().or_else(|| ai::default_model(&self.name).map(Into::into)) {
            return Ok(m);
        }
        self.list()
            .ok()
            .and_then(|m| m.into_iter().next())
            .ok_or_else(|| "No models are available from OpenCode right now. Check your connection and try again.".into())
    }

    pub fn test(&self) -> Value {
        let ask = || {
            let hello = ai::start(self.name == "gemini", "", &[json!({"role": "user", "content": "Hi"})]);
            let body = ai::request(self.name == "gemini", &self.model_id()?, "", &hello, &[], Some(5));
            self.turn(&self.model_id()?, &body, 30, &AtomicBool::new(false), &mut |_| {}).map(drop)
        };
        match ask() {
            Ok(()) => json!({"success": true}),
            Err(e) => json!({"success": false, "error": e}),
        }
    }

    /// One request. Tries again when the provider is busy, as long as no text has arrived.
    fn turn(&self, model: &str, body: &Value, seconds: u64, stop: &AtomicBool, token: &mut dyn FnMut(String)) -> Res<ai::Turn> {
        let gemini = self.name == "gemini";
        let session = format!("ses_{}", uuid::Uuid::new_v4());
        let mut attempt = 1;
        let r = loop {
            let url = match self.name.as_str() {
                "gemini" => format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse"),
                "openrouter" => "https://openrouter.ai/api/v1/chat/completions".into(),
                _ => "https://opencode.ai/zen/v1/chat/completions".into(),
            };
            #[cfg(test)]
            let url = tests::local(&url);
            let mut q = agent(seconds).post(&url);
            if gemini {
                q = q.header("x-goog-api-key", &self.key);
            } else {
                q = q.header("Authorization", format!("Bearer {}", if self.key.is_empty() { "public" } else { &self.key }));
            }
            if self.name == "opencode" {
                for (k, v) in opencode_headers(&session) {
                    q = q.header(k, v);
                }
            }
            let (retry, why, wait) = match q.send_json(body) {
                Ok(r) if r.status().is_success() => break r,
                Ok(r) => {
                    let status = r.status();
                    let wait = header(&r, "retry-after").parse::<u64>().ok().filter(|s| *s <= 60);
                    let answer: Value = bytes(r).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
                    let why = ai::error_text(&answer).unwrap_or_else(|| format!("The AI service answered with an error (HTTP {}).", status.as_u16()));
                    (matches!(status.as_u16(), 408 | 409 | 429 | 500..), why, wait)
                }
                Err(e) => (true, problem(e), None),
            };
            if !retry {
                return Err(why);
            }
            if attempt == 3 {
                return Err(format!("Failed after 3 attempts. Last error: {why}"));
            }
            std::thread::sleep(Duration::from_secs(wait.unwrap_or(1 << attempt)));
            if stop.load(Ordering::Relaxed) {
                return Err(String::new());
            }
            attempt += 1;
        };
        let mut turn = ai::Turn::default();
        for line in BufReader::new(r.into_body().into_reader()).lines() {
            if stop.load(Ordering::Relaxed) {
                return Err(String::new());
            }
            let line = line.map_err(|e| format!("The connection to the AI service broke: {e}"))?;
            let Some(data) = line.strip_prefix("data:").map(js::trim).filter(|d| *d != "[DONE]") else {
                continue;
            };
            let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
            let new = turn.event(gemini, &event)?;
            if !new.is_empty() {
                token(new);
            }
        }
        turn.finish();
        Ok(turn)
    }

    /// A whole answer, with up to eight rounds of tools. `run_tool` gets a name and its arguments.
    pub fn chat(
        &self,
        system: &str,
        history: &[Value],
        tools: &[(&str, &str, Value)],
        stop: &AtomicBool,
        token: &mut dyn FnMut(String),
        run_tool: &mut dyn FnMut(&str, &Value) -> Res<String>,
    ) -> Res<String> {
        let gemini = self.name == "gemini";
        let model = self.model_id()?;
        let mut messages = ai::start(gemini, system, history);
        let mut text = String::new();
        for _ in 0..8 {
            let turn = self.turn(&model, &ai::request(gemini, &model, system, &messages, tools, None), 180, stop, token)?;
            text += &turn.text;
            if turn.calls.is_empty() {
                break;
            }
            // The model hears about a failed tool and can go on without it.
            let results: Vec<String> = turn
                .calls
                .iter()
                .map(|c| run_tool(&c.name, &c.args).unwrap_or_else(|e| json!({"error": e}).to_string()))
                .collect();
            turn.append(gemini, &mut messages, &results);
        }
        if js::trim(&text).is_empty() {
            return Err("The AI model returned an empty response. Check your provider setup or try a different model.".into());
        }
        Ok(text)
    }
}

/// OpenCode's models that cost nothing: its own list, narrowed by the public price catalog.
fn free_models() -> Option<Vec<String>> {
    let catalog = std::thread::spawn(|| {
        let (status, body) = get_json("https://models.dev/api.json", 10, &[]).ok()?;
        let models = body["opencode"]["models"].as_object().filter(|_| status == 200)?;
        Some(
            models
                .iter()
                .filter(|(_, m)| m["cost"]["input"].as_f64() == Some(0.0))
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>(),
        )
    });
    let mut headers = opencode_headers(&format!("ses_{}", uuid::Uuid::new_v4()));
    headers.push(("Authorization", "Bearer public".into()));
    let listed = get_json("https://opencode.ai/zen/v1/models", 30, &headers)
        .ok()
        .filter(|(s, _)| *s == 200)
        .map(|(_, b)| ai::model_names("opencode", &b));
    let free = catalog.join().ok().flatten();
    match (listed, free) {
        (Some(l), Some(f)) => Some(l.into_iter().filter(|m| f.contains(m)).collect()),
        (l, f) => l.or(f),
    }
    .filter(|m: &Vec<String>| !m.is_empty())
}

// ---- the search model ----

const MODEL_FILES: [&str; 4] = ["config.json", "tokenizer_config.json", "tokenizer.json", "onnx/model.onnx"];

/// Downloads the model's files. `progress` gets 0 to 100.
pub fn download_model(folder: &Path, mut progress: impl FnMut(u32)) -> Res<()> {
    for name in MODEL_FILES {
        let target = folder.join(name);
        if target.exists() {
            continue;
        }
        fs::create_dir_all(target.parent().unwrap_or(folder)).map_err(|e| e.to_string())?;
        let r = agent(3600)
            .get(format!("https://huggingface.co/{}/resolve/main/{name}", ai::MODEL_ID))
            .call()
            .map_err(problem)?;
        if !r.status().is_success() {
            return Err(format!("The model could not be downloaded (HTTP {}).", r.status().as_u16()));
        }
        let size: u64 = header(&r, "content-length").parse().unwrap_or(0);
        let part = target.with_extension("part");
        let mut out = fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut from = r.into_body().into_reader();
        let (mut buffer, mut done, mut shown) = (vec![0; 1 << 16], 0u64, 0);
        loop {
            let n = from.read(&mut buffer).map_err(|e| format!("The download broke: {e}"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
            done += n as u64;
            let percent = if name.ends_with("onnx") && size > 0 { (done * 100 / size) as u32 } else { 0 };
            if percent > shown {
                shown = percent;
                progress(percent);
            }
        }
        if size > 0 && done != size {
            return Err("The download ended too early. Try again.".into());
        }
        drop(out);
        fs::rename(&part, &target).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        io::{Read, Write},
        net::TcpListener,
        thread::JoinHandle,
    };

    thread_local!(static SERVER: RefCell<String> = const { RefCell::new(String::new()) });

    /// The same address on the stand-in server of this test.
    pub fn local(url: &str) -> String {
        let path = url.splitn(4, '/').nth(3).unwrap_or("");
        SERVER.with_borrow(|s| format!("http://{s}/{path}"))
    }

    /// Gives these answers, one per request, and returns what was asked.
    fn serve(answers: Vec<(u16, String)>) -> JoinHandle<Vec<(String, Value)>> {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        SERVER.set(server.local_addr().unwrap().to_string());
        std::thread::spawn(move || {
            let mut asked = Vec::new();
            for (status, body) in answers {
                let mut c = server.accept().unwrap().0;
                let (mut got, mut part) = (Vec::new(), [0; 4096]);
                let (head, start, size) = loop {
                    let n = c.read(&mut part).unwrap();
                    got.extend_from_slice(&part[..n]);
                    let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8_lossy(&got[..end]).to_lowercase();
                    let size: usize = head.split("content-length: ").nth(1).unwrap().lines().next().unwrap().parse().unwrap();
                    break (head, end + 4, size);
                };
                while got.len() < start + size {
                    let n = c.read(&mut part).unwrap();
                    got.extend_from_slice(&part[..n]);
                }
                asked.push((head, serde_json::from_slice(&got[start..]).unwrap()));
                write!(c, "HTTP/1.1 {status} X\r\nretry-after: 0\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
            asked
        })
    }

    fn events(list: &[Value]) -> (u16, String) {
        (200, list.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n")
    }

    fn ask(name: &str) -> (Res<String>, Vec<String>, Vec<(String, Value)>) {
        let provider = Provider { name: name.into(), key: "k".into(), model: Some("m".into()) };
        let (mut tokens, mut calls) = (Vec::new(), Vec::new());
        let history = [json!({"role": "user", "content": "hi"})];
        let answer = provider.chat("be brief", &history, &ai::tools(false), &AtomicBool::new(false), &mut |t| tokens.push(t), &mut |tool, args| {
            calls.push((tool.to_string(), args.clone()));
            Ok("{\"count\":1}".into())
        });
        (answer, tokens, calls)
    }

    #[test]
    fn an_openai_style_chat_with_a_tool() {
        let piece = |v: Value| json!({"choices": [{"delta": v}]});
        let server = serve(vec![
            (429, json!({"error": {"message": "busy"}}).to_string()),
            events(&[
                piece(json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "search_articles", "arguments": "{\"que"}}]})),
                piece(json!({"tool_calls": [{"index": 0, "function": {"arguments": "ry\":\"rust\"}"}}]})),
            ]),
            events(&[piece(json!({"content": "One "})), piece(json!({"content": "found é"}))]),
        ]);
        let (answer, tokens, calls) = ask("opencode");
        assert_eq!(answer.unwrap(), "One found é");
        assert_eq!(tokens, ["One ", "found é"]);
        assert_eq!(calls, [("search_articles".to_string(), json!({"query": "rust"}))]);
        let asked = server.join().unwrap();
        assert_eq!(asked[0].1, asked[1].1); // the same question again
        assert!(asked[2].0.starts_with("post /zen/v1/chat/completions") && asked[2].0.contains("authorization: bearer k") && asked[2].0.contains("x-opencode-session"));
        let messages = asked[2].1["messages"].as_array().unwrap();
        assert_eq!(messages.iter().map(|m| m["role"].as_str().unwrap()).collect::<Vec<_>>(), ["system", "user", "assistant", "tool"]);
        assert_eq!((&messages[3]["tool_call_id"], &messages[3]["content"]), (&json!("c1"), &json!("{\"count\":1}")));
    }

    #[test]
    fn a_gemini_chat_with_a_tool() {
        let parts = |v: Value| json!({"candidates": [{"content": {"role": "model", "parts": v}}]});
        let server = serve(vec![
            events(&[parts(json!([{"functionCall": {"name": "search_articles", "args": {"query": "rust"}}, "thoughtSignature": "sig"}]))]),
            events(&[parts(json!([{"text": "Done"}]))]),
        ]);
        let (answer, _, calls) = ask("gemini");
        assert_eq!((answer.unwrap().as_str(), calls.len()), ("Done", 1));
        let asked = server.join().unwrap();
        assert!(asked[1].0.starts_with("post /v1beta/models/m:streamgeneratecontent?alt=sse") && asked[1].0.contains("x-goog-api-key: k"));
        let text = asked[1].1.to_string();
        assert!(text.contains("\"thoughtSignature\":\"sig\"") && text.contains("functionResponse"), "{text}");
    }

    #[test]
    fn a_wrong_key_is_not_tried_again() {
        let server = serve(vec![(401, json!({"error": {"message": "bad key"}}).to_string())]);
        assert_eq!(ask("openrouter").0.unwrap_err(), "bad key");
        assert_eq!(server.join().unwrap().len(), 1);
    }
}
