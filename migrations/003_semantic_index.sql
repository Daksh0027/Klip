CREATE TABLE embeddings (
    item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    model TEXT NOT NULL,
    vector BLOB NOT NULL CHECK(length(vector)=384)
);

UPDATE items SET emb_state=0 WHERE coalesce(text,ocr_text,'')<>'';
CREATE INDEX pending_embeddings ON items(pinned DESC,last_seen_at DESC,id DESC) WHERE emb_state=0;

CREATE TRIGGER items_queue_embedding AFTER INSERT ON items
WHEN coalesce(new.text,new.ocr_text,'')<>''
BEGIN
    UPDATE items SET emb_state=0 WHERE id=new.id;
END;

CREATE TRIGGER items_invalidate_embedding AFTER UPDATE OF text,ocr_text ON items
WHEN old.text IS NOT new.text OR old.ocr_text IS NOT new.ocr_text
BEGIN
    DELETE FROM embeddings WHERE item_id=new.id;
    UPDATE items SET revision=revision+1,
        emb_state=CASE WHEN coalesce(new.text,new.ocr_text,'')<>'' THEN 0 ELSE 3 END
        WHERE id=new.id;
END;
