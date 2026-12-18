CREATE TABLE screenshots (
    item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    png BLOB NOT NULL,
    png_bytes INTEGER NOT NULL CHECK(png_bytes = length(png)),
    thumb BLOB NOT NULL CHECK(length(thumb) = 2304)
);
CREATE INDEX screenshots_pending ON items(id) WHERE kind=1 AND ocr_state=0;
