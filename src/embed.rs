//! Turns text into vectors with the same model as the original (all-MiniLM-L6-v2), on this PC only.
use crate::net;
use ort::{environment::Environment, session::Session, value::Tensor};
use readapp::logic::{Res, ai, err, js};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use tokenizers::Tokenizer;

pub fn folder(data: &Path) -> PathBuf {
    data.join("ai").join("embed-model")
}

fn files(data: &Path) -> PathBuf {
    folder(data).join(ai::MODEL_ID)
}

fn marker(data: &Path) -> PathBuf {
    folder(data).join(".ready.json")
}

pub fn ready(data: &Path) -> bool {
    fs::read_to_string(marker(data)).is_ok_and(|t| serde_json::from_str::<Value>(&t).is_ok())
}

pub fn size_mb(data: &Path) -> u64 {
    fn size(dir: &Path) -> u64 {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| {
                if e.path().is_dir() {
                    size(&e.path())
                } else {
                    e.metadata().map_or(0, |m| m.len())
                }
            })
            .sum()
    }
    (size(&folder(data)) as f64 / 1_048_576.0).round() as u64
}

fn runtime() -> Res<&'static Environment> {
    static RUNTIME: OnceLock<Environment> = OnceLock::new();
    if RUNTIME.get().is_none() {
        let _ = RUNTIME.set(ort::init().with_telemetry(false).build().map_err(err)?);
    }
    RUNTIME.get().ok_or_else(String::new)
}

/// Loaded for one job and freed after it: the model takes about 100 MB.
pub struct Embedder {
    session: Session,
    words: Tokenizer,
}

impl Embedder {
    pub fn load(data: &Path) -> Res<Self> {
        let dir = files(data);
        let mut words = Tokenizer::from_file(dir.join("tokenizer.json")).map_err(err)?;
        words.with_padding(None);
        words.with_truncation(None).map_err(err)?;
        let session = Session::builder(runtime()?)
            .map_err(err)?
            .commit_from_file(dir.join("onnx/model.onnx"))
            .map_err(err)?;
        Ok(Self { session, words })
    }

    pub fn embed(&mut self, text: &str) -> Res<Vec<f32>> {
        let tokens = self.words.encode(text, true).map_err(err)?;
        // The original's library cuts long texts like this, with the end mark, so vectors made by both can be compared.
        let ids: Vec<i64> = tokens.get_ids().iter().take(512).map(|n| i64::from(*n)).collect();
        let n = ids.len();
        let tensor = |v: Vec<i64>| Tensor::from_array(([1, n], v)).map_err(err);
        let out = self
            .session
            .run(ort::inputs!["input_ids" => tensor(ids)?, "attention_mask" => tensor(vec![1; n])?, "token_type_ids" => tensor(vec![0; n])?])
            .map_err(err)?;
        let (_, states) = out["last_hidden_state"].try_extract_tensor::<f32>().map_err(err)?;
        if states.len() != n * ai::DIMS {
            return Err(format!("Expected {}-dim embeddings", ai::DIMS));
        }
        let mut mean = vec![0f32; ai::DIMS];
        for row in states.chunks_exact(ai::DIMS) {
            mean.iter_mut().zip(row).for_each(|(m, x)| *m += x / n as f32);
        }
        let size = mean.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
        mean.iter_mut().for_each(|x| *x /= size);
        Ok(mean)
    }
}

/// Loads the model at the first use.
pub fn lazy(data: PathBuf) -> impl FnMut(&str) -> Res<Vec<f32>> {
    let mut model = None;
    move |text| {
        if !ready(&data) {
            return Err("Embedding model is not downloaded yet — download it from Chat settings first.".into());
        }
        if model.is_none() {
            model = Some(Embedder::load(&data)?);
        }
        model.as_mut().map_or(Err(String::new()), |m| m.embed(text))
    }
}

pub fn download(data: &Path, progress: impl FnMut(u32)) -> Res<()> {
    net::download_model(&files(data), progress)?;
    Embedder::load(data)?.embed("Read app embedding model verification")?;
    let mark = json!({"modelId": ai::MODEL_ID, "dims": ai::DIMS, "downloadedAt": js::iso(js::now_ms())});
    fs::write(marker(data), format!("{mark:#}")).map_err(err)
}
