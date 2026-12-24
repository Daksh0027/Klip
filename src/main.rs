#![windows_subsystem = "windows"]

mod clipboard;
mod paste;
mod screenshots;
mod semantic;
mod shell;
#[cfg(test)]
mod smoke;
mod startup;
mod theme;
mod view;
mod win_v;
mod worker;

use anyhow::{Result, ensure};
use clipboard::{Formats, Listener};
use klip::{
    config::{Profile, Settings},
    store::{Reader, Writer},
};
use paste::{Outcome, Target};
use shell::*;
use std::{
    ptr::null_mut,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use view::view;
use windows_sys::{
    Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    core::w,
};
use worker::*;

struct Replay {
    target: Target,
    sequence: u32,
    id: i64,
    started: Instant,
}

struct App {
    listener: Option<Listener>,
    workers: Workers,
    shell: Shell,
    profile: Profile,
    formats: Formats,
    visible: bool,
    target: Option<Target>,
    generation: u64,
    fetching: Option<bool>,
    replay: Option<Replay>,
    last_error: Option<Instant>,
}

impl App {
    fn open(&mut self, hotkey: bool) {
        self.shell.refresh_theme();
        if self.visible {
            self.hide();
            return;
        }
        self.target = if hotkey { Target::current() } else { None };
        self.visible = true;
        self.shell.position(hotkey);
        view(|v| {
            v.paused = self.shell.paused;
            v.list = false;
        });
        self.search(true);
        unsafe {
            ShowWindow(self.shell.hwnd, SW_SHOW);
            ShowWindow(self.shell.edit, SW_SHOWNA);
            SetForegroundWindow(self.shell.hwnd);
            SetFocus(self.shell.edit);
        }
    }
    fn hide(&mut self) {
        if let Some(worker) = &self.workers.semantic {
            worker.request(None);
        }
        self.visible = false;
        self.generation += 1;
        self.fetching = None;
        unsafe {
            ShowWindow(self.shell.hwnd, SW_HIDE);
            SetWindowTextW(self.shell.edit, w!(""));
        }
        view(|v| {
            *v = view::View {
                acrylic: v.acrylic,
                ..Default::default()
            }
        });
    }
    fn search(&mut self, reset: bool) {
        if !self.visible {
            return;
        }
        let query = self.shell.query();
        if !reset && self.fetching.is_some() {
            return;
        }
        self.fetching = None;
        self.generation += 1;
        view(|v| {
            if reset {
                v.select(0);
                v.rows.clear();
            }
            v.error = false;
            v.loading = true;
            v.searching_meaning = false;
            v.query.clone_from(&query);
        });
        self.workers
            .request(Request::Search(self.generation, query));
        if let Some(worker) = &self.workers.semantic {
            worker.request(None);
        }
        self.shell.refresh();
    }
    fn change(&self, change: Change) {
        if self.workers.write.try_send(change).is_err() {
            self.shell
                .notice("History is busy. Wait briefly and try again.");
        }
    }
    fn choose(&mut self, copy: bool) {
        self.choose_content(copy, false);
    }
    fn choose_content(&mut self, copy: bool, plain: bool) {
        if self.fetching.is_some() || self.replay.is_some() {
            return;
        }
        let Some(id) = view(|v| v.selected_id()) else {
            return;
        };
        if self.shell.query() != view(|v| v.query.clone()) {
            return;
        }
        self.generation += 1;
        self.fetching = Some(copy);
        self.workers
            .request(Request::Fetch(self.generation, id, plain));
    }
    fn preview(&mut self) {
        if self.fetching.is_some() {
            return;
        }
        let Some(id) = view(|v| {
            v.rows
                .get(v.selected)
                .filter(|hit| hit.screenshot)
                .map(|hit| hit.id)
        }) else {
            return;
        };
        self.generation += 1;
        self.fetching = Some(false);
        self.workers.request(Request::Preview(self.generation, id));
    }
    fn answer(&mut self) {
        let Some(reply) = self.workers.answers.take() else {
            return;
        };
        if !self.visible {
            return;
        }
        match reply {
            Answer::Results(n, rows) if n == self.generation => {
                let query = self.shell.query();
                let semantic = self.workers.semantic.as_ref().filter(|_| {
                    query.trim().chars().count() >= 3 && query.chars().any(char::is_alphanumeric)
                });
                view(|v| {
                    let id = v.selected_id();
                    v.rows = rows;
                    let i = v
                        .rows
                        .iter()
                        .position(|r| Some(r.id) == id)
                        .unwrap_or(v.selected);
                    v.select(i);
                    v.loading = false;
                    v.searching_meaning = semantic.is_some();
                });
                self.shell.refresh();
                if let Some(worker) = semantic {
                    worker.request(Some((n, query)));
                }
            }
            Answer::Content(n, id, content) if n == self.generation => {
                let Some(copy) = self.fetching.take() else {
                    return;
                };
                let Some(content) = content else {
                    self.shell.notice("No text is available for this item yet.");
                    return;
                };
                let hwnd = self.shell.hwnd;
                if unsafe { GetForegroundWindow() } != hwnd
                    || self.shell.query() != view(|v| v.query.clone())
                {
                    self.hide();
                    return;
                }
                let result = match content {
                    Payload::Text(text) => clipboard::write(hwnd, self.formats, &text),
                    Payload::Image { png, dib } => {
                        clipboard::write_image(hwnd, self.formats, &png, &dib)
                    }
                };
                let Ok(sequence) = result else {
                    self.shell
                        .notice("Could not write the clipboard. Try again.");
                    return;
                };
                let restored = if !copy {
                    self.target.filter(|t| t.restore())
                } else {
                    None
                };
                self.hide();
                if !copy {
                    if let Some(target) = restored {
                        self.replay = Some(Replay {
                            target,
                            sequence,
                            id,
                            started: Instant::now(),
                        });
                        self.attempt();
                        return;
                    }
                    self.shell
                        .notice("Copied. Select the destination and press Ctrl+V.");
                }
                self.change(Change::Used(id, false));
            }
            Answer::Preview(n, preview) if n == self.generation => {
                self.fetching = None;
                if let Some(preview) = preview {
                    view(|v| v.preview = Some(preview));
                    unsafe {
                        ShowWindow(self.shell.edit, SW_HIDE);
                    }
                    self.shell.refresh();
                }
            }
            Answer::Failure(n) if n == self.generation => {
                self.fetching = None;
                view(|v| {
                    v.rows.clear();
                    v.loading = false;
                    v.searching_meaning = false;
                    v.error = true;
                });
                self.shell.refresh();
            }
            _ => {}
        }
    }
    fn semantic_answer(&self) {
        let Some((generation, rows)) = self
            .workers
            .semantic
            .as_ref()
            .and_then(|worker| worker.answers.take())
        else {
            return;
        };
        if !self.visible || generation != self.generation {
            return;
        }
        view(|v| {
            v.searching_meaning = false;
            if !rows.is_empty() {
                let selection = (v.selected > 0).then(|| v.selected_id()).flatten();
                v.rows = semantic::merge(std::mem::take(&mut v.rows), rows, &v.query);
                v.select(
                    selection
                        .and_then(|id| v.rows.iter().position(|hit| hit.id == id))
                        .unwrap_or(0),
                );
            }
        });
        self.shell.refresh();
    }
    fn clear_history(&mut self, include_pinned: bool) {
        let text = if include_pinned {
            "Delete all Klip history, including pinned items? This cannot be undone."
        } else {
            "Delete all unpinned Klip history? Pinned items will be kept. This cannot be undone."
        };
        let confirmed = unsafe {
            MessageBoxW(
                if self.visible {
                    self.shell.hwnd
                } else {
                    null_mut()
                },
                wide(text).as_ptr(),
                w!("Clear Klip history"),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING | MB_TOPMOST,
            )
        } == IDYES;
        if confirmed
            && self
                .workers
                .write
                .try_send(Change::Clear {
                    include_pinned,
                    at: klip::store::now(),
                })
                .is_ok()
        {
            if self.visible {
                self.generation += 1;
                self.fetching = None;
                if let Some(worker) = &self.workers.semantic {
                    worker.request(None);
                }
                view(|v| {
                    v.rows.clear();
                    v.select(0);
                    v.searching_meaning = false;
                    v.loading = true;
                });
                self.shell.refresh();
            }
        } else if confirmed {
            self.shell
                .notice("History is busy. Wait briefly and try again.");
        }
    }
    fn attempt(&mut self) {
        let hwnd = self.shell.hwnd;
        unsafe {
            KillTimer(hwnd, REPLAY);
        }
        let Some(r) = self.replay.take() else { return };
        let outcome = if r.started.elapsed() < Duration::from_millis(700) {
            paste::attempt(hwnd, r.target, r.sequence)
        } else {
            Outcome::Wait
        };
        if outcome == Outcome::Wait
            && r.started.elapsed() < Duration::from_millis(700)
            && unsafe { SetTimer(hwnd, REPLAY, 15, None) } != 0
        {
            self.replay = Some(r);
            return;
        }
        let notice = match outcome {
            Outcome::Sent => None,
            Outcome::Wait | Outcome::FocusChanged => Some(
                "Copied. Klip could not confirm the original field. Select it and press Ctrl+V.",
            ),
            Outcome::ClipboardChanged => Some(
                "The clipboard changed before Klip could paste. Select the item again to retry.",
            ),
            Outcome::Blocked | Outcome::Partial => Some(
                "Windows did not complete automatic paste. Check the destination before pasting manually.",
            ),
        };
        if let Some(notice) = notice {
            self.shell.notice(notice);
        }
        self.change(Change::Used(r.id, outcome == Outcome::Sent));
    }
    fn step(&self, by: isize) {
        view(|v| v.select(v.selected.saturating_add_signed(by)));
        self.shell.refresh();
    }
    fn key(&mut self, key: u16) -> bool {
        if view(|v| v.preview.is_some()) {
            if matches!(key, VK_ESCAPE | VK_SPACE) {
                view(|v| v.preview = None);
                unsafe {
                    ShowWindow(self.shell.edit, SW_SHOWNA);
                }
                self.shell.refresh();
            }
            return true;
        }
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        match key {
            VK_SPACE if view(|v| v.list) => self.preview(),
            VK_ESCAPE => self.hide(),
            VK_RETURN => self.choose_content(ctrl, unsafe { GetKeyState(VK_SHIFT as i32) } < 0),
            VK_UP => self.step(-1),
            VK_DOWN => self.step(1),
            VK_PRIOR => self.step(-(view::ROWS as isize)),
            VK_NEXT => self.step(view::ROWS as isize),
            VK_TAB => {
                let list = view(|v| {
                    v.list = !v.list;
                    v.list
                });
                unsafe {
                    SetFocus(if list {
                        self.shell.hwnd
                    } else {
                        self.shell.edit
                    });
                }
                self.shell.refresh();
            }
            VK_P if ctrl => {
                if let Some(id) = view(|v| v.selected_id()) {
                    self.change(Change::Pin(id));
                }
            }
            VK_DELETE if unsafe { GetFocus() } == self.shell.hwnd && view(|v| v.list) => {
                if let Some(id) = view(|v| v.selected_id()) {
                    self.change(Change::Delete(id));
                }
            }
            _ => return false,
        }
        true
    }
    fn tray_action(&mut self, action: u32) -> Result<bool> {
        match action {
            OPEN => self.open(false),
            PAUSE => {
                self.shell.paused = !self.shell.paused;
                if self.shell.paused {
                    self.listener.take();
                } else {
                    self.listener = Some(Listener::start(
                        self.formats,
                        self.workers.write.clone(),
                        Some(self.workers.images.clone()),
                        Wake(self.shell.hwnd as isize),
                    )?);
                }
                self.shell.tray(false);
                view(|v| v.paused = self.shell.paused);
                self.shell.refresh();
            }
            CLEAR => self.clear_history(false),
            CLEAR_ALL => self.clear_history(true),
            RELOAD => {
                self.shell.configure(&self.profile.root);
                if let Ok(settings) = Settings::load(&self.profile.root) {
                    self.workers
                        .configure(settings.ocr_enabled, settings.keep_model_warm);
                    view(|v| v.ocr_disabled = !settings.ocr_enabled);
                    self.shell.refresh();
                }
                self.shell.tray(false);
            }
            OCR | KEEP_WARM => {
                let result = (|| -> Result<_> {
                    let mut settings = Settings::load(&self.profile.root)?;
                    if action == OCR {
                        settings.ocr_enabled = !self.workers.ocr_enabled();
                    } else {
                        settings.keep_model_warm = !self.workers.keep_warm();
                    }
                    settings.save(&self.profile.root)?;
                    self.workers
                        .configure(settings.ocr_enabled, settings.keep_model_warm);
                    view(|v| v.ocr_disabled = !settings.ocr_enabled);
                    self.shell.refresh();
                    Ok(settings)
                })();
                match result {
                    Ok(settings) if action == OCR => self.shell.notice(if settings.ocr_enabled {
                        "Screenshot OCR is on. Pending screenshots will be processed."
                    } else {
                        "Screenshot OCR is off. Previously recognized text stays searchable."
                    }),
                    Ok(settings) => self.shell.notice(if settings.keep_model_warm {
                        "Klip will keep the semantic model in memory when available."
                    } else {
                        "Klip will unload the semantic model after it has been idle."
                    }),
                    Err(err) => {
                        dialog(
                            &format!("Could not save Klip settings.\n\n{err:#}"),
                            MB_ICONWARNING,
                        );
                    }
                }
            }
            EXPORT => {
                if self.workers.exporting() {
                    self.shell.notice("A history export is already running.");
                } else {
                    let result = (|| -> Result<()> {
                        if let Some(path) = self.shell.export_path()? {
                            ensure!(!path.try_exists()?, "Choose a new filename for the export.");
                            self.workers.export(path)?;
                            unsafe { SetTimer(self.shell.hwnd, MAINTENANCE, 200, None) };
                            self.shell.notice("Exporting Klip history…");
                        }
                        Ok(())
                    })();
                    if let Err(err) = result {
                        dialog(
                            &format!("Could not export history.\n\n{err:#}"),
                            MB_ICONWARNING,
                        );
                    }
                }
            }
            REINDEX => {
                if self.workers.rebuilding() {
                    self.shell.notice("The search index is already rebuilding.");
                } else if dialog(
                    "Rebuild word and semantic search from saved history? Semantic matches will return as background indexing completes.",
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONINFORMATION,
                ) == IDYES
                {
                    if self.workers.reindex().is_ok() {
                        unsafe { SetTimer(self.shell.hwnd, MAINTENANCE, 200, None) };
                        self.shell.notice("Rebuilding the search index…");
                    } else {
                        self.shell
                            .notice("History is busy. Try rebuilding the search index again.");
                    }
                }
            }
            WIN_V => {
                if let Err(err) = self.shell.toggle_win_v(&self.profile.root) {
                    dialog(&format!("Could not change Win+V.\n\n{err}"), MB_ICONWARNING);
                }
            }
            STARTUP => match startup::toggle(self.shell.portable) {
                Ok(true) => self
                    .shell
                    .notice("Klip will start when you sign in to Windows."),
                Ok(false) => self.shell.notice("Klip startup is turned off."),
                Err(err) => {
                    dialog(
                        &format!("Could not change Klip startup.\n\n{err}"),
                        MB_ICONWARNING,
                    );
                }
            },
            STATUS => {
                let status = if let Some(l) = &self.listener {
                    let s = &l.counts;
                    format!(
                        "Capture active since last resume\n\nExcluded or replayed   {}\nClipboard busy   {}\nOversized   {}\nMalformed   {}\nQueue full   {}",
                        s.excluded.load(Ordering::Relaxed),
                        s.busy.load(Ordering::Relaxed),
                        s.oversize.load(Ordering::Relaxed),
                        s.malformed.load(Ordering::Relaxed),
                        s.full.load(Ordering::Relaxed)
                    )
                } else {
                    "Capture paused".into()
                };
                dialog(
                    &format!(
                        "{status}\n\nPlaintext database\n{}",
                        self.profile.db.display()
                    ),
                    MB_ICONINFORMATION,
                );
            }
            QUIT => return Ok(false),
            _ => {}
        }
        Ok(true)
    }
    fn run(&mut self) -> Result<()> {
        let hwnd = self.shell.hwnd;
        let mut msg = MSG::default();
        loop {
            let rc = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            ensure!(rc >= 0, "Window event loop failed");
            if rc == 0 {
                break;
            }
            match msg.message {
                WM_HOTKEY | win_v::OPEN => self.open(true),
                TRAY => match msg.lParam as u32 {
                    WM_LBUTTONUP => self.open(false),
                    WM_RBUTTONUP => {
                        let action = self.shell.menu(self.workers.ocr_enabled(), self.workers.keep_warm());
                        if !self.tray_action(action)? {
                            break;
                        }
                    }
                    _ => {}
                },
                SHELL_READY => {
                    self.shell.tray(true);
                }
                THEME_CHANGED => self.shell.refresh_theme(),
                WM_TIMER if msg.wParam == BLUR => {
                    unsafe {
                        KillTimer(hwnd, BLUR);
                    }
                    if self.visible && unsafe { GetForegroundWindow() } != hwnd {
                        self.hide();
                    }
                }
                WM_TIMER if msg.wParam == REPLAY => self.attempt(),
                // Ignore auto-repeat for delete, pin and preview.
                WM_KEYDOWN
                    if self.visible
                        && msg.lParam & (1 << 30) != 0
                        && ((msg.wParam as u16 == VK_DELETE && unsafe { GetFocus() } == hwnd)
                            || (msg.wParam as u16 == VK_SPACE && view(|v| v.list))
                            || (msg.wParam as u16 == VK_P
                                && unsafe { GetKeyState(VK_CONTROL as i32) } < 0)) => {}
                WM_KEYDOWN if self.visible && self.key(msg.wParam as u16) => {}
                WM_MOUSEWHEEL if self.visible => {
                    self.step(if (msg.wParam >> 16) as i16 > 0 { -3 } else { 3 })
                }
                CLICK if self.visible => {
                    if view(|v|v.preview.is_some()){continue}
                    if view(|v|v.clear_at(msg.lParam as i16 as i32,(msg.lParam >> 16) as i16 as i32)){
                        self.clear_history(true);
                        continue
                    }
                    if let Some(row) = view(|v| v.row_at((msg.lParam >> 16) as i16 as i32)) {
                        view(|v| v.select(row));
                        self.choose(unsafe { GetKeyState(VK_CONTROL as i32) } < 0);
                    } else {
                        unsafe {
                            SetFocus(self.shell.edit);
                        }
                        view(|v| v.list = false);
                        self.shell.refresh();
                    }
                }
                HIDE => self.hide(),
                EDITED if self.visible && self.shell.query() != view(|v| v.query.clone()) => {
                    self.search(true)
                }
                CHANGED => self.search(false),
                WM_TIMER if msg.wParam == MAINTENANCE => {
                    if let Some(success) = self.workers.take_reindex() {
                        if success {
                            self.search(false);
                        }
                        self.shell.notice(if success {
                            "Word index rebuilt. Semantic indexing will resume in the background if the model is available."
                        } else {
                            "Could not rebuild the search index. Check disk space and permissions."
                        });
                    }
                    if let Some(result) = self.workers.take_export() {
                        match result {
                            Ok(count) => self.shell.notice(&format!("Exported {count} history items.")),
                            Err(err) => {
                                dialog(&format!("Could not export history.\n\n{err:#}"), MB_ICONWARNING);
                            }
                        }
                    }
                    if !self.workers.rebuilding() && !self.workers.exporting() {
                        unsafe { KillTimer(hwnd, MAINTENANCE) };
                    }
                }
                ANSWER => self.answer(),
                SEMANTIC => self.semantic_answer(),
                MODEL_UNAVAILABLE => self.shell.notice("Semantic search is unavailable. Word search is still active."),
                OCR_UNAVAILABLE => self.shell.notice("Windows OCR is unavailable. Screenshots are still saved. Check the Windows OCR language settings."),
                FAILED | LOSS => {
                    if msg.message==FAILED {
                        self.search(false);
                    }
                    if self
                        .last_error
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(30))
                    {
                        self.last_error = Some(Instant::now());
                        self.shell.notice(if msg.message == FAILED {
                            "History write failed. Check disk space and permissions."
                        } else {
                            "Some copies were skipped. Open Capture status from the Klip tray menu."
                        });
                    }
                }
                _ => unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                },
            }
        }
        Ok(())
    }
}

fn start(portable: bool) -> Result<()> {
    let profile = Profile::open(portable)?;
    let db = Writer::open(&profile.db)?;
    let mut shell = Shell::new()?;
    shell.portable = portable;
    if !db.consented()? {
        let prompt = format!(
            "Enable local clipboard history?\n\nKlip saves copied text, screenshots, recognized text, file paths and source app names in plaintext at\n{}\n\nPasswords and other secrets may be saved if the source app does not opt out. Klip does not sync history. Use the tray icon to pause capture, clear history or quit.\n\nPress Ctrl+Shift+V to search. Click Yes to start capture on this and future launches for this profile.",
            profile.db.display()
        );
        if dialog(&prompt, MB_YESNO | MB_DEFBUTTON2 | MB_ICONINFORMATION) != IDYES {
            return Ok(());
        }
        db.consent()?;
    }
    let formats = Formats::register()?;
    shell.configure(&profile.root);
    ensure!(
        shell.tray(true),
        "Cannot add the Klip tray icon. Capture has not started."
    );
    let wake = Wake(shell.hwnd as isize);
    let settings = Settings::load(&profile.root).ok();
    let workers = Workers::start_configured(
        &profile.db,
        db,
        wake,
        settings.as_ref().is_none_or(|s| s.ocr_enabled),
        settings.is_some_and(|s| s.keep_model_warm),
    )?;
    view(|v| v.ocr_disabled = !workers.ocr_enabled());
    let listener = Some(Listener::start(
        formats,
        workers.write.clone(),
        Some(workers.images.clone()),
        wake,
    )?);
    let mut app = App {
        shell,
        profile,
        formats,
        workers,
        listener,
        visible: false,
        target: None,
        generation: 0,
        fetching: None,
        replay: None,
        last_error: None,
    };
    app.run()
}

fn main() {
    let mut args = std::env::args_os().skip(1).peekable();
    let portable = args.next_if(|arg| arg == "--portable").is_some();
    let args: Vec<_> = args.collect();
    if !args.is_empty() {
        if let Err(err) = maintenance(portable, &args) {
            eprintln!("Klip: {err:#}");
            std::process::exit(1);
        }
    } else if let Err(err) = start(portable) {
        dialog(&format!("Klip stopped.\n\n{err:#}"), MB_ICONERROR);
        std::process::exit(1);
    }
}

fn maintenance(portable: bool, args: &[std::ffi::OsString]) -> Result<()> {
    use std::io::Write;
    use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, System::Console::*};

    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    let root = Profile::root(portable)?;
    let db = root.join("klip.db");
    let mut stdout = std::io::stdout().lock();
    match args {
        [cmd, flag] if cmd == "stats" && flag == "--json" => {
            let mut stats = serde_json::to_value(Reader::open(&db)?.stats()?)?;
            stats["database_bytes"] = db.metadata()?.len().into();
            stats["wal_bytes"] = root
                .join("klip.db-wal")
                .metadata()
                .map_or(0, |m| m.len())
                .into();
            writeln!(stdout, "{stats}")?;
        }
        [cmd] if cmd == "reindex" => {
            let _profile = Profile::acquire(root)?;
            ensure!(db.is_file(), "There is no Klip history for this profile");
            Writer::open(&db)?.rebuild_search()?;
            writeln!(
                stdout,
                "Search index rebuilt. Semantic indexing resumes when Klip runs."
            )?;
        }
        [cmd, flag, path] if cmd == "export" && (flag == "--out" || flag == "--output") => {
            let count = Reader::open(&db)?.export_history(std::path::Path::new(path))?;
            writeln!(stdout, "Exported {count} items.")?;
        }
        [cmd, sub] if cmd == "models" && sub == "list" => {
            if let Some(path) = semantic::find_assets(&root) {
                semantic::verified_assets(&path)?;
                writeln!(stdout, "{}  {}", semantic::MODEL, path.display())?;
            } else {
                writeln!(stdout, "{}  unavailable", semantic::MODEL)?;
            }
        }
        [cmd, sub, path] if cmd == "models" && sub == "import" => {
            let profile = Profile::acquire(root)?;
            semantic::import_assets(&profile.root, std::path::Path::new(path))?;
            writeln!(stdout, "Installed {}.", semantic::MODEL)?;
        }
        [cmd] if cmd == "install-autostart" || cmd == "uninstall-autostart" => {
            let enabled = cmd == "install-autostart";
            startup::set(enabled, portable)?;
            writeln!(
                stdout,
                "Klip startup is {}.",
                if enabled { "on" } else { "off" }
            )?;
        }
        _ => anyhow::bail!(
            "Usage: klip.exe [--portable] [stats --json | reindex | export --out FILE | models list | models import DIRECTORY | install-autostart | uninstall-autostart]"
        ),
    }
    stdout.flush()?;
    Ok(())
}
