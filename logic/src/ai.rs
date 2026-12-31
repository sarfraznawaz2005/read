//! The chat's prompts, text chunks, similarity search, and what goes to and comes from each AI provider.
use super::{
    Res,
    db::{self, all, one, run, transaction},
    js, library,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

pub const MODEL_ID: &str = "sentence-transformers/all-MiniLM-L6-v2";
pub const DIMS: usize = 384;
const MAX_ARTICLE_CHARS: usize = 24_000;
const TOP_K: usize = 5;
const MIN_SIMILARITY: f64 = 0.35;

// ---- prompts ----

pub fn article_prompt(article: &Value) -> String {
    let text = article["contentText"].as_str().unwrap_or("");
    let note = if js::len(text) > MAX_ARTICLE_CHARS {
        "\n\n[Note: the article was truncated for length.]"
    } else {
        ""
    };
    format!(
        "You are a reading assistant inside the Read! app. The user is reading the article below and wants to discuss it.

Title: {}
Author: {}

--- ARTICLE TEXT ---
{}{note}
--- END ARTICLE TEXT ---

Answer questions about this article, summarize it, explain parts of it simply, or pull out key takeaways as asked. Be concise and helpful. Base your answers only on the article text above — do not invent facts it does not contain.",
        article["title"].as_str().unwrap_or("Untitled"),
        article["author"].as_str().unwrap_or("Unknown"),
        js::head(text, MAX_ARTICLE_CHARS),
    )
}

pub const LIBRARY_PROMPT: &str = "You are the Read! app's library assistant — a Q&A helper over the user's saved articles.

You can:
- Search titles/content for a keyword (`search_articles`)
- Search by meaning when there's no exact keyword match (`semantic_search_articles`, if available)
- Read one article's full text once you have its id (`read_article`)

Always search before answering a question about the user's articles — don't guess from general knowledge. Cite which articles you used by naming their titles naturally in your answer.

Be concise and helpful. If the user's message is short or ambiguous, search for it first rather than asking what they meant.";

// ---- chunks and vectors ----

const CHUNK: usize = 220;
const OVERLAP: usize = 40;

pub fn chunks(title: &str, text: &str) -> Vec<String> {
    let all = format!("{title}\n\n{text}");
    let words: Vec<&str> = js::words(&all).collect();
    let mut out = Vec::new();
    let mut start = 0;
    while start < words.len() {
        let end = (start + CHUNK).min(words.len());
        out.push(words[start..end].join(" "));
        if end == words.len() {
            break;
        }
        start = end - OVERLAP;
    }
    out
}

pub fn pack(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|n| n.to_le_bytes()).collect()
}

pub fn unpack(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

pub fn similarity(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut x2, mut y2) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        x2 += x * x;
        y2 += y * y;
    }
    let size = x2.sqrt() * y2.sqrt();
    if size == 0.0 { 0.0 } else { dot / size }
}

/// Positions in `corpus`, most similar first.
pub fn rank(query: &[f32], corpus: &[Vec<f32>], limit: usize) -> Vec<(usize, f64)> {
    let mut out: Vec<(usize, f64)> = corpus
        .iter()
        .enumerate()
        .filter(|(_, v)| v.len() == query.len())
        .map(|(i, v)| (i, similarity(query, v)))
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out.truncate(limit);
    out
}

/// Replaces an article's chunks in one step: a failure while embedding leaves the old ones.
pub fn index_article(db: &Connection, id: &str, embed: &mut dyn FnMut(&str) -> Res<Vec<f32>>) -> Res<()> {
    let row = one(
        db,
        "SELECT title, content_text FROM articles WHERE id = ? AND extraction_status = 'ok' AND content_text != ''",
        &[&id],
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
    )?;
    let Some((title, text)) = row else { return Ok(()) };
    let mut done = Vec::new();
    for chunk in chunks(&title.unwrap_or_default(), &text) {
        let vector = pack(&embed(&chunk)?);
        done.push((chunk, vector));
    }
    transaction(db, || {
        run(db, "DELETE FROM article_chunks WHERE article_id = ?", &[&id])?;
        for (i, (chunk, vector)) in done.iter().enumerate() {
            run(
                db,
                "INSERT INTO article_chunks (id, article_id, chunk_index, chunk_text, embedding, embedding_model) VALUES (?, ?, ?, ?, ?, ?)",
                &[&db::new_id(), &id, &(i as i64), chunk, vector, &MODEL_ID],
            )?;
        }
        Ok(())
    })
}

// ---- tools of the "All articles" chat ----

pub fn tools(semantic: bool) -> Vec<(&'static str, &'static str, Value)> {
    let one = |name: &str, about: &str| json!({"type": "object", "properties": {name: {"type": "string", "description": about}}, "required": [name]});
    let mut out = vec![(
        "search_articles",
        "Keyword search over the user's saved articles (title + content). Always available.",
        one("query", "Search text"),
    )];
    if semantic {
        out.push((
            "semantic_search_articles",
            "Meaning-based search over articles using embeddings — better than search_articles for fuzzy/conceptual queries.",
            one("query", "Natural-language query"),
        ));
    }
    out.push((
        "read_article",
        "Read an article's full text by id. Use an id from a prior search result.",
        one("article_id", "The article's id, from a prior search result"),
    ));
    out
}

fn cite(citations: &mut Vec<Value>, article: &Value) {
    if !citations.iter().any(|c| c["articleId"] == article["id"]) {
        citations.push(json!({"articleId": article["id"], "title": article["title"].as_str().unwrap_or("Untitled")}));
    }
}

/// Runs a tool the model asked for. The answer is JSON text, also when it failed.
pub fn call_tool(db: &Connection, name: &str, args: &Value, citations: &mut Vec<Value>, embed: &mut dyn FnMut(&str) -> Res<Vec<f32>>) -> Res<String> {
    let query = args["query"].as_str().unwrap_or("");
    match name {
        "search_articles" => {
            let found = library::list_articles(db, &json!({"query": query, "status": "all"}))?;
            let results: Vec<Value> = found
                .as_array()
                .into_iter()
                .flatten()
                .take(10)
                .map(|a| {
                    cite(citations, a);
                    json!({"id": a["id"], "title": a["title"], "snippet": js::head(a["contentText"].as_str().unwrap_or(""), 300)})
                })
                .collect();
            Ok(json!({"results": results, "count": results.len()}).to_string())
        }
        "semantic_search_articles" => {
            let rows = all(
                db,
                "SELECT article_id, chunk_text, embedding FROM article_chunks WHERE embedding IS NOT NULL",
                &[],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, unpack(&r.get::<_, Vec<u8>>(2)?))),
            )?;
            if rows.is_empty() {
                return Ok(json!({"results": [], "count": 0, "note": "No indexed articles yet."}).to_string());
            }
            let (keys, corpus): (Vec<_>, Vec<_>) = rows.into_iter().map(|(id, text, v)| ((id, text), v)).unzip();
            let mut results: Vec<Value> = Vec::new();
            for (i, _) in rank(&embed(query)?, &corpus, TOP_K * 2).into_iter().filter(|(_, s)| *s >= MIN_SIMILARITY) {
                let (id, text) = &keys[i];
                if results.len() == TOP_K || results.iter().any(|r| r["id"] == id.as_str()) {
                    continue;
                }
                let article = library::article(db, id)?;
                cite(citations, &article);
                results.push(json!({"id": id, "title": article["title"], "snippet": js::head(text, 300)}));
            }
            let mut out = json!({"results": results, "count": results.len()});
            if results.is_empty() {
                out["note"] = "No sufficiently relevant articles found by meaning.".into();
            }
            Ok(out.to_string())
        }
        "read_article" => {
            let article = library::article(db, args["article_id"].as_str().unwrap_or(""))?;
            if article.is_null() {
                return Ok(json!({"error": "Article not found"}).to_string());
            }
            cite(citations, &article);
            Ok(json!({"id": article["id"], "title": article["title"], "author": article["author"], "contentText": js::head(article["contentText"].as_str().unwrap_or(""), MAX_ARTICLE_CHARS)}).to_string())
        }
        _ => Ok(json!({"error": format!("There is no tool named {name}")}).to_string()),
    }
}

// ---- what the providers speak ----

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// One answer of a model, collected from its stream.
#[derive(Default)]
pub struct Turn {
    pub text: String,
    pub calls: Vec<Call>,
    /// Gemini: the parts exactly as they came. They hold signatures the next request must repeat.
    parts: Vec<Value>,
    /// OpenAI style: calls arrive in pieces, by position.
    pieces: Vec<(String, String, String)>,
}

pub fn is_gemini(provider: &str) -> bool {
    provider == "gemini"
}

/// The first messages: `history` holds {role, content}.
pub fn start(gemini: bool, system: &str, history: &[Value]) -> Vec<Value> {
    if gemini {
        return history
            .iter()
            .map(|m| json!({"role": if m["role"] == "user" { "user" } else { "model" }, "parts": [{"text": m["content"]}]}))
            .collect();
    }
    let system = (!system.is_empty()).then(|| json!({"role": "system", "content": system}));
    system.into_iter().chain(history.iter().cloned()).collect()
}

pub fn request(gemini: bool, model: &str, system: &str, messages: &[Value], tools: &[(&str, &str, Value)], max_tokens: Option<u32>) -> Value {
    let mut body = Map::new();
    if gemini {
        body.insert("contents".into(), messages.into());
        if !system.is_empty() {
            body.insert("systemInstruction".into(), json!({"parts": [{"text": system}]}));
        }
        if !tools.is_empty() {
            let list: Vec<Value> = tools.iter().map(|(n, d, p)| json!({"name": n, "description": d, "parameters": p})).collect();
            body.insert("tools".into(), json!([{"functionDeclarations": list}]));
        }
        if let Some(n) = max_tokens {
            body.insert("generationConfig".into(), json!({"maxOutputTokens": n}));
        }
    } else {
        body.insert("model".into(), model.into());
        body.insert("messages".into(), messages.into());
        body.insert("stream".into(), true.into());
        if !tools.is_empty() {
            let list: Vec<Value> = tools
                .iter()
                .map(|(n, d, p)| json!({"type": "function", "function": {"name": n, "description": d, "parameters": p}}))
                .collect();
            body.insert("tools".into(), list.into());
            body.insert("tool_choice".into(), "auto".into());
        }
        if let Some(n) = max_tokens {
            body.insert("max_tokens".into(), n.into());
        }
    }
    body.into()
}

/// The provider's own words for what went wrong.
pub fn error_text(body: &Value) -> Option<String> {
    let e = if body.is_array() { &body[0]["error"] } else { &body["error"] };
    e["message"].as_str().or(e.as_str()).map(str::to_string)
}

impl Turn {
    /// Takes one event of the stream and returns its new text.
    pub fn event(&mut self, gemini: bool, event: &Value) -> Res<String> {
        if let Some(message) = error_text(event) {
            return Err(message);
        }
        let mut new = String::new();
        if gemini {
            for part in event["candidates"][0]["content"]["parts"].as_array().into_iter().flatten() {
                if let Some(call) = part.get("functionCall") {
                    let id = call["id"].as_str().map_or_else(String::new, str::to_string);
                    self.calls.push(Call {
                        id,
                        name: call["name"].as_str().unwrap_or("").into(),
                        args: call["args"].clone(),
                    });
                } else if part["thought"] != true {
                    new += part["text"].as_str().unwrap_or("");
                }
                self.parts.push(part.clone());
            }
            if let Some(reason) = event["promptFeedback"]["blockReason"].as_str() {
                return Err(format!("Google blocked this question ({reason})."));
            }
        } else {
            let delta = &event["choices"][0]["delta"];
            new += delta["content"].as_str().unwrap_or("");
            for piece in delta["tool_calls"].as_array().into_iter().flatten() {
                let at = piece["index"].as_u64().map_or(self.pieces.len(), |i| i as usize).min(63);
                if self.pieces.len() <= at {
                    self.pieces.resize(at + 1, Default::default());
                }
                let (id, name, args) = &mut self.pieces[at];
                *id += if id.is_empty() { piece["id"].as_str().unwrap_or("") } else { "" };
                *name += if name.is_empty() {
                    piece["function"]["name"].as_str().unwrap_or("")
                } else {
                    ""
                };
                *args += piece["function"]["arguments"].as_str().unwrap_or("");
            }
        }
        self.text += &new;
        Ok(new)
    }

    pub fn finish(&mut self) {
        for (id, name, args) in &self.pieces {
            self.calls.push(Call {
                id: id.clone(),
                name: name.clone(),
                args: serde_json::from_str(args).unwrap_or_else(|_| json!({})),
            });
        }
    }

    /// Adds this answer and the tools' results for the next request.
    pub fn append(&self, gemini: bool, messages: &mut Vec<Value>, results: &[String]) {
        if gemini {
            messages.push(json!({"role": "model", "parts": self.parts}));
            let parts: Vec<Value> = self
                .calls
                .iter()
                .zip(results)
                .map(|(c, r)| {
                    let mut f = json!({"name": c.name, "response": {"name": c.name, "content": r}});
                    if !c.id.is_empty() {
                        f["id"] = c.id.as_str().into();
                    }
                    json!({"functionResponse": f})
                })
                .collect();
            messages.push(json!({"role": "user", "parts": parts}));
        } else {
            let calls: Vec<Value> = self
                .calls
                .iter()
                .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args.to_string()}}))
                .collect();
            messages.push(json!({"role": "assistant", "content": self.text, "tool_calls": calls}));
            messages.extend(
                self.calls
                    .iter()
                    .zip(results)
                    .map(|(c, r)| json!({"role": "tool", "tool_call_id": c.id, "content": r})),
            );
        }
    }
}

// ---- model lists ----

pub fn fallback_models(provider: &str) -> &'static [&'static str] {
    match provider {
        "gemini" => &["gemini-2.5-pro", "gemini-2.5-flash", "gemini-2.0-flash", "gemini-1.5-pro", "gemini-1.5-flash"],
        "openrouter" => &[
            "anthropic/claude-sonnet-4-5",
            "anthropic/claude-opus-4-5",
            "anthropic/claude-haiku-4-5",
            "openai/gpt-4o",
            "openai/gpt-4o-mini",
            "openai/o3",
            "google/gemini-2.5-pro-preview",
            "google/gemini-2.0-flash-001",
            "meta-llama/llama-3.3-70b-instruct",
            "mistralai/mistral-large-2411",
            "x-ai/grok-3",
        ],
        _ => &[],
    }
}

/// Used when no model is chosen. OpenCode's free list changes, so it has no fixed one.
pub fn default_model(provider: &str) -> Option<&'static str> {
    match provider {
        "gemini" => Some("gemini-2.5-flash"),
        "openrouter" => Some("anthropic/claude-sonnet-4-5"),
        _ => None,
    }
}

/// The model names in a provider's answer.
pub fn model_names(provider: &str, body: &Value) -> Vec<String> {
    if !is_gemini(provider) {
        let mut out: Vec<String> = body["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_string))
            .collect();
        if provider == "openrouter" {
            out.sort();
        }
        return out;
    }
    let usable = |m: &&Value| {
        m["supportedGenerationMethods"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x == "generateContent"))
    };
    let all = body["models"].as_array().into_iter().flatten().filter(usable);
    let mut out: Vec<String> = all
        .filter_map(|m| m["name"].as_str())
        .map(|n| n.replacen("models/", "", 1))
        .filter(|n| n.starts_with("gemini"))
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_call_in_pieces() {
        let mut t = Turn::default();
        for e in [
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "a", "function": {"name": "search_articles", "arguments": "{\"que"}}]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "ry\":\"x\"}"}}]}}]}),
        ] {
            t.event(false, &e).unwrap();
        }
        t.finish();
        assert_eq!(
            t.calls,
            [Call {
                id: "a".into(),
                name: "search_articles".into(),
                args: json!({"query": "x"})
            }]
        );
    }

    #[test]
    fn gemini_signatures_are_repeated() {
        let mut t = Turn::default();
        let part = json!({"functionCall": {"name": "read_article", "args": {}}, "thoughtSignature": "sig"});
        t.event(true, &json!({"candidates": [{"content": {"parts": [part]}}]})).unwrap();
        t.finish();
        let mut m = Vec::new();
        t.append(true, &mut m, &["{}".into()]);
        assert_eq!(m[0]["parts"][0]["thoughtSignature"], "sig");
        assert!(t.event(true, &json!({"error": {"message": "quota"}})).is_err());
    }
}
