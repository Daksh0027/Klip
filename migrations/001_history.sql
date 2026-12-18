CREATE TABLE items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind INTEGER NOT NULL CHECK(kind IN (0,1,2)),
    hash BLOB NOT NULL CHECK(length(hash) = 32),
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    last_used_at INTEGER,
    copies INTEGER NOT NULL DEFAULT 1,
    copy_only_count INTEGER NOT NULL DEFAULT 0,
    paste_requests INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
    source_exe TEXT,
    revision INTEGER NOT NULL DEFAULT 1,
    text TEXT,
    ocr_text TEXT,
    ocr_state INTEGER NOT NULL DEFAULT 3,
    emb BLOB,
    emb_model TEXT,
    emb_state INTEGER NOT NULL DEFAULT 3,
    CHECK((kind = 1) = (text IS NULL)),
    UNIQUE(kind, hash)
);
CREATE INDEX palette ON items(pinned DESC, last_seen_at DESC, id DESC);
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE VIEW searchable AS SELECT id, coalesce(text,ocr_text,'') AS body FROM items;
CREATE VIRTUAL TABLE items_fts USING fts5(
    body, content='searchable', content_rowid='id',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid,body) VALUES (new.id,coalesce(new.text,new.ocr_text,''));
END;
CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts,rowid,body)
        VALUES ('delete',old.id,coalesce(old.text,old.ocr_text,''));
END;
CREATE TRIGGER items_au AFTER UPDATE OF text,ocr_text ON items BEGIN
    INSERT INTO items_fts(items_fts,rowid,body)
        VALUES ('delete',old.id,coalesce(old.text,old.ocr_text,''));
    INSERT INTO items_fts(rowid,body) VALUES (new.id,coalesce(new.text,new.ocr_text,''));
END;
