use anyhow::{Context, Result, ensure};
use klip::store::{EMBEDDING_DIM, Hit, Reader};
use ort::{session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use tokenizers::{Tokenizer, TruncationParams};

#[cfg(test)]
mod audit;

pub const MODEL: &str = "minilm-l6-v2-int8-751bff3-256-v1";
pub type Vector = klip::store::Embedding;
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
    [
        profile.join("models").join(MODEL),
        profile.join("models"),
        executable.parent()?.join("models"),
    ]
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

pub fn verified_assets(dir: &Path) -> Result<[Vec<u8>; 2]> {
    Ok([
        verified(
            &dir.join("model.onnx"),
            22_972_370,
            "afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1",
        )?,
        verified(
            &dir.join("tokenizer.json"),
            711_661,
            "da0e79933b9ed51798a3ae27893d3c5fa4a201126cef75586296df9b4d2c62a0",
        )?,
    ])
}

pub fn import_assets(profile: &Path, source: &Path) -> Result<()> {
    use std::io::Write;
    let [model, tokenizer] = verified_assets(source)?;
    let root = profile.join("models");
    let destination = root.join(MODEL);
    if destination.try_exists()? {
        verified_assets(&destination).context("The existing model folder failed verification")?;
        return Ok(());
    }
    fs::create_dir_all(&root)?;
    let staging = tempfile::tempdir_in(&root)?;
    for (name, bytes) in [("model.onnx", model), ("tokenizer.json", tokenizer)] {
        let mut file = File::create(staging.path().join(name))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(staging.path(), destination)?;
    Ok(())
}

pub struct Engine {
    model: Session,
    tokenizer: Tokenizer,
}

impl Engine {
    pub fn open(dir: &Path) -> Result<Self> {
        let [data, tokens] = verified_assets(dir)?;
        let mut tokenizer = Tokenizer::from_bytes(tokens).map_err(anyhow::Error::msg)?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: 256,
                ..Default::default()
            }))
            .map_err(anyhow::Error::msg)?;
        let model = Session::builder(runtime()?)?
            .with_intra_threads(std::thread::available_parallelism().map_or(2, |n| n.get().min(4)))
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .with_inter_threads(1)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .with_memory_pattern(false)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .commit_from_memory(&data)?;
        Ok(Self { model, tokenizer })
    }

    pub fn embed(&mut self, text: &str) -> Result<Vector> {
        Ok(self.embed_batch([text])?.remove(0))
    }

    pub fn embed_batch<'a>(
        &mut self,
        texts: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<Vector>> {
        let mut encoded = texts
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                Ok((
                    i,
                    self.tokenizer
                        .encode(text, true)
                        .map_err(anyhow::Error::msg)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut vectors = vec![[0; EMBEDDING_DIM]; encoded.len()];
        // Group similarly sized inputs and bound padding and intermediate tensors.
        encoded.sort_by_key(|(_, input)| input.len());
        let mut start = 0;
        while start < encoded.len() {
            let mut end = start + 1;
            let first_len = encoded[start].1.len();
            while end < encoded.len()
                && encoded[end].1.len() <= (first_len * 2).max(16)
                && (end - start + 1) * encoded[end].1.len() <= 1024
            {
                end += 1;
            }
            self.run_batch(&encoded[start..end], &mut vectors)?;
            start = end;
        }
        Ok(vectors)
    }

    fn run_batch(
        &mut self,
        batch: &[(usize, tokenizers::Encoding)],
        vectors: &mut [Vector],
    ) -> Result<()> {
        let width = batch
            .last()
            .context("An empty batch reached inference")?
            .1
            .len();
        let shape = [batch.len(), width];
        let tensor = |field: fn(&tokenizers::Encoding) -> &[u32]| {
            let mut values = vec![0_i64; batch.len() * width];
            for ((_, input), row) in batch.iter().zip(values.chunks_exact_mut(width)) {
                for (dst, src) in row.iter_mut().zip(field(input)) {
                    *dst = i64::from(*src);
                }
            }
            Tensor::from_array((shape, values))
        };
        let output = self.model.run(ort::inputs! {
            "input_ids"=>tensor(tokenizers::Encoding::get_ids)?,
            "attention_mask"=>tensor(tokenizers::Encoding::get_attention_mask)?,
            "token_type_ids"=>tensor(tokenizers::Encoding::get_type_ids)?
        })?;
        let (_, values) = output
            .get("last_hidden_state")
            .context("Missing model output")?
            .try_extract_tensor::<f32>()?;
        ensure!(
            values.len() == batch.len() * width * EMBEDDING_DIM,
            "Unexpected embedding shape"
        );
        for ((index, input), sequence) in
            batch.iter().zip(values.chunks_exact(width * EMBEDDING_DIM))
        {
            let mut sum = [0.0f32; EMBEDDING_DIM];
            for row in sequence.chunks_exact(EMBEDDING_DIM).take(input.len()) {
                for (dst, value) in sum.iter_mut().zip(row) {
                    *dst += value;
                }
            }
            let norm = sum.iter().map(|v| v * v).sum::<f32>().sqrt();
            ensure!(norm.is_finite() && norm > 0.0, "Invalid embedding");
            vectors[*index] = sum.map(|value| (value / norm * 127.0).round() as i8 as u8);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct VectorCache {
    version: Option<i64>,
    entries: Vec<(i64, Vector)>,
}

impl VectorCache {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn matches(
        &mut self,
        db: &Reader,
        query: &Vector,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        const MAX_CACHE: usize = 100_000;
        let version = db.data_version()?;
        let mut top = BestMatches::new(query);
        if self.version != Some(version) {
            self.entries.clear();
            self.version = None;
            let mut visited = 0;
            db.scan_embeddings(MODEL, |id, bytes| {
                visited += 1;
                if visited % 128 == 0 && cancelled() {
                    return false;
                }
                if let Ok(vector) = <&Vector>::try_from(bytes) {
                    if self.entries.len() < MAX_CACHE {
                        self.entries.push((id, *vector));
                    }
                    top.consider(id, vector);
                }
                true
            })?;
            if !cancelled() && visited <= MAX_CACHE {
                self.version = Some(version);
            } else {
                self.clear();
            }
        } else {
            for (i, (id, vector)) in self.entries.iter().enumerate() {
                if i % 128 == 0 && cancelled() {
                    return Ok(Vec::new());
                }
                top.consider(*id, vector);
            }
        }
        if cancelled() {
            return Ok(Vec::new());
        }
        top.finish(db)
    }
}

#[cfg(test)]
pub fn matches(db: &Reader, query: &Vector, cancelled: impl Fn() -> bool) -> Result<Vec<Hit>> {
    VectorCache::default().matches(db, query, cancelled)
}

struct BestMatches<'a> {
    query: &'a Vector,
    items: BinaryHeap<Reverse<(i32, i64)>>,
    dot: unsafe fn(&Vector, &Vector) -> i32,
}

impl<'a> BestMatches<'a> {
    fn new(query: &'a Vector) -> Self {
        let dot = if std::is_x86_feature_detected!("avx2") {
            dot_avx2
        } else {
            dot_scalar
        };
        Self {
            query,
            items: BinaryHeap::with_capacity(24),
            dot,
        }
    }
    fn consider(&mut self, id: i64, vector: &Vector) {
        const LIMIT: usize = 24;
        const MIN_SCORE: i32 = 5_800;
        // The AVX2 implementation is selected only after a runtime feature check.
        let score = unsafe { (self.dot)(self.query, vector) };
        if score < MIN_SCORE {
            return;
        }
        let candidate = (score, id);
        if self.items.len() < LIMIT {
            self.items.push(Reverse(candidate));
        } else if let Some(mut lowest) = self.items.peek_mut()
            && candidate > lowest.0
        {
            *lowest = Reverse(candidate);
        }
    }
    fn finish(self, db: &Reader) -> Result<Vec<Hit>> {
        self.items
            .into_sorted_vec()
            .into_iter()
            .filter_map(|Reverse((_, id))| db.hit(id).transpose())
            .collect()
    }
}

fn dot_scalar(left: &Vector, right: &Vector) -> i32 {
    left.iter()
        .zip(right)
        .map(|(&a, &b)| i32::from(a as i8) * i32::from(b as i8))
        .sum()
}

#[target_feature(enable = "avx2")]
unsafe fn dot_avx2(left: &Vector, right: &Vector) -> i32 {
    use std::arch::x86_64::*;
    let mut total = _mm256_setzero_si256();
    // Each load reads one complete 16-byte chunk of the fixed-size vector.
    for (a, b) in left.chunks_exact(16).zip(right.chunks_exact(16)) {
        let a = _mm256_cvtepi8_epi16(unsafe { _mm_loadu_si128(a.as_ptr().cast()) });
        let b = _mm256_cvtepi8_epi16(unsafe { _mm_loadu_si128(b.as_ptr().cast()) });
        total = _mm256_add_epi32(total, _mm256_madd_epi16(a, b));
    }
    let mut lanes = [0; 8];
    unsafe {
        _mm256_storeu_si256(lanes.as_mut_ptr().cast(), total);
    }
    lanes.into_iter().sum()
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
    fn vector_cache_tracks_deletions_and_signed_scoring() -> Result<()> {
        let test = std::array::from_fn(|i| i as u8);
        let reverse = std::array::from_fn(|i| 255_u8.wrapping_sub(i as u8));
        if std::is_x86_feature_detected!("avx2") {
            assert_eq!(
                unsafe { dot_avx2(&test, &reverse) },
                dot_scalar(&test, &reverse)
            );
        }
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("cache.db");
        let writer = Writer::open(&path)?;
        writer.add(
            &Clip {
                kind: Kind::Text,
                text: "cached match".into(),
                source: None,
            },
            now(),
        )?;
        let reader = Reader::open(&path)?;
        let (id, revision, _) = reader.pending_embedding()?.unwrap();
        let mut vector = [0; EMBEDDING_DIM];
        vector[12] = 127;
        writer.save_embedding(id, revision, MODEL, &vector)?;
        let mut cache = VectorCache::default();
        for _ in 0..2 {
            assert_eq!(cache.matches(&reader, &vector, || false)?[0].id, id);
        }
        writer.delete(id)?;
        assert!(cache.matches(&reader, &vector, || false)?.is_empty());
        Ok(())
    }

    #[test]
    #[ignore = "requires the pinned MiniLM assets and Windows ONNX Runtime"]
    fn batched_model_preserves_single_item_vectors_with_padding() -> Result<()> {
        let mut engine = Engine::open(Path::new("target/probes"))?;
        let sample = ["doctor visit", "connection reset by the peer during deploy"];
        let batch = engine.embed_batch(sample)?;
        for (text, batched) in sample.into_iter().zip(batch) {
            let single = engine.embed(text)?;
            assert!(dot_scalar(&single, &batched) > 15_000);
        }
        Ok(())
    }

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
