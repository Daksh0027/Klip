use crate::screenshots::{self, Snapshot};
use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use klip::store::{Clip, Hit, Reader, Writer, now};
use std::{
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const CHANGED: u32 = WM_APP + 1;
pub const FAILED: u32 = WM_APP + 2;
pub const ANSWER: u32 = WM_APP + 3;
pub const LOSS: u32 = WM_APP + 4;
pub const OCR_UNAVAILABLE: u32 = WM_APP + 5;
#[derive(Copy, Clone)]
pub struct Wake(pub isize);
impl Wake {
    fn post(self, id: u32) {
        if self.0 != 0 {
            unsafe {
                PostMessageW(self.0 as HWND, id, 0, 0);
            }
        }
    }
    pub fn loss(self) {
        self.post(LOSS)
    }
}

pub enum Change {
    Capture(Clip, i64),
    Screenshot(screenshots::Prepared, Option<String>, i64, Sender<bool>),
    Ocr(i64, i64, Option<String>, Sender<bool>),
    Pin(i64),
    Delete(i64),
    Used(i64, bool),
    Clear,
    Stop,
}
pub enum Request {
    Search(u64, String),
    Fetch(u64, i64, bool),
    Preview(u64, i64),
}
pub enum Payload {
    Text(String),
    Image { png: Vec<u8>, dib: Vec<u8> },
}
pub enum Answer {
    Results(u64, Vec<Hit>),
    Content(u64, i64, Option<Payload>),
    Preview(u64, Option<crate::view::Preview>),
    Failure(u64),
}
pub struct Workers {
    pub write: Sender<Change>,
    pub images: Sender<(Snapshot, i64)>,
    stop_images: Sender<()>,
    image_worker: Option<thread::JoinHandle<()>>,
    requests: Arc<Latest<Option<Request>>>,
    pub answers: Arc<Latest<Answer>>,
    writer: Option<thread::JoinHandle<()>>,
    reader: Option<thread::JoinHandle<()>>,
}

// Each direction has one producer. Replace a stale queued request or result
// instead of making the UI wait for a slow prefix query.
pub struct Latest<T> {
    send: Sender<T>,
    receive: Receiver<T>,
}
impl<T> Latest<T> {
    fn new() -> Self {
        let (send, receive) = bounded(1);
        Self { send, receive }
    }
    fn replace(&self, msg: T) {
        let _ = self.receive.try_recv();
        let _ = self.send.try_send(msg);
    }
    pub fn take(&self) -> Option<T> {
        self.receive.try_recv().ok()
    }
}

fn writer_loop(db: Writer, rx: Receiver<Change>, wake: Wake) {
    let mut last_prune = Instant::now();
    let mut dirty = true;
    let mut writes = 0;
    if db.prune(now()).is_err() {
        wake.post(FAILED);
    }
    loop {
        let job = match rx.recv_timeout(if dirty {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(3600)
        }) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => None,
        };
        if let Some(job) = job {
            let visible = !matches!(job, Change::Used(..));
            let result = match job {
                Change::Capture(item, t) => {
                    writes += 1;
                    db.add(&item, t)
                }
                Change::Screenshot(image, source, time, ack) => {
                    writes += 1;
                    let result = db.add_screenshot(
                        &image.hash,
                        &image.png,
                        &image.thumbnail,
                        source.as_deref(),
                        time,
                    );
                    let _ = ack.send(result.is_ok());
                    result
                }
                Change::Ocr(id, state, text, ack) => {
                    let result = db.finish_ocr(id, state, text.as_deref());
                    let _ = ack.send(result.is_ok());
                    result
                }
                Change::Pin(id) => db.pin(id),
                Change::Delete(id) => db.delete(id),
                Change::Used(id, paste) => db.used(id, paste),
                Change::Clear => {
                    db.0.execute_batch("DELETE FROM items WHERE pinned=0")
                        .map_err(Into::into)
                }
                Change::Stop => break,
            };
            if result.is_err() {
                wake.post(FAILED)
            } else if visible {
                wake.post(CHANGED)
            }
            dirty = true;
        } else if dirty {
            dirty =
                db.0.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    r.get::<_, i32>(0)
                })
                .unwrap_or(1)
                    != 0;
            let _ = db.0.execute_batch("PRAGMA shrink_memory");
        }
        if writes >= 500 || last_prune.elapsed() >= Duration::from_secs(86400) {
            if db.prune(now()).is_err() {
                wake.post(FAILED)
            }
            writes = 0;
            last_prune = Instant::now();
            dirty = true;
        }
    }
}

fn image_loop(
    db: Reader,
    incoming: Receiver<(Snapshot, i64)>,
    stop: Receiver<()>,
    writer: Sender<Change>,
    wake: Wake,
) {
    let apartment = screenshots::Apartment::initialize().ok();
    let mut engine = None;
    let mut warned = false;
    let mut pending = true;
    loop {
        if stop.try_recv().is_ok() {
            break;
        }
        crossbeam_channel::select_biased! {
            recv(stop) -> _ => break,
            recv(incoming) -> input => {
                let Ok((raw,time))=input else{break};
                match screenshots::decode(&raw.bytes,raw.png).and_then(|pixels|screenshots::encode(&pixels)) {
                    Ok(image)=>{
                        let (ack,committed)=bounded(1);
                        if writer.send(Change::Screenshot(image,raw.source,time,ack)).is_err(){break}
                        pending |= committed.recv().unwrap_or(false);
                    }
                    Err(_)=>wake.loss(),
                }
            }
            default(if pending {Duration::ZERO} else {Duration::from_secs(30)}) => {
                match db.pending_screenshot() {
                    Ok(Some((id,png)))=>{
                        if engine.is_none() && apartment.is_some() {
                            engine=screenshots::Recognizer::new().ok();
                        }
                        let (state,text)=if let Some(engine)=&engine {
                            match screenshots::decode(&png,true).and_then(|image|engine.text(image)){
                                Ok(text)=>(1,Some(text)),
                                Err(_)=>(2,None),
                            }
                        }else {
                            if !warned {wake.post(OCR_UNAVAILABLE);warned=true;}
                            (3,None)
                        };
                        let (ack,done)=bounded(1);
                        if writer.send(Change::Ocr(id,state,text,ack)).is_err(){break}
                        pending=done.recv().unwrap_or(false);
                    }
                    Ok(None)=>pending=false,
                    Err(_)=>{wake.post(FAILED);pending=false;}
                }
            }
        }
    }
}

fn fetch(read: &Reader, id: i64, plain: bool) -> Result<Option<Payload>> {
    if !plain && let Some(png) = read.screenshot(id)? {
        let dib = screenshots::dib(&screenshots::decode(&png, true)?);
        return Ok(Some(Payload::Image { png, dib }));
    }
    Ok(read.recognized_text(id)?.map(Payload::Text))
}

impl Workers {
    pub fn start(path: &Path, db: Writer, wake: Wake) -> Result<Self> {
        let read = Reader::open(path)?;
        let ocr_read = Reader::open(path)?;
        let requests = Arc::new(Latest::<Option<Request>>::new());
        let answers = Arc::new(Latest::new());
        let input = requests.clone();
        let output = answers.clone();
        let (write, rx) = bounded(8);
        let writer = thread::Builder::new()
            .name("history".into())
            .spawn(move || writer_loop(db, rx, wake))?;
        let reader = thread::Builder::new()
            .name("search".into())
            .spawn(move || {
                while let Ok(Some(req)) = input.receive.recv() {
                    let answer = match req {
                        Request::Search(n, q) => read
                            .search(&q)
                            .map(|rows| Answer::Results(n, rows))
                            .unwrap_or(Answer::Failure(n)),
                        Request::Fetch(n, id, plain) => fetch(&read, id, plain)
                            .map(|content| Answer::Content(n, id, content))
                            .unwrap_or(Answer::Failure(n)),
                        Request::Preview(n, id) => read
                            .screenshot(id)
                            .and_then(|png| {
                                png.map(|png| {
                                    let img = screenshots::decode(&png, true)?;
                                    let img = image::DynamicImage::ImageRgba8(img)
                                        .thumbnail((crate::view::WIDTH - 28) as u32, 296)
                                        .into_rgba8();
                                    let (width, height) = img.dimensions();
                                    Ok(crate::view::Preview {
                                        width: width as i32,
                                        height: height as i32,
                                        pixels: screenshots::bgra(img),
                                    })
                                })
                                .transpose()
                            })
                            .map(|preview| Answer::Preview(n, preview))
                            .unwrap_or(Answer::Failure(n)),
                    };
                    output.replace(answer);
                    wake.post(ANSWER);
                }
            })?;
        let (images, incoming) = bounded(1);
        let (stop_images, stop) = bounded(1);
        let image_writer = write.clone();
        let image_worker = thread::Builder::new()
            .name("screenshots".into())
            .spawn(move || image_loop(ocr_read, incoming, stop, image_writer, wake))?;
        Ok(Self {
            write,
            images,
            stop_images,
            image_worker: Some(image_worker),
            requests,
            answers,
            writer: Some(writer),
            reader: Some(reader),
        })
    }
    pub fn request(&self, req: Request) {
        self.requests.replace(Some(req))
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        let _ = self.stop_images.try_send(());
        if let Some(handle) = self.image_worker.take() {
            let _ = handle.join();
        }
        self.requests.replace(None);
        let _ = self.write.send(Change::Stop);
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}
