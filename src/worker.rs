use crate::screenshots::{self, Snapshot};
use crate::semantic;
use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use klip::store::{Clip, Hit, Reader, Writer, now};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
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
pub const SEMANTIC: u32 = WM_APP + 6;
pub const MODEL_UNAVAILABLE: u32 = WM_APP + 7;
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
    Ocr(i64, i64, Option<String>, u64, Sender<bool>),
    Pin(i64),
    Delete(i64),
    Used(i64, bool),
    Clear { include_pinned: bool, at: i64 },
    Embeddings(Vec<(i64, i64, semantic::Vector)>, Sender<bool>),
    Reindex(Sender<bool>),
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
    controls: Arc<Controls>,
    ocr_changed: Sender<()>,
    stop_images: Sender<()>,
    image_worker: Option<thread::JoinHandle<()>>,
    requests: Arc<Latest<Option<Request>>>,
    pub answers: Arc<Latest<Answer>>,
    writer: Option<thread::JoinHandle<()>>,
    reader: Option<thread::JoinHandle<()>>,
    pub semantic: Option<SemanticWorker>,
    export_db: PathBuf,
    export: Option<thread::JoinHandle<Result<u64>>>,
    rebuild: Option<Receiver<bool>>,
}

struct Controls {
    // Bit zero is enabled. Increment on every change to invalidate in-flight OCR.
    ocr: AtomicU64,
    keep_warm: AtomicBool,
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

type SemanticQuery = Option<(u64, String)>;
type SemanticResult = (u64, Vec<Hit>);

pub struct SemanticWorker {
    requests: Arc<Latest<SemanticQuery>>,
    pub answers: Arc<Latest<SemanticResult>>,
    stop: Sender<()>,
    join: Option<thread::JoinHandle<()>>,
}

impl SemanticWorker {
    fn start(
        db: Reader,
        assets: std::path::PathBuf,
        writer: Sender<Change>,
        wake: Wake,
        controls: Arc<Controls>,
    ) -> Result<Self> {
        let requests = Arc::new(Latest::new());
        let answers = Arc::new(Latest::new());
        let input = requests.clone();
        let output = answers.clone();
        let (stop, done) = bounded(1);
        let join = thread::Builder::new()
            .name("semantic".into())
            .spawn(move || {
                semantic_loop(db, assets, input, output, done, (writer, wake), controls)
            })?;
        Ok(Self {
            requests,
            answers,
            stop,
            join: Some(join),
        })
    }

    pub fn request(&self, query: SemanticQuery) {
        self.requests.replace(query);
    }
}

impl Drop for SemanticWorker {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn semantic_loop(
    db: Reader,
    assets: PathBuf,
    input: Arc<Latest<SemanticQuery>>,
    output: Arc<Latest<SemanticResult>>,
    stop: Receiver<()>,
    (writer, wake): (Sender<Change>, Wake),
    controls: Arc<Controls>,
) {
    let mut engine = None;
    let mut vectors = semantic::VectorCache::default();
    let mut last_search = Instant::now();
    let mut last_used = Instant::now();
    let mut notified = false;
    let mut indexed = false;
    let mut wait = Duration::from_millis(150);
    loop {
        crossbeam_channel::select_biased! {
            recv(stop) -> _ => return,
            recv(input.receive) -> request => {
                let Ok(Some((generation,query)))=request else{continue};
                let rows=(||->Result<_>{
                    let model=load_engine(&mut engine,&assets)?;
                    last_used=Instant::now();
                    let embedding=model.embed(&query)?;
                    last_search=Instant::now();
                    vectors.matches(&db,&embedding,||!input.receive.is_empty())
                })();
                if rows.is_err() && !notified {wake.post(MODEL_UNAVAILABLE);notified=true;}
                if input.receive.is_empty(){
                    output.replace((generation,rows.unwrap_or_default()));
                    wake.post(SEMANTIC);
                }
            }
            default(wait) => {
                wait=Duration::from_secs(1);
                if last_search.elapsed()>=Duration::from_secs(20){vectors.clear();}
                let jobs=match db.pending_embeddings(32) {
                    Ok(jobs)=>jobs,
                    Err(_)=>{wake.post(FAILED);continue}
                };
                if jobs.is_empty() {
                    if std::mem::take(&mut indexed) {wake.post(CHANGED);}
                    if controls.keep_warm.load(Ordering::Relaxed) {
                        if load_engine(&mut engine, &assets).is_err() {
                            if !notified {wake.post(MODEL_UNAVAILABLE);notified=true;}
                            wait=Duration::from_secs(15);
                        }
                    } else if last_used.elapsed()>=Duration::from_secs(60) {
                        engine=None;
                    }
                    continue
                }
                let vectors=load_engine(&mut engine,&assets).and_then(|model|model.embed_batch(jobs.iter().map(|(_,_,text)|text.as_str())));
                let Ok(vectors)=vectors else {
                    if !notified {wake.post(MODEL_UNAVAILABLE);notified=true;}
                    wait=Duration::from_secs(15);
                    continue
                };
                let batch=jobs.into_iter().zip(vectors).map(|((id,revision,_),vector)|(id,revision,vector)).collect();
                last_used=Instant::now();
                let (ack,saved)=bounded(1);
                crossbeam_channel::select_biased! {
                    recv(stop) -> _ => return,
                    send(writer, Change::Embeddings(batch,ack)) -> result => {
                        if result.is_err(){return}
                    }
                }
                if saved.recv().unwrap_or(false) {
                    indexed=true;
                    wait=Duration::ZERO;
                }
            }
        }
    }
}

fn load_engine<'a>(
    engine: &'a mut Option<semantic::Engine>,
    assets: &Path,
) -> Result<&'a mut semantic::Engine> {
    if engine.is_none() {
        *engine = Some(semantic::Engine::open(assets)?);
    }
    Ok(engine.as_mut().unwrap())
}

fn writer_loop(db: Writer, rx: Receiver<Change>, wake: Wake, controls: Arc<Controls>) {
    let mut last_prune = Instant::now();
    let mut dirty = true;
    let mut writes = 0;
    let mut cleared_through = i64::MIN;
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
            let visible = !matches!(job, Change::Used(..) | Change::Embeddings(..));
            let result = match job {
                Change::Capture(item, t) => {
                    if t <= cleared_through {
                        continue;
                    }
                    writes += 1;
                    db.add(&item, t)
                }
                Change::Screenshot(image, source, time, ack) => {
                    if time <= cleared_through {
                        let _ = ack.send(false);
                        continue;
                    }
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
                Change::Ocr(id, state, text, policy, ack) => {
                    if controls.ocr.load(Ordering::Acquire) != policy {
                        let _ = ack.send(false);
                        continue;
                    }
                    let result = db.finish_ocr(id, state, text.as_deref());
                    let _ = ack.send(result.is_ok());
                    result
                }
                Change::Pin(id) => db.pin(id),
                Change::Delete(id) => db.delete(id),
                Change::Used(id, paste) => db.used(id, paste),
                Change::Clear { include_pinned, at } => {
                    db.clear(include_pinned).map(|()| cleared_through = at)
                }
                Change::Embeddings(batch, ack) => {
                    let result = db.save_embeddings(
                        semantic::MODEL,
                        batch
                            .iter()
                            .map(|(id, revision, vector)| (*id, *revision, vector)),
                    );
                    let _ = ack.send(result.is_ok());
                    result
                }
                Change::Reindex(done) => {
                    let _ = done.send(db.rebuild_search().is_ok());
                    dirty = true;
                    continue;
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
    changed: Receiver<()>,
    writer: Sender<Change>,
    wake: Wake,
    controls: Arc<Controls>,
) {
    let apartment = screenshots::Apartment::initialize().ok();
    let mut engine = None;
    let mut warned = false;
    let mut pending = true;
    loop {
        if stop.try_recv().is_ok() {
            break;
        }
        let policy = controls.ocr.load(Ordering::Acquire);
        let enabled = policy & 1 != 0;
        if !enabled {
            engine = None;
        }
        crossbeam_channel::select_biased! {
            recv(stop) -> _ => break,
            recv(changed) -> _ => pending=true,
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
            default(if enabled && pending {Duration::ZERO} else {Duration::from_secs(30)}) => {
                if !enabled || controls.ocr.load(Ordering::Acquire) != policy {continue}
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
                        if writer.send(Change::Ocr(id,state,text,policy,ack)).is_err(){break}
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
    #[cfg(test)]
    pub fn start(path: &Path, db: Writer, wake: Wake) -> Result<Self> {
        Self::start_configured(path, db, wake, true, false)
    }

    pub fn start_configured(
        path: &Path,
        db: Writer,
        wake: Wake,
        ocr_enabled: bool,
        keep_warm: bool,
    ) -> Result<Self> {
        let read = Reader::open(path)?;
        let ocr_read = Reader::open(path)?;
        let requests = Arc::new(Latest::<Option<Request>>::new());
        let answers = Arc::new(Latest::new());
        let input = requests.clone();
        let output = answers.clone();
        let (write, rx) = bounded(8);
        let controls = Arc::new(Controls {
            ocr: AtomicU64::new(u64::from(ocr_enabled)),
            keep_warm: AtomicBool::new(keep_warm),
        });
        let writer_controls = controls.clone();
        let writer = thread::Builder::new()
            .name("history".into())
            .spawn(move || writer_loop(db, rx, wake, writer_controls))?;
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
        let (ocr_changed, changed) = bounded(1);
        let image_writer = write.clone();
        let image_controls = controls.clone();
        let image_worker = thread::Builder::new()
            .name("screenshots".into())
            .spawn(move || {
                image_loop(
                    ocr_read,
                    incoming,
                    stop,
                    changed,
                    image_writer,
                    wake,
                    image_controls,
                )
            })?;
        let semantic = if let Some(assets) = path.parent().and_then(semantic::find_assets) {
            Some(SemanticWorker::start(
                Reader::open(path)?,
                assets,
                write.clone(),
                wake,
                controls.clone(),
            )?)
        } else {
            None
        };
        Ok(Self {
            semantic,
            write,
            images,
            controls,
            ocr_changed,
            stop_images,
            image_worker: Some(image_worker),
            requests,
            answers,
            writer: Some(writer),
            reader: Some(reader),
            export_db: path.to_owned(),
            export: None,
            rebuild: None,
        })
    }
    pub fn ocr_enabled(&self) -> bool {
        self.controls.ocr.load(Ordering::Acquire) & 1 != 0
    }
    pub fn keep_warm(&self) -> bool {
        self.controls.keep_warm.load(Ordering::Relaxed)
    }
    pub fn configure(&self, ocr_enabled: bool, keep_warm: bool) {
        if self.ocr_enabled() != ocr_enabled {
            self.controls.ocr.fetch_add(1, Ordering::AcqRel);
            let _ = self.ocr_changed.try_send(());
        }
        self.controls.keep_warm.store(keep_warm, Ordering::Relaxed);
    }
    pub fn exporting(&self) -> bool {
        self.export.is_some()
    }
    pub fn export(&mut self, destination: PathBuf) -> Result<()> {
        anyhow::ensure!(!self.exporting(), "An export is already running");
        let db = self.export_db.clone();
        self.export = Some(
            thread::Builder::new()
                .name("export".into())
                .spawn(move || Reader::open(&db)?.export_history(&destination))?,
        );
        Ok(())
    }
    pub fn take_export(&mut self) -> Option<Result<u64>> {
        self.export
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
            .then(|| self.finish_export())
    }
    fn finish_export(&mut self) -> Result<u64> {
        self.export
            .take()
            .ok_or_else(|| anyhow::anyhow!("No export is running"))?
            .join()
            .map_err(|_| anyhow::anyhow!("The export worker stopped"))?
    }
    pub fn rebuilding(&self) -> bool {
        self.rebuild.is_some()
    }
    pub fn reindex(&mut self) -> Result<()> {
        anyhow::ensure!(!self.rebuilding(), "The search index is already rebuilding");
        let (ack, done) = bounded(1);
        self.write
            .try_send(Change::Reindex(ack))
            .map_err(|_| anyhow::anyhow!("History is busy"))?;
        self.rebuild = Some(done);
        Ok(())
    }
    pub fn take_reindex(&mut self) -> Option<bool> {
        use crossbeam_channel::TryRecvError;
        let success = match self.rebuild.as_ref()?.try_recv() {
            Ok(success) => success,
            Err(TryRecvError::Disconnected) => false,
            Err(TryRecvError::Empty) => return None,
        };
        self.rebuild = None;
        Some(success)
    }
    pub fn request(&self, req: Request) {
        self.requests.replace(Some(req))
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        if self.exporting() {
            let _ = self.finish_export();
        }
        self.semantic.take();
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
