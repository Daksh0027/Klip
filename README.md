# Klip for Windows

Klip saves copied text, file paths and screenshots locally. Press **Ctrl+Shift+V**, type the beginning of a word, and press **Enter** to paste the selected result into the app you came from.

On Windows x64, prefix and semantic search cover copied text, file paths and words recognized in screenshots.

The palette follows Windows app mode, accent color and contrast themes. It updates when Windows changes these settings.

The palette uses the Windows 11 Desktop Acrylic backdrop when transparency effects are enabled. Klip uses solid theme colors with contrast themes, when transparency is off, and on older Windows versions.

![Klip showing synthetic history](docs/palette.png)

## Start

Download [Klip for Windows x64](https://github.com/Daksh0027/Klip/releases/latest/download/Klip-Windows-x64.zip) and choose **Extract All**. Keep the `models` folder beside `Klip.exe` for semantic search. The ZIP includes the local MiniLM model and tokenizer. The executable is unsigned.

To update, quit Klip from the tray and replace the application files in the same folder. Keep your profile files if you use portable mode. If you change the executable path, turn **Run at startup** off and back on.

1. Open `klip.exe`. The first launch asks whether to save clipboard history for this profile. Choosing **No** exits without starting capture.
2. Choose **Yes** and look for the green K in the notification area, possibly under hidden icons. Klip saves new copies while it runs. Copy text in another app, then press **Ctrl+Shift+V**.
3. Type part of a word. For example, `conn res` finds `connection reset`. Keyword search matches the significant prefixes together. Exact phrases get priority, and broad prefixes show a bounded set of recent matches. The empty query shows the latest 50 entries with pins first.
4. Right-click the tray icon to pause, resume, view skipped-copy counts, clear unpinned history or quit. Pause lasts until resume or exit.

Choose **Clear…** at the top of the palette to delete the full history, including pins, after confirmation. Choose **Clear unpinned history…** from the tray to retain pins. This clears Klip's saved items and search index. The current Windows clipboard stays available.

To launch Klip each time you sign in to Windows, right-click the tray icon and select **Run at startup**. The option starts off. Select it again to turn off startup. If you move the executable, turn the option off and back on from its new location.

To open Klip with **Win+V**, choose **Use Win+V for Klip** in the tray. It takes effect while Klip runs. Turn off the option to restore the Windows shortcut. If you already remapped Win+V in PowerToys, remove that mapping first. The palette opens near the text cursor when Windows reports its position and near the pointer otherwise.

## Search a screenshot

With Klip running, press **Win+Shift+S** and snip an area containing text. Make sure the screenshot is copied to your Windows clipboard. Open Klip and type a word from the snip. Large screenshots can take a moment to index.

OCR runs locally using the Windows recognizer for your installed languages. If a row says **OCR unavailable**, check the OCR optional feature for your language under Windows **Settings → Time & language → Language & region**. Copy the screenshot again to retry after enabling it. Microsoft documents package identity as a requirement for supported desktop OCR. The unpackaged build was verified on Windows 11 build 26200. [Windows OCR documentation](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr)

To pause OCR, uncheck **Recognize text in screenshots** in the tray menu. Klip continues saving screenshots, and previously recognized text stays searchable. Klip resumes processing pending screenshots when you turn OCR back on. The setting persists across restarts.

## Search by meaning

Type a short phrase such as `doctor visit` to find a note about a physician appointment, or `socket error` to find a screenshot containing “Connection reset by peer.” Word matches appear first, followed by results from the local MiniLM model. The first search may take a moment and older history is indexed in the background. Good results depend on the wording and the model works best in English.

The build uses the pinned quantized MiniLM model and tokenizer under `models\` beside the executable or in the Klip profile. Keep both files with the app. Inference uses the system ONNX Runtime on compatible Windows machines. Word search and OCR are available when the model or runtime is unavailable. Klip processes queries and history locally.

To stage the model for a source build, run [the verified download script](experiments/fetch-probe.ps1). Copy `target/probes/model.onnx` and `target/probes/tokenizer.json` into the `models` directory beside the executable. Klip verifies these files on load.

Enable **Keep semantic model warm** in the tray to keep the model loaded between searches. It is off by default and uses more memory when enabled.

| Shortcut or action | Result |
|---|---|
| Ctrl+Shift+V | Show or dismiss history |
| ↑ / ↓ or Page Up / Page Down | Select a result |
| Enter or click | Paste the original screenshot or text |
| Shift+Enter | Paste recognized text from a screenshot |
| Ctrl+Enter or Ctrl+click | Copy the selected screenshot or text without automatic paste |
| Ctrl+P | Pin or unpin the selected item |
| Tab | Move between the search field and list |
| Space in the list | Preview the selected screenshot |
| Delete in the list | Delete the selected item, including a pinned one |
| Esc or switch windows | Dismiss history |

Opening from the tray has no reliable paste destination, so selecting a result copies it for manual paste. The same fallback applies when Windows refuses to restore the target. Check the destination and clipboard before retrying. Copied file lists paste as newline-separated paths. Klip never opens the files.

## Maintain history

- **Export history…** saves all retained items, including pins, to a new plaintext JSON Lines file you choose. Each line contains one item with its content, recognized text, source when known, timestamps and usage counts. Screenshot rows include the stored PNG in `png_base64`. Search indexes and thumbnails can be regenerated from saved history. Clearing Klip history leaves any exports on disk.
- **Rebuild search index…** repairs the word index and queues fresh semantic embeddings. It preserves copies, pinned items, screenshots and recognized text. Word search returns after the rebuild, and semantic results refill in the background when the model is available.

The CLI can report history counts, index queues and file sizes, export history, rebuild search, manage startup and verify or import local MiniLM assets. Put `--portable` before the command to use the profile beside the executable. Quit the tray app for the same profile before running `reindex` or `models import`. When running these commands interactively in PowerShell, pipe the output to `Out-Host` to wait for the GUI executable.

```powershell
.\klip.exe stats --json | Out-Host
.\klip.exe export --out .\history.jsonl | Out-Host
.\klip.exe reindex | Out-Host
.\klip.exe models list | Out-Host
.\klip.exe models import .\target\probes | Out-Host
.\klip.exe install-autostart | Out-Host
.\klip.exe uninstall-autostart | Out-Host
```

## Privacy and limits

**The database is plaintext.** Screenshots and recognized text may contain sensitive information. Klip skips the Windows exclusion flag, denied or invalid history permission, and its own replays. It sets both Windows history and cloud permission to zero on replay. Other applications with clipboard access may still read replayed data.

- The default folder is `%LOCALAPPDATA%\Klip`. Use `klip.exe --portable` to keep the profile beside the executable on a writable local drive. Each profile has its own consent, settings and lock.
- Klip records text, screenshots, recognized text, source executable name when available, timestamps, counters and pins. It stores no window titles. It has no account, model download, telemetry or application network client.
- The maximum accepted text is 1 MiB of UTF-8. Oversized, malformed, unsupported or rapidly replaced data may be skipped. File drops need Unicode paths. Preview rows use the first 240 characters. Pasting retrieves the entire accepted item.
- PNG and common 24-bit and 32-bit Windows bitmap clipboard formats are accepted up to 40 MiB of input and 10 megapixels. Screenshots and thumbnails are stored in a separate table in the same database. OCR downsizes large images to 2048 px on the longest side.
- Maintenance targets 50,000 entries and a 180-day lifetime for unpinned text or 90 days for screenshots. New screenshots enforce an additional 5,000-image and 2 GiB image-data limit. Pins survive pruning and bulk clearing. Deletion is logical and does not guarantee secure erasure or clear Windows' clipboard.
- To remove the whole local profile, quit Klip and remove its `klip.db`, any `klip.db-wal` and `klip.db-shm`, `klip.lockfile` and `settings.json`. Preserve any unrelated files in a portable folder.

To change the shortcut, edit `settings.json` in that folder, then select **Reload hotkey** from the tray. If registration fails, the previous binding stays active. You can still click the tray icon.

```json
{ "hotkey": "Ctrl+Alt+K" }
```

## Build and verify

Use Windows x64, Microsoft C++ Build Tools with a Windows SDK, and rustup with its MSVC host. The toolchain file pins Rust 1.96.0. The first build needs registry access for dependencies. SQLite and the C runtime are linked into the application.

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
.\target\release\klip.exe
```

If PowerShell cannot find Cargo, add `$HOME\.cargo\bin` to the current session's PATH. Separate opt-in desktop tests overwrite the Windows clipboard. See the [experiment log](docs/experiments/README.md) for instructions and measurements.

[Implementation plan](docs/implementation-plan.md) · [Design review](docs/design-review.md) · [Original design brief](docs/design-brief.md)

The design brief describes the planned product. This README describes what runs today.
