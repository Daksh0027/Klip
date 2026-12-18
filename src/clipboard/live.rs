use super::*;
use crate::{shell::Shell, worker::Workers};
use klip::store::{Reader, Writer};
use std::time::Instant;
fn publish(hwnd: HWND, flags: &[(u32, u32)], text: &str) -> Result<()> {
    unsafe {
        ensure!(OpenClipboard(hwnd) != 0);
        let _open = Open;
        ensure!(EmptyClipboard() != 0);
        Block::new(&[0; 4])?.publish(Formats::register()?.cloud)?;
        for (format, value) in flags {
            Block::new(&value.to_le_bytes())?.publish(*format)?;
        }
        Block::new(&utf16(text))?.publish(UNICODE)
    }
}

#[track_caller]
fn until(mut test: impl FnMut() -> bool) {
    let start = Instant::now();
    while !test() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "timed out at caller"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "overwrites the interactive clipboard with synthetic test data"]
fn native_clipboard() -> Result<()> {
    ensure!(
        std::env::var("KLIP_REPLACE_CLIPBOARD").as_deref() == Ok("yes"),
        "Requires explicit opt-in"
    );
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("klip.db");
    let f = Formats::register()?;
    let shell = Shell::new()?;
    let hwnd = shell.hwnd;
    assert!(shell.tray(true));
    let sample = "Déploiement 🌱 connection reset";
    {
        let worker = Workers::start(&db, Writer::open(&db)?, Wake(0))?;
        let listener = Listener::start(f, worker.write.clone(), None, Wake(0))?;
        let read = Reader::open(&db)?;
        for (i, flags) in [
            vec![(f.exclude, 0)],
            vec![(f.history, 0)],
            vec![(f.exclude, 1), (f.history, 1)],
            vec![(f.history, 55)],
            vec![(f.own, 1)],
        ]
        .iter()
        .enumerate()
        {
            publish(hwnd, flags, "excluded canary")?;
            until(|| listener.counts.excluded.load(Ordering::Relaxed) == i as u64 + 1);
        }
        publish(hwnd, &[(f.history, 1)], sample)?;
        until(|| !read.search("dépl conn").unwrap().is_empty());
        publish(hwnd, &[], sample)?;
        let check = rusqlite::Connection::open(&db)?;
        until(|| {
            check
                .query_row("SELECT copies FROM items", [], |r| r.get::<_, i64>(0))
                .unwrap()
                == 2
        });
        assert!(read.search("canary")?.is_empty());
        drop(listener);
        publish(hwnd, &[], "paused canary")?;
    }
    let reader = Reader::open(&db)?;
    let hits = reader.search("conn res")?;
    assert_eq!(hits.len(), 1);
    let full = reader.full(hits[0].id)?.unwrap();
    assert_eq!(full, sample);
    let (tx, rx) = bounded(1);
    let listener = Listener::start(f, tx, None, Wake(0))?;
    let seq = write(hwnd, f, &full)?;
    until(|| listener.counts.excluded.load(Ordering::Relaxed) == 1);
    assert_eq!(seq, unsafe { GetClipboardSequenceNumber() });
    assert!(rx.is_empty());
    unsafe {
        assert_ne!(OpenClipboard(hwnd), 0);
        let open = Open;
        for format in [f.cloud, f.history] {
            assert!(bytes(&open, format, 64).unwrap().starts_with(&[0; 4]));
        }
        drop(open);
        SendMessageW(shell.edit, WM_PASTE, 0, 0);
    }
    assert_eq!(shell.query(), sample);
    publish(hwnd, &[], "one")?;
    until(|| !rx.is_empty());
    publish(hwnd, &[], "two")?;
    until(|| listener.counts.full.load(Ordering::Relaxed) == 1);
    assert_eq!(reader.search("")?.len(), 1);
    drop(listener);
    let (tx, rx) = bounded(2);
    let listener = Listener::start(f, tx, None, Wake(0))?;
    unsafe {
        ensure!(OpenClipboard(hwnd) != 0);
        let open = Open;
        ensure!(EmptyClipboard() != 0);
        Block::new(&[0; 4])?.publish(f.cloud)?;
        let mut files = vec![0u8; 20];
        files[0] = 20;
        files[16] = 1;
        files.extend(utf16("C:\\Klip-synthetic.txt\0D:\\Klip-doc.txt\0"));
        Block::new(&files)?.publish(FILES)?;
        drop(open);
    }
    let Change::Capture(paths, _) = rx.recv_timeout(Duration::from_secs(2))? else {
        panic!()
    };
    assert_eq!(paths.kind, Kind::Files);
    assert_eq!(paths.text, "C:\\Klip-synthetic.txt\r\nD:\\Klip-doc.txt");
    drop(listener);
    write(hwnd, f, "Klip clipboard test complete")?;
    Ok(())
}
