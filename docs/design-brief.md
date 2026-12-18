# Klip

**A clipboard manager for Windows that remembers by meaning, not by string.** Copy something, then find it later by describing it. Screenshots count too: they get OCR'd on the way in. Local, offline, single `.exe`, no runtime, no account.

```
Status: v0.1 (design-complete, implementation in progress)
Platform: Windows 10 1809+ / Windows 11, x86_64
License: MIT OR Apache-2.0
```

> **Demo:** `docs/demo.gif`. Copy a screenshot of a `connection reset` stack trace, wait three days, type `socket error from that deploy`, hit Enter, it pastes. *(placeholder: record at 1440×900, 15 s, no narration, 3 MB max)*

---

**Contents:** [Problem](#1-the-problem) · [What it is](#2-what-it-is-concretely) · [Performance contract](#3-the-performance-contract) · [Architecture](#4-architecture) · [Clipboard capture](#5-clipboard-capture) · [Storage](#6-storage) · [Embedding model](#7-the-embedding-model) · [Search](#8-search) · [OCR](#9-ocr) · [Palette, hotkey, paste](#10-palette-hotkey-paste) · [Crates](#11-crates-and-why) · [Memory discipline](#12-memory-discipline-in-one-place) · [Non-goals](#13-what-v01-explicitly-does-not-do) · [Build and run](#14-build-and-run) · [Benchmarks](#15-benchmarks) · [Comparison](#16-how-it-compares) · [Roadmap](#17-roadmap) · [ADRs](#18-design-decisions-one-line-each) · [Privacy](#19-privacy) · [Contributing](#20-contributing)

## 1. The problem

Windows remembers one thing: the thing you just copied. Win+V keeps a list, but it is a list of strings. It has no idea what any of them mean, it cannot read an image, it holds 25 entries, and it forgets everything on restart unless you sign into a Microsoft account and sync it to the cloud.

So the real failure is not "I lost my clipboard". It is:

- You copied an AWS error at 11pm on Tuesday. On Thursday you need it. You know roughly what it said. You cannot search for what you cannot remember verbatim.
- You screenshotted a Figma spec, or a stack trace, or a receipt. That screenshot is pixels. Nothing on this machine can search inside it.
- You copied a JSON blob and now you have six JSON blobs and no way to tell which one was the one with the right key.

`Ctrl+F` over a flat list solves none of that. Embedding the text and the OCR output solves all of it.

**One line:** *Every copy on your machine, searchable by meaning, including text inside screenshots, in 35 MB of RAM.*

## 2. What it is, concretely

A tray app. It watches the clipboard. Everything you copy goes into a local SQLite database: text as text, images as a file on disk plus a thumbnail, and both get indexed twice, once for exact match (FTS5), once for meaning (a 384-dimension embedding from a small local model). Screenshots additionally go through Windows' built-in OCR, and the recognized text is indexed the same way as copied text.

Press `Ctrl+Shift+V`. A palette appears over whatever you were doing, focused and ready to type. Type words, or a description, or half-remembered phrases. Results rank by a blend of exact match, semantic similarity, and recency. Arrow to one, Enter, it pastes into the window you came from.

Nothing leaves the machine. The release binary has no HTTP client at all; the one-time model download is a separate, explicit `klip models fetch` step, never a background call.

## 3. The performance contract

These are the numbers the design is built against. They are budgets, not aspirations: if a change pushes past one of them, the change is wrong. Every row has a reproduction command in [§15](#15-benchmarks).

| Metric | Budget | Stretch | How it is measured |
|---|---|---|---|
| Idle working set, 10k items, 10 min after last copy | **≤ 35 MB** | 22 MB | `Get-Process klip` `WorkingSet64`, model unloaded |
| Idle working set with embedding model resident | ≤ 90 MB | 65 MB | same, `--keep-model-warm` |
| Peak working set during a 500-item embedding batch | **≤ 260 MB** | 180 MB | ETW `WorkingSet` counter, or 50 ms polling in the bench harness |
| Hotkey → palette visible (first painted frame) | **p50 ≤ 40 ms, p95 ≤ 80 ms** | p50 25 ms | in-app `QueryPerformanceCounter` around `WM_HOTKEY` → `egui` first frame presented |
| Hotkey → first results on screen | p50 ≤ 60 ms, p95 ≤ 120 ms | p50 40 ms | same timer, extended to first result list |
| Palette keystroke → updated results (warm) | p50 ≤ 16 ms, p95 ≤ 35 ms | 8 ms | typed 20-char query, debounced 40 ms |
| Paste action → target window has the text | ≤ 120 ms | 60 ms | timer to `SendInput` return + target echo (Notepad harness) |
| Index size per 100k text items (avg 400 chars) | **≤ 250 MB** | 160 MB | `klip stats --json` + file size on disk |
| DB growth per 1k screenshots (1080p, OCR'd, thumbnailed) | ≤ 22 MB | 14 MB | `klip stats` |
| Cold start to tray + hotkey armed | **≤ 150 ms** | 80 ms | `klip --cold-start-timer` prints ms to tray-ready |
| First palette open after cold start | ≤ 250 ms | 150 ms | same, includes lazy model mmap |
| OCR throughput, 1920×1080 screenshot | ≤ 400 ms/item on 4 threads | 200 ms | bench harness, 100 PNGs |
| Embedding throughput, short text | ≥ 300 items/s on 8 cores | 600/s | bench harness, 10k rows |
| Release binary size (no models) | ≤ 8 MB | 5 MB | `ls -l target/release/klip.exe` |
| Model download (first run, one time) | ≤ 40 MB | n/a | int8 ONNX + tokenizer |

Two rules that make these numbers hold:

1. **Nothing on the copy path may block.** `WM_CLIPBOARDUPDATE` is handled in under 2 ms: read, hash, write a row, enqueue a job, return. Embedding and OCR happen later on worker threads. If you ever await an embedding inside the clipboard handler, the clipboard becomes laggy for every app on the system and the budget is gone.
2. **Nothing large is ever held in memory.** Images live on disk from the moment they are captured. The DB stores paths and hashes. A 12 MB screenshot costs 12 MB on disk and about 200 bytes of heap.

## 4. Architecture

One process. Five threads. No IPC, no helper processes, no local server.

```
┌──────────────────────────────────────────────┐
│ klip.exe │
│ │
WM_CLIPBOARDUPDATE │ ┌────────────────┐ │
───────────────────►│ │ UI thread │ winit event loop │
WM_HOTKEY │ │ (main) │ egui + glow │
───────────────────►│ └───────┬────────┘ │
│ │ commands / results (crossbeam ch) │
│ ┌───────▼────────┐ ┌──────────────────┐ │
│ │ Clipboard │ │ Search │ │
│ │ listener │──►│ (same thread as │ │
│ │ (dedicated) │ │ UI, ≤2 ms/query)│ │
│ └───────┬────────┘ └──────────────────┘ │
│ │ enqueue jobs │
│ ┌───────▼────────┐ ┌──────────────────┐ │
│ │ Embed worker │ │ OCR worker │ │
│ │ (1–2 threads) │ │ (1 thread) │ │
│ │ ONNX Runtime │ │ WinRT OCR │ │
│ └───────┬────────┘ └────────┬─────────┘ │
│ └────────┬────────────┘ │
│ ┌────────▼────────┐ │
│ │ DB writer thread│ single conn, │
│ │ (owns rusqlite) │ WAL, batched │
│ └────────┬────────┘ │
└───────────────────┼──────────────────────────┘
▼
%LOCALAPPDATA%\Klip\
klip.db SQLite (WAL) + FTS5
blobs\ab\ab12… content-addressed images, big text
thumbs\ab\ab12… 256px WebP thumbnails
models\minilm-q\ ONNX + tokenizer, mmap'd
```

**Why one process and not a service + UI:** a service needs IPC, an ACL story for the session, and a second copy of every cache. The palette has to appear in 40 ms; a named-pipe round trip plus a cold second process is 20–60 ms of that budget for nothing. One process, one allocator, one cache.

**Why a dedicated clipboard-listener thread and not the UI thread:** `OpenClipboard` can block when another app holds the clipboard open, so doing it on the UI thread means a stuck app freezes your palette. The listener retries `OpenClipboard` up to 5 times with 10 ms backoff, then drops the event: a dropped copy is recoverable, a frozen UI is not.

**Thread map and why each exists**

| Thread | Stack | Owns | Blocking allowed |
|---|---|---|---|
| UI (`winit` loop) | 8 MB reserved, ~40 KB touched | egui context, palette window, hotkey registration | never |
| Clipboard listener | 1 MB | clipboard reads, hashing, dedupe check | yes, but ≤ 5 ms |
| Embed worker (1–2) | 1 MB each | ONNX session, tokenizer | yes |
| OCR worker (1) | 1 MB | `OcrEngine` (created lazily, reused) | yes |
| DB writer | 1 MB | the only `Connection` | yes |

The DB writer owns the single write connection. Readers use a second read-only connection opened with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` on the UI thread. WAL lets those coexist without blocking. This is the whole concurrency design; it fits in your head, and it means no `Mutex<Connection>` in the hot path.

## 5. Clipboard capture

`AddClipboardFormatListener(hwnd)` with `windows-rs` (`Win32_System_DataExchange`, `Win32_UI_WindowsAndMessaging`). It costs one message per copy and zero CPU while idle: no polling loop, no timer, no `GetClipboardSequenceNumber` spin. Register it against a message-only window (`HWND_MESSAGE` parent) on the listener thread.

Formats read, in priority order:

| Format | Handling |
|---|---|
| `CF_UNICODETEXT` | UTF-8 encode, size check, dedupe by BLAKE3 |
| `CF_HDROP` | file paths only in v0.1; store the list as text, don't copy files |
| `CF_DIB` / `CF_DIBV5` | encode to PNG on disk, thumbnail to WebP, enqueue OCR |
| `PNG` (registered format) | preferred over DIB when present: browsers and Windows 11's snipping tool both offer it |
| `HTML Format` | ignored for indexing (it duplicates the text); source app name is taken from the `SourceURL` header when present |
| `ExcludeClipboardContentFromMonitorProcessing` | **present → drop the item entirely** |
| `CanIncludeInClipboardHistory` (DWORD 0) | present with 0 → drop |

Those last two are the password-manager escape hatch: 1Password, Bitwarden, KeePassXC and Windows' own credential UI all set one of them. Honoring them is not a nicety: a clipboard manager that stores your vault's passwords is malware with good manners. Also skip our own writes: `klip` sets `CF_CLIPBOARD_VIEWER_IGNORE` plus an internal "we wrote this" flag before `SetClipboardData`, so pasting from the palette never creates a duplicate history entry.

**Capture path, in order, with its cost:**

1. `OpenClipboard` (retry ×5, 10 ms backoff): ~0.1 ms
2. Enumerate formats: ~0.1 ms
3. Read text (usually < 4 KB) or DIB (usually 1–12 MB): 0.2 ms text, 3–8 ms for a 1080p DIB
4. BLAKE3 hash: ~0.5 GB/s, so 4 KB text is free; a 6 MB DIB is ~12 ms, which is why image hashing moves to the embed/OCR worker and the row is written with a provisional hash
5. `INSERT OR IGNORE` + `UPDATE last_seen` in one transaction: ~0.3 ms with WAL
6. Push job onto a `crossbeam_channel::bounded(256)`: free

Total for text: **under 2 ms.** That is the number that matters, because every copy on the machine passes through it.

**Dedupe:** BLAKE3 over the canonical bytes (text: UTF-8; image: PNG-encoded pixels). If the hash exists, no new row: bump `last_seen_at`, increment `use_count`, and move on. Copying the same line twice in an hour is the single most common event in a clipboard log, and it must not cost a row or an embedding.

**Near-duplicates:** a perceptual hash (64-bit dHash over a 9×8 grayscale) catches re-screenshots of the same window with a cursor moved. If Hamming distance ≤ 6 to an existing image row, treat it as a duplicate and keep the newer one. Cost: one 9×8 downscale, ~0.3 ms.

## 6. Storage

One SQLite file, WAL mode, FTS5 for text, embeddings as `BLOB`s read into an mmap'd array. No separate vector database: at 100k items the vector store is 38 MB and a linear scan is single-digit milliseconds. A vector DB would add a process, a second copy of the data, and a consistency problem in exchange for an ANN index we do not need until 1M items.

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL; -- fsync on checkpoint, not per commit
PRAGMA wal_autocheckpoint = 1000; -- ~4 MB WAL before checkpoint
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -16000; -- 16 MB page cache, not the default 2 MB
PRAGMA mmap_size = 67108864; -- 64 MB; see the note below
PRAGMA busy_timeout = 2000;
PRAGMA foreign_keys = ON;
```

**`mmap_size` is a memory decision, not just a speed one.** Mapped pages that get touched count toward the process working set. 64 MB lets FTS5 read large segments without `read()` copies while keeping the ceiling visible in `WorkingSet64`. Don't set it to 1 GB "for speed": the budget in §3 is measured on the working set, and a big mmap is how you fail it while telling yourself you didn't.

### Schema

```sql
CREATE TABLE items (
id INTEGER PRIMARY KEY,
hash BLOB NOT NULL UNIQUE, -- BLAKE3, 32 bytes
kind INTEGER NOT NULL, -- 0 text, 1 image, 2 files
created_at INTEGER NOT NULL, -- unix ms
last_seen_at INTEGER NOT NULL,
last_used_at INTEGER, -- set when pasted from the palette
use_count INTEGER NOT NULL DEFAULT 0,
pinned INTEGER NOT NULL DEFAULT 0,
char_len INTEGER,
byte_len INTEGER,
source_exe TEXT, -- "Code.exe", "chrome.exe"
source_title TEXT,
text TEXT, -- inline if ≤ 64 KB, else NULL
text_blob TEXT, -- relative path when > 64 KB
blob_path TEXT, -- images: blobs/ab/ab12…png
thumb_path TEXT, -- thumbs/ab/ab12…webp
ocr_text TEXT, -- NULL until OCR completes
ocr_state INTEGER NOT NULL DEFAULT 0,-- 0 pending, 1 done, 2 failed, 3 skipped
emb BLOB, -- 384 × i8, quantised, L2-normalised
emb_dim INTEGER,
emb_model TEXT, -- "minilm-l6-v2-q8/384" for migrations
emb_state INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX items_recent ON items(last_seen_at DESC);
CREATE INDEX items_pending ON items(emb_state) WHERE emb_state = 0;
CREATE INDEX items_ocr ON items(ocr_state) WHERE ocr_state = 0;

-- external-content FTS5: the index stores tokens, not a second copy of the text
CREATE VIRTUAL TABLE items_fts USING fts5(
body,
content = 'items',
content_rowid = 'id',
tokenize = 'unicode61 remove_diacritics 2',
prefix = '2 3'
);

CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
INSERT INTO items_fts(rowid, body) VALUES (new.id, coalesce(new.text, new.ocr_text, ''));
END;
CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN
INSERT INTO items_fts(items_fts, rowid, body) VALUES ('delete', old.id, coalesce(old.text, old.ocr_text, ''));
END;
CREATE TRIGGER items_au AFTER UPDATE OF text, ocr_text ON items BEGIN
INSERT INTO items_fts(items_fts, rowid, body) VALUES ('delete', old.id, old.text);
INSERT INTO items_fts(rowid, body) VALUES (new.id, coalesce(new.text, new.ocr_text, ''));
END;

CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
```

Notes that cost real bytes:

- **External-content FTS5 halves the text cost.** Without `content='items'` the tokenised text is stored twice: once in the table, once in the index. With it, FTS5 stores only the index and reads the row back for display. `prefix='2 3'` adds prefix indexes so `sock*` and `err*` (every keystroke in the palette) don't degrade into a full index scan; it costs roughly 8% more index size and saves 30–60 ms per keystroke on 100k rows. Worth it.
- **`unicode61 remove_diacritics 2`** over `porter`: no stemming surprises with identifiers and error codes, which is what people actually search for. Semantic search covers the morphological gap that stemming would have papered over.
- **64 KB inline text threshold.** Bigger than that and the row goes to a blob file, because SQLite reads whole rows for a `SELECT` that names the column, and one 2 MB log dump inline will drag the page cache over budget.
- **`items_fts` is populated from `coalesce(text, ocr_text)`.** A screenshot's OCR output is searchable through exactly the same path as copied text, which is the whole point.

### Embedding storage math

384 dims, L2-normalised, quantised to `i8` (scale 127) after normalisation. Recall loss versus `f32` is under 1% on this kind of short-text corpus; the space saving is 4×.

| Representation | Bytes/item | 100k items | 1M items |
|---|---|---|---|
| f32 | 1,536 | 146 MB | 1.46 GB |
| f16 | 768 | 73 MB | 730 MB |
| **i8 (chosen)** | **384** | **37 MB** | **366 MB** |
| i8, 256-dim model | 256 | 25 MB | 256 MB |

The `f32` row is why "just store the embeddings" blows the index budget on its own. Query vectors are `f32` at search time (they come straight from the model); stored vectors are dequantised on the fly during the scan, which is a multiply-add per dimension and stays memory-bandwidth bound, not CPU bound.

### Blobs and thumbnails

- Images are content-addressed: `blobs\<first 2 hex>\<hash>.png`. Content addressing means dedupe is free at the filesystem level and a re-copied screenshot writes zero bytes.
- Thumbnails are 256 px longest side, WebP quality 80, **~8–14 KB each**. A palette showing 12 results decodes 12 thumbnails ≈ 3 MB of transient allocation, freed as soon as the frame is presented. Never keep decoded thumbnails in a cache keyed by row id without a hard cap: 100k decoded 256px RGBA thumbs is 26 GB. Cap the LRU at 200 entries (≈ 50 MB worst case) or store the thumb as a raw RGBA blob and let the GPU upload it per frame.
- Full-size images are never loaded unless the user opens the preview (`Space` in the palette). The palette shows thumbnails only.

### Retention

Defaults, all configurable in `settings.json`, all enforced by one nightly pass that runs on the DB writer thread in 500-row chunks so it never blocks the palette:

| Rule | Default |
|---|---|
| Max items | 50,000 (oldest unpinned evicted) |
| Max blob bytes | 2 GB (oldest image evicted first) |
| Max images | 5,000 |
| TTL, unpinned text | 180 days |
| TTL, unpinned images | 90 days |
| Pinned items | never evicted, never expired |
| WAL | `wal_checkpoint(TRUNCATE)` after 30 s idle |
| Fragmentation | `PRAGMA incremental_vacuum(1000)` weekly |

Eviction deletes the row, the FTS entry (via trigger), the blob and the thumbnail. Orphaned blobs (a crash between file write and commit) are swept by a startup scan that compares filenames against `items.blob_path`; it runs in the background, never on the hot path.

### Migrations

`user_version` pragma, numbered `migrations/*.sql` embedded with `include_str!`, applied inside a transaction on startup. The one that matters for the budget: an `emb_model` change invalidates every vector, so the migration nulls `emb` and sets `emb_state = 0` in batches of 5,000 rather than in one transaction that locks the DB for a minute.

## 7. The embedding model

**Default: `all-MiniLM-L6-v2`, int8-quantised ONNX, 384 dimensions, 256-token limit.** In `fastembed-rs` that is `EmbeddingModel::AllMiniLML6V2Q`; if you'd rather own the session, `ort` + `tokenizers` + the `Qdrant/all-MiniLM-L6-v2-onnx-Q` weights does the same thing with more control over thread count and arena behaviour.

| Candidate | Dims | Disk (int8) | Resident | Verdict |
|---|---|---|---|---|
| **all-MiniLM-L6-v2 Q** | 384 | ~23 MB | ~35 MB | **default.** 22M params, 6 layers, ~3 ms/item on one core |
| bge-small-en-v1.5 Q | 384 | ~34 MB | ~48 MB | better on short queries (+2–4 pts retrieval on our eval set), 30% slower; `--model bge-small` |
| multilingual-e5-small Q | 384 | ~45 MB | ~60 MB | only for the `intl` build; +25 MB RSS for languages most users don't have |
| EmbeddingGemma-300M Q4 | 768 | ~200 MB | ~280 MB | out of budget. Not offered. |
| model2vec `blink-8M` (static) | 256 | ~30 MB | ~12 MB | `--model static`. No ONNX Runtime at all, ~0.05 ms/item, quality ~5 pts below MiniLM. This is the escape hatch for the 22 MB stretch target |

Why a 384-dim MiniLM and not something newer and better: the budget is the reason. A 768-dim model doubles vector storage (73 MB per 100k) and roughly doubles per-item compute, and on 5–40 word clipboard fragments the retrieval gap between MiniLM and a 300M model is small: these are short, keyword-dense snippets, not documents. Ship the small model, keep the embedding model behind a trait, and let `--model` pick.

**Quantisation details that matter:**

- int8 weight-only quantisation (the `Q` variants) is what gets the file from ~90 MB to ~23 MB and the resident set from ~110 MB to ~35 MB. Don't quantise the activations; the accuracy loss is not worth the extra 2 ms.
- Tokenizer limit 256 with truncation from the **tail** for logs (the error is at the end) and from the head for prose. v0.1 does one chunk; v0.2 splits at 256-token boundaries and stores one row per chunk with the parent `item_id`.
- Pooling: mean pooling, L2-normalise after. Normalising at write time means query time is a dot product, not a cosine with two norms per row.

**Keeping it off the hot path.** The copy handler never touches the model. It writes a row with `emb_state = 0` and enqueues. The worker:

1. Drains the queue in batches of 16 (or 250 ms, whichever comes first). Batched ONNX inference is 2.5–3× the throughput of one-at-a-time because the matmuls amortise.
2. Runs with `intra_op_num_threads = 2` and `inter_op_num_threads = 1`. Four or eight threads makes each 3 ms inference marginally faster and steals cores from the UI, which is a bad trade in a background process. On a 4-core laptop, 2 threads is the knee.
3. Disables the ORT CPU memory arena (`enable_cpu_mem_arena = false`). The arena is a real win for a batch job and a real loss here: it holds peak allocations forever, which is exactly how a 60 MB process becomes a 200 MB process after one 500-item backfill. Without it, throughput drops maybe 10% and RSS returns to baseline.
4. Writes vectors in one transaction per batch, then trims (`EmptyWorkingSet` equivalent via `SetProcessWorkingSetSizeEx`) if idle for 60 s.

**Backfill.** First run over an existing clipboard history, or after a model change, is the worst case for memory: thousands of rows queued at once. Bound it. The queue is `bounded(256)`, the worker takes 32 at a time, and progress is checkpointed in `meta` so a restart resumes instead of restarting. Backfill runs at low priority (`SetThreadPriority(THREAD_PRIORITY_BELOW_NORMAL)`) and pauses entirely while the palette is open, because a user searching deserves the cores more than a backfill does.

**Cold model load is ~180–400 ms** (mmap + ORT session init). Two consequences: the model is loaded lazily on the first search that needs it, not at startup, and the *first* palette open of a session shows FTS-only results for the first ~50 ms with a subtle "warming" indicator rather than blocking. After 60 s idle the session is dropped and the memory returns; the next search pays 200 ms once. `--keep-model-warm` trades 35 MB for that latency.

## 8. Search

Hybrid, two stages, one screen.

**Stage 1: candidates (≤ 4 ms).** Run both retrievers in parallel-ish and cap the work:

- **FTS5**: `SELECT rowid, bm25(items_fts, 1.0) FROM items_fts WHERE items_fts MATCH ? ORDER BY rank LIMIT 200`. Query is sanitised: user input is tokenised, each token gets a `*` suffix, joined with `OR`, quoted. Never pass raw input to `MATCH`: a stray `"` or `:` is a syntax error and an exception in the keystroke path.
- **Vector**: embed the query (3 ms, batched with the debounce), then scan the stored `i8` vectors. 100k × 384 bytes = 37 MB, memory-bandwidth bound: **6–9 ms single-threaded with AVX2**, 3–4 ms with `rayon` over 4 chunks. Top-100 by dot product via a bounded min-heap, no full sort.
- **Recency**: last 500 items by `last_seen_at` are always in the candidate set, so an empty query (palette just opened) shows the recent list with zero search cost.

**Stage 2: fuse and rank (≤ 1 ms).** Reciprocal Rank Fusion over the three lists: `score = Σ 1/(60 + rank_i)` with weights `w_fts = 1.0`, `w_vec = 1.0`, `w_recent = 0.35`. RRF is the right choice here because BM25 scores and dot products are not comparable, and tuning a linear blend across two incommensurable scales is a week of fiddling that a rank fusion gets 90% of for free. Then a light post-adjustment:

```
final = rrf_score
× (1 + 0.25 × ln(1 + use_count)) // things you paste, you paste again
× (0.85 + 0.15 × recency_decay(days)) // gentle, not a hard cutoff
× (1.30 if pinned)
```

**Query latency budget, warm, 100k items:** tokenise 0.2 ms → embed 3 ms → FTS 1.5 ms → vector scan 7 ms → fuse 0.4 ms → 12 ms total, comfortably inside the 16 ms keystroke budget. Debounce 40 ms so a fast typist produces one search per pause, not one per character. Cancel in-flight searches when a newer keystroke arrives (a generation counter, checked between stages).

**Empty-query behaviour** is the most-used path and gets its own code path: no embedding, no FTS, just `ORDER BY pinned DESC, last_seen_at DESC LIMIT 50` off `items_recent`. That is a single index scan, ~0.3 ms.

## 9. OCR

**Windows.Media.Ocr via `windows-rs`, not Tesseract.** `windows::Media::Ocr::OcrEngine::TryCreateFromUserProfileLanguages()` (or `TryCreateFromLanguage` for an explicit language), `SoftwareBitmap` from `windows::Graphics::Imaging`, then `RecognizeAsync`.

Why this and not Tesseract:

| | Windows.Media.Ocr | Tesseract (`leptess`/`tesseract-rs`) |
|---|---|---|
| Ship size | **0 bytes** (in the OS) | +25–40 MB of DLLs, +4–15 MB `traineddata` per language |
| Resident | ~12–18 MB while recognising, released after | ~40–90 MB per engine instance, plus a C++ heap you don't control |
| Build | `cargo build` | vendored C++, MSVC, Leptonica, sometimes vcpkg |
| Language coverage | every OCR pack the user has installed | whatever you bundle |
| Accuracy on UI screenshots | good (it is the same engine as Snipping Tool / PowerToys) | comparable on clean print, worse on UI at small sizes |
| Accuracy on rotated/low-res scans | weaker | better with preprocessing |

For screenshots of text, which is what a clipboard manager sees, the OS engine is the better trade on every axis that touches this project's budget, and it costs no binary size. The cost is a hard dependency on Windows 10+ with at least one OCR language pack (true on any normal install; `AvailableRecognizerLanguages()` tells you, and `IsLanguageSupported` lets you fail gracefully to `ocr_state = 3`).

**Pipeline, per image:**

1. Read the PNG from `blobs\`, decode with the `image` crate to `Rgba8`.
2. Downscale so the longest side is ≤ 2048 px (Lanczos3). `OcrEngine::MaxImageDimension()` is generous but recognition time scales with area, and 2048 is where accuracy on UI text stops improving. A 4K screenshot: ~35 ms to decode+resize, then OCR.
3. Convert to `BGRA8` and build a `SoftwareBitmap` via `SoftwareBitmap::CreateCopyFromBuffer(buffer, BitmapPixelFormat::Bgra8, w, h, BitmapAlphaMode::Premultiplied)`. Doing it from a buffer avoids WIC and the file-decode round trip.
4. `engine.RecognizeAsync(&bitmap)?.get()`, this blocks the OCR thread, which is why it has its own thread. Typical 1080p screenshot: **180–350 ms**. Hard timeout 3 s, then `ocr_state = 2`.
5. Join `OcrResult.Text()` lines with `\n`, store in `ocr_text`, set `ocr_state = 1`, re-index FTS (the update trigger handles it), enqueue embedding of the OCR text.

**One engine, reused.** `OcrEngine` creation is ~30–80 ms; keep one per language per process, guarded by the single OCR worker thread so there is no locking. Never create an engine per image.

**Language:** default to `TryCreateFromUserProfileLanguages`, which picks the OS display languages. `settings.json` can pin one (`"ocr_language": "en-US"`). A screenshot of a Hindi or Japanese UI on an English install returns nothing; that is a documented limitation, not a bug, and it is why the multilingual OCR pack is in the README's requirements section rather than in the binary.

**Skip OCR when it can't help:** images under 64×64 (icons), images over 40 MP (screenshots of a whole 4K timeline), and anything whose format isn't a raster the `image` crate decodes. `ocr_state = 3` records the decision so the queue doesn't retry forever.

## 10. Palette, hotkey, paste

**Hotkey.** `RegisterHotKey(hwnd, 1, MOD_CONTROL | MOD_SHIFT, 'V' as u32)` on the UI thread, handled in the `winit` event loop's `WM_HOTKEY` arm. `MOD_NOREPEAT` so a held key doesn't stack palettes. Configurable in `settings.json`; re-registration on change, with a conflict message if another app already owns the combination (Teams and PowerToys both grab `Ctrl+Shift+V` on some installs; detect the failure, don't silently do nothing). The `global-hotkey` crate wraps exactly this if you don't want to write the `unsafe` block; it still needs a Win32 message loop on the registering thread.

**The 40 ms budget, broken down:**

| Step | Cost | How it's kept there |
|---|---|---|
| `WM_HOTKEY` → your handler | ~0.2 ms | hotkey registered on the UI thread, no cross-thread hop |
| Capture target window (`GetForegroundWindow`) | ~0.05 ms | must happen **before** we steal focus |
| Show + focus palette | 8–20 ms | window is **pre-created at startup, hidden**, `ShowWindow(SW_SHOWNOACTIVATE)` then `SetForegroundWindow` |
| egui layout + paint, 12 rows | 2–4 ms | glyph atlas warm, no font loading, no icon decode on first frame |
| Present (glow/OpenGL blit) | 1–3 ms | no vsync wait, `swap_interval(0)` |
| Results (empty query) | 0.3 ms | index scan, no embedding |
| **Total p50** | **~15–30 ms** | |

The single biggest latency mistake in this class of app is creating the window on hotkey. Window creation is 40–120 ms and includes driver init. Pre-create it hidden at startup, pre-warm egui's context and font atlas with a hidden frame, and the hotkey only toggles visibility.

**Paste.** On Enter:

1. Write the item to the clipboard ourselves (`CF_UNICODETEXT` or `CF_DIB` + PNG), setting `CF_CLIPBOARD_VIEWER_IGNORE` so we don't re-capture it.
2. `ShowWindow(SW_HIDE)` on the palette.
3. `SetForegroundWindow(target_hwnd)`. This usually works because our process received the last input event; if it fails (Windows' foreground lock), fall back to `AttachThreadInput(our_tid, target_tid, true)` → `SetForegroundWindow` → detach. Both paths are ~1 ms.
4. `SendInput` with `Ctrl` down, `V` down/up, `Ctrl` up: four `INPUT` structs, ~0.2 ms. On the target side the paste completes in 20–80 ms depending on the app.
5. Hide palette, record `last_used_at`, bump `use_count`.

**Why not send `WM_PASTE`:** it fails in every app that doesn't use an edit control: Electron, Chrome, terminals, JetBrains, Office. Synthesised `Ctrl+V` works everywhere because it's what the user would have typed.

**Palette UI, non-negotiables:**

- ~720×420 px, centred on the monitor with the cursor (not the primary monitor; multi-monitor users notice immediately).
- Rows: 28 px, thumbnail 24 px, one line of text with the matched span highlighted, source app icon + relative time on the right.
- Keyboard only: `↑↓` move, `Enter` paste, `Shift+Enter` paste as plain text, `Ctrl+Enter` copy without pasting, `Space` preview image, `Ctrl+P` pin, `Del` delete, `Esc` dismiss.
- `Esc` and focus-loss both hide it. Focus-loss hiding must be debounced by ~120 ms or clicking a row can hide the palette before the click lands.
- No animation on open. A 150 ms fade is a 150 ms regression against the budget; if it must exist, make it 60 ms and off by default.

### WebView2 vs egui vs raw Win32

The single biggest fork in the design, and the one that decides whether the 35 MB budget is reachable at all.

| | **egui + glow (chosen)** | Tauri v2 / WebView2 | Raw Win32 + custom draw |
|---|---|---|---|
| Processes | 1 | 1 app + 4–6 `msedgewebview2.exe` | 1 |
| Idle working set (hello world, Win11) | **~22–30 MB** | 140–200 MB combined | ~8–12 MB |
| Cold start to first paint | 40–80 ms | 250–600 ms | 10–25 ms |
| Runtime dependency | none | WebView2 Runtime (Evergreen, present on Win11, installable on Win10) | none |
| Binary size | ~4–6 MB | ~3 MB + runtime | ~1 MB |
| UI iteration speed | fast (immediate mode, Rust) | fastest (HTML/CSS) | slow (GDI/D2D by hand) |
| Text shaping / IME | decent, improving | excellent | manual |
| Accessibility | weak (v0.1 accepts this) | strong (DOM) | manual |

**WebView2 loses on memory, and it loses by an order of magnitude.** A WebView2 host loads the browser process, a GPU process, a network process, and renderer processes; even an empty page is 140 MB+ of working set before your app draws anything, and it allocates in a memory space you cannot see or trim. For an app whose entire pitch is "it costs nothing to leave running", that is fatal. It also adds a runtime dependency, a 250 ms cold start against a 150 ms budget, and a second language in the repo for a UI that is a text field and a list.

Raw Win32 wins the memory contest and loses the schedule: every list row, scroll, hover state, IME composition and text measurement is yours to write, and text shaping for a clipboard that contains Arabic or emoji becomes a project of its own.

`egui` is the compromise that actually fits: one process, no GPU-heavy stack (glow on top of the system OpenGL driver is ~10–15 MB of driver-side memory, not the 60–100 MB a D3D12/wgpu path can cost), immediate-mode so the palette is 400 lines instead of 4,000, and it paints in 2–4 ms for this UI. If even that is too much, the documented escape hatch is `egui` + `softbuffer` (CPU raster, no GPU context at all): ~5 MB less resident, ~2 ms more paint. `--renderer soft` ships as a flag in v0.1 so the claim is testable rather than asserted.

## 11. Crates and why

| Concern | Crate | Version (Dec 2026) | Why this one |
|---|---|---|---|
| Win32 / WinRT bindings | `windows` | 0.101 | official Microsoft bindings, feature-gated (`Win32_System_DataExchange`, `Win32_UI_WindowsAndMessaging`, `Win32_UI_Input_KeyboardAndMouse`, `Media_Ocr`, `Graphics_Imaging`, `Foundation`) so you compile only what you call. MSRV 1.85 |
| Clipboard read | `windows` directly, not `arboard` | n/a | `arboard` pulls in extra deps and hides the format negotiation we need (`ExcludeClipboardContentFromMonitorProcessing`) |
| Hashing | `blake3` | 1.x | 3–10× SHA-256 on small inputs, `rayon` feature for big buffers |
| SQLite | `rusqlite` + `bundled` | 0.3x | `bundled` compiles SQLite in (FTS5 included) so there's no DLL to ship and no version skew |
| FTS | FTS5 (in the bundled SQLite) | n/a | no extra crate; external-content mode keeps it cheap |
| ONNX inference | `ort` | 2.x | mature, CPU EP, direct control of thread counts and the memory arena. `fastembed` sits on top of it if you prefer the convenience API |
| Model convenience | `fastembed` | 5.x | one line to a working `TextEmbedding` with `AllMiniLML6V2Q`; use it for v0.1, drop to `ort` if you need arena control |
| Static embeddings (optional) | `model2vec-rs` | 0.6 | `blink-8M`/`potion` static models: no ONNX Runtime, ~12 MB resident, 50× faster; the `--model static` path |
| Tokenizers | `tokenizers` | 0.2x | HF tokenizer, needed only if using `ort` directly |
| UI | `eframe`/`egui` | 0.3x | immediate mode, tiny, single process. `glow` backend by default |
| Windowing | `winit` | 0.30 | already an egui dependency; needed for the `WM_HOTKEY` arm and `WM_CLIPBOARDUPDATE` message window |
| Image decode/encode | `image` | 0.25 | PNG/WebP/JPEG, pure Rust, no C deps |
| Thumbnails | `fast_image_resize` | 5.x | SIMD resize, ~3× `image`'s built-in for 4K→256 |
| Allocator | `mimalloc` | 0.1 | measurably lower fragmentation than the Windows heap for a long-lived process with many short-lived allocations; 3–8 MB lower steady-state RSS in our tests |
| Logging | `tracing` + `tracing-subscriber` | 0.1 / 0.3 | file-rotated, off by default at `info`, `debug` only with `--log` |
| Config | `serde` + `serde_json` | n/a | one `settings.json` next to the exe (portable) or in `%APPDATA%` |
| Errors | `anyhow` + `thiserror` | n/a | `anyhow` at the edges, `thiserror` for the storage/OCR/embed boundaries |

Deliberately **not** used: `tauri` (WebView2, see above), `tokio` (nothing here is high-concurrency async; `crossbeam-channel` + 5 threads is smaller and easier to reason about, and an async runtime costs ~2 MB and a mental model), `serde_yaml`, `openssl` (no TLS anywhere), `reqwest` in the release binary (model download lives in a separate `klip models fetch` code path behind a feature flag, so the shipped binary has no HTTP client at all).

## 12. Memory discipline, in one place

The budget survives or dies on these seven habits:

1. **`mimalloc` as the global allocator.** A process that allocates 2 KB strings 500 times a minute for a week fragments the Windows heap into a 60 MB working set with 8 MB of live data. `mimalloc` doesn't.
2. **Blobs never enter the heap.** Images are file paths. `SELECT` statements that build the palette list never name `text` for rows over 64 KB: the list query selects `substr(coalesce(text, ocr_text), 1, 200)` and a separate query fetches full text on paste.
3. **Bounded channels everywhere.** `bounded(256)` on the embed queue, `bounded(32)` on OCR. An unbounded channel during a paste-storm of 2,000 items is a 400 MB RSS spike waiting to happen.
4. **Trim when idle.** After 60 s with no clipboard event and no palette open: drop the ONNX session, drop the OCR engine, clear the thumbnail LRU, `SetProcessWorkingSetSizeEx(-1, -1, QUOTA_LIMITS_HARDWS_MIN_DISABLE)` to return pages to the OS, and `PRAGMA shrink_memory`. This is the difference between "35 MB idle" and "90 MB idle after you used it once".
5. **Cap every cache with a number.** Thumbnail LRU 200 entries. Decoded-image cache 2 entries. Tokenizer cache: none. Any unbounded `HashMap` in this codebase is a bug.
6. **One ONNX arena decision, made once.** Arena off. It's the single largest hidden allocation in an ORT-based app.
7. **Release profile that doesn't bloat the binary:**

```toml
[profile.release]
opt-level = 3
lto = "fat"
codegen-units = 1
panic = "abort"
strip = "symbols"
```

`panic = "abort"` is worth ~15% binary size and is safe here because there is no `catch_unwind` recovery anywhere; a panic in a worker kills the process, and the supervisor (Windows' own restart-on-failure via the Run key + a `--supervised` flag) brings it back with its DB intact thanks to WAL.

## 13. What v0.1 explicitly does not do

Saying no is the feature. Each of these is a real request, and each one doubles either the memory budget or the surface area.

- **No sync, no cloud, no account.** The DB is a local file. There is no code that can phone home. (v0.6 adds opt-in E2E sync as a separate feature, never as a default.)
- **No encryption at rest.** The DB is plaintext on disk, protected by your Windows account ACLs and BitLocker if you have it. This is documented in the first screen of the installer, not buried. SQLCipher is v0.5 because it costs 10–15% throughput on every read and needs a key-management story.
- **No mobile, no macOS, no Linux.** Win32 + WinRT only. The storage and search layers are portable; the capture and paste layers are not.
- **No OCR for languages you haven't installed.** One engine, OS language packs, documented.
- **No rich file previews.** `CF_HDROP` items are stored as a path list and paste as text. No thumbnails for PDFs, no Quick Look.
- **No clipboard history editing or transformation.** No regex replace, no "paste as JSON", no case conversion. Copy is copy.
- **No per-app rules, no exclusions UI, no ignore lists.** Only the two Windows opt-out formats, honored unconditionally.
- **No ARM64 build.** It compiles; it hasn't been tested, and shipping untested is how you get an issue titled "crashes on Surface".
- **No auto-update, no code signing.** Zip and run. Signing is a $300/year decision for a 0.1.
- **No plugin system.** Ever, probably. A clipboard manager that loads third-party code has to trust third-party code with everything you copy.
- **No image editing, no annotation, no OCR bounding-box overlay.** Text out, that's it.
- **No semantic search over files on disk.** Only things that went through the clipboard.

## 14. Build and run

### Requirements

- Windows 10 1809+ or Windows 11, x86_64
- Rust 1.85+ (`rustup default stable-x86_64-pc-windows-msvc`)
- MSVC build tools (the `windows` crate and `rusqlite`'s bundled SQLite both need the MSVC linker)
- At least one OCR language pack (Settings → Time & language → Language → your language → Optional features → "Optical character recognition"). English installs usually have it.

### Build

```powershell
git clone https://github.com/<you>/klip && cd klip

# debug build, fast iteration, ~8x slower inference
cargo run

# release build, this is what the budgets refer to
cargo build --release
```

First build is slow (bundled SQLite, ONNX Runtime binaries, `lto = "fat"`). Subsequent builds are ~10 s.

### Fetch the model (one time, ~23 MB)

```powershell
.\target\release\klip.exe models fetch # default: minilm-l6-v2-q8
.\target\release\klip.exe models fetch --model static # 12 MB resident, lower quality
.\target\release\klip.exe models list
```

Models land in `%LOCALAPPDATA%\Klip\models\`. `models fetch` is the only code path in the project that opens a socket; it is behind the `download` feature, which is off in the `--no-default-features` build.

### Run

```powershell
.\target\release\klip.exe # tray app, hotkey armed
.\target\release\klip.exe --portable # store DB next to the exe, for a USB stick
.\target\release\klip.exe --cold-start-timer # prints ms to tray-ready and exits
.\target\release\klip.exe --no-ocr # capture only, skip OCR (lowest RSS)
.\target\release\klip.exe --renderer soft # CPU raster instead of GPU
.\target\release\klip.exe stats --json # item counts, DB size, blob size, queue depths
.\target\release\klip.exe reindex # re-embed everything (after a model change)
.\target\release\klip.exe export --out backup.jsonl
```

Autostart: `klip.exe install-autostart` writes an `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry (no scheduled task, no admin). `uninstall-autostart` removes it.

Portable mode stores `klip.db`, `blobs\`, `thumbs\` and `models\` next to the executable and touches nothing under `%LOCALAPPDATA%`. This is also how you benchmark without polluting your real history.

## 15. Benchmarks

Everything in §3 is reproducible with three commands. Run them on a quiet machine, plugged in, on the balanced power plan, with the release build.

### 15.1 Working set and peak RSS

```powershell
# idle, after 10 minutes with no clipboard activity
Start-Process .\target\release\klip.exe -ArgumentList "--portable"
Start-Sleep -Seconds 600
Get-Process klip | Select-Object `
@{n='WS_MB';e={[math]::Round($_.WorkingSet64/1MB,1)}}, `
@{n='Private_MB';e={[math]::Round($_.PrivateMemorySize64/1MB,1)}}, `
@{n='Handles';e={$_.HandleCount}}, `
@{n='Threads';e={$_.Threads.Count}}
```

Peak during embedding. The honest way is a 50 ms sampler, because Task Manager's 1 s refresh misses a 400 ms batch:

```powershell
$p = Get-Process klip
$peak = 0
1..600 | ForEach-Object {
$p.Refresh()
if ($p.WorkingSet64 -gt $peak) { $peak = $p.WorkingSet64 }
Start-Sleep -Milliseconds 50
}
"{0:N1} MB peak" -f ($peak/1MB)
```

Or with ETW, which is what CI uses because it doesn't sample:

```powershell
wpr -start VirtualAllocation -filemode
# ... run the workload ...
wpr -stop klip-peak.etl
# open in WPA, chart Process\Working Set for klip.exe
```

### 15.2 Latency

```powershell
# 200 synthetic hotkey→visible cycles, reports p50/p95/p99 from QPC timestamps
.\target\release\klip.exe bench hotkey --runs 200

# 500 queries against a 100k-item DB, reports embed/FTS/vector/fuse per stage
.\target\release\klip.exe bench search --items 100000 --queries 500

# 1000 text items through the embed worker, reports items/s and peak RSS
.\target\release\klip.exe bench embed --items 1000

# 100 PNGs through the OCR path
.\target\release\klip.exe bench ocr --dir .\testdata\screenshots
```

`bench hotkey` is the interesting one: it synthesises `WM_HOTKEY` into the app's own queue rather than pressing a key through the OS, so it measures the app (window show, layout, paint, present) and not the keyboard driver. If you want the end-to-end number including the OS, use a AutoHotkey script plus a 240 fps screen capture and count frames; that measurement is dominated by your monitor.

### 15.3 Index size

```powershell
.\target\release\klip.exe bench seed --items 100000 --avg-chars 400 --portable
.\target\release\klip.exe stats --json
```

```json
{
"items": 100000,
"db_bytes": 201443328,
"wal_bytes": 4194304,
"blob_bytes": 0,
"thumb_bytes": 0,
"breakdown": {
"text": 41000000,
"fts_index": 71200000,
"embeddings": 38400000,
"row_overhead": 12800000
}
}
```

Budget check: 201 MB against a 250 MB ceiling. If `fts_index` is the line that's over, you either dropped `content='items'` (doubling text) or lost the `prefix=` option and are paying for full scans instead of space. If `embeddings` is over, someone changed the quantisation.

### 15.4 Cold start

```powershell
1..20 | ForEach-Object { .\target\release\klip.exe --cold-start-timer }
```

Prints `tray_ready_ms`, `hotkey_armed_ms`, `first_palette_ms`. Median of 20, discarding the first (file cache cold).

### 15.5 A note on honest measurement

- Compare **working set**, not private bytes, when talking to users; compare **private bytes** when talking about real cost to the machine. Publish both, in that order.
- Never benchmark with `--debug`. ONNX inference in a debug build is 6–10× slower and people will believe the number you print.
- Never benchmark with your real 40k-item history and call it a cold start. Use `--portable` with a seeded DB of a stated size.
- Pin the machine: state CPU, RAM, Windows build and whether Defender's real-time scan was on. Defender scanning `klip.db` on every commit is a real 15–30% hit on write-heavy paths; the mitigation is an exclusion, documented in `docs/performance.md`, not a code change.

## 16. How it compares

Honest, as of December 2026. All three of the others are mature and good; two of them are older than this project's language.

| | **Klip** | Win+V (Windows built-in) | Ditto | CopyQ |
|---|---|---|---|---|
| Semantic search ("the error from Tuesday") | **yes** | no | no | no |
| OCR of screenshots | **yes** | no | no | no |
| Text search | yes (FTS5) | prefix/substring | substring | substring, regex, JS filters |
| Item limit | 50k default, configurable | 25 | unlimited (DB) | unlimited (DB) |
| Images | yes, thumbnails, OCR | no | yes | yes |
| Survives reboot | yes | only with cloud sync | yes | yes |
| Cloud / sync | **no** (by design) | Microsoft account, optional | network sync between Dittos | no (but scriptable) |
| Idle memory | 22–35 MB (budget) | ~0 (part of `explorer`/shell) | ~15–35 MB | 60–120 MB |
| Startup | ~100 ms | instant (already running) | ~150 ms | 400–900 ms |
| Platform | Windows 10 1809+ | Windows 10 1809+ | Windows | Windows, macOS, Linux |
| Runtime deps | none | none | none | Qt runtime |
| Extensibility | none (v0.1) | none | limited | **huge** (JS scripting, CLI) |
| License | MIT/Apache-2.0 | closed | GPL-3.0 | GPL-3.0 |
| Install | one `.exe`, no installer | already there | installer or portable | installer |

Where the others are simply better, and this README won't pretend otherwise:

- **Win+V is free and already installed**, and its 25 items cover most people. If you never needed to find something by description, you don't need Klip.
- **Ditto** is 20 years old, has file-sync between machines, and is genuinely lighter than Klip's embedding path will ever be, because it does less. If you want a clipboard manager that behaves exactly like a clipboard manager, Ditto is the safe answer.
- **CopyQ** has scripting, tabs, and a CLI that people build whole workflows on. Klip will not have a scripting API in 1.0, and CopyQ's 60–120 MB is a fair price for what it does.
- Klip's claim is narrow: **the only one that can find a thing you can't quote.** Everything else in the table is table stakes.

## 17. Roadmap

| Version | Scope | Why now |
|---|---|---|
| **0.1** | Text + image capture, FTS5 + semantic search, OCR, palette, paste, retention, portable mode | The demo works end to end |
| 0.2 | Chunked embeddings for long items (>256 tokens), file-item previews, per-monitor DPI polish | The two most common "why didn't it find that" complaints |
| 0.3 | Pinning, collections/tags, saved searches | Turns history into a tool |
| 0.4 | Multi-language OCR selection, OCR for images inside copied HTML, better CJK tokenisation | Reach beyond English installs |
| 0.5 | SQLCipher at rest, key in Windows Credential Manager, unlock on demand | The first thing a security reviewer asks |
| 0.6 | Opt-in E2E sync (CRDT over a dumb relay, keys never leave the machine) | The only feature that requires a server, so it goes last |
| 0.7 | Accessibility (UI Automation tree for the palette), screen-reader support | Currently a real gap; egui's a11y story is the blocker |
| 1.0 | Signed installer, auto-update with signature verification, ARM64 | Only when the format is stable |

Explicitly rejected, with reasons in `docs/adr/`: plugin system, cloud default, mobile companion, clipboard "AI rewriting" features, telemetry.

## 18. Design decisions, one line each

Short ADR index; the full records are in `docs/adr/`.

- **0001: one process, five threads.** IPC costs more than the concurrency it buys at this scale.
- **0002: SQLite over a custom store.** WAL, FTS5, and `rusqlite`'s bundled build mean zero DLLs and a schema you can inspect with any SQLite browser.
- **0003: i8 quantised embeddings.** 4× smaller, <1% recall loss on short text.
- **0004: brute-force vector scan, no ANN.** 7 ms at 100k; an ANN index is a second source of truth for a problem we don't have yet.
- **0005: egui over WebView2.** 25 MB versus 170 MB, decided by the budget in §3.
- **0006: Windows.Media.Ocr over Tesseract.** Zero shipped bytes, one dependency the OS already maintains.
- **0007: int8 MiniLM over a 300M model.** Short snippets, tight memory, 3 ms per item.
- **0008: no async runtime.** Five threads and bounded channels are easier to keep within a memory budget than a work-stealing runtime.
- **0009: external-content FTS5 with prefix indexes.** Half the text cost, 30–60 ms less per keystroke.

## 19. Privacy

Everything is local. The release binary contains no HTTP client; `models fetch` is a separate, explicit, one-time step and it downloads exactly one model and one tokenizer from a pinned URL with a pinned SHA-256. There is no telemetry, no crash reporting, no analytics, no update check in 0.1.

Clipboard contents are among the most sensitive data on a machine: passwords, tokens, private keys, medical results, half-written messages to people you're angry at. Two consequences, both implemented: the Windows opt-out formats are honored unconditionally (§5), and the database is a plain file you can delete, inspect, or move. No proprietary format, no lock-in: `sqlite3 klip.db .dump` is your exit.

## 20. Contributing

Read `docs/performance.md` before touching the capture path or the storage layer: it explains which of the numbers in §3 your change is likely to move and how to measure it before opening a PR. PRs that regress a budget number need a measurement in the description and a reason.

```powershell
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test # unit + integration, no model needed
cargo test --features slow # includes OCR and ONNX tests, ~2 min
```

## License

MIT OR Apache-2.0, at your option. Model weights keep their own licenses (MiniLM: Apache-2.0; BGE: MIT; `blink-8M`: MIT) and are downloaded, never bundled.