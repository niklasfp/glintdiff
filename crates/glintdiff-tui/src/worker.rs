//! The TUI's side of the background worker in `glintdiff_core::worker`: syntax tokens as the
//! terminal renderer draws them, plus a dedicated image preparation worker so decoding,
//! pixel-diffing, and protocol encoding never block Git reloads or file navigation and can
//! coalesce superseded resize requests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use glintdiff_core::ast::{SyntaxSpan, tokenize_lines};
use glintdiff_core::worker::{self, WorkerFrontend};

use crate::graphics::{CellSize, GraphicsProtocol, WindowGeometry};
use crate::preview::{
    ImageDecodeCache, ImageKey, ImageSource, PreparedImage, prepare, prepare_cached,
};

/// The TUI as a frontend of the shared worker.
#[derive(Debug)]
pub enum Tui {}

/// Decode an image, or compare two, and encode the result for the terminal's graphics
/// protocol.
#[derive(Debug)]
pub struct PrepareImage {
    pub key: ImageKey,
    pub source: ImageSource,
    pub cell: Option<CellSize>,
    pub protocol: GraphicsProtocol,
    pub background: [u8; 3],
}

/// The answer to a [`PrepareImage`].
#[derive(Debug)]
pub struct ImagePrepared {
    pub key: ImageKey,
    pub result: Result<PreparedImage, String>,
}

impl WorkerFrontend for Tui {
    type Syntax = Vec<Vec<SyntaxSpan>>;
    type Job = PrepareImage;
    type JobDone = ImagePrepared;

    const THREAD_NAME: &'static str = "glintdiff-tui-worker";
    const PEEK_CONTEXT: (u32, u32) = (5, 15);

    fn highlight(path: &str, text: &str) -> Self::Syntax {
        tokenize_lines(path, text)
    }

    fn run(job: PrepareImage) -> ImagePrepared {
        let PrepareImage {
            key,
            source,
            cell,
            protocol,
            background,
        } = job;
        let result = prepare(source, key.columns, key.rows, cell, protocol, background);
        ImagePrepared { key, result }
    }
}

/// Requests dispatched from the TUI runtime to the background worker.
pub type WorkerReq = worker::WorkerReq<Tui>;
/// Completed work sent back from the background worker.
pub type WorkerResp = worker::WorkerResp<Tui>;
/// Handle to the background worker thread.
pub type WorkerHandle = worker::WorkerHandle<Tui>;

/// One image preparation request submitted to [`ImageWorker`].
#[derive(Debug)]
pub struct ImageJob {
    pub key: ImageKey,
    pub source: ImageSource,
    pub window: Option<WindowGeometry>,
    pub protocol: GraphicsProtocol,
    pub background: [u8; 3],
    pub kitty_id: Option<u32>,
}

#[derive(Default)]
struct ImageQueue {
    jobs: VecDeque<ImageJob>,
    shutdown: bool,
}

/// Dedicated background worker for TUI image decoding, pixel comparison, and protocol encoding.
///
/// Running image work off the Git worker prevents slow decodes from stalling file navigation,
/// lets superseded resize or file-switch requests be dropped before running, and keeps a
/// single-file decoded/diff cache across resizes of the active file.
pub struct ImageWorker {
    queue: Arc<(Mutex<ImageQueue>, Condvar)>,
    latest_generation: Arc<AtomicU64>,
    rx: Receiver<ImagePrepared>,
    join: Option<thread::JoinHandle<()>>,
}

impl ImageWorker {
    /// Spawns the image worker thread. `notify` is set to `true` after every completed job so
    /// the event loop wakes promptly without waiting for a full idle poll tick.
    pub fn spawn(notify: Arc<AtomicBool>) -> Self {
        let queue = Arc::new((Mutex::new(ImageQueue::default()), Condvar::new()));
        let latest_generation = Arc::new(AtomicU64::new(0));
        let (tx, rx) = mpsc::channel::<ImagePrepared>();

        let q = Arc::clone(&queue);
        let gen_ref = Arc::clone(&latest_generation);
        let join = thread::Builder::new()
            .name("glintdiff-tui-images".to_string())
            .spawn(move || {
                let mut cache = ImageDecodeCache::default();
                loop {
                    let job = {
                        let (lock, cvar) = &*q;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.jobs.is_empty() && !guard.shutdown {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if guard.shutdown {
                            break;
                        }
                        guard.jobs.pop_front()
                    };
                    let Some(job) = job else {
                        continue;
                    };
                    let result = if job.key.generation < gen_ref.load(Ordering::Acquire) {
                        Err("superseded by a newer file load".to_string())
                    } else {
                        prepare_cached(
                            &mut cache,
                            job.key,
                            job.source,
                            job.window,
                            job.protocol,
                            job.background,
                            job.kitty_id,
                        )
                    };
                    let _ = tx.send(ImagePrepared {
                        key: job.key,
                        result,
                    });
                    notify.store(true, Ordering::Release);
                }
            })
            .expect("spawn the TUI image worker");

        Self {
            queue,
            latest_generation,
            rx,
            join: Some(join),
        }
    }

    /// Advances the active generation and immediately drops any queued jobs from older
    /// generations, returning their keys so the caller can clear tracking counts.
    pub fn set_generation(&self, generation: u64) -> Vec<ImageKey> {
        self.latest_generation.store(generation, Ordering::Release);
        let (lock, _) = &*self.queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut dropped = Vec::new();
        let mut kept = VecDeque::with_capacity(guard.jobs.len());
        while let Some(job) = guard.jobs.pop_front() {
            if job.key.generation < generation {
                dropped.push(job.key);
            } else {
                kept.push_back(job);
            }
        }
        guard.jobs = kept;
        dropped
    }

    /// Queues `job`, coalescing any pending queued job for the same `Picture` (e.g. from an
    /// earlier resize size) or an older generation. Returns the keys of any dropped queued jobs.
    pub fn submit(&self, job: ImageJob) -> Vec<ImageKey> {
        let (lock, cvar) = &*self.queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut dropped = Vec::new();
        let mut kept = VecDeque::with_capacity(guard.jobs.len() + 1);
        while let Some(existing) = guard.jobs.pop_front() {
            if existing.key.generation < job.key.generation
                || existing.key.picture == job.key.picture
            {
                dropped.push(existing.key);
            } else {
                kept.push_back(existing);
            }
        }
        kept.push_back(job);
        guard.jobs = kept;
        cvar.notify_one();
        dropped
    }

    /// Non-blocking poll for the next finished image preparation.
    pub fn try_recv(&self) -> Option<ImagePrepared> {
        self.rx.try_recv().ok()
    }
}

impl Drop for ImageWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.queue;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            guard.jobs.clear();
        }
        cvar.notify_all();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}
