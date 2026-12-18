# Klip v0.1 design review

[Original brief](design-brief.md) · [Implementation plan](implementation-plan.md)

**Proceed with a text-only prototype. Resolve OCR packaging before promising a release format.** A local history with fast prefix search, followed by semantic reranking, is a useful product even while the model is missing or loading. The hardest release question is whether the same artifact can deliver supported screenshot OCR, offline inference and the proposed footprint on a clean Windows machine.

This review covers the supplied design, including its example SQL. The workspace contained no application to benchmark. The SQLite results below are measurements from an isolated experiment. All product timings, memory figures, retrieval scores and competitor comparisons in the brief remain unverified.

## Decisions that change the release

| Priority | Issue in the brief | Recommendation |
|---|---|---|
| Blocker | §§9, 13–14 promise built-in OCR in an unsigned, unpackaged executable. | If screenshot search is required, target a package with identity and plan for signing and distribution. If an unpackaged executable is essential, test a redistributable offline OCR engine and account for its size and language data. Keep image capture and paste usable without OCR. |
| Blocker | §§6, 9 can return stale OCR matches and cannot rebuild the specified FTS index. | Correct the content source and update trigger before creating migration 1. Test the actual bundled SQLite version. |
| Blocker | §§5, 10, 19 can lose privacy flags on replay or send a paste to a different window. | Make capture exclusion, replay policy and target checks mandatory for the first working build. On uncertainty, stop before sending keys. |
| High | §§3, 7, 11, 14, 19 combine one executable, no runtime, an 8 MB limit and conflicting downloader defaults. | Build a minimal release with real inference early. Verify every shipped file. Separate model acquisition from the offline application. |
| High | §§3–4, 7–8 require a 40 ms debounce inside a 16 ms response and put inference-dependent work on the UI thread. | Show lexical results immediately, run semantic work asynchronously and time both from the last keystroke. |
| High | §§5–6 allow near-identical screenshots to replace history automatically. | Deduplicate exact content within a kind. Retain visually similar captures separately. A single changed digit can be the reason for the copy. |

### Distribution and dependencies

Microsoft limits desktop support for [Windows.Media.Ocr](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr?view=winrt-26100) to apps with package identity. Success in an unpackaged development run would establish behavior on that machine only. [Packaging with an external location](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/grant-identity-to-nonpackaged-apps) also involves signing and registration. Portable **data location** and portable **deployment** are separate decisions. Test the claimed Windows 10 1809 floor explicitly.

The [ort feature list](https://docs.rs/crate/ort/latest/features) includes downloading binaries and copying dynamic libraries by default. Inspect the locked dependency graph, DLL imports and actual staging directory. Compare a [reduced ONNX Runtime build](https://onnxruntime.ai/docs/build/custom.html) with a packaged runtime. Include native dependencies in the total. A smaller executable plus a DLL still has a distribution cost. Verify the selected graph's operators, input names, pooling and quantization. A model nickname does not establish any of those properties.

Recommend an offline main binary with `models list` and local import, plus a separately built, explicit fetch tool. Pin artifact revisions, lengths and SHA-256 digests in a reviewed manifest. Verify staging files before activation, keep the previous good model on failure and never send clipboard data to the fetcher. This changes the proposed `klip models fetch` interface. An alternative is a clearly labeled download-enabled build, with the network-free claim limited to the offline build.

## What the SQLite experiment showed

I ran the §6 schema from the brief in two fresh in-memory databases using Python's SQLite 3.49.1 with FTS5. I inserted an image row, changed OCR from NULL to `socket` to `network`, queried both tokens, read the indexed body, checked consistency, rebuilt and deleted. The second run changed only the content view, update trigger and ordering index.

| Check | Supplied SQL | Revised SQL |
|---|---|---|
| Search after second OCR update | Both words return row 1 | Only `network` returns row 1 |
| Read matching body | `no such column: T.body` | `network` |
| FTS external integrity check | SQL logic error | Pass |
| FTS rebuild | Missing `T.body` | Pass |
| Empty palette query plan | Table scan and temporary sort | Covering index for the ID-only query |

The original trigger deletes `old.text`, which is NULL for screenshots. FTS5 needs the exact previously indexed content. Its external table also has to expose the column named by the virtual table. A query that selects only matching IDs can hide the second defect. See [SQLite external content tables](https://www.sqlite.org/fts5.html#external_content_tables) and [integrity checks](https://www.sqlite.org/fts5.html#the_integrity_check_command).

**Minimal correction tested** for inline text and OCR. Keep the brief's insert and delete triggers. Substitute these definitions for the FTS table and update trigger, then add the ordering index.

```sql
CREATE VIEW searchable AS
  SELECT id, coalesce(text, ocr_text, '') AS body FROM items;

CREATE VIRTUAL TABLE items_fts USING fts5(
  body, content='searchable', content_rowid='id',
  tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);

CREATE TRIGGER items_au AFTER UPDATE OF text, ocr_text ON items BEGIN
  INSERT INTO items_fts(items_fts, rowid, body)
    VALUES ('delete', old.id, coalesce(old.text, old.ocr_text, ''));
  INSERT INTO items_fts(rowid, body)
    VALUES (new.id, coalesce(new.text, new.ocr_text, ''));
END;

CREATE INDEX palette ON items(pinned DESC, last_seen_at DESC, id DESC);
```

For a populated database, recreate the affected FTS definitions in a migration and run both commands below. Run the integrity check **before** rebuilding in regression tests too, so the rebuild cannot conceal a trigger error.

```sql
INSERT INTO items_fts(items_fts) VALUES ('rebuild');
INSERT INTO items_fts(items_fts, rank) VALUES ('integrity-check', 1);
```

### Storage questions the patch leaves open

- **Long text.** A path in `text_blob` supplies no tokens to this view. For v0.1, keep the full text in SQLite up to an explicit, measured capture limit. Read only a short preview for the palette. If the 64 KiB spill rule is mandatory, design a reproducible content source for indexing, deletion and rebuild from blobs. Test a term found only beyond byte 65,536. Avoid silently truncating the pasted content.
- **Identity.** A global unique hash conflates file lists with literal text. Use `UNIQUE(kind, hash)`, canonical bytes per kind and a stable, non-reused item ID. Hash canonical pixels plus dimensions for images. Different PNG encoders can produce different bytes for the same pixels. Treat dHash as an optional grouping hint.
- **Lifecycle.** Give text and file lists a skipped OCR state. Defer image embeddings until successful nonempty OCR. Commit OCR text, FTS updates and embedding invalidation together. Match worker results to item ID, content revision and model revision so late results cannot overwrite a recopy, deletion or migration.
- **Maintenance.** Enable [incremental auto-vacuum](https://www.sqlite.org/pragma.html#pragma_auto_vacuum) before creating tables. Keep WAL transactions short, check checkpoint results and use local storage. Pin a bundled build with the [SQLite WAL-reset fix](https://www.sqlite.org/wal.html#the_wal_reset_bug). The in-memory probe did not exercise WAL. Sweep only unreferenced, finalized files inside managed directories. Include thumbnails and any external text, and exclude active staging files.

## Trust boundaries on Windows

1. **Check exclusions first.** Skip on `ExcludeClipboardContentFromMonitorProcessing`, zero history permission, unreadable opt-out data or Klip's own replay marker. Read no payload, title or URL before that decision. [Windows defines history and cloud sync separately](https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats). Set both permissions to zero on replay by default and explain the effect on Win+V. A producer may omit all flags, including for a secret.
2. **Bound the snapshot.** [Clipboard handles expire when closed](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getclipboarddata). Copy checked bytes into owned memory, release the clipboard, then decode, hash and persist. Validate lengths, row stride, signed dimensions, offsets, decoded pixel counts and integer overflow. [Delayed rendering](https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-operations) and retries invalidate a universal 2 ms bound. Measure lock duration separately from commit time.
3. **Replay deliberately.** Prepare payloads before clearing the clipboard. Use a real owner window and respect [ownership transfer](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setclipboarddata). Verify the saved target still belongs to the expected process, focus returned, modifiers are released and the clipboard still contains this replay. [Focus can be denied](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow). [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput) can be blocked by integrity levels. Check the event count, avoid blind retries and report a copy-only fallback only if copying succeeded. Focus can still change between check and injection.
4. **Minimize stored data.** Show the plaintext location before capture starts. Omit source titles and URLs by default. Provide pause, quit, delete and clear. Avoid content in diagnostics, crash output, test fixtures and benchmark reports. Explain that logical deletion does not guarantee forensic erasure or clear the OS clipboard. Explicitly warn about exports and removable media.

## Search and resource trade-offs

| Assumption | Impact and proposed test |
|---|---|
| Recent 500 always contribute | An unrelated recent item can win or appear on a nonsense query. For nonempty queries require a lexical hit or a calibrated semantic match, then apply recency and use boosts. Test old exact IDs, paraphrases, OCR noise and true no-match cases. |
| FTS prefix search is exact | Token boundaries discard punctuation. Test `C++`, `0x80070005`, JSON keys and paths. Separate literal identifier matches from token-prefix results. Quote each token, place the prefix star outside the quotes and bind the expression. |
| 100k vectors are a mapped array | 100,000 × 384 bytes is 38.4 MB before IDs. SQLite row BLOBs do not form a contiguous matrix. Start with a rebuildable packed cache, measure cold load and release it on idle. Count every extra disk or memory copy. |
| 35 MB idle follows from cache limits | A 200-entry RGBA thumbnail cache alone can reach 50 MiB. A 40 MP RGBA decode needs about 160 MB before copies. Budget by bytes across queues, decoding and textures. Record working set and private bytes before forced trimming, then measure the next open. |
| One schedule fits every path | Backfill must yield to query inference. Independent OCR and embedding workers should pull durable pending rows. Bounded notifications can be lost without losing committed work. Track pre-commit drops separately. |
| The model covers the full item | [MiniLM's model card](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2) describes 384 dimensions and truncation at 256 word pieces. Specify which end is retained. Compare logs retaining the end with prose retaining the beginning. Keep full lexical coverage. |

Finally, resolve the brief's smaller contradictions before publication. Ship pinning with v0.1 if retention depends on it. Keep Space and Delete usable while editing multiword queries. Treat software rendering as separate implementation work after checking [eframe's features](https://docs.rs/crate/eframe/latest/features). The [Run key](https://learn.microsoft.com/en-us/windows/win32/setupapi/run-and-runonce-registry-keys) starts apps at sign-in and provides no crash supervision. Replace sample benchmarks and competitive claims with evidence or remove them from release copy.
