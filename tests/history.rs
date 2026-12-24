use anyhow::Result;

#[test]
fn prefix_search_keeps_old_literals_and_filters_common_words() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("prefix.db");
    let writer = Writer::open(&path)?;
    writer.add(&clip("keep exact phrase on file"), now())?;
    writer.add(&clip("the invoice is attached"), now())?;
    for i in 0..320 {
        writer.add(&clip(&format!("keeper entry {i}")), now())?;
    }
    let read = Reader::open(&path)?;
    assert_eq!(read.search("keep")?[0].preview, "keep exact phrase on file");
    assert!(read.search("piano concert on Mars")?.is_empty());
    assert!(read.search("how heavy is Saturn")?.is_empty());
    assert_eq!(read.search("exact ph")?.len(), 1);
    Ok(())
}

#[test]
fn clearing_keeps_pins_only_when_requested() -> Result<()> {
    use klip::store::{Clip, Kind, Reader, Writer, now};
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("klip.db");
    let writer = Writer::open(&path)?;
    for text in ["pin this entry", "remove this entry"] {
        writer.add(
            &Clip {
                kind: Kind::Text,
                text: text.into(),
                source: None,
            },
            now(),
        )?;
    }
    let reader = Reader::open(&path)?;
    let pinned = reader.search("pin")?[0].id;
    writer.pin(pinned)?;
    writer.clear(false)?;
    assert_eq!(reader.search("")?.len(), 1);
    assert_eq!(reader.search("")?[0].id, pinned);
    writer.clear(true)?;
    assert!(reader.search("entry")?.is_empty());
    Ok(())
}
use klip::{
    config::{Profile, Settings},
    store::*,
};

fn clip(text: &str) -> Clip {
    Clip {
        kind: Kind::Text,
        text: text.into(),
        source: None,
    }
}

#[test]
fn profiles_are_exclusive_and_keys_are_validated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || Profile::acquire(dir.path().to_owned());
    let p = open()?;
    assert!(open().is_err());
    assert!(!Writer::open(&p.db)?.consented()?);
    assert!(Settings::load(dir.path())?.binding().is_ok());
    for binding in [
        "V",
        "Ctrl+Shift+",
        "Ctrl+CTRL+v",
        "Ctrl+AB",
        "Shift+1",
        "Ctrl+V",
    ] {
        assert!(
            Settings {
                replace_win_v: false,
                hotkey: binding.into()
            }
            .binding()
            .is_err()
        );
    }
    drop(p);
    open()?;
    Ok(())
}

#[test]
fn persists_exact_content_deduplicates_by_kind_and_honors_pins() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("klip.db");
    let w = Writer::open(&path)?;
    w.consent()?;
    let r = Reader::open(&path)?;
    let text = "déjà 東京 🌳\r\n  socket reset";
    w.add(&clip(text), 1)?;
    w.add(&clip("second"), 2)?;
    w.add(&clip(text), 3)?;
    let item = &r.search("deja sock")?[0];
    assert_eq!(r.full(item.id)?.as_deref(), Some(text));
    assert_eq!(r.search("東京")?.len(), 1);
    assert_eq!(r.search("")?.len(), 2);
    assert_eq!(r.search("")?[0].id, item.id);
    w.pin(item.id)?;
    w.add(
        &Clip {
            kind: Kind::Files,
            ..clip(text)
        },
        4,
    )?;
    w.used(item.id, true)?;
    w.used(item.id, false)?;
    drop(r);
    drop(w);
    let w = Writer::open(&path)?;
    assert!(w.consented()?);
    let r = Reader::open(&path)?;
    let hits = r.search("")?;
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].id, item.id);
    assert!(hits[1].files);
    assert!(w.0.query_row(
        "SELECT copies=2 AND paste_requests=1 AND copy_only_count=1 FROM items WHERE id=?",
        [item.id],
        |row| row.get::<_, bool>(0)
    )?);
    w.prune(now())?;
    assert_eq!(r.search("")?.len(), 1);
    w.delete(item.id)?;
    assert!(r.search("sock")?.is_empty());
    assert!(r.full(item.id)?.is_none());
    Ok(())
}

#[test]
fn long_text_and_arbitrary_search_input() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("klip.db");
    let w = Writer::open(&path)?;
    let r = Reader::open(&path)?;
    for n in [65535, 65536, 65537, MAX_BYTES] {
        let text = "a ".repeat((n - 9) / 2) + if n % 2 == 0 { " " } else { "" } + "rare_tail";
        assert_eq!(text.len(), n);
        w.add(&clip(&text), n as i64)?;
        let id = r.search("")?[0].id;
        assert_eq!(r.full(id)?.unwrap(), text);
    }
    assert_eq!(r.search("tail")?.len(), 4);
    for input in ["", "a\0b", &"a".repeat(MAX_BYTES + 1)] {
        assert!(w.add(&clip(input), 1).is_err());
    }
    for q in [
        "\"* NEAR(",
        ":::",
        "OR ) - + (",
        "%';DROP TABLE items;--",
        "{}",
        "\0",
        "hello:world",
    ] {
        r.search(q)?;
    }
    assert_eq!(r.search("")?.len(), 4);
    Ok(())
}

#[test]
fn fts_is_rebuildable_and_recent_uses_index() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("klip.db");
    let w = Writer::open(&path)?;
    let r = Reader::open(&path)?;
    let db = &w.0;
    assert!(rusqlite::version_number() >= 3051003);
    for (pragma, expected) in [
        ("auto_vacuum", 2),
        ("foreign_keys", 1),
        ("cache_size", -2048),
        ("busy_timeout", 2000),
        ("mmap_size", 16777216),
    ] {
        assert_eq!(
            db.query_row(&format!("PRAGMA {pragma}"), [], |r| r.get::<_, i64>(0))?,
            expected
        );
    }
    let plan:String=db.query_row("EXPLAIN QUERY PLAN SELECT id FROM items ORDER BY pinned DESC,last_seen_at DESC,id DESC LIMIT 50",[],|r|r.get(3))?;
    assert!(plan.contains("palette"));
    db.execute_batch(
        "INSERT INTO items(kind,hash,created_at,last_seen_at) VALUES(1,randomblob(32),1,1)",
    )?;
    for s in [Some("socket"), Some("network"), None, Some("network")] {
        db.execute("UPDATE items SET ocr_text=?", [s])?;
        for word in ["socket", "network"] {
            assert_eq!(r.search(word)?.len(), usize::from(s == Some(word)));
        }
        db.execute_batch("INSERT INTO items_fts(items_fts,rank) VALUES('integrity-check',1)")?;
    }
    db.execute_batch("INSERT INTO items_fts(items_fts) VALUES('rebuild')")?;
    w.delete(r.search("network")?[0].id)?;
    db.execute_batch("INSERT INTO items_fts(items_fts,rank) VALUES('integrity-check',1)")?;
    Ok(())
}
