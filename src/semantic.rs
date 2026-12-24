use anyhow::{Context, Result, ensure};
use klip::store::{EMBEDDING_DIM, Hit, Reader};
use ort::{session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use tokenizers::{Tokenizer, TruncationParams};

pub const MODEL: &str = "minilm-l6-v2-int8-751bff3-256-v1";
pub type Vector = [u8; EMBEDDING_DIM];
static ENVIRONMENT: OnceLock<std::result::Result<ort::environment::Environment, String>> =
    OnceLock::new();

fn runtime() -> Result<&'static ort::environment::Environment> {
    ENVIRONMENT
        .get_or_init(|| {
            (|| -> Result<_> {
                let path = PathBuf::from(
                    std::env::var_os("SystemRoot").context("Windows directory unavailable")?,
                )
                .join("System32/onnxruntime.dll");
                Ok(ort::init_from(path)?.build()?)
            })()
            .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(|err| anyhow::anyhow!("{err}"))
}

pub fn find_assets(profile: &Path) -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    [profile.join("models"), executable.parent()?.join("models")]
        .into_iter()
        .find(|dir| dir.join("model.onnx").is_file() && dir.join("tokenizer.json").is_file())
}

fn verified(path: &Path, length: usize, hash: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(length);
    File::open(path)?
        .take(length as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() == length && format!("{:x}", Sha256::digest(&bytes)) == hash,
        "Model assets do not match the supported MiniLM revision"
    );
    Ok(bytes)
}

pub struct Engine {
    model: Session,
    tokenizer: Tokenizer,
}

impl Engine {
    pub fn open(dir: &Path) -> Result<Self> {
        let data = verified(
            &dir.join("model.onnx"),
            22_972_370,
            "afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1",
        )?;
        let tokens = verified(
            &dir.join("tokenizer.json"),
            711_661,
            "da0e79933b9ed51798a3ae27893d3c5fa4a201126cef75586296df9b4d2c62a0",
        )?;
        let mut tokenizer = Tokenizer::from_bytes(tokens).map_err(anyhow::Error::msg)?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: 256,
                ..Default::default()
            }))
            .map_err(anyhow::Error::msg)?;
        let model = Session::builder(runtime()?)?
            .with_intra_threads(2)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .with_inter_threads(1)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .with_memory_pattern(false)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .commit_from_memory(&data)?;
        Ok(Self { model, tokenizer })
    }

    pub fn embed(&mut self, text: &str) -> Result<Vector> {
        let input = self
            .tokenizer
            .encode(text, true)
            .map_err(anyhow::Error::msg)?;
        let len = input.len();
        let tensor = |v: &[u32]| {
            Tensor::from_array((
                [1, len],
                v.iter().copied().map(i64::from).collect::<Vec<_>>(),
            ))
        };
        let output = self.model.run(ort::inputs! {
            "input_ids"=>tensor(input.get_ids())?,
            "attention_mask"=>tensor(input.get_attention_mask())?,
            "token_type_ids"=>tensor(input.get_type_ids())?
        })?;
        let (_, values) = output
            .get("last_hidden_state")
            .context("Missing model output")?
            .try_extract_tensor::<f32>()?;
        ensure!(
            values.len() == len * EMBEDDING_DIM,
            "Unexpected embedding shape"
        );
        let mut sum = [0.0f32; EMBEDDING_DIM];
        for row in values.chunks_exact(EMBEDDING_DIM) {
            for (dst, value) in sum.iter_mut().zip(row) {
                *dst += value;
            }
        }
        let norm = sum.iter().map(|v| v * v).sum::<f32>().sqrt();
        ensure!(norm.is_finite() && norm > 0.0, "Invalid embedding");
        Ok(sum.map(|value| (value / norm * 127.0).round() as i8 as u8))
    }
}

pub fn matches(db: &Reader, query: &Vector, cancelled: impl Fn() -> bool) -> Result<Vec<Hit>> {
    const LIMIT: usize = 24;
    const MIN_SCORE: i32 = 5_800; // Approximately 0.36 cosine similarity for normalized int8 vectors.
    let mut top = BinaryHeap::with_capacity(LIMIT + 1);
    db.scan_embeddings(MODEL, |id, value| {
        if cancelled() {
            return false;
        }
        if value.len() != EMBEDDING_DIM {
            return true;
        }
        let score = query
            .iter()
            .zip(value)
            .map(|(&a, &b)| i32::from(a as i8) * i32::from(b as i8))
            .sum::<i32>();
        if score >= MIN_SCORE {
            top.push(Reverse((score, id)));
            if top.len() > LIMIT {
                top.pop();
            }
        }
        true
    })?;
    if cancelled() {
        return Ok(Vec::new());
    }
    top.into_sorted_vec()
        .into_iter()
        .filter_map(|Reverse((_, id))| db.hit(id).transpose())
        .collect()
}

pub fn merge(lexical: Vec<Hit>, semantic: Vec<Hit>, query: &str) -> Vec<Hit> {
    let normalized = query.trim().to_lowercase();
    let mut ranks = HashMap::new();
    for (i, hit) in lexical.into_iter().enumerate() {
        let exact = hit.preview.to_lowercase().contains(&normalized);
        ranks.insert(
            hit.id,
            (hit, if exact { 1.0 } else { 0.0 } + 1.0 / (16 + i) as f64),
        );
    }
    for (i, hit) in semantic.into_iter().enumerate() {
        let score = 1.0 / (16 + i) as f64;
        ranks
            .entry(hit.id)
            .and_modify(|(_, rank)| *rank += score)
            .or_insert((hit, score));
    }
    let mut sorted: Vec<_> = ranks.into_values().collect();
    sorted.sort_by(|(a, left), (b, right)| {
        right
            .total_cmp(left)
            .then_with(|| b.seen.cmp(&a.seen))
            .then_with(|| b.id.cmp(&a.id))
    });
    sorted.into_iter().map(|(hit, _)| hit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{Change, Wake, Workers};
    use klip::store::{Clip, Kind, Writer, now};
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };

    #[test]
    #[ignore = "requires the pinned local MiniLM assets and Windows ONNX Runtime"]
    fn searches_paraphrases_after_reopening_and_clears_the_index() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let models = dir.path().join("models");
        fs::create_dir(&models)?;
        for file in ["model.onnx", "tokenizer.json"] {
            fs::copy(Path::new("target/probes").join(file), models.join(file))?;
        }
        let path = dir.path().join("klip.db");
        let writer = Writer::open(&path)?;
        writer.add(
            &Clip {
                kind: Kind::Text,
                text: "Physician appointment scheduled for Friday".into(),
                source: None,
            },
            now(),
        )?;
        let png = include_bytes!("../tests/fixtures/ocr-sample.png");
        writer.add_screenshot(&[42; 32], png, &[0; 2304], None, now())?;
        let reader = Reader::open(&path)?;
        let screen = reader
            .search("")?
            .into_iter()
            .find(|hit| hit.screenshot)
            .unwrap();
        writer.finish_ocr(screen.id, 1, Some("Connection reset by peer 104"))?;
        let workers = Workers::start(&path, writer, Wake(0))?;
        let until = Instant::now() + Duration::from_secs(25);
        while reader.pending_embedding()?.is_some() {
            ensure!(Instant::now() < until, "Indexing timed out");
            thread::sleep(Duration::from_millis(20));
        }
        drop(workers);
        let workers = Workers::start(&path, Writer::open(&path)?, Wake(0))?;
        let worker = workers.semantic.as_ref().unwrap();
        for (generation, query, screenshot) in
            [(1, "doctor visit", false), (2, "socket error", true)]
        {
            assert!(reader.search(query)?.is_empty());
            worker.request(Some((generation, query.into())));
            let result = loop {
                if let Some((n, rows)) = worker.answers.take() {
                    assert_eq!(n, generation);
                    break rows;
                }
                ensure!(Instant::now() < until, "Semantic query timed out");
                thread::sleep(Duration::from_millis(15));
            };
            assert_eq!(
                result.first().map(|hit| hit.screenshot),
                Some(screenshot),
                "Query {query} should find its paraphrase"
            );
        }
        workers.write.send(Change::Clear {
            include_pinned: true,
            at: now(),
        })?;
        while !reader.search("")?.is_empty() {
            ensure!(Instant::now() < until, "Clearing timed out");
            thread::sleep(Duration::from_millis(15));
        }
        assert!(reader.screenshot(screen.id)?.is_none());
        reader.scan_embeddings(MODEL, |_, _| panic!("Clear retained a vector"))?;
        Ok(())
    }
}
