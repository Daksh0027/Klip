use super::*;
use crate::worker::{Answer, Payload, Request, Wake, Workers};
use klip::store::{Reader, Writer, now};

const SAMPLE: &[u8] = include_bytes!("../../tests/fixtures/ocr-sample.png");

#[test]
fn dib_roundtrip_and_bounds() -> Result<()> {
    let source = decode(SAMPLE, true)?;
    let mut raw = dib(&source);
    assert_eq!(decode(&raw, false)?, source);
    raw.truncate(60);
    assert!(decode(&raw, false).is_err());
    raw[4..8].copy_from_slice(&i32::MAX.to_le_bytes());
    assert!(decode(&raw, false).is_err());
    Ok(())
}

#[test]
#[ignore = "requires a Windows OCR recognizer for English"]
fn screenshot_search_and_replay_after_restart() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("klip.db");
    let writer = Writer::open(&path)?;
    let prepared = encode(&decode(SAMPLE, true)?)?;
    // Simulate exiting after the first capture was committed but before OCR completed.
    writer.add_screenshot(
        &prepared.hash,
        &prepared.png,
        &prepared.thumbnail,
        None,
        now(),
    )?;
    assert!(Reader::open(&path)?.search("conn")?.is_empty());
    drop(writer);

    let workers = Workers::start_configured(&path, Writer::open(&path)?, Wake(0), false, false)?;
    let reader = Reader::open(&path)?;
    assert_eq!(reader.search("")?.len(), 1);
    workers.images.send((
        Snapshot {
            bytes: SAMPLE.to_vec(),
            png: true,
            source: None,
        },
        now(),
    ))?;
    let inspect = rusqlite::Connection::open(&path)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while inspect.query_row("SELECT copies FROM items", [], |r| r.get::<_, i64>(0))? != 2 {
        ensure!(
            Instant::now() < deadline,
            "Capture did not run with OCR disabled"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(reader.stats()?.pending_ocr, 1);
    assert!(reader.search("connection")?.is_empty());
    workers.configure(true, false);
    let deadline = Instant::now() + Duration::from_secs(8);
    let hit = loop {
        if let Some(hit) = reader.search("connection")?.pop() {
            break hit;
        }
        let rows = reader.search("")?;
        ensure!(
            rows.first().is_some_and(|row| row.ocr_state == 0),
            "OCR ended without indexing the fixture: {rows:?}"
        );
        ensure!(Instant::now() < deadline, "OCR search timed out");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(hit.screenshot && hit.preview.to_lowercase().contains("reset by peer"));
    assert_eq!(hit.thumbnail.as_ref().unwrap().len(), 24 * 24 * 4);
    workers.configure(false, false);
    workers.images.send((
        Snapshot {
            bytes: SAMPLE.to_vec(),
            png: true,
            source: None,
        },
        now(),
    ))?;
    while inspect.query_row("SELECT copies FROM items WHERE id=?", [hit.id], |r| {
        r.get::<_, i64>(0)
    })? != 3
    {
        ensure!(
            Instant::now() < deadline,
            "Screenshot deduplication timed out"
        );
        thread::sleep(Duration::from_millis(20));
    }
    for plain in [false, true] {
        workers.request(Request::Fetch(u64::from(plain), hit.id, plain));
        let answer = loop {
            if let Some(answer) = workers.answers.take() {
                break answer;
            }
            ensure!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        };
        match (plain, answer) {
            (false, Answer::Content(_, _, Some(Payload::Image { png, dib }))) => {
                let expected = decode(SAMPLE, true)?;
                assert_eq!(decode(&png, true)?, expected);
                assert_eq!(decode(&dib, false)?, expected);
            }
            (true, Answer::Content(_, _, Some(Payload::Text(text)))) => {
                assert!(text.contains("104"))
            }
            _ => panic!("Wrong paste payload"),
        }
    }
    drop(workers);
    assert_eq!(Reader::open(&path)?.search("peer")?[0].id, hit.id);
    let writer = Writer::open(&path)?;
    writer.delete(hit.id)?;
    assert!(reader.search("peer")?.is_empty());
    assert!(reader.screenshot(hit.id)?.is_none());
    Ok(())
}
