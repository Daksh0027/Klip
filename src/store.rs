use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use std::{
    io::{BufWriter, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const MAX_BYTES: usize = 1024 * 1024;
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001_history.sql"),
    include_str!("../migrations/002_screenshots.sql"),
    include_str!("../migrations/003_semantic_index.sql"),
];
pub const EMBEDDING_DIM: usize = 384;
pub type Embedding = [u8; EMBEDDING_DIM];
pub type EmbeddingJob = (i64, i64, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum Kind {
    Text = 0,
    Files = 2,
}

pub struct Clip {
    pub kind: Kind,
    pub text: String,
    pub source: Option<String>,
}

#[derive(Debug)]
pub struct Hit {
    pub id: i64,
    pub files: bool,
    pub screenshot: bool,
    pub ocr_state: i64,
    pub thumbnail: Option<Vec<u8>>,
    pub preview: String,
    pub source: Option<String>,
    pub seen: i64,
    pub pinned: bool,
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn configure(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;
        PRAGMA cache_size=-2048; PRAGMA mmap_size=16777216;",
    )?;
    Ok(())
}

fn migrate(db: &mut Connection, migrations: &[&str]) -> Result<()> {
    let current: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    ensure!(
        current >= 0 && current <= migrations.len() as i64,
        "This history needs a newer Klip version"
    );
    for (i, sql) in migrations.iter().enumerate().skip(current as usize) {
        let tx = db.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

pub struct Writer(pub Connection);
impl Writer {
    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        configure(&db)?;
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        ensure!(
            mode == "wal",
            "History requires a local volume supporting SQLite WAL"
        );
        db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint=1000;")?;
        migrate(&mut db, MIGRATIONS)?;
        Ok(Self(db))
    }
    pub fn consented(&self) -> Result<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key='consent_v1' AND value='yes')",
            [],
            |r| r.get(0),
        )?)
    }
    pub fn consent(&self) -> Result<()> {
        self.0
            .execute("INSERT OR REPLACE INTO meta VALUES('consent_v1','yes')", [])?;
        Ok(())
    }
    pub fn add(&self, item: &Clip, time: i64) -> Result<()> {
        ensure!(
            !item.text.is_empty() && item.text.len() <= MAX_BYTES && !item.text.contains('\0'),
            "Invalid text"
        );
        let hash = blake3::hash(item.text.as_bytes());
        self.0
            .prepare_cached(
                "INSERT INTO items(kind,hash,text,source_exe,created_at,last_seen_at)
            VALUES(?1,?2,?3,?4,?5,?5) ON CONFLICT(kind,hash) DO UPDATE SET
            copies=copies+1,last_seen_at=excluded.last_seen_at,source_exe=excluded.source_exe",
            )?
            .execute(params![
                item.kind as i64,
                hash.as_bytes().as_slice(),
                item.text,
                item.source,
                time
            ])?;
        Ok(())
    }
    pub fn pin(&self, id: i64) -> Result<()> {
        self.0
            .execute("UPDATE items SET pinned=1-pinned WHERE id=?", [id])?;
        Ok(())
    }
    pub fn add_screenshot(
        &self,
        hash: &[u8; 32],
        png: &[u8],
        thumbnail: &[u8],
        source: Option<&str>,
        time: i64,
    ) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        let id: i64 = tx.query_row(
            "INSERT INTO items(kind,hash,source_exe,created_at,last_seen_at,ocr_state)
             VALUES(1,?1,?2,?3,?3,0) ON CONFLICT(kind,hash) DO UPDATE SET
             copies=copies+1,last_seen_at=excluded.last_seen_at,source_exe=excluded.source_exe,
             ocr_state=CASE WHEN ocr_state IN (2,3) THEN 0 ELSE ocr_state END RETURNING id",
            params![hash.as_slice(), source, time],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO screenshots VALUES(?1,?2,?3,?4) ON CONFLICT(item_id) DO NOTHING",
            params![id, png, png.len() as i64, thumbnail],
        )?;
        tx.execute_batch("DELETE FROM items WHERE id IN (
            SELECT id FROM (
                SELECT id,
                    row_number() OVER (ORDER BY pinned DESC,last_seen_at DESC,id DESC) AS position,
                    sum(png_bytes+length(thumb)) OVER (ORDER BY pinned DESC,last_seen_at DESC,id DESC) AS bytes
                FROM items JOIN screenshots ON item_id=id
            ) WHERE position>5000 OR bytes>2147483648
        ) AND pinned=0")?;
        tx.commit()?;
        Ok(())
    }
    pub fn finish_ocr(&self, id: i64, state: i64, text: Option<&str>) -> Result<()> {
        self.0.execute(
            "UPDATE items SET ocr_state=?1,ocr_text=?2 WHERE id=?3 AND kind=1 AND ocr_state=0",
            params![state, text, id],
        )?;
        Ok(())
    }
    pub fn delete(&self, id: i64) -> Result<()> {
        self.0.execute("DELETE FROM items WHERE id=?", [id])?;
        Ok(())
    }
    pub fn clear(&self, include_pinned: bool) -> Result<()> {
        self.0
            .execute("DELETE FROM items WHERE ?1 OR pinned=0", [include_pinned])?;
        Ok(())
    }
    pub fn rebuild_search(&self) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute_batch(
            "INSERT INTO items_fts(items_fts) VALUES('rebuild');
             INSERT INTO items_fts(items_fts,rank) VALUES('integrity-check',1);
             DELETE FROM embeddings;
             UPDATE items SET revision=revision+1,
                 emb_state=CASE WHEN coalesce(text,ocr_text,'')<>'' THEN 0 ELSE 3 END;",
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn save_embedding(
        &self,
        id: i64,
        revision: i64,
        model: &str,
        vector: &[u8; EMBEDDING_DIM],
    ) -> Result<()> {
        self.save_embeddings(model, [(id, revision, vector)])
    }
    pub fn save_embeddings<'a>(
        &self,
        model: &str,
        entries: impl IntoIterator<Item = (i64, i64, &'a Embedding)>,
    ) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR REPLACE INTO embeddings(item_id,model,vector)
            SELECT id,?3,?4 FROM items WHERE id=?1 AND revision=?2",
            )?;
            let mut update =
                tx.prepare_cached("UPDATE items SET emb_state=1 WHERE id=?1 AND revision=?2")?;
            for (id, revision, vector) in entries {
                insert.execute(params![id, revision, model, vector.as_slice()])?;
                update.execute(params![id, revision])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn used(&self, id: i64, paste: bool) -> Result<()> {
        self.0.execute(
            "UPDATE items SET last_used_at=?1,paste_requests=paste_requests+?2,
            copy_only_count=copy_only_count+(1-?2) WHERE id=?3",
            params![now(), paste, id],
        )?;
        Ok(())
    }
    pub fn prune(&self, time: i64) -> Result<()> {
        let cutoff = time - 180 * 86_400_000;
        while self.0.execute("DELETE FROM items WHERE id IN
            (SELECT id FROM items WHERE pinned=0 AND last_seen_at<CASE WHEN kind=1 THEN ?2 ELSE ?1 END
             ORDER BY last_seen_at,id LIMIT 500)",[cutoff,time-90*86_400_000])?==500 {}
        while self.0.execute(
            "DELETE FROM items WHERE id IN
            (SELECT id FROM items WHERE pinned=0 ORDER BY last_seen_at,id
             LIMIT min(500,max(0,(SELECT count(*) FROM items)-50000)))",
            [],
        )? == 500
        {}
        Ok(())
    }
}

pub fn terms(input: &str) -> impl Iterator<Item = &str> {
    input
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .take(16)
}

pub struct Reader(Connection);

fn hit(row: &rusqlite::Row<'_>) -> rusqlite::Result<Hit> {
    let text: String = row.get(2)?;
    Ok(Hit {
        id: row.get(0)?,
        files: row.get::<_, i64>(1)? == 2,
        screenshot: row.get::<_, i64>(1)? == 1,
        ocr_state: row.get(6)?,
        thumbnail: row.get(7)?,
        preview: text.split_whitespace().collect::<Vec<_>>().join(" "),
        source: row.get(3)?,
        seen: row.get(4)?,
        pinned: row.get(5)?,
    })
}

#[derive(Serialize)]
pub struct HistoryStats {
    pub text: i64,
    pub files: i64,
    pub screenshots: i64,
    pub pinned: i64,
    pub pending_ocr: i64,
    pub pending_embeddings: i64,
    pub indexed_embeddings: i64,
    pub screenshot_png_bytes: i64,
}

#[derive(Serialize)]
struct ExportItem {
    id: i64,
    kind: &'static str,
    text: Option<String>,
    ocr_text: Option<String>,
    source: Option<String>,
    created_at_ms: i64,
    last_seen_at_ms: i64,
    last_used_at_ms: Option<i64>,
    copies: i64,
    copy_only_count: i64,
    paste_requests: i64,
    pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    png_base64: Option<String>,
}

impl Reader {
    pub fn stats(&self) -> Result<HistoryStats> {
        Ok(self.0.query_row(
            "SELECT count(*) FILTER (WHERE kind=0), count(*) FILTER (WHERE kind=2),
                    count(*) FILTER (WHERE kind=1), count(*) FILTER (WHERE pinned=1),
                    count(*) FILTER (WHERE kind=1 AND ocr_state=0),
                    count(*) FILTER (WHERE emb_state=0),
                    (SELECT count(*) FROM embeddings),
                    coalesce((SELECT sum(png_bytes) FROM screenshots),0)
             FROM items",
            [],
            |r| {
                Ok(HistoryStats {
                    text: r.get(0)?,
                    files: r.get(1)?,
                    screenshots: r.get(2)?,
                    pinned: r.get(3)?,
                    pending_ocr: r.get(4)?,
                    pending_embeddings: r.get(5)?,
                    indexed_embeddings: r.get(6)?,
                    screenshot_png_bytes: r.get(7)?,
                })
            },
        )?)
    }

    pub fn export_history(&self, destination: &Path) -> Result<u64> {
        ensure!(
            !destination.try_exists()?,
            "Choose a new filename for the export"
        );
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        let count = {
            let mut out = BufWriter::new(temp.as_file_mut());
            let mut stmt = self.0.prepare(
                "SELECT i.id, i.kind, i.text, i.ocr_text, i.source_exe, i.created_at,
                        i.last_seen_at, i.last_used_at, i.copies, i.copy_only_count,
                        i.paste_requests, i.pinned, s.png
                 FROM items AS i LEFT JOIN screenshots AS s ON s.item_id=i.id ORDER BY i.id",
            )?;
            let mut rows = stmt.query([])?;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                let item = ExportItem {
                    id: row.get(0)?,
                    kind: match row.get::<_, i64>(1)? {
                        0 => "text",
                        1 => "screenshot",
                        2 => "files",
                        _ => anyhow::bail!("Unrecognized history item type"),
                    },
                    text: row.get(2)?,
                    ocr_text: row.get(3)?,
                    source: row.get(4)?,
                    created_at_ms: row.get(5)?,
                    last_seen_at_ms: row.get(6)?,
                    last_used_at_ms: row.get(7)?,
                    copies: row.get(8)?,
                    copy_only_count: row.get(9)?,
                    paste_requests: row.get(10)?,
                    pinned: row.get(11)?,
                    png_base64: row.get::<_, Option<Vec<u8>>>(12)?.map(base64::encode),
                };
                serde_json::to_writer(&mut out, &item)?;
                out.write_all(b"\n")?;
                count += 1;
            }
            out.flush()?;
            count
        };
        temp.as_file().sync_all()?;
        temp.persist_noclobber(destination)
            .with_context(|| format!("Could not save the export to {}", destination.display()))?;
        Ok(count)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        configure(&db)?;
        Ok(Self(db))
    }
    pub fn full(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT text FROM items WHERE id=? AND text IS NOT NULL",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }
    pub fn recognized_text(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT coalesce(text,nullif(ocr_text,'')) FROM items WHERE id=?",
                [id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }
    pub fn screenshot(&self, id: i64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .0
            .query_row("SELECT png FROM screenshots WHERE item_id=?", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }
    pub fn pending_screenshot(&self) -> Result<Option<(i64, Vec<u8>)>> {
        Ok(self
            .0
            .query_row(
                "SELECT id,png FROM items JOIN screenshots ON item_id=id
            WHERE kind=1 AND ocr_state=0 ORDER BY id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }
    pub fn pending_embedding(&self) -> Result<Option<(i64, i64, String)>> {
        Ok(self.pending_embeddings(1)?.pop())
    }
    pub fn pending_embeddings(&self, limit: u32) -> Result<Vec<EmbeddingJob>> {
        let mut statement = self.0.prepare_cached(
            "SELECT id,revision,substr(coalesce(text,ocr_text),1,8192)
            FROM items WHERE emb_state=0
            ORDER BY pinned DESC,last_seen_at DESC,id DESC LIMIT ?",
        )?;
        let rows =
            statement.query_map([limit], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .0
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }
    pub fn scan_embeddings(
        &self,
        model: &str,
        mut visit: impl FnMut(i64, &[u8]) -> bool,
    ) -> Result<()> {
        let mut stmt = self
            .0
            .prepare_cached("SELECT item_id,vector FROM embeddings WHERE model=?")?;
        let mut rows = stmt.query([model])?;
        while let Some(row) = rows.next()? {
            if let rusqlite::types::ValueRef::Blob(vector) = row.get_ref(1)?
                && !visit(row.get(0)?, vector)
            {
                break;
            }
        }
        Ok(())
    }
    pub fn hit(&self, id: i64) -> Result<Option<Hit>> {
        Ok(self
            .0
            .prepare_cached(
                "SELECT id,kind,substr(coalesce(text,ocr_text,''),1,240),
            source_exe,last_seen_at,pinned,ocr_state,thumb FROM items
            LEFT JOIN screenshots ON item_id=id WHERE id=?",
            )?
            .query_row([id], hit)
            .optional()?)
    }
    pub fn search(&self, q: &str) -> Result<Vec<Hit>> {
        let recent = q.trim().is_empty();
        let words: Vec<_> = terms(q).collect();
        let significant: Vec<_> = words
            .iter()
            .copied()
            .filter(|term| !is_query_stop_word(term))
            .collect();
        let phrase = format!("\"{}\"", words.join(" "));
        let expr = if q.trim().chars().any(char::is_whitespace) && !significant.is_empty() {
            significant
        } else {
            words
        }
        .into_iter()
        .map(|s| format!("\"{s}\"*"))
        .collect::<Vec<_>>()
        .join(" AND ");
        if !recent && expr.is_empty() {
            return Ok(vec![]);
        }
        let sql = if recent {
            "SELECT id,kind,substr(coalesce(text,ocr_text,''),1,240),source_exe,last_seen_at,pinned,ocr_state,thumb
             FROM items LEFT JOIN screenshots ON item_id=id ORDER BY pinned DESC,last_seen_at DESC,id DESC LIMIT 50"
        } else {
            "WITH prefixes AS MATERIALIZED (
                SELECT rowid AS matched FROM items_fts WHERE items_fts MATCH ?1 ORDER BY rowid DESC LIMIT 240
             ), literals AS MATERIALIZED (
                SELECT rowid AS matched FROM items_fts WHERE items_fts MATCH ?3 ORDER BY rowid DESC LIMIT 48
             ), candidates AS (SELECT matched FROM prefixes UNION SELECT matched FROM literals)
             SELECT id,kind,substr(coalesce(text,ocr_text,''),1,240),source_exe,last_seen_at,pinned,ocr_state,thumb
             FROM candidates JOIN items ON id=matched LEFT JOIN screenshots ON item_id=id
             ORDER BY id IN (SELECT matched FROM literals) DESC,
                      instr(lower(substr(coalesce(text,ocr_text,''),1,4096)), lower(?2))=0,
                      pinned DESC,last_seen_at DESC,id DESC LIMIT 200"
        };
        let mut stmt = self.0.prepare_cached(sql)?;
        let mut bindings = Vec::new();
        if !recent {
            bindings.extend([expr.as_str(), q.trim(), phrase.as_str()]);
        }
        let rows = stmt.query_map(rusqlite::params_from_iter(bindings), hit)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

fn is_query_stop_word(term: &str) -> bool {
    matches!(
        term.to_ascii_lowercase().as_str(),
        "a" | "an"
            | "and"
            | "are"
            | "at"
            | "be"
            | "by"
            | "for"
            | "from"
            | "how"
            | "in"
            | "is"
            | "it"
            | "of"
            | "on"
            | "or"
            | "that"
            | "the"
            | "this"
            | "to"
            | "was"
            | "what"
            | "when"
            | "where"
            | "which"
            | "who"
            | "with"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screenshot_migration_preserves_text_history() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("old.db");
        let mut old = Connection::open(&path)?;
        migrate(&mut old, &MIGRATIONS[..1])?;
        let old = Writer(old);
        old.consent()?;
        old.add(
            &Clip {
                kind: Kind::Text,
                text: "migration canary".into(),
                source: None,
            },
            now(),
        )?;
        drop(old);
        let upgraded = Writer::open(&path)?;
        assert!(upgraded.consented()?);
        let reader = Reader::open(&path)?;
        let rows = reader.search("migr")?;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            reader.recognized_text(rows[0].id)?.as_deref(),
            Some("migration canary")
        );
        assert!(reader.pending_screenshot()?.is_none());
        Ok(())
    }
    #[test]
    fn failed_migration_rolls_back() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        assert!(migrate(&mut db, &["CREATE TABLE tmp(id); BROKEN;"]).is_err());
        migrate(&mut db, &["CREATE TABLE tmp(id);"])?;
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            1
        );
        Ok(())
    }
}
