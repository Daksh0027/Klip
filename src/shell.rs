//! Windows shell integration. The window procedure forwards actions into
//! the main event loop so reentrant Win32 callbacks never alias mutable App state.
use crate::theme;
use crate::view::{self, HEIGHT, WIDTH, view};
use anyhow::{Result, ensure};
use klip::config::Settings;
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        Graphics::Gdi::*,
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

pub const TRAY: u32 = WM_APP + 10;
pub const EDITED: u32 = WM_APP + 11;
pub const HIDE: u32 = WM_APP + 12;
pub const CLICK: u32 = WM_APP + 13;
const TRAY_CALLBACK: u32 = WM_APP + 14;
pub const SHELL_READY: u32 = WM_APP + 15;
pub const THEME_CHANGED: u32 = WM_APP + 16;
pub const BLUR: usize = 10;
pub const REPLAY: usize = 11;
pub const MAINTENANCE: usize = 12;
pub const OPEN: u32 = 1;
pub const PAUSE: u32 = 2;
pub const RELOAD: u32 = 3;
pub const CLEAR: u32 = 4;
pub const STATUS: u32 = 5;
pub const QUIT: u32 = 6;
pub const STARTUP: u32 = 7;
pub const WIN_V: u32 = 8;
pub const CLEAR_ALL: u32 = 9;
pub const EXPORT: u32 = 10;
pub const REINDEX: u32 = 11;
pub const OCR: u32 = 12;
pub const KEEP_WARM: u32 = 13;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn dialog(text: &str, kind: u32) -> i32 {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            w!("Klip"),
            kind | MB_SETFOREGROUND | MB_TOPMOST,
        )
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match message {
            TRAY_CALLBACK => {
                PostMessageW(hwnd, TRAY, wp, lp);
            }
            msg if msg >= 0xc000 && msg == RegisterWindowMessageW(w!("TaskbarCreated")) => {
                PostMessageW(hwnd, SHELL_READY, 0, 0);
            }
            WM_PAINT => view::paint(hwnd),
            WM_ERASEBKGND => return 1,
            WM_SETTINGCHANGE
            | WM_THEMECHANGED
            | WM_SYSCOLORCHANGE
            | WM_DWMCOMPOSITIONCHANGED
            | WM_DWMCOLORIZATIONCOLORCHANGED => {
                PostMessageW(hwnd, THEME_CHANGED, 0, 0);
                return DefWindowProcW(hwnd, message, wp, lp);
            }
            WM_CTLCOLOREDIT => {
                let colors = theme::current();
                SetTextColor(wp as HDC, colors.text);
                SetBkColor(wp as HDC, colors.surface);
                SetDCBrushColor(wp as HDC, colors.surface);
                return GetStockObject(DC_BRUSH) as isize;
            }
            WM_CLOSE => {
                PostMessageW(hwnd, HIDE, 0, 0);
            }
            WM_COMMAND if wp >> 16 == EN_CHANGE as usize => {
                PostMessageW(hwnd, EDITED, 0, 0);
            }
            WM_COMMAND if wp >> 16 == EN_SETFOCUS as usize => {
                view(|v| v.list = false);
                InvalidateRect(hwnd, null(), 0);
            }
            WM_ACTIVATE => {
                if wp & 0xffff == WA_INACTIVE as usize {
                    SetTimer(hwnd, BLUR, 120, None);
                } else {
                    KillTimer(hwnd, BLUR);
                }
            }
            WM_LBUTTONUP => {
                PostMessageW(hwnd, CLICK, 0, lp);
            }
            _ => return DefWindowProcW(hwnd, message, wp, lp),
        }
        0
    }
}

pub struct Shell {
    pub hwnd: HWND,
    pub edit: HWND,
    pub paused: bool,
    pub portable: bool,
    font: HFONT,
    icons: [HICON; 2],
    binding: Option<(u32, u32)>,
    hotkey_id: i32,
    shortcut: String,
    win_v: Option<crate::win_v::WinV>,
}

impl Shell {
    pub fn new() -> Result<Self> {
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let class = WNDCLASSW {
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(procedure),
                hInstance: GetModuleHandleW(null()),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: w!("Klip.Palette"),
                ..Default::default()
            };
            ensure!(RegisterClassW(&class) != 0, "Cannot register the palette");
            theme::set(theme::Theme::system());
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class.lpszClassName,
                w!("Klip"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                WIDTH,
                HEIGHT,
                null_mut(),
                null_mut(),
                class.hInstance,
                null(),
            );
            ensure!(!hwnd.is_null(), "Cannot create the palette");
            let edit = CreateWindowExW(
                0,
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
                50,
                12,
                540,
                28,
                hwnd,
                null_mut(),
                class.hInstance,
                null(),
            );
            ensure!(!edit.is_null(), "Cannot create the search field");
            SendMessageW(edit, EM_LIMITTEXT, 256, 0);
            SendMessageW(
                edit,
                EM_SETCUEBANNER,
                1,
                w!("Search clipboard history") as isize,
            );
            let mut shell = Self {
                hwnd,
                edit,
                paused: false,
                portable: false,
                font: null_mut(),
                icons: [view::icon(false), view::icon(true)],
                binding: None,
                hotkey_id: 1,
                shortcut: String::new(),
                win_v: None,
            };
            shell.apply_backdrop(theme::current());
            shell.position(false);
            Ok(shell)
        }
    }
    pub fn position(&mut self, near_caret: bool) {
        unsafe {
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor);
            let anchor = near_caret.then(|| caret_position().unwrap_or(cursor));
            let monitor = MonitorFromPoint(anchor.unwrap_or(cursor), MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info);
            let work = info.rcWork;
            let mut x = 96;
            let mut y = 96;
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) != 0 {
                x = 96;
            }
            let dpi = (x as i32)
                .min((work.right - work.left) * 96 / WIDTH)
                .min((work.bottom - work.top) * 96 / HEIGHT)
                .max(48);
            let px = |v: i32| (v * dpi + 48) / 96;
            let (width, height) = (px(WIDTH), px(HEIGHT));
            let (left, top) = placement(work, width, height, px(10), anchor);
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                left,
                top,
                width,
                height,
                SWP_NOACTIVATE,
            );
            let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, px(18), px(18));
            if SetWindowRgn(self.hwnd, region, 1) == 0 {
                DeleteObject(region);
            }
            MoveWindow(
                self.edit,
                px(view::EDIT_X),
                px(view::EDIT_Y),
                px(WIDTH - 66),
                px(26),
                1,
            );
            let font = view::font(px(17), false);
            SendMessageW(self.edit, WM_SETFONT, font as usize, 1);
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
            self.font = font;
            view(|v| v.dpi = dpi);
        }
    }
    pub fn refresh(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }
    pub fn refresh_theme(&mut self) {
        let colors = theme::Theme::system();
        let backdrop_changed = self.apply_backdrop(colors);
        if theme::current() == colors {
            if backdrop_changed {
                self.refresh();
            }
            return;
        }
        theme::set(colors);
        let updated = [view::icon(false), view::icon(true)];
        let mut old = updated;
        for (icon, next) in self.icons.iter_mut().zip(&mut old) {
            if !next.is_null() {
                std::mem::swap(icon, next);
            }
        }
        self.tray(false);
        unsafe {
            for icon in old {
                if !icon.is_null() {
                    DestroyIcon(icon);
                }
            }
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }
    fn apply_backdrop(&self, colors: theme::Theme) -> bool {
        let dark = i32::from(!colors.contrast && theme::luminance(colors.surface) < 0.5);
        let margins = MARGINS {
            cxLeftWidth: -1,
            ..Default::default()
        };
        let acrylic = unsafe {
            let set = |attribute, value: &i32| {
                DwmSetWindowAttribute(self.hwnd, attribute as u32, (value as *const i32).cast(), 4)
                    >= 0
            };
            set(DWMWA_USE_IMMERSIVE_DARK_MODE, &dark);
            let acrylic = colors.transparency
                && set(DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_TRANSIENTWINDOW)
                && DwmExtendFrameIntoClientArea(self.hwnd, &margins) >= 0;
            if !acrylic {
                set(DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE);
                DwmExtendFrameIntoClientArea(self.hwnd, &MARGINS::default());
            }
            // The system backdrop can be solid on a tool window. Set the native
            // accent policy as well when Windows exposes the compatibility API.
            apply_acrylic_accent(self.hwnd, acrylic, colors.surface);
            acrylic
        };
        view(|v| std::mem::replace(&mut v.acrylic, acrylic) != acrylic)
    }
    pub fn query(&self) -> String {
        let mut buf = [0; 257];
        let len = unsafe { GetWindowTextW(self.edit, buf.as_mut_ptr(), 257) };
        String::from_utf16_lossy(&buf[..len as usize])
    }
    pub fn configure(&mut self, root: &Path) {
        let Ok((settings, key)) = Settings::load(root).and_then(|s| {
            let binding = s.binding()?;
            Ok((s, binding))
        }) else {
            dialog(
                &format!(
                    "Cannot read a valid hotkey in {}. Use Ctrl+Shift+V or a similar shortcut, then choose Reload hotkey in the tray. Any previous shortcut stays active.",
                    root.join("settings.json").display()
                ),
                MB_ICONWARNING,
            );
            return;
        };
        if let Err(err) = self.set_win_v(settings.replace_win_v) {
            self.notice(&format!("Win+V is unavailable. {err}"));
        }
        let name = settings.hotkey;
        if Some(key) == self.binding {
            return;
        }
        let next = 3 - self.hotkey_id;
        unsafe {
            if RegisterHotKey(self.hwnd, next, key.0, key.1) == 0 {
                dialog(
                    &format!(
                        "{name} is unavailable. Click the Klip tray icon to open history. Edit {} and choose Reload hotkey. Any previous shortcut stays active.",
                        root.join("settings.json").display()
                    ),
                    MB_ICONWARNING,
                );
                return;
            }
            if self.binding.is_some() {
                UnregisterHotKey(self.hwnd, self.hotkey_id);
            }
        }
        self.hotkey_id = next;
        self.binding = Some(key);
        self.shortcut = name;
    }
    fn set_win_v(&mut self, enabled: bool) -> Result<()> {
        match (enabled, self.win_v.is_some()) {
            (true, false) => self.win_v = Some(crate::win_v::WinV::install(self.hwnd)?),
            (false, true) => self.win_v = None,
            _ => {}
        }
        Ok(())
    }
    pub fn toggle_win_v(&mut self, root: &Path) -> Result<()> {
        let previous = self.win_v.is_some();
        let mut settings = Settings::load(root)?;
        settings.replace_win_v = !previous;
        if settings.replace_win_v {
            self.set_win_v(true)?;
            if let Err(err) = settings.save(root) {
                self.set_win_v(false)?;
                return Err(err);
            }
        } else {
            settings.save(root)?;
            self.set_win_v(false)?;
        }
        self.tray(false);
        Ok(())
    }
    fn data(&self) -> NOTIFYICONDATAW {
        let mut n = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: TRAY_CALLBACK,
            hIcon: self.icons[self.paused as usize],
            ..Default::default()
        };
        let tip = if self.paused {
            "Klip • Paused".into()
        } else {
            let key = if self.win_v.is_some() {
                "Win+V"
            } else {
                &self.shortcut
            };
            format!("Klip • Clipboard history  {key}")
        };
        copy_str(&mut n.szTip, &tip);
        n
    }
    pub fn tray(&self, add: bool) -> bool {
        unsafe { Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &self.data()) != 0 }
    }
    pub fn notice(&self, s: &str) {
        let mut n = self.data();
        n.uFlags = NIF_INFO;
        n.dwInfoFlags = NIIF_INFO;
        copy_str(&mut n.szInfoTitle, "Klip");
        copy_str(&mut n.szInfo, s);
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &n);
        }
    }
    pub fn export_path(&self) -> Result<Option<PathBuf>> {
        use windows_sys::Win32::UI::Controls::Dialogs::*;
        let mut filename = vec![0; 32768];
        let default = wide("klip-history.jsonl");
        filename[..default.len()].copy_from_slice(&default);
        let mut dialog = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd,
            lpstrFilter: w!("JSON Lines (*.jsonl)\0*.jsonl\0\0"),
            lpstrFile: filename.as_mut_ptr(),
            nMaxFile: filename.len() as u32,
            lpstrTitle: w!("Export Klip history as a plaintext file"),
            lpstrDefExt: w!("jsonl"),
            Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
            ..Default::default()
        };
        unsafe {
            if GetSaveFileNameW(&mut dialog) == 0 {
                let code = CommDlgExtendedError();
                ensure!(
                    code == 0,
                    "Windows could not open the export dialog ({code:#x})"
                );
                return Ok(None);
            }
        }
        let end = filename
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(filename.len());
        Ok(Some(OsString::from_wide(&filename[..end]).into()))
    }

    pub fn menu(&self, ocr_enabled: bool, keep_warm: bool) -> u32 {
        unsafe {
            let menu = CreatePopupMenu();
            for (id, label) in [
                (OPEN, "Open history"),
                (
                    PAUSE,
                    if self.paused {
                        "Resume capture"
                    } else {
                        "Pause capture"
                    },
                ),
                (RELOAD, "Reload hotkey"),
                (WIN_V, "Use Win+V for Klip"),
                (STARTUP, "Run at startup"),
                (OCR, "Recognize text in screenshots"),
                (KEEP_WARM, "Keep semantic model warm"),
                (STATUS, "Capture status"),
                (EXPORT, "Export history…"),
                (REINDEX, "Rebuild search index…"),
                (CLEAR, "Clear unpinned history…"),
                (CLEAR_ALL, "Clear all history…"),
                (QUIT, "Quit Klip"),
            ] {
                if matches!(id, EXPORT | CLEAR | QUIT) {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
                let checked = if (id == STARTUP && crate::startup::registered().unwrap_or(false))
                    || (id == WIN_V && self.win_v.is_some())
                    || (id == OCR && ocr_enabled)
                    || (id == KEEP_WARM && keep_warm)
                {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
                AppendMenuW(menu, MF_STRING | checked, id as usize, wide(label).as_ptr());
            }
            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            SetForegroundWindow(self.hwnd);
            let id = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            id as u32
        }
    }
}

fn apply_acrylic_accent(hwnd: HWND, enabled: bool, surface: u32) {
    #[repr(C)]
    struct AccentPolicy {
        state: i32,
        flags: u32,
        color: u32,
        animation: u32,
    }
    #[repr(C)]
    struct CompositionAttribute {
        attribute: i32,
        data: *const AccentPolicy,
        size: usize,
    }
    type SetComposition = unsafe extern "system" fn(HWND, *const CompositionAttribute) -> i32;
    const ACCENT_POLICY: i32 = 19;
    const ACRYLIC_BLUR: i32 = 4;
    const USE_TINT: u32 = 2;
    unsafe {
        let module = GetModuleHandleW(w!("user32.dll"));
        if module.is_null() {
            return;
        }
        let Some(address) =
            GetProcAddress(module, c"SetWindowCompositionAttribute".as_ptr().cast())
        else {
            return;
        };
        let set_composition =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, SetComposition>(address);
        let policy = AccentPolicy {
            state: if enabled { ACRYLIC_BLUR } else { 0 },
            flags: if enabled { USE_TINT } else { 0 },
            color: if enabled { 0xb0000000 | surface } else { 0 },
            animation: 0,
        };
        set_composition(
            hwnd,
            &CompositionAttribute {
                attribute: ACCENT_POLICY,
                data: &policy,
                size: size_of_val(&policy),
            },
        );
    }
}

fn copy_str(dst: &mut [u16], s: &str) {
    let n = dst.len() - 1;
    for (out, c) in dst.iter_mut().take(n).zip(s.encode_utf16()) {
        *out = c
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        self.win_v.take();
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.data());
            UnregisterHotKey(self.hwnd, self.hotkey_id);
            DestroyWindow(self.hwnd);
            DeleteObject(self.font);
            for icon in self.icons {
                DestroyIcon(icon);
            }
        }
    }
}

fn caret_position() -> Option<POINT> {
    unsafe {
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(0, &mut info) == 0
            || info.hwndCaret.is_null()
            || info.hwndActive != GetForegroundWindow()
        {
            return None;
        }
        let mut point = POINT {
            x: info.rcCaret.left,
            y: info.rcCaret.bottom,
        };
        (ClientToScreen(info.hwndCaret, &mut point) != 0).then_some(point)
    }
}

fn placement(work: RECT, width: i32, height: i32, gap: i32, anchor: Option<POINT>) -> (i32, i32) {
    let Some(point) = anchor else {
        return (
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2,
        );
    };
    let below = point.y + gap;
    let above = point.y - gap - height;
    let y = if below + height > work.bottom && above >= work.top {
        above
    } else {
        below
    };
    (
        point
            .x
            .clamp(work.left, (work.right - width).max(work.left)),
        y.clamp(work.top, (work.bottom - height).max(work.top)),
    )
}

#[cfg(test)]
#[test]
fn palette_placement_stays_on_the_caret_monitor() {
    let work = RECT {
        left: -1280,
        top: 0,
        right: 0,
        bottom: 680,
    };
    assert_eq!(
        placement(work, 540, 420, 10, Some(POINT { x: -1200, y: 40 })),
        (-1200, 50)
    );
    assert_eq!(
        placement(work, 540, 420, 10, Some(POINT { x: -20, y: 650 })),
        (-540, 220)
    );
}
