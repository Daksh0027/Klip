# Windows x64 feasibility log

Host for these runs: Windows 11 Home Single Language build 26200, Intel Core i5-12450H with 8 cores, two monitors, MSVC 14.50, Rust 1.96.0. The development machine has Visual Studio Build Tools installed. These observations leave Windows 10 1809, packaged OCR, clean-machine behavior, mixed-DPI transitions, actual IME entry, remote sessions and the full release performance matrix unverified.

## Desktop and clipboard

The [desktop probe](../../experiments/desktop.ps1) used Windows PowerShell 5.1, a hidden WinForms window and CPU drawing. Run all commands here from the project root.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File experiments/desktop.ps1
```

```text
Displays: 2, cursor work area: {X=-2560,Y=-360,Width=2560,Height=1392}
Ctrl+Shift+V available: True
Duplicate registration: False (error 1409)
Hidden CPU paint: 16.186 ms
```

The working palette uses the native Windows edit control and GDI. The prototype exercises a CPU path without a graphics driver requirement for OpenGL. This changes the egui choice in the brief. The hidden form timing above is a preliminary check, separate from the actual Klip renderer. [Rendered palette with synthetic content](../palette.png).

The live tests require an interactive Windows session and **replace the clipboard**. Do not run them during ordinary work. Their listeners filter out data from other processes, and the tests create disposable databases. Run each test in a separate process.

```powershell
$env:KLIP_REPLACE_CLIPBOARD = 'yes'
try {
    cargo test --locked --bin klip native_clipboard -- --ignored --nocapture
    cargo test --locked --bin klip foreground_echo -- --ignored --nocapture
} finally {
    Remove-Item Env:KLIP_REPLACE_CLIPBOARD
}
```

- The tray icon registered. The real listener dropped exclusions, history permission zero, conflicting flags, an invalid permission and Klip replays. Two copies of Unicode text yielded one row and two captures. Reopening found it by prefix. A stopped listener missed the paused canary as intended. A full one-slot queue counted the dropped event. A Unicode DROPFILES fixture returned two paths. The native edit control pasted the expected text and replay flags read back as zero.
- During the first run, Windows advanced the clipboard sequence from 68 to 71 across close. Klip now samples after closing and checks both sequence and owner again before sending input. The retest passed.
- The foreground test registered F24 temporarily, used the real OS hotkey queue to acquire foreground rights, called the palette open and Enter handlers, and verified the exact Unicode echo in a second process via Ctrl+V. A debug run reported **36.1057 ms** to first results and **69.4943 ms** to editor exit after paste. This includes polling, a synthetic query and editor exit. It does not measure physical key timing. Ctrl+Shift+V registration was checked separately.
- A portable release launch in a new folder with the first-run dialog declined returned exit code 0. Both the consent and item tables were empty. No autostart changes were made.
- The initial release imported VCRUNTIME140.dll. Enabling static CRT in [Cargo configuration](../../.cargo/config.toml) removed the dependency. MSVC `dumpbin /dependents` now lists only Windows DLLs and API sets. The main Cargo graph includes no ONNX library, tokenizer, web renderer or HTTP client.

## Storage

The [schema](../../migrations/001_history.sql) uses a content view for FTS, matching old/new body expressions, a compound recent index and kind-specific uniqueness. The app uses bundled SQLite 3.55.0. The [test suite](../../tests/history.rs) exercises 64 KiB boundaries, the 1 MiB cap, FTS consistency, WAL readers, pins, pruning and restart.

```powershell
cargo test --locked --release --test latency -- --ignored --nocapture
```

[Fixture](../../tests/latency.rs) with 10,000 distinct, highly repetitive text entries. Each query runs 200 times in one process and retrieves previews. The DB had 8,089,600 bytes after checkpoint. No model, UI or event-queue time is included.

| Query | Candidates in fixture | p50 | p95 |
|---|---:|---:|---:|
| Empty | Recent 50 | 0.0529 ms | 0.0942 ms |
| `sock res` | 100 | 0.3390 ms | 0.4586 ms |
| `track` | 9,900 capped to 200 results | 7.9982 ms | 15.5458 ms |

The broad prefix was substantially slower. Keep reads on a worker and replace superseded queries. These samples cannot establish the 100k end-to-end search budget.

## OCR

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File experiments/ocr.ps1
```

The [probe](../../experiments/ocr.ps1) generates its own 960×150 PNG locally. It uses Windows Runtime APIs from unpackaged Windows PowerShell.

```text
Installed: en-GB en-US
Missing ja-JP returned null: True
Unpackaged OCR: Connection reset by peer 104 (25 ms including engine creation)
```

This machine recognized the sample without packaging. Microsoft documents [package identity as a condition of desktop OCR support](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr?view=winrt-26100). Keep OCR out of the portable build pending packaged and oldest-supported-OS tests or a separate supported engine. A missing language must leave text capture functional.

## Offline inference

The [Rust probe](../../experiments/inference/src/main.rs) is a separate crate with its own lockfile. It uses ort 2.0.0-rc.15 with the API 17 feature, tokenizers 0.22.2, two intra-op threads and one inter-op thread. It dynamically loads the absolute system ONNX Runtime path. The local system DLL version was 1.17.260914-0959.1.os-germanium.2f9444f, size 10,675,544 bytes. Its presence on another Windows installation remains to be tested.

The optional [download script](../../experiments/fetch-probe.ps1) verifies lengths and SHA-256 digests for [Xenova MiniLM revision 751bff3](https://huggingface.co/Xenova/all-MiniLM-L6-v2/tree/751bff37182d3f1213fa05d7196b954e230abad9). It fetches 22,972,370 model bytes and 711,661 tokenizer bytes under the ignored target directory. The tray executable never runs this script or uses the downloaded files.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File experiments/fetch-probe.ps1
cargo build --release --locked --manifest-path experiments/inference/Cargo.toml
.\experiments\inference\target\release\klip-inference.exe
```

The initial 3,022,848-byte standalone probe ran before the static CRT build change. Both input sequences were unpadded. It pooled over tokens and normalized 384 floats. Timings are single samples with no forced working-set trim.

```text
start: WS=5103616 private=733184
load 239.5571ms
loaded: WS=63606784 private=72609792
cold through first 251.6877ms
warm 9.2566ms, cosine 0.69197
warm: WS=66269184 private=73347072
dropped: WS=22188032 private=13541376
after 5s: WS=22188032 private=13541376
```

The model artifacts fit the proposed 40 MB download limit. Cold inference alone exceeded the 250 ms first-open target in this run. Keep lexical results independent of model loading. The combined app, a redistributable runtime, signed packaging, embedding quality, and idle memory after ten minutes still need measurement before any semantic release.
