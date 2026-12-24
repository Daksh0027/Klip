use super::*;
use crate::{
    screenshots,
    worker::{Wake, Workers},
};
use klip::store::{Clip, Kind, Writer, now};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

const EXAMPLES: [(&str, &str); 14] = [
    ("clinic", "Physician appointment scheduled for Friday"),
    ("network", "Connection reset by peer 104"),
    ("garden", "Water the tomato plants every morning"),
    ("finance", "Send payment to settle the overdue invoice"),
    ("travel", "Boarding pass for the flight to Mumbai"),
    ("editor", "Open the attachment in a new tab"),
    (
        "database",
        "Unique constraint violation for customers_email_key",
    ),
    (
        "database2",
        "Database server migration checklist and rollback",
    ),
    ("cancel", "Please call to cancel the dentist appointment"),
    ("bus", "Bus departure times from the city center"),
    (
        "recipe",
        "Add the chopped onions and simmer for ten minutes",
    ),
    ("noisy", "Env1ronment variab1e DEPLOY_REGION is miss1ng"),
    ("code1", "Error code E_CONN_RESET_104 in WorkerQueue::flush"),
    ("code2", "Error code E_CONN_RESET_105 in RetryQueue::flush"),
];

fn add(writer: &Writer, text: String, seen: i64) -> Result<()> {
    writer.add(
        &Clip {
            kind: Kind::Text,
            text,
            source: None,
        },
        seen,
    )
}

fn timings(label: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    let at = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
    println!(
        "{label}: n={} p50={:.3} ms p95={:.3} ms",
        samples.len(),
        at(50).as_secs_f64() * 1000.0,
        at(95).as_secs_f64() * 1000.0
    );
}

#[test]
#[ignore = "release audit with local model and OCR assets"]
fn retrieval_quality() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("audit.db");
    let writer = Writer::open(&path)?;
    let cold = Instant::now();
    let mut engine = Engine::open(Path::new("target/probes"))?;
    println!(
        "Model load: {:.1} ms",
        cold.elapsed().as_secs_f64() * 1000.0
    );
    for (i, (label, body)) in EXAMPLES.iter().enumerate() {
        if *label == "network" || *label == "noisy" {
            writer.add_screenshot(&[i as u8; 32], b"fixture", &[0; 2304], None, now())?;
            let reader = Reader::open(&path)?;
            let id = reader
                .search("")?
                .into_iter()
                .filter(|h| h.screenshot)
                .map(|h| h.id)
                .max()
                .unwrap();
            writer.finish_ocr(id, 1, Some(body))?;
        } else {
            add(&writer, body.to_string(), now() + i as i64)?;
        }
    }
    let reader = Reader::open(&path)?;
    while let Some((id, rev, text)) = reader.pending_embedding()? {
        writer.save_embedding(id, rev, MODEL, &engine.embed(&text)?)?;
    }

    let queries = [
        ("doctor visit", "clinic"),
        ("socket error", "network"),
        ("irrigate the vegetable patch", "garden"),
        ("pay an outstanding bill", "finance"),
        ("airplane ticket", "travel"),
        ("duplicate customer address rejected", "database"),
        ("DEPLOY_REGION", "noisy"),
        ("E_CONN_RESET_104", "code1"),
        ("E_CONN_RESET_105", "code2"),
        ("public transit timetable", "bus"),
        ("cooking a meal", "recipe"),
        ("piano concert on Mars", ""),
        ("how heavy is Saturn", ""),
    ];
    let mut top1 = [0; 3];
    let mut top5 = [0; 3];
    let mut misses = [0; 3];
    let mut reciprocal = [0.0; 3];
    let mut warm = Vec::new();
    for (query, expected) in queries {
        let start = Instant::now();
        let vector = engine.embed(query)?;
        let semantic = matches(&reader, &vector, || false)?;
        warm.push(start.elapsed());
        let lexical = reader.search(query)?;
        let vector_ids: Vec<_> = semantic.iter().map(|h| h.id).collect();
        let lexical_ids: Vec<_> = lexical.iter().map(|h| h.id).collect();
        let fused = merge(lexical, semantic, query);
        let candidates = [
            lexical_ids,
            vector_ids,
            fused.iter().map(|h| h.id).collect(),
        ];
        let expected_id = if expected.is_empty() {
            None
        } else {
            EXAMPLES
                .iter()
                .position(|(tag, _)| *tag == expected)
                .map(|i| i as i64 + 1)
        };
        let position =
            |items: &[i64]| expected_id.and_then(|id| items.iter().position(|&found| id == found));
        for (i, hits) in candidates.iter().enumerate() {
            if expected_id.is_none() {
                misses[i] += usize::from(!hits.is_empty());
                continue;
            }
            if let Some(pos) = position(hits) {
                top1[i] += usize::from(pos == 0);
                top5[i] += usize::from(pos < 5);
                reciprocal[i] += 1.0 / (1 + pos) as f64;
            }
        }
        println!(
            "{query:?} expected={expected:?}: word={:?} semantic={:?} hybrid={:?}",
            position(&candidates[0]).map(|i| i + 1),
            position(&candidates[1]).map(|i| i + 1),
            position(&candidates[2]).map(|i| i + 1)
        );
    }
    println!(
        "Word / semantic / hybrid | top-1 {top1:?} top-5 {top5:?} out of 11 | MRR {:?} | false matches {misses:?} out of 2",
        reciprocal.map(|v| v / 11.0)
    );
    timings("Warm query embedding and 14-row vector search", warm);
    Ok(())
}

#[test]
#[ignore = "release audit with 100,000 synthetic rows"]
fn retrieval_scale() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("scale.db");
    let writer = Writer::open(&path)?;
    let now = now();
    let query = [7; EMBEDDING_DIM];
    for (from, to) in [(0, 10_000), (10_000, 50_000), (50_000, 100_000)] {
        let tx = writer.0.unchecked_transaction()?;
        for id in from..to {
            let tag = if id % 100 == 0 {
                "socket connection reset"
            } else {
                "tracking issue pending"
            };
            let text = format!("{tag} case-{id:05} {}", "sample log entry ".repeat(22));
            add(&writer, text, now + id)?;
            let mut vector = [0u8; EMBEDDING_DIM];
            blake3::Hasher::new()
                .update(&id.to_le_bytes())
                .finalize_xof()
                .fill(&mut vector);
            tx.prepare_cached("INSERT INTO embeddings(item_id,model,vector) VALUES(?,?,?)")?
                .execute(rusqlite::params![id + 1, MODEL, vector.as_slice()])?;
        }
        tx.commit()?;
        writer.0.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        let reader = Reader::open(&path)?;
        println!(
            "{to} rows: {} bytes including FTS and vectors",
            path.metadata()?.len()
        );
        for (label, term) in [
            ("recent", ""),
            ("selective prefix", "sock res"),
            ("broad prefix", "track"),
        ] {
            let mut samples = Vec::new();
            for _ in 0..80 {
                let start = Instant::now();
                assert!(!reader.search(term)?.is_empty());
                samples.push(start.elapsed());
            }
            timings(label, samples);
        }
        let mut cache = VectorCache::default();
        let start = Instant::now();
        cache.matches(&reader, &query, || false)?;
        println!(
            "Cold vector cache: {:.3} ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
        let mut samples = Vec::new();
        for _ in 0..80 {
            let start = Instant::now();
            cache.matches(&reader, &query, || false)?;
            samples.push(start.elapsed());
        }
        timings("Warm packed vector scan and scoring", samples);
    }
    Ok(())
}

#[test]
#[ignore = "release audit with a live model and 100 synthetic screenshots"]
fn indexing_and_ocr_throughput() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("audit.db");
    let assets = temp.path().join("models");
    fs::create_dir(&assets)?;
    for file in ["model.onnx", "tokenizer.json"] {
        fs::copy(Path::new("target/probes").join(file), assets.join(file))?;
    }
    let writer = Writer::open(&path)?;
    let count = if std::env::var_os("KLIP_AUDIT_FULL_BACKFILL").is_some() {
        10_000
    } else {
        500
    };
    for i in 0..count {
        add(
            &writer,
            format!("Synthetic incident number {i}, reconnect the socket before proceeding."),
            now(),
        )?;
    }
    let started = Instant::now();
    let workers = Workers::start(&path, writer, Wake(0))?;
    let reader = Reader::open(&path)?;
    while reader.pending_embedding()?.is_some() {
        ensure!(
            started.elapsed() < Duration::from_secs(120),
            "Backfill timed out"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "{count} queued vectors in {elapsed:.2}s {:.1} items/s (includes cold model load)",
        f64::from(count) / elapsed
    );
    drop(workers);
    let _apartment = screenshots::Apartment::initialize()?;
    let recognizer = screenshots::Recognizer::new()?;
    let fixture = screenshots::decode(include_bytes!("../../tests/fixtures/ocr-sample.png"), true)?;
    let mut image = image::RgbaImage::from_pixel(1920, 1080, image::Rgba([255; 4]));
    image::imageops::replace(&mut image, &fixture, 60, 60);
    let mut samples = Vec::new();
    for _ in 0..100 {
        let start = Instant::now();
        let text = recognizer.text(image.clone())?;
        ensure!(text.to_lowercase().contains("connection reset"));
        samples.push(start.elapsed());
    }
    println!(
        "OCR average: {:.1} ms",
        samples.iter().map(|d| d.as_secs_f64()).sum::<f64>() * 10.0
    );
    timings("OCR on 1920x1080 fixture", samples);
    Ok(())
}
