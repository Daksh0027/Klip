//! All clipboard handles are borrowed only while OpenClipboard is held.
//! The listener never calls SQLite or waits for queue capacity.
use crate::screenshots;
use crate::worker::{Change, Wake};
use anyhow::{Result, ensure};
use crossbeam_channel::{Sender, bounded};
use klip::store::{Clip, Kind, MAX_BYTES, now};
use std::{
    path::Path,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{DataExchange::*, Memory::*, Threading::*},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

const UNICODE: u32 = 13;
const FILES: u32 = 15;
const DIB: u32 = 8;
const DIBV5: u32 = 17;
const MAX_RAW: usize = 2 * MAX_BYTES + 64;

#[derive(Clone, Copy)]
pub struct Formats {
    exclude: u32,
    history: u32,
    cloud: u32,
    own: u32,
    png: u32,
}
impl Formats {
    pub fn register() -> Result<Self> {
        unsafe {
            let f = Self {
                exclude: RegisterClipboardFormatW(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )),
                history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                own: RegisterClipboardFormatW(w!("Klip.Replay.v1")),
                png: RegisterClipboardFormatW(w!("PNG")),
            };
            ensure!(
                ![f.exclude, f.history, f.cloud, f.own, f.png].contains(&0),
                "Cannot register privacy formats"
            );
            Ok(f)
        }
    }
}

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Skip {
    Busy,
    Oversize,
    Malformed,
    Excluded,
    Full,
    Unsupported,
}
#[derive(Default)]
pub struct Counts {
    pub busy: AtomicU64,
    pub oversize: AtomicU64,
    pub malformed: AtomicU64,
    pub excluded: AtomicU64,
    pub full: AtomicU64,
}
impl Counts {
    fn record(&self, why: Skip, wake: Wake) {
        let counter = match why {
            Skip::Busy => &self.busy,
            Skip::Oversize => &self.oversize,
            Skip::Malformed => &self.malformed,
            Skip::Excluded => &self.excluded,
            Skip::Full => &self.full,
            Skip::Unsupported => return,
        };
        let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
        if (why == Skip::Full && n == 1) || (why != Skip::Excluded && n.is_multiple_of(10)) {
            wake.loss();
        }
    }
}

type Read<T> = std::result::Result<T, Skip>;

fn available(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

// GetClipboardData may invoke delayed rendering. Copy, unlock and leave
// validation/UTF conversion to owned memory outside the clipboard lock.
fn bytes(_token: &Open, format: u32, limit: usize) -> Read<Vec<u8>> {
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return Err(Skip::Malformed);
        }
        let len = GlobalSize(handle);
        if len == 0 {
            return Err(Skip::Malformed);
        }
        if len > limit {
            return Err(Skip::Oversize);
        }
        let ptr = GlobalLock(handle).cast::<u8>();
        if ptr.is_null() {
            return Err(Skip::Malformed);
        }
        let data = std::slice::from_raw_parts(ptr, len).to_vec();
        GlobalUnlock(handle);
        Ok(data)
    }
}

enum Capture {
    Text(Clip),
    Image(screenshots::Snapshot),
}

fn snapshot(open: &Open, f: Formats, images: bool) -> Read<(u32, Vec<u8>, u32)> {
    if available(f.exclude) || available(f.own) {
        return Err(Skip::Excluded);
    }
    if available(f.history) {
        let flag = bytes(open, f.history, 64).map_err(|_| Skip::Excluded)?;
        if !flag.starts_with(&1u32.to_le_bytes()) {
            return Err(Skip::Excluded);
        }
    }
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(GetClipboardOwner(), &mut pid);
    }
    let formats = [UNICODE, FILES, f.png, DIBV5, DIB];
    let mut failure = Skip::Unsupported;
    for format in formats.into_iter().take(if images { 5 } else { 2 }) {
        if !available(format) {
            continue;
        }
        match bytes(
            open,
            format,
            if matches!(format, UNICODE | FILES) {
                MAX_RAW
            } else {
                screenshots::MAX_RAW
            },
        ) {
            Ok(raw) => return Ok((format, raw, pid)),
            Err(err) => failure = err,
        }
    }
    Err(failure)
}

fn decode(kind: Kind, data: &[u8]) -> Read<String> {
    let start = if kind == Kind::Files {
        // DROPFILES header and double-NUL terminated UTF-16 paths.
        if data.len() < 20 || data[16..20] == [0; 4] {
            return Err(Skip::Malformed);
        }
        let offset = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        if offset < 20 || !offset.is_multiple_of(2) || offset >= data.len() {
            return Err(Skip::Malformed);
        }
        offset
    } else {
        0
    };
    let mut words = Vec::new();
    let mut end = false;
    for pair in data[start..].chunks_exact(2) {
        let ch = u16::from_le_bytes([pair[0], pair[1]]);
        if ch == 0 && (kind == Kind::Text || words.last() == Some(&0)) {
            end = true;
            break;
        }
        words.push(ch);
    }
    if !end || words.is_empty() {
        return Err(Skip::Malformed);
    }
    if kind == Kind::Files {
        words.pop();
    }
    let mut text = String::from_utf16(&words).map_err(|_| Skip::Malformed)?;
    if kind == Kind::Files {
        text = text.replace('\0', "\r\n");
    }
    if text.is_empty() {
        return Err(Skip::Malformed);
    }
    if text.len() > MAX_BYTES {
        return Err(Skip::Oversize);
    }
    Ok(text)
}

fn source(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&path[..len as usize]);
        Some(Path::new(&full).file_name()?.to_string_lossy().into_owned())
    }
}

fn read(hwnd: HWND, f: Formats, last: &mut u32, images: bool) -> Read<Capture> {
    for attempt in 0..=5 {
        if attempt != 0 {
            thread::sleep(Duration::from_millis(10));
        }
        if unsafe { OpenClipboard(hwnd) } == 0 {
            continue;
        }
        let open = Open;
        #[cfg(test)]
        if unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(GetClipboardOwner(), &mut pid);
            pid != GetCurrentProcessId()
        } {
            return Err(Skip::Unsupported);
        }
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != 0 && *last == seq {
            return Err(Skip::Unsupported);
        }
        let data = snapshot(&open, f, images);
        *last = unsafe { GetClipboardSequenceNumber() };
        drop(open);
        let (format, raw, pid) = data?;
        let source = source(pid);
        return if matches!(format, UNICODE | FILES) {
            let kind = if format == UNICODE {
                Kind::Text
            } else {
                Kind::Files
            };
            Ok(Capture::Text(Clip {
                kind,
                text: decode(kind, &raw)?,
                source,
            }))
        } else {
            Ok(Capture::Image(screenshots::Snapshot {
                bytes: raw,
                png: format == f.png,
                source,
            }))
        };
    }
    Err(Skip::Busy)
}

pub struct Listener {
    thread: u32,
    join: Option<thread::JoinHandle<()>>,
    pub counts: Arc<Counts>,
}
impl Listener {
    pub fn start(
        f: Formats,
        writer: Sender<Change>,
        images: Option<Sender<(screenshots::Snapshot, i64)>>,
        wake: Wake,
    ) -> Result<Self> {
        let (init, ready) = bounded(1);
        let counts = Arc::new(Counts::default());
        let stats = counts.clone();
        let join = thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || unsafe {
                let hwnd = CreateWindowExW(
                    0,
                    w!("STATIC"),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    null_mut(),
                    null_mut(),
                    null(),
                );
                if hwnd.is_null() || AddClipboardFormatListener(hwnd) == 0 {
                    return;
                }
                let mut last = GetClipboardSequenceNumber();
                let _ = init.send(GetCurrentThreadId());
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    if msg.message == WM_CLIPBOARDUPDATE {
                        match read(hwnd, f, &mut last, images.is_some()) {
                            Ok(Capture::Text(clip)) => {
                                if writer.try_send(Change::Capture(clip, now())).is_err() {
                                    stats.record(Skip::Full, wake)
                                }
                            }
                            Ok(Capture::Image(image)) => {
                                if let Some(images) = &images
                                    && images.try_send((image, now())).is_err()
                                {
                                    stats.record(Skip::Full, wake);
                                }
                            }
                            Err(e) => stats.record(e, wake),
                        }
                    } else {
                        DispatchMessageW(&msg);
                    }
                }
                RemoveClipboardFormatListener(hwnd);
                DestroyWindow(hwnd);
            })?;
        let thread = ready
            .recv()
            .map_err(|_| anyhow::anyhow!("Clipboard notifications are unavailable"))?;
        Ok(Self {
            thread,
            join: Some(join),
            counts,
        })
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.thread, WM_QUIT, 0, 0);
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

// Ownership transfers to Windows only after a successful SetClipboardData.
struct Block(HGLOBAL);
impl Block {
    fn new(bytes: &[u8]) -> Result<Self> {
        unsafe {
            let block = Self(GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()));
            ensure!(!block.0.is_null(), "Clipboard allocation failed");
            let ptr = GlobalLock(block.0);
            ensure!(!ptr.is_null(), "Clipboard memory is unavailable");
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
            GlobalUnlock(block.0);
            Ok(block)
        }
    }
    fn publish(mut self, format: u32) -> Result<()> {
        ensure!(
            !unsafe { SetClipboardData(format, self.0) }.is_null(),
            "Clipboard write failed"
        );
        self.0 = null_mut();
        Ok(())
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}

pub fn write(hwnd: HWND, f: Formats, text: &str) -> Result<u32> {
    write_blocks(hwnd, f, [(UNICODE, Block::new(&utf16(text))?)])
}

pub fn write_image(hwnd: HWND, f: Formats, png: &[u8], dib: &[u8]) -> Result<u32> {
    write_blocks(
        hwnd,
        f,
        [(DIB, Block::new(dib)?), (f.png, Block::new(png)?)],
    )
}

fn write_blocks(
    hwnd: HWND,
    f: Formats,
    blocks: impl IntoIterator<Item = (u32, Block)>,
) -> Result<u32> {
    let marker = Block::new(&1u32.to_le_bytes())?;
    let history = Block::new(&[0; 4])?;
    let cloud = Block::new(&[0; 4])?;
    unsafe {
        ensure!(OpenClipboard(hwnd) != 0, "Clipboard busy");
        let open = Open;
        ensure!(EmptyClipboard() != 0, "Cannot become clipboard owner");
        marker.publish(f.own)?;
        history.publish(f.history)?;
        cloud.publish(f.cloud)?;
        for (format, payload) in blocks {
            payload.publish(format)?;
        }
        // Closing can publish synthesized formats and advance the sequence.
        // Sample only after CloseClipboard, then check it again before input.
        drop(open);
        Ok(GetClipboardSequenceNumber())
    }
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(test)]
pub(crate) mod echo;
#[cfg(test)]
mod live;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_payloads_are_rejected() {
        assert_eq!(decode(Kind::Text, &[1, 0]), Err(Skip::Malformed));
        assert_eq!(decode(Kind::Text, &[0, 216, 0, 0]), Err(Skip::Malformed));
        let mut files = vec![0u8; 20];
        files[0] = 20;
        files[16] = 1;
        files.extend(utf16("C:\\one\0D:\\two\0"));
        assert_eq!(decode(Kind::Files, &files).unwrap(), "C:\\one\r\nD:\\two");
        files[0] = 255;
        assert_eq!(decode(Kind::Files, &files), Err(Skip::Malformed));
        assert_eq!(
            decode(Kind::Text, &utf16(&"x".repeat(MAX_BYTES + 1))),
            Err(Skip::Oversize)
        );
    }
}
