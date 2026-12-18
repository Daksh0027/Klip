use anyhow::Result;
use klip::store::{Clip, Kind, Reader, Writer, now};
use std::time::Instant;

#[test]
#[ignore = "release-mode measurements on a synthetic database"]
fn latency_sample() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("klip.db");
    let writer = Writer::open(&db)?;
    let t = now();
    writer.0.execute_batch("BEGIN")?;
    for i in 0..10000 {
        let label = if i % 100 == 0 {
            "socket connection reset"
        } else {
            "tracking issue pending"
        };
        let s = format!("{label} {i:05} {}", "example message ".repeat(23));
        writer.add(
            &Clip {
                kind: Kind::Text,
                text: s,
                source: None,
            },
            t + i,
        )?;
    }
    writer
        .0
        .execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE)")?;
    let reader = Reader::open(&db)?;
    println!(
        "SQLite {} | DB {} bytes",
        rusqlite::version(),
        db.metadata()?.len()
    );
    for q in ["", "sock res", "track"] {
        let mut samples = Vec::new();
        for _ in 0..200 {
            let start = Instant::now();
            let hits = reader.search(q)?;
            samples.push(start.elapsed());
            assert!(!hits.is_empty());
        }
        samples.sort_unstable();
        println!("{q:?} p50 {:?}, p95 {:?}", samples[99], samples[189]);
    }
    Ok(())
}
