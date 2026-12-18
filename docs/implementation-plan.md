# Klip v0.1 implementation plan

[Design review and SQL findings](design-review.md) · [Original brief](design-brief.md)

**Release goal** — On a clean Windows x64 machine, copy a screenshot containing a connection reset, restart Klip, find the screenshot by describing the error and paste the original image into the intended app. A second run must find a copied text snippet without a model installed. Run both offline with a synthetic history.

**First usable milestone** — Finish steps 0–3 for a tray app that captures permitted Unicode text, survives restart, searches by prefix and pastes safely. Use it to measure latency before adding model or image costs. This milestone alone does not complete v0.1.

## 0 · Settle release constraints first

Run three small experiments. Save the build commands, locked versions, environment, raw results and decisions under `docs/experiments/`. Use throwaway profiles and synthetic copies throughout.

| Experiment | Work | Decision at exit |
|---|---|---|
| OCR support | Recognize a known PNG on Windows 10 1809 and Windows 11, with and without identity and with a missing language pack. Record packaging steps, error codes and recognized words. | Prefer a signed, identity-bearing build for supported Windows OCR. If unsigned portable deployment wins, measure an alternative local engine. If neither fits, mark screenshot search blocked. |
| Inference footprint | Build a release program that loads a pinned MiniLM artifact and tokenizer offline, embeds two texts and unloads. Compare runtime linkage, dependencies, file sizes, warm and cold memory, first query and idle recovery on a machine without developer tools. | Choose the supported artifact layout and downloader boundary. Keep the 8 MB and 40 MB targets visible. Record any miss for an explicit product decision. |
| Desktop integration | Register the hotkey, create a hidden palette and tray menu, open at the cursor monitor, paint once and restore focus to a test editor. Test a hotkey conflict, mixed DPI and unavailable OpenGL. | Select the event loop and renderer. Require a usable conflict message and tray path. Decide whether a software renderer is necessary for the supported machines. |

These are design decisions, pending measurement. The independent storage work in step 1 can begin while the experiments run. Do not promise a portable OCR build based on a development-machine success.

## 1 · Create a durable, searchable store

**Depends on** the Windows x64 Rust/MSVC toolchain. Keep the core independent of Win32.

- Create a Cargo package with a thin executable and testable library. Commit `Cargo.lock`. Pin the Rust toolchain and verify the resolved minimum Rust version. Inspect feature trees for native binaries, network clients and unused renderers. Set up format, lint, unit and release build checks on Windows.
- Give `config` one data-root resolver for the GUI and CLI. Default to local app data. Portable mode uses the executable directory on writable local storage and fails visibly if unwritable. Never silently switch roots. Prevent competing writers for the same root.
- Give `store` one writer, short read-only transactions and numbered transactional migrations. Set incremental vacuum before tables, then verify WAL, foreign keys, timeout, cache and mapping settings on the relevant connections. Use the [corrected FTS definitions](design-review.md#what-the-sqlite-experiment-showed).
- Store stable ID, kind, canonical hash, timestamps, counts, pin, content revision, text or managed file references, OCR state and embedding metadata. Make identical copies atomic upserts. Maintain a deterministic pinned/recent order with ID as tie-breaker.
- Start with bounded inline text and a small display projection. Set and document a maximum from memory tests. Preserve full accepted text for paste and FTS. If external text is required, add a rebuildable content source before enabling spill.

**Exit tests** — Reopen after migration and interrupted migration. Insert, recopy, replace OCR, clear OCR, pin, delete, rebuild and run FTS external integrity checks. Check Unicode, identical text versus file paths, empty input, 64 KiB boundaries and a keyword at the end of a long log. Verify recent ordering without a temporary sort. Compare actual bundled SQLite behavior with the review probe.

## 2 · Capture permitted text and file lists

**Depends on** step 1. Keep Win32 calls behind a small adapter with explicit handle ownership.

- Create a message-only window on a dedicated listener thread. Subscribe to clipboard updates. Retry contention on that thread, cap attempts and re-evaluate the current clipboard after a delay. Never infer permission from an earlier event.
- Apply exclusions and the replay marker before reading content. Prefer Unicode text, then file paths, then PNG and DIB variants for step 4. Store file lists as paths only. Never open the listed files. Use an explicit kind in the hash key.
- Copy bounded bytes while the clipboard is open, release handles immediately and submit work without waiting on disk or inference. Limit total bytes and item counts. Count busy, oversized, malformed, excluded and queue-full outcomes separately. Show an actionable warning for persistent loss or disk failure.
- Add the first-run plaintext notice, visible tray state, pause/resume and quit. Start listening only after the notice. Keep diagnostics content-free, including filenames, window titles and search strings.

**Exit tests** — A test publisher exercises each opt-out separately and together, malformed permission values, delayed rendering, self-writes, contested access and rapid copies. An excluded canary produces no payload read, row, blob, thumbnail, model job or log content. Repeated copies update one row. A stalled writer leaves the UI responsive and memory bounded.

## 3 · Close the text copy-to-paste loop

**Depends on** steps 1–2 and the desktop experiment.

- Pre-create a hidden egui palette. Register configurable Ctrl+Shift+V with no repeat. Preserve the old binding on a failed change. Provide a tray fallback. Save the previous foreground target before showing the palette on the cursor's monitor.
- Use a read worker for recent 50 and FTS top 200. Send only IDs and previews to the UI. Assign each query a generation and discard stale replies. Highlight matches, label the source when available and show relative time. Keep selection stable by ID while results update.
- Implement arrows, Enter, Shift+Enter, Ctrl+Enter, Ctrl+P and Escape. Allow spaces in queries and Delete in the editor. Use Space for image preview and Delete for removal when the list has focus. Debounce focus loss and test mouse selection.
- Route clipboard writes through the owner window. Set the private marker and Windows replay restrictions. Await confirmed write success, hide, restore and recheck the target, verify the clipboard and modifiers, then request Ctrl+V. If focus fails, leave the copy available and explain manual paste. Track copy-only actions and paste requests separately from confirmed target echoes.

**Exit tests** — With no model or network, copy, restart, search a two-word prefix, pin and paste into a controlled editor. Verify exact content and no recapture. Repeat with a closed target, another app stealing focus, an elevated target, held Shift, a changed clipboard, a failed clipboard write and partial input injection. Never inject after a failed precondition. Test a second monitor, IME input, focus loss and an occupied hotkey.

## 4 · Add image storage, lifecycle and OCR

**Depends on** steps 1–3 and the OCR decision. Step 5 can proceed independently against text.

1. Validate PNG and DIB/DIBV5 input before allocating. Cover top-down and bottom-up rows, padding, alpha, masks, malformed headers and dimension limits. Bound simultaneous decoded bytes. Normalize pixels, hash, create a PNG and a 256 px WebP thumbnail, then publish via temporary files and rename before committing references.
2. Implement thumbnail display, explicit full preview and PNG plus DIB replay. Offer recognized text on Shift+Enter only when available. Keep original screenshots distinct when small details change.
3. Run OCR on its own initialized worker. Reuse the engine, select installed languages, skip small or unsuitable images per §9 and downscale to at most 2048 px. Enforce a deadline, cancel where supported and discard late responses. Surface missing language support and allow retry. Update text, FTS and embedding state atomically.
4. Enforce the brief's retention defaults in 500-row chunks. Protect pins, report when pins alone exceed a cap, and account for all managed files. Delete database references first, then unlink unreferenced files. Reconcile orphans on restart without racing active writes. Add clear-history with explicit handling of pins.

**Exit tests** — Match OCR words after restart, replace OCR without stale hits and paste pixel-equivalent content. Simulate missing language, timeout, corrupt image, full disk, crash between rename and commit, deletion during recognition, interrupted eviction and expired pins. No missing dependency should disable text search.

## 5 · Add local semantic retrieval

**Depends on** the inference experiment and step 3. Reuse the same indexing path for OCR after step 4.

- Implement model listing and verified local import. Build the proposed fetch utility separately. Test corrupt, interrupted, wrong-revision and offline installs. The tray process must never start a download. Keep lexical search available during missing, incompatible, warming and failed model states.
- Give one inference worker ownership of the tokenizer and CPU session. Check reference vectors for tokenization, attention-mask-aware pooling, normalization and 384 signed bytes per item. Record the artifact, tokenizer and preprocessing revisions together. Reject invalid dimensions and zero norms.
- Use durable pending rows, bounded wake-ups and small batches. Start with 16 items or 250 ms, prioritize queries between batches and measure contention. Resume on restart. Invalidate old versions in chunks, filter stale vectors immediately and reject late writes. Drop the session after 60 seconds idle unless explicitly kept warm.
- Build a packed, revision-aware vector cache from committed rows. Measure a bounded top-100 scan at 10k, 50k and 100k. Start with the brief's reciprocal rank fusion weights and constant 60. Apply recency only to eligible matches. Keep the lexical result visible while the latest semantic request completes.
- Create a held-out synthetic set with old and recent distractors, code identifiers, paraphrases, OCR errors and queries with no answer. Compare lexical-only, vector-only and fused results. Report top-1, recall@5, reciprocal rank and false matches. Split tuning and evaluation cases.

**Exit tests** — The screenshot demo and a text paraphrase appear in the top five without shared search words. Require improvement over lexical-only on held-out paraphrases without reducing exact-ID top-1 accuracy. Compare i8 with float retrieval and publish the delta. Verify no stale results after rapid typing, restart, model replacement, deletion or idle unload.

## 6 · Ship only against measured results

**Depends on** steps 4–5. Keep a release checklist with one row per budget in [brief §3](design-brief.md#3-the-performance-contract), including actual value, test command, build, machine and pass, fail or unmeasured status.

| Test | Reproducible workload and gate |
|---|---|
| Launch and palette | 20 launches with cold and cached samples separated. 200 opens timed through presentation. Tray ≤150 ms, first open ≤250 ms, visible p50/p95 ≤40/80 ms, first results ≤60/120 ms. |
| Search and paste | 500 queries on 100k rows plus timed typing. Measure key-to-first-update p50/p95 ≤16/35 ms. Report final semantic latency including debounce separately. Measure text paste to target echo ≤120 ms. |
| Resources | At 10k rows, sample working set and private bytes after 10 minutes idle, cold ≤35 MB and warm ≤90 MB working set. Sample at 50 ms or finer during 500-item backfill, peak ≤260 MB. Include a screenshot burst and time to reopen after idle. |
| Throughput | Index 10k short texts on the specified eight-core host, target ≥300/s. OCR 100 known 1080p PNGs, target ≤400 ms/item on the specified four-thread setup. Include errors, skipped items and concurrency. |
| Disk and distribution | Measure 100k texts averaging 400 characters with vectors complete, ≤250 MB. Measure DB growth for 1k screenshots, ≤22 MB. Report WAL, thumbnails, blobs, models and runtime separately. Target executable ≤8 MB and model download ≤40 MB. |

Use disposable portable profiles, a fixed seed and an explicit retention override for 100k rows. Use the same root for seeding and stats. Record bytes and units, CPU, RAM, OS build, model hashes, storage and security software state. Label the split latency metric as a proposed revision. A 40 ms waiting period cannot meet the original 35 ms p95 for final results. Do not declare the original target met using the first lexical update.

### Final checks

- [ ] Run formatting, Clippy with warnings denied, unit tests, model/OCR integration tests and release builds from a clean checkout. Test offline on both target OS versions without build tools. Check imports, package contents, licenses and observed network activity.
- [ ] Implement and test `stats --json`, `reindex`, explicit JSONL export, autostart install/removal where supported, portable mode, OCR disable, keep-warm and benchmark commands. Document export coverage for images and verify no writes to the default profile in portable mode.
- [ ] Test normal exit, forced termination, WAL recovery, disk pressure, pending-job replay, sustained capture while searching and deletion with workers active. Check for leftover plaintext files and any unintended replay into other apps.
- [ ] Publish supported options and limitations, privacy and deletion behavior, measured results, and the 15-second synthetic demo. Record misses and resolve them before claiming compliance. Keep alternative models, automatic near-duplicate merging and additional renderers outside the critical path unless the experiments require them.
