use anyhow::{Result, ensure};
use klip::store::{Clip, Kind, Reader, Writer, now};
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn clip(text: &str) -> Clip {
    Clip {
        kind: Kind::Text,
        text: text.into(),
        source: None,
    }
}

#[test]
fn database_full_leaves_existing_history_searchable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("history.db");
    let writer = Writer::open(&path)?;
    writer.add(&clip("keep this word"), now())?;
    let pages: i64 = writer
        .0
        .query_row("PRAGMA page_count", [], |row| row.get(0))?;
    writer.0.pragma_update(None, "max_page_count", pages)?;
    let large = clip(&("synthetic payload ".repeat(12_000) + "uncommitted"));
    let error = writer.add(&large, now()).unwrap_err();
    let sqlite_error = error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code);
    assert_eq!(sqlite_error, Some(rusqlite::ErrorCode::DiskFull));
    let reader = Reader::open(&path)?;
    assert_eq!(reader.search("keep")?.len(), 1);
    assert!(reader.search("uncommitted")?.is_empty());
    writer
        .0
        .pragma_update(None, "max_page_count", pages + 2_048)?;
    writer.add(&large, now())?;
    assert_eq!(reader.search("uncommitted")?.len(), 1);
    Ok(())
}

#[test]
fn old_ocr_vector_cannot_reappear_after_change_or_delete() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("history.db");
    let writer = Writer::open(&path)?;
    writer.add_screenshot(&[42; 32], b"fixture", &[0; 2304], None, now())?;
    let reader = Reader::open(&path)?;
    let id = reader.search("")?[0].id;
    writer.finish_ocr(id, 1, Some("initial recognized content"))?;
    let (_, revision, _) = reader.pending_embedding()?.unwrap();
    writer.save_embedding(id, revision, "fixture", &[1; 384])?;
    writer.0.execute(
        "UPDATE items SET ocr_text='replacement recognized content' WHERE id=?",
        [id],
    )?;
    writer.save_embedding(id, revision, "fixture", &[2; 384])?;
    reader.scan_embeddings("fixture", |_, _| panic!("Stale vector returned"))?;
    assert!(reader.search("initial")?.is_empty());
    assert_eq!(reader.search("replacement")?.len(), 1);
    let (_, replacement_revision, _) = reader.pending_embedding()?.unwrap();
    writer.delete(id)?;
    writer.save_embedding(id, replacement_revision, "fixture", &[3; 384])?;
    reader.scan_embeddings("fixture", |_, _| panic!("Deleted vector returned"))?;
    assert!(reader.pending_embedding()?.is_none());
    assert!(reader.screenshot(id)?.is_none());
    Ok(())
}

#[test]
#[ignore = "helper that leaves a synthetic write transaction open"]
fn crash_writer_child() -> Result<()> {
    let root = std::env::var_os("KLIP_AUDIT_CRASH_DIR")
        .ok_or_else(|| anyhow::anyhow!("Run wal_restarts_after_process_termination"))?;
    let root = Path::new(&root);
    let writer = Writer::open(&root.join("history.db"))?;
    writer
        .0
        .execute_batch("PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=0;")?;
    writer.add(&clip("completed transaction"), now())?;
    writer.0.execute_batch("BEGIN IMMEDIATE")?;
    writer.add(&clip("aborted transaction"), now())?;
    fs::write(root.join("ready"), b"ready")?;
    thread::sleep(Duration::from_secs(10));
    Ok(())
}

#[test]
fn wal_restarts_after_process_termination() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--exact", "crash_writer_child", "--ignored"])
        .env("KLIP_AUDIT_CRASH_DIR", root.path())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let ready = root.path().join("ready");
    while !ready.exists() && Instant::now() < deadline && child.try_wait()?.is_none() {
        thread::sleep(Duration::from_millis(15));
    }
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    ensure!(
        ready.exists(),
        "Temporary writer did not reach the open transaction"
    );
    let path = root.path().join("history.db");
    let writer = Writer::open(&path)?;
    let reader = Reader::open(&path)?;
    assert_eq!(reader.search("completed")?.len(), 1);
    assert!(reader.search("aborted")?.is_empty());
    assert!(reader.pending_embedding()?.is_some());
    writer
        .0
        .execute_batch("INSERT INTO items_fts(items_fts,rank) VALUES('integrity-check',1)")?;
    Ok(())
}

#[test]
fn searches_while_history_commits() -> Result<()> {
    use std::sync::mpsc;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("concurrent.db");
    let writer = Writer::open(&path)?;
    let reader = Reader::open(&path)?;
    let (done, status) = mpsc::channel();
    let handle = thread::spawn(move || {
        let result = (|| -> Result<()> {
            for i in 0..2000 {
                writer.add(
                    &clip(&format!("concurrent fixture under load record {i:04}")),
                    now(),
                )?;
            }
            Ok(())
        })();
        let _ = done.send(result);
    });
    let mut samples = 0;
    loop {
        let hits = reader.search("concurr fix")?;
        assert!(
            hits.iter()
                .all(|hit| hit.preview.starts_with("concurrent fixture"))
        );
        samples += 1;
        match status.try_recv() {
            Ok(result) => {
                result?;
                break;
            }
            Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(2)),
            Err(error) => return Err(error.into()),
        }
    }
    assert!(handle.join().is_ok());
    assert!(samples > 1);
    assert_eq!(reader.search("1999")?.len(), 1);
    assert_eq!(reader.search("0000")?.len(), 1);
    Ok(())
}
