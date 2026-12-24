//! Native text entry plus a double-buffered result list. All coordinates are
//! in 96-DPI logical units, including hit testing.
use crate::theme;
use klip::store::{Hit, now, terms};
use std::{cell::RefCell, ptr::null_mut};
use windows_sys::{
    Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*},
    core::w,
};

pub const WIDTH: i32 = 540;
pub const HEIGHT: i32 = 420;
pub const ROWS: usize = 8;
pub struct Preview {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}
pub const EDIT_X: i32 = 49;
pub const EDIT_Y: i32 = 45;
const TOP: i32 = 116;
const ROW: i32 = 34;
#[derive(Default)]
pub struct View {
    pub rows: Vec<Hit>,
    pub query: String,
    pub selected: usize,
    pub top: usize,
    pub list: bool,
    pub paused: bool,
    pub ocr_disabled: bool,
    pub loading: bool,
    pub searching_meaning: bool,
    pub error: bool,
    pub dpi: i32,
    pub preview: Option<Preview>,
    pub acrylic: bool,
}

thread_local! {static VIEW:RefCell<View>=RefCell::new(View::default());}
pub fn view<T>(f: impl FnOnce(&mut View) -> T) -> T {
    VIEW.with_borrow_mut(f)
}

pub fn font(size: i32, bold: bool) -> HFONT {
    unsafe {
        CreateFontW(
            -size,
            0,
            0,
            0,
            if bold { 600 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            w!("Segoe UI"),
        )
    }
}

pub fn icon(paused: bool) -> HICON {
    let colors = theme::current();
    let background = if paused { colors.muted } else { colors.icon };
    let glyph = if theme::luminance(background) > 0.179 {
        0xff000000
    } else {
        0xffffffff
    };
    let background = 0xff000000 | (background.swap_bytes() >> 8);
    let mut pixels = [0u32; 32 * 32];
    for y in 0i32..32 {
        for x in 0i32..32 {
            let dx = (x - 16).abs().saturating_sub(9).max(0);
            let dy = (y - 16).abs().saturating_sub(9).max(0);
            if dx * dx + dy * dy > 42 {
                continue;
            }
            let mark = (7..25).contains(&y)
                && if paused {
                    (9..14).contains(&x) || (18..23).contains(&x)
                } else {
                    (8..12).contains(&x) || (x >= 11 && (x - 14 - (y - 16).abs()).abs() <= 2)
                };
            pixels[((31 - y) * 32 + x) as usize] = if mark { glyph } else { background };
        }
    }
    unsafe {
        CreateIcon(
            null_mut(),
            32,
            32,
            1,
            32,
            [0; 128].as_ptr(),
            pixels.as_ptr().cast(),
        )
    }
}

fn age(ms: i64) -> String {
    let t = now().saturating_sub(ms) / 1000;
    match t {
        ..60 => "now".into(),
        60..3600 => format!("{}m", t / 60),
        3600..86400 => format!("{}h", t / 3600),
        _ => format!("{}d", t / 86400),
    }
}

impl View {
    pub fn clear_at(&self, x: i32, y: i32) -> bool {
        let dpi = self.dpi.max(1);
        (WIDTH - 88..WIDTH - 12).contains(&(x * 96 / dpi)) && (7..38).contains(&(y * 96 / dpi))
    }
    pub fn selected_id(&self) -> Option<i64> {
        self.rows.get(self.selected).map(|r| r.id)
    }
    pub fn select(&mut self, i: usize) {
        self.selected = i.min(self.rows.len().saturating_sub(1));
        self.top = self
            .top
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(ROWS));
        self.top = self.top.min(self.rows.len().saturating_sub(ROWS));
    }
    pub fn row_at(&self, y: i32) -> Option<usize> {
        let y = y * 96 / self.dpi.max(1) - TOP;
        if !(0..ROW * ROWS as i32).contains(&y) {
            return None;
        }
        let i = self.top + (y / ROW) as usize;
        (i < self.rows.len()).then_some(i)
    }
    pub(crate) fn render(&self, dc: HDC) {
        let colors = theme::current();
        let draw = Canvas(dc);
        draw.fill(0, 0, WIDTH, HEIGHT, colors.border);
        draw.fill(1, 1, WIDTH - 2, HEIGHT - 2, colors.surface);
        draw.fill(1, 82, WIDTH - 2, 1, colors.divider);
        draw.fill(1, 388, WIDTH - 2, 1, colors.divider);
        if !self.acrylic || self.preview.is_some() {
            draw.fill(1, 389, WIDTH - 2, 30, colors.footer);
        }
        let small = font(13, false);
        let label = font(13, true);
        let normal = font(15, false);
        let large = font(19, true);
        let glyph = unsafe {
            CreateFontW(
                -17,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                w!("Segoe MDL2 Assets"),
            )
        };
        let old = unsafe { SelectObject(dc, glyph) };
        if let Some(preview) = &self.preview {
            draw.text(20, 24, 460, "Screenshot preview", colors.text, large, false);
            draw.bitmap(
                (WIDTH - preview.width) / 2,
                86 + (298 - preview.height) / 2,
                preview,
            );
            draw.text(
                19,
                404,
                460,
                "Esc or Space   Back to results",
                colors.muted,
                small,
                false,
            );
        } else {
            draw.text(19, 57, 25, "\u{E721}", colors.accent, glyph, false);
            draw.text(
                18,
                23,
                250,
                "Klip history",
                if self.paused {
                    colors.muted
                } else {
                    colors.accent
                },
                large,
                false,
            );
            if self.paused {
                draw.text(310, 23, 123, "Capture paused", colors.muted, small, true);
            }
            draw.card(WIDTH - 88, 7, 76, 31, colors.footer);
            draw.text(WIDTH - 80, 22, 61, "Clear…", colors.text, label, false);
            let title = if self.query.trim().is_empty() {
                "Recent history"
            } else {
                "Search results"
            };
            draw.text(20, 100, 210, title, colors.muted, label, false);
            if self.loading {
                draw.text(215, 100, 115, "Searching…", colors.muted, small, false)
            } else if self.searching_meaning {
                draw.text(
                    180,
                    100,
                    175,
                    "Searching by meaning…",
                    colors.muted,
                    small,
                    false,
                );
            }
            draw.text(370, 100, 88, "Source", colors.muted, label, true);
            draw.text(466, 100, 52, "Copied", colors.muted, label, true);
            if self.rows.is_empty() && !self.loading && !self.searching_meaning {
                let (heading, detail) = if self.error {
                    (
                        "History unavailable",
                        "Check the data folder and available disk space.",
                    )
                } else if !self.query.is_empty() {
                    (
                        "No matching copies",
                        "Try the beginning of a word or a shorter phrase.",
                    )
                } else if self.paused {
                    (
                        "Capture is paused",
                        "Use the tray menu to resume saving copies.",
                    )
                } else {
                    (
                        "Your history is empty",
                        "Copy some text or file paths to see them here.",
                    )
                };
                draw.text(36, 211, 460, heading, colors.text, large, false);
                draw.text(36, 244, 460, detail, colors.muted, normal, false);
            }
            for (i, hit) in self.rows.iter().enumerate().skip(self.top).take(ROWS) {
                let y = TOP + ROW * (i - self.top) as i32;
                let selected = i == self.selected;
                let (ink, secondary, accent) = if selected && colors.contrast {
                    (
                        colors.selected_text,
                        colors.selected_text,
                        colors.selected_text,
                    )
                } else {
                    (colors.text, colors.muted, colors.accent)
                };
                if selected {
                    draw.card(9, y, WIDTH - 18, ROW - 3, colors.selected);
                    draw.fill(9, y + 4, 3, ROW - 9, accent);
                }
                let logo = if hit.pinned {
                    "\u{E718}"
                } else if hit.screenshot {
                    "\u{EB9F}"
                } else if hit.files {
                    "\u{E8B7}"
                } else {
                    "\u{E8C8}"
                };
                if let Some(pixels) = hit.thumbnail.as_deref().filter(|_| !hit.pinned) {
                    draw.pixels(19, y + 4, 24, 24, pixels);
                } else {
                    draw.text(
                        20,
                        y + 15,
                        24,
                        logo,
                        if hit.pinned || selected {
                            accent
                        } else {
                            secondary
                        },
                        glyph,
                        false,
                    );
                }
                if !self.query.is_empty() {
                    draw.underline_matches(&hit.preview, &self.query, normal, y, accent);
                }
                let preview = if hit.screenshot && hit.preview.is_empty() {
                    match hit.ocr_state {
                        0 if self.ocr_disabled => "Screenshot · OCR off",
                        0 => "Screenshot · Reading text…",
                        2 => "Screenshot · OCR failed",
                        3 => "Screenshot · OCR unavailable",
                        _ => "Screenshot · No text found",
                    }
                } else if hit.preview.is_empty() {
                    "(whitespace)"
                } else {
                    &hit.preview
                };
                draw.text(50, y + 15, 308, preview, ink, normal, false);
                let source = hit.source.as_deref().unwrap_or("—");
                draw.text(
                    367,
                    y + 15,
                    91,
                    source.strip_suffix(".exe").unwrap_or(source),
                    secondary,
                    small,
                    true,
                );
                draw.text(466, y + 15, 52, &age(hit.seen), secondary, small, true);
            }
            if self.rows.len() > ROWS {
                let track = ROW as usize * ROWS;
                let h = track * ROWS / self.rows.len();
                let offset = (track - h) * self.top / (self.rows.len() - ROWS);
                draw.fill(WIDTH - 6, TOP + offset as i32, 3, h as i32, colors.muted);
            }
            let actions = if self.list
                && self
                    .rows
                    .get(self.selected)
                    .is_some_and(|hit| hit.screenshot)
            {
                "Enter  Paste image     Shift+Enter  Text     Space  Preview"
            } else if self.list {
                "Enter  Paste     Ctrl+Enter  Copy     Ctrl+P  Pin     Del  Delete"
            } else {
                "↑↓  Select     Enter  Paste     Ctrl+Enter  Copy     Tab  List"
            };
            draw.text(19, 404, 420, actions, colors.muted, small, false);
            draw.text(450, 404, 68, "Esc   Close", colors.muted, small, true);
        }
        unsafe {
            SelectObject(dc, old);
            for f in [small, label, normal, large, glyph] {
                DeleteObject(f);
            }
        }
    }
}

struct Canvas(HDC);
impl Canvas {
    fn card(&self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        unsafe {
            let region = CreateRoundRectRgn(x, y, x + width, y + height, 10, 10);
            let brush = CreateSolidBrush(color);
            FillRgn(self.0, region, brush);
            DeleteObject(brush);
            DeleteObject(region);
        }
    }
    fn bitmap(&self, x: i32, y: i32, img: &Preview) {
        self.pixels(x, y, img.width, img.height, &img.pixels)
    }
    fn pixels(&self, x: i32, y: i32, width: i32, height: i32, bgra: &[u8]) {
        if bgra.len() != (width * height * 4) as usize {
            return;
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        unsafe {
            StretchDIBits(
                self.0,
                x,
                y,
                width,
                height,
                0,
                0,
                width,
                height,
                bgra.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }
    fn fill(&self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        unsafe {
            let brush = CreateSolidBrush(color);
            FillRect(
                self.0,
                &RECT {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + height,
                },
                brush,
            );
            DeleteObject(brush);
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn text(&self, x: i32, y: i32, width: i32, s: &str, color: u32, font: HFONT, right: bool) {
        let s: Vec<_> = s.encode_utf16().collect();
        let mut area = RECT {
            left: x,
            top: y - 15,
            right: x + width,
            bottom: y + 15,
        };
        unsafe {
            SetTextColor(self.0, color);
            SelectObject(self.0, font);
            DrawTextW(
                self.0,
                s.as_ptr(),
                s.len() as i32,
                &mut area,
                DT_SINGLELINE
                    | DT_VCENTER
                    | DT_END_ELLIPSIS
                    | DT_NOPREFIX
                    | if right { DT_RIGHT } else { 0 },
            );
        }
    }
    fn underline_matches(&self, s: &str, q: &str, font: HFONT, y: i32, accent: u32) {
        let lower = s.to_ascii_lowercase();
        let width = |part: &str| {
            let chars: Vec<_> = part.encode_utf16().collect();
            let mut size = SIZE::default();
            unsafe {
                GetTextExtentPoint32W(self.0, chars.as_ptr(), chars.len() as i32, &mut size);
            }
            size.cx
        };
        unsafe {
            SelectObject(self.0, font);
        }
        for term in terms(q) {
            if let Some(start) = lower.find(&term.to_ascii_lowercase()) {
                let left = width(&s[..start]);
                let right = width(&s[..start + term.len()]).min(298);
                if left < right {
                    self.fill(50 + left, y + 23, right - left, 2, accent);
                }
            }
        }
    }
}

pub fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dest = BeginPaint(hwnd, &mut ps);
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let (w, h) = (rect.right, rect.bottom);
        let dc = CreateCompatibleDC(dest);
        let acrylic = VIEW.with_borrow(|view| view.acrylic);
        let mut pixels = null_mut();
        let bmp = if acrylic {
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            CreateDIBSection(dest, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0)
        } else {
            CreateCompatibleBitmap(dest, w, h)
        };
        if dc.is_null() || bmp.is_null() {
            DeleteObject(bmp);
            DeleteDC(dc);
            EndPaint(hwnd, &ps);
            return;
        }
        let old = SelectObject(dc, bmp);
        SetMapMode(dc, MM_ANISOTROPIC);
        SetWindowExtEx(dc, WIDTH, HEIGHT, null_mut());
        SetViewportExtEx(dc, w, h, null_mut());
        SetBkMode(dc, TRANSPARENT as i32);
        VIEW.with_borrow(|v| v.render(dc));
        if !pixels.is_null() {
            GdiFlush();
            let color = theme::current().surface.swap_bytes() >> 8;
            let preview = VIEW.with_borrow(|v| v.preview.is_some());
            // Clear the flat surface for DWM and preserve the text, controls and image pixels.
            for pixel in
                std::slice::from_raw_parts_mut(pixels.cast::<u32>(), (w as usize) * (h as usize))
            {
                let rgb = *pixel & 0x00ffffff;
                *pixel = if rgb == color && !preview {
                    0
                } else {
                    rgb | 0xff000000
                };
            }
        }
        SetMapMode(dc, MM_TEXT);
        BitBlt(dest, 0, 0, w, h, dc, 0, 0, SRCCOPY);
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
        EndPaint(hwnd, &ps);
    }
}
