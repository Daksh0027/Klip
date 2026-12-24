# Klip v0.1 release audit

[Implementation plan](../implementation-plan.md)

This audit checks build `0a77849` on Windows 11 Home build 26200, x64, with an Intel Core i5-12450H and the Windows system ONNX Runtime 1.17. It uses disposable SQLite databases, generated text and a synthetic screenshot fixture. The running Klip profile and Windows clipboard were left alone.

## Follow-up after search fixes

The release rerun used the same synthetic histories and device. Keyword search now ignores common English filler in mixed queries and requires the remaining prefixes to match together. It ranks a bounded set of recent prefix candidates and separately retrieves exact phrases so older literal matches can still surface. Semantic search caches packed vectors briefly, discards the cache after database changes, and uses AVX2 scoring when available. Backfill runs small batches with padding masked and saves each batch atomically.

| Check | Baseline | After fixes |
|---|---:|---:|
| Hybrid answers in the top five | 11/11 | 10/11 |
| Hybrid false answers on queries with no match | 2/2 | 0/2 |
| Broad prefix at 100,000 items, database p95 | 116.43 ms | 8.76 ms |
| Selective prefix at 100,000 items, database p95 | 8.73 ms | 5.18 ms |
| Vector scan at 100,000 items, warm p95 | 68.61 ms without a cache | 4.49 ms |
| 500-item worker backfill including model load | 40.2 items/s | 516.9 items/s |
| 10,000-item worker backfill including model load | Unmeasured | 437.6 items/s |

The full synthetic backfill completed in 22.85 seconds and exceeded the 300 items/s target. The stricter word search no longer retrieves the garden entry solely through the shared word “the”. Its semantic score remains below the threshold. Both exact error codes still ranked first. This is a targeted regression check on a small fixture, with no claim about production false-match rates.

The post-fix cold vector cache took 67.49 ms to load and scan at 100,000 rows. The first keyword update and final semantic refresh are separate, and the original UI and memory targets still need end-to-end measurement. The vector cache is held only during recent search activity and adds memory while warm. The baseline results and packaging checks follow.

## Feature and compatibility checks

| Item | Status | Evidence |
|---|---|---|
| Clean CI checkout | Passed | The Windows x64 workflow built and tested the pushed commit on GitHub Actions. This checks compilation and the default tests. [Workflow run](https://github.com/Daksh0027/Klip/actions/runs/51612864746) |
| Keyword search without model files | Passed locally | The native palette smoke test searched and selected fixture text without loading MiniLM. |
| Screenshot OCR after restart | Passed locally | Native Windows OCR indexed an English fixture, and reopening the database returned the recognized text and original pixels. |
| Semantic text and OCR search | Passed locally | The bundled MiniLM model found “physician appointment” with `doctor visit` and “connection reset” in OCR text with `socket error`. Neither query returned a keyword match. The index survived reopening and clearing removed its entries. |
| Startup and portable mode | Partly verified | A temporary HKCU registry key passed the startup entry write/remove test. Profile locking passed. Actual sign-in and portable isolation on a clean machine remain untested. |
| Export, reindex, show stats as JSON, disable OCR, keep model warm | Missing | The app exposes no commands or settings for these features. |
| Model listing and local import | Partly implemented | The build verifies its pinned MiniLM files at load time. The developer script can fetch and verify them. Model listing and an import workflow are missing. |
| Windows 10 and clean Windows 11 | Unverified | This host has developer tools and a compatible ONNX Runtime installed. No separate clean Windows environment was available. |
| Release packaging | Open | The current executable is unsigned and its import list has no separate Visual C++ runtime import. Semantic search loads the system ONNX DLL at runtime. The repo has no MSIX package or complete distribution notices. Microsoft documents package identity as the desktop OCR support requirement. [Windows OCR documentation](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr?view=winrt-26100) |
| Release demo | Missing | The screenshot and build instructions exist. The planned 15-second demo and release results are still separate deliverables. |

## Recovery checks

- **Full database** — SQLite's page limit induced `SQLITE_FULL` in the temporary test database. Previous history remained searchable and the failed insert left no search match. Raising the limit allowed that same insert to succeed.
- **Terminated writer** — The test killed its own child process with an uncommitted WAL write. A fresh connection found the completed transaction, discarded the interrupted write, and passed the FTS integrity check. The committed text remained eligible for embedding.
- **Stale OCR and semantic data** — Replacing OCR invalidated the old vector and keyword hits. A late attempt to save the earlier revision did not recreate the vector. Deleting the screenshot cascaded to its image and vector records.
- **Concurrent DB capture and search** — A separate reader queried during 2,000 synthetic commits. Results remained valid and the first and final entries were searchable after completion. The test exercised the database writer and reader with no interaction with the system clipboard.

Forced shutdown of the complete tray app, physical disk exhaustion, sustained system clipboard capture, capture while the actual UI is in use, and missing-language behavior on a fresh machine remain unverified.

## Search quality

The release harness searched 14 fixtures with 11 answerable queries and two queries without an answer. The fixture included paraphrases, near-identical error codes, an OCR-like typo and unrelated entries. Two paraphrases were also used in the earlier integration test, so this is a smoke evaluation rather than a fully held-out dataset.

| Retriever | Top-1 | Recall@5 | Mean reciprocal rank | False matches |
|---|---:|---:|---:|---:|
| Keyword | 5/11 | 7/11 | 0.545 | 2/2 |
| Semantic | 9/11 | 10/11 | 0.864 | 0/2 |
| Combined | 10/11 | 11/11 | 0.955 | 2/2 |

The combined results ranked both exact error codes first. The screenshot result for `socket error` ranked second. Both unmatched queries returned keyword results even though semantic search rejected them. This sample is too small to estimate production false-match rates. Float versus int8 retrieval remains untested.

## Performance samples

All sizes are decimal MB. Timings are from a release-mode harness on the stated machine. The scale fixture used approximately 400 characters per item and deterministic synthetic vectors. Each query type ran 80 times per scale. These timings omit UI rendering, keyboard messages and model inference.

| Items | Recent p95 | Selective prefix p95 | Broad prefix p95 | Vector scan p95 | DB incl. vectors |
|---:|---:|---:|---:|---:|---:|
| 10,000 | 0.19 ms | 0.94 ms | 12.01 ms | 2.54 ms | 13.82 MB |
| 50,000 | 0.12 ms | 1.93 ms | 59.52 ms | 31.32 ms | 69.66 MB |
| 100,000 | 0.20 ms | 8.73 ms | 116.43 ms | 68.61 ms | 137.82 MB |

- **Search latency missed the budget** for broad prefixes. At 100,000 entries, the database component alone exceeded the planned 35 ms p95 for the first search update. The semantic scan alone took 68.61 ms p95. Only 80 samples per query type were run and a typed end-to-end test is still pending.
- **Backfill missed the throughput target** in the sample. The real worker embedded 500 short texts in 12.44 s, including model load. That is **40.2 items/s** against a target of 300 items/s on eight cores. The full planned 10,000-item workload has yet to run.
- **OCR met its timing target on the fixture.** A single worker recognized the same 1920×1080 English screenshot 100 times. It averaged **33.1 ms** per image with **43.29 ms p95**, including an in-memory copy. Screenshot diversity and the separate image capture pipeline still need measurement.
- **Executable and model sizes met their size budgets.** The executable was **5.47 MB** against 8 MB and the verified model plus tokenizer totaled **23.68 MB** against 40 MB. The latter excludes the system ONNX Runtime. The synthetic 100,000-item database stayed below the 250 MB target after checkpoint. The 1,000-screenshot disk budget remains unmeasured.
- **Cold model load was 218 ms** in one sample. Warm query embedding plus the 14-item semantic scan took **3.32 ms p95** over 13 queries. Release targets for launch, palette paint, key-to-results, paste-to-echo, idle memory and peak working set still need end-to-end measurements.

## Reproduce

Run from the repository root with the pinned files in `target/probes`. Use `experiments/fetch-probe.ps1` to stage the files if needed.

```powershell
cargo fmt --all -- --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --locked
cargo test --offline --locked --bin klip searches_paraphrases_after_reopening_and_clears_the_index -- --ignored
cargo test --offline --locked --bin klip screenshot_search_and_replay_after_restart -- --ignored
cargo test --offline --locked --release --bin klip semantic::audit -- --ignored --nocapture --test-threads=1
# Optional 10,000-item backfill in place of the 500-item sample
$env:KLIP_AUDIT_FULL_BACKFILL = '1'
cargo test --offline --locked --release --bin klip semantic::audit::indexing_and_ocr_throughput -- --ignored --nocapture
```
