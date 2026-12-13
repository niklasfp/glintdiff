//! Dedicated background thread and `AppState` integration for incremental, viewport-prioritized
//! syntax highlighting in `glintdiff-gui`.
//!
//! Uses `rune_kit::syntax::SyntaxSession` to lex documents up to [`MAX_HIGHLIGHT_BYTES`] (8 MiB)
//! in [`CHUNK_LINES`]-line chunks off the UI thread, emitting chunks overlapping the reader's
//! viewport first and expanding outward in the background. Switching files cancels the in-flight
//! run immediately via a lock-free sequence number so the old `SyntaxSession` and its linear
//! memory are dropped right away.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use glintdiff_core::FocusedFileView;
use glintdiff_core::store::DiffSide;
use glintdiff_core::worker::WorkerNotify;
use rune_kit::syntax::{Highlight, SessionConfig, StepBudget, SyntaxSession};

use crate::rows::{DiffRow, DiffRows};
use crate::syntax::{
    CAP_FALLBACK_SENTENCE, CHUNK_LINES, ChunkViewport, FileHighlights, MAX_FILE_TOKEN_CACHE_BYTES,
    MAX_HIGHLIGHT_BYTES, PackedChunk, next_chunk_to_emit, resolve_language, sanitize_lone_cr,
};
use crate::{AppState, DiffLayoutMode, MainViewMode};

/// Per-line byte ceiling passed to [`SessionConfig`]. Covers `MAX_LINE_DISPLAY_CHARS` (10,000
/// characters, up to 40 KiB of UTF-8) while keeping minified megabyte lines plain without losing
/// downstream multiline lexer state.
const MAX_HIGHLIGHT_LINE_BYTES: usize = 40 * 1024;

/// Lexer step budget between cancellation and viewport-preemption checks on the background thread.
const LEX_STEP_LINES: usize = 1024;
const LEX_STEP_BYTES: usize = 128 * 1024;

/// Maximum off-screen chunks coalesced into one channel message so background completion does not
/// wake the UI thread hundreds of times.
const BG_BATCH_CHUNKS: usize = 8;
const BG_BATCH_INTERVAL: Duration = Duration::from_millis(4);

/// Bounded capacity (in batches) of the worker-to-UI channel so an unpolled window cannot queue
/// unbounded token batches outside the cache budget.
const BATCH_CHANNEL_CAPACITY: usize = 32;

/// Overscan lines added around the visible viewport when prioritizing chunks.
const VIEWPORT_OVERSCAN_LINES: usize = 16;

/// Half-window of lines/rows around `active_diff_cursor` always included in the viewport set so
/// programmatic jumps highlight and repaint even when Rune skips an `on_visible_rows` report.
const CURSOR_WINDOW_LINES: usize = 32;
const CURSOR_WINDOW_DIFF_ROWS: usize = 24;

/// Which document a highlight chunk belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HighlightSide {
    Old,
    New,
    Source,
}

/// One document side queued for incremental highlighting.
#[derive(Clone, Debug)]
pub struct HighlightSideJob {
    pub side: HighlightSide,
    pub text: String,
    /// Initial visible chunk set to highlight first.
    pub viewport: ChunkViewport,
}

/// A highlighting job for the currently displayed file (Source view or Diff view).
#[derive(Clone, Debug)]
pub struct HighlightJob {
    pub seq: u64,
    pub lang: String,
    pub sides: Vec<HighlightSideJob>,
}

/// A batch of compact [`PackedChunk`]s produced on the background thread.
#[derive(Debug)]
pub struct HighlightBatch {
    pub seq: u64,
    pub side: HighlightSide,
    pub chunks: Vec<(usize, PackedChunk)>,
    /// Total chunks in `side`'s document once known (`0` if empty/unknown).
    pub total_chunks: usize,
    /// `true` once `side` itself has finished emitting all chunks.
    pub side_done: bool,
    /// `true` once every side of `seq` has finished emitting all chunks.
    pub done: bool,
}

/// Result of non-blocking [`HighlightRun::poll`].
#[derive(Debug)]
pub struct PollOutcome {
    pub batches: Vec<HighlightBatch>,
    /// `true` if the background thread exited unexpectedly and should be respawned on next use.
    pub disconnected: bool,
}

#[derive(Clone, Debug)]
struct ViewportUpdate {
    seq: u64,
    old: Option<ChunkViewport>,
    new_or_source: Option<ChunkViewport>,
}

#[derive(Default)]
struct RunControl {
    pending_job: Option<HighlightJob>,
    viewport: Option<ViewportUpdate>,
    shutdown: bool,
}

/// Handle to the single long-lived background syntax highlighting thread (`glintdiff-gui-syntax`).
///
/// At most one job runs at a time; starting a new job or calling [`Self::cancel`] updates
/// `active_seq` atomically and drains stale queued batches so the worker aborts its current
/// `SyntaxSession` between bounded steps and drops its linear memory immediately.
pub struct HighlightRun {
    active_seq: Arc<AtomicU64>,
    control: Arc<(Mutex<RunControl>, Condvar)>,
    rx: Receiver<HighlightBatch>,
    notify: Arc<OnceLock<WorkerNotify>>,
}

impl std::fmt::Debug for HighlightRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HighlightRun")
            .field("active_seq", &self.active_seq.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl HighlightRun {
    /// Spawns the background syntax highlighting thread.
    pub fn start(notify: Option<WorkerNotify>) -> Self {
        let active_seq = Arc::new(AtomicU64::new(0));
        let control = Arc::new((Mutex::new(RunControl::default()), Condvar::new()));
        let (tx, rx) = mpsc::sync_channel(BATCH_CHANNEL_CAPACITY);
        let notify_slot: Arc<OnceLock<WorkerNotify>> = Arc::new(OnceLock::new());
        if let Some(waker) = notify {
            let _ = notify_slot.set(waker);
        }

        let seq_worker = Arc::clone(&active_seq);
        let control_worker = Arc::clone(&control);
        let notify_worker = Arc::clone(&notify_slot);

        let _ = thread::Builder::new()
            .name("glintdiff-gui-syntax".to_string())
            .spawn(move || {
                worker_loop(&seq_worker, &control_worker, &tx, &notify_worker);
            });

        Self {
            active_seq,
            control,
            rx,
            notify: notify_slot,
        }
    }

    /// Registers the window waker called after each emitted batch. Takes effect once.
    pub fn set_notify(&self, waker: WorkerNotify) {
        let _ = self.notify.set(waker);
    }

    /// Starts `job`, immediately cancelling any earlier job and draining stale queued batches.
    pub fn request(&self, job: HighlightJob) {
        self.active_seq.store(job.seq, Ordering::Release);
        while self.rx.try_recv().is_ok() {}
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            guard.pending_job = Some(job);
            guard.viewport = None;
            cvar.notify_one();
        }
    }

    /// Cancels any running or queued job by advancing the active sequence number.
    pub fn cancel(&self, next_seq: u64) {
        self.active_seq.store(next_seq, Ordering::Release);
        while self.rx.try_recv().is_ok() {}
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            guard.pending_job = None;
            guard.viewport = None;
            cvar.notify_one();
        }
    }

    /// Updates the reader's visible chunk set(s) for the running job `seq` without restarting it.
    pub fn update_viewport(
        &self,
        seq: u64,
        old: Option<ChunkViewport>,
        new_or_source: Option<ChunkViewport>,
    ) {
        if self.active_seq.load(Ordering::Acquire) != seq {
            return;
        }
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            guard.viewport = Some(ViewportUpdate {
                seq,
                old,
                new_or_source,
            });
            cvar.notify_one();
        }
    }

    /// Non-blocking drain of every batch that has arrived so far, reporting thread disconnection.
    pub fn poll(&self) -> PollOutcome {
        let mut batches = Vec::new();
        let mut disconnected = false;
        loop {
            match self.rx.try_recv() {
                Ok(batch) => batches.push(batch),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        PollOutcome {
            batches,
            disconnected,
        }
    }

    /// Blocking wait for the next batch (used in synchronous headless/scene/test mode).
    pub fn recv(&self) -> Option<HighlightBatch> {
        self.rx.recv().ok()
    }
}

impl Drop for HighlightRun {
    fn drop(&mut self) {
        self.active_seq.fetch_add(1, Ordering::Release);
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            guard.pending_job = None;
            guard.viewport = None;
            cvar.notify_all();
        }
    }
}

struct SideWorker {
    side: HighlightSide,
    pending_text: Option<String>,
    session: Option<SyntaxSession>,
    line_count: usize,
    total_chunks: usize,
    emitted: Vec<bool>,
    remaining: usize,
    viewport: ChunkViewport,
    initialized: bool,
}

impl SideWorker {
    fn new(job: HighlightSideJob) -> Self {
        Self {
            side: job.side,
            pending_text: Some(job.text),
            session: None,
            line_count: 0,
            total_chunks: 0,
            emitted: Vec::new(),
            remaining: 0,
            viewport: job.viewport,
            initialized: false,
        }
    }

    fn has_work(&self) -> bool {
        !self.initialized || self.remaining > 0
    }

    fn ensure_session(&mut self, lang: &str) -> &mut SyntaxSession {
        if !self.initialized {
            let mut text = self.pending_text.take().unwrap_or_default();
            // Keep session line indices aligned with `SourceLines` and `glintdiff-core`'s diff,
            // which split on `\n` only (`SyntaxSession` would treat a lone `\r` as a line break).
            sanitize_lone_cr(&mut text);
            let config = SessionConfig::new().with_max_line_bytes(Some(MAX_HIGHLIGHT_LINE_BYTES));
            let session = SyntaxSession::with_config(Some(lang), &text, config);
            let line_count = session.line_count();
            let total_chunks = line_count.div_ceil(CHUNK_LINES);
            self.line_count = line_count;
            self.total_chunks = total_chunks;
            self.emitted = vec![false; total_chunks];
            self.remaining = total_chunks;
            self.session = Some(session);
            self.initialized = true;
        }
        self.session
            .as_mut()
            .expect("session initialized while remaining > 0")
    }

    fn finish_if_complete(&mut self) {
        if self.initialized && self.remaining == 0 {
            self.session = None;
        }
    }
}

fn worker_loop(
    active_seq: &AtomicU64,
    control: &(Mutex<RunControl>, Condvar),
    tx: &SyncSender<HighlightBatch>,
    notify: &OnceLock<WorkerNotify>,
) {
    let (lock, cvar) = control;
    loop {
        let job = {
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            while !guard.shutdown && guard.pending_job.is_none() {
                match cvar.wait(guard) {
                    Ok(g) => guard = g,
                    Err(_) => return,
                }
            }
            if guard.shutdown {
                return;
            }
            guard.pending_job.take()
        };
        if let Some(job) = job {
            run_job(job, active_seq, control, tx, notify);
        }
    }
}

/// Sends `batch` over the bounded channel without deadlocking on cancellation: if the channel is
/// full, retries briefly until space frees up or `active_seq` moves past `batch.seq`.
fn send_batch(
    tx: &SyncSender<HighlightBatch>,
    notify: &OnceLock<WorkerNotify>,
    active_seq: &AtomicU64,
    mut batch: HighlightBatch,
) -> bool {
    loop {
        match tx.try_send(batch) {
            Ok(()) => {
                if let Some(waker) = notify.get() {
                    waker();
                }
                return true;
            }
            Err(TrySendError::Full(returned)) => {
                if active_seq.load(Ordering::Acquire) != returned.seq {
                    return false;
                }
                if let Some(waker) = notify.get() {
                    waker();
                }
                thread::sleep(Duration::from_millis(2));
                batch = returned;
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
}

fn pull_viewport(
    seq: u64,
    control: &(Mutex<RunControl>, Condvar),
    sides: &mut [SideWorker],
) -> bool {
    let (lock, _) = control;
    let Ok(mut guard) = lock.try_lock() else {
        return false;
    };
    // Only consume an update belonging to this job so a cancelled worker cannot discard an update
    // meant for its successor.
    if guard.viewport.as_ref().is_none_or(|u| u.seq != seq) {
        return false;
    }
    let Some(update) = guard.viewport.take() else {
        return false;
    };
    let mut changed = false;
    for side in sides.iter_mut() {
        let next = match side.side {
            HighlightSide::Old => update.old.as_ref(),
            HighlightSide::New | HighlightSide::Source => update.new_or_source.as_ref(),
        };
        if let Some(vp) = next
            && side.viewport != *vp
        {
            side.viewport = vp.clone();
            changed = true;
        }
    }
    changed
}

/// Picks the next `(side_index, chunk_idx, is_visible)` to highlight across all active sides.
/// Visible chunks on any side always preempt off-screen background chunks on every side.
fn pick_next_work(sides: &mut [SideWorker], lang: &str) -> Option<(usize, usize, bool)> {
    // Pass 1: prioritize any un-emitted visible chunk on any side.
    for (idx, side) in sides.iter_mut().enumerate() {
        if !side.has_work() {
            continue;
        }
        let _ = side.ensure_session(lang);
        if let Some((chunk, true)) =
            next_chunk_to_emit(&side.viewport, side.total_chunks, &side.emitted)
        {
            return Some((idx, chunk, true));
        }
    }
    // Pass 2: expand outward from the viewport on the first incomplete side.
    for (idx, side) in sides.iter_mut().enumerate() {
        if !side.has_work() {
            continue;
        }
        let _ = side.ensure_session(lang);
        if let Some((chunk, is_visible)) =
            next_chunk_to_emit(&side.viewport, side.total_chunks, &side.emitted)
        {
            return Some((idx, chunk, is_visible));
        }
    }
    None
}

fn run_job(
    job: HighlightJob,
    active_seq: &AtomicU64,
    control: &(Mutex<RunControl>, Condvar),
    tx: &SyncSender<HighlightBatch>,
    notify: &OnceLock<WorkerNotify>,
) {
    if active_seq.load(Ordering::Acquire) != job.seq {
        return;
    }
    let mut sides: Vec<SideWorker> = job.sides.into_iter().map(SideWorker::new).collect();
    if sides.is_empty() {
        let _ = send_batch(
            tx,
            notify,
            active_seq,
            HighlightBatch {
                seq: job.seq,
                side: HighlightSide::Source,
                chunks: Vec::new(),
                total_chunks: 0,
                side_done: true,
                done: true,
            },
        );
        return;
    }

    let mut scratch: Vec<Highlight> = Vec::new();
    let mut line_buf: Vec<Vec<Highlight>> = Vec::with_capacity(CHUNK_LINES);
    let mut pending_side: Option<(HighlightSide, usize)> = None;
    let mut pending_chunks: Vec<(usize, PackedChunk)> = Vec::new();
    let mut batch_started = Instant::now();

    let flush_pending = |pending_side: &mut Option<(HighlightSide, usize)>,
                         pending_chunks: &mut Vec<(usize, PackedChunk)>,
                         side_done: bool,
                         done: bool|
     -> bool {
        if let Some((side, total_chunks)) = pending_side.take() {
            let chunks = std::mem::take(pending_chunks);
            send_batch(
                tx,
                notify,
                active_seq,
                HighlightBatch {
                    seq: job.seq,
                    side,
                    chunks,
                    total_chunks,
                    side_done,
                    done,
                },
            )
        } else if done {
            send_batch(
                tx,
                notify,
                active_seq,
                HighlightBatch {
                    seq: job.seq,
                    side: HighlightSide::Source,
                    chunks: Vec::new(),
                    total_chunks: 0,
                    side_done: true,
                    done: true,
                },
            )
        } else {
            true
        }
    };

    loop {
        if active_seq.load(Ordering::Acquire) != job.seq {
            return;
        }
        pull_viewport(job.seq, control, &mut sides);

        let Some((side_idx, chunk_idx, is_visible)) = pick_next_work(&mut sides, &job.lang) else {
            let _ = flush_pending(&mut pending_side, &mut pending_chunks, true, true);
            return;
        };

        let chunk_start = chunk_idx * CHUNK_LINES;
        let chunk_end = (chunk_start + CHUNK_LINES).min(sides[side_idx].line_count);
        let target_side = sides[side_idx].side;
        let total_chunks = sides[side_idx].total_chunks;

        // Advance the lexer up to `chunk_end` in bounded steps, checking for cancellation and
        // viewport changes between steps without decoding off-screen intermediate lines.
        let mut preempted = false;
        while !sides[side_idx]
            .session
            .as_ref()
            .is_none_or(|s| s.is_viewport_ready(chunk_start..chunk_end))
        {
            if active_seq.load(Ordering::Acquire) != job.seq {
                return;
            }
            if pull_viewport(job.seq, control, &mut sides)
                && let Some((next_side, next_chunk, next_vis)) =
                    pick_next_work(&mut sides, &job.lang)
                && (next_side != side_idx || next_chunk != chunk_idx || next_vis != is_visible)
            {
                preempted = true;
                break;
            }
            let Some(session) = sides[side_idx].session.as_mut() else {
                break;
            };
            let step = session.step(
                chunk_start..chunk_end,
                StepBudget::new(LEX_STEP_LINES, LEX_STEP_BYTES),
            );
            if session.is_faulted() || !step.pending {
                break;
            }
        }
        if preempted {
            continue;
        }
        if active_seq.load(Ordering::Acquire) != job.seq {
            return;
        }

        // Decode only the chosen 128-line chunk into compact packed words.
        line_buf.clear();
        if let Some(session) = sides[side_idx].session.as_mut() {
            for line in chunk_start..chunk_end {
                scratch.clear();
                let _ = session.line_highlights_into(line, &mut scratch);
                line_buf.push(scratch.clone());
            }
        }
        let packed = PackedChunk::from_lines(&line_buf);

        sides[side_idx].emitted[chunk_idx] = true;
        sides[side_idx].remaining = sides[side_idx].remaining.saturating_sub(1);
        let side_done = sides[side_idx].remaining == 0;
        sides[side_idx].finish_if_complete();

        let all_done = sides.iter().all(|s| !s.has_work());

        if let Some((prev_side, _)) = pending_side
            && prev_side != target_side
            && !flush_pending(&mut pending_side, &mut pending_chunks, false, false)
        {
            return;
        }
        if pending_side.is_none() {
            pending_side = Some((target_side, total_chunks));
            batch_started = Instant::now();
        }
        pending_chunks.push((chunk_idx, packed));

        if is_visible
            || side_done
            || all_done
            || pending_chunks.len() >= BG_BATCH_CHUNKS
            || batch_started.elapsed() >= BG_BATCH_INTERVAL
        {
            if !flush_pending(&mut pending_side, &mut pending_chunks, side_done, all_done) {
                return;
            }
            if all_done {
                return;
            }
        }
    }
}

/// Content fingerprint used to keep cached highlights across same-file reloads when the text did
/// not change (e.g., marking a hunk reviewed, adding a comment, expanding context, toggling `-w`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DocSignature {
    path: String,
    lang: String,
    len: usize,
    hash: u64,
}

impl DocSignature {
    fn compute(path: &str, lang: &str, text: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        text.as_bytes().hash(&mut hasher);
        Self {
            path: path.to_string(),
            lang: lang.to_string(),
            len: text.len(),
            hash: hasher.finish(),
        }
    }

    fn same_doc(&self, path: &str, lang: &str) -> bool {
        self.path == path && self.lang == lang
    }
}

/// UI-side state tracking the active background syntax highlighting run for the main pane.
#[derive(Default)]
pub struct SyntaxUi {
    pub(crate) seq: u64,
    pub(crate) run: Option<HighlightRun>,
    pub(crate) running: bool,
    /// `true` when `cancel_syntax` cancelled an in-flight run during a file switch whose load
    /// has not arrived yet (so a failed load can resume highlighting the still-shown file).
    pub(crate) interrupted: bool,
    /// Status sentence while the shown file has a known language and exceeds
    /// [`MAX_HIGHLIGHT_BYTES`].
    pub(crate) cap_notice: Option<String>,
    pub(crate) last_old_vp: Option<ChunkViewport>,
    pub(crate) last_new_vp: Option<ChunkViewport>,
    /// Viewport(s) for which an evicted-chunk restart was already issued, preventing restart loops.
    pub(crate) last_evict_restart: Option<(ChunkViewport, ChunkViewport)>,
    pub(crate) old_sig: Option<DocSignature>,
    pub(crate) new_sig: Option<DocSignature>,
    pub(crate) source_sig: Option<DocSignature>,
    pub(crate) old_complete: bool,
    pub(crate) new_complete: bool,
    pub(crate) source_complete: bool,
    pub(crate) notify: Option<WorkerNotify>,
}

impl std::fmt::Debug for SyntaxUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxUi")
            .field("seq", &self.seq)
            .field("running", &self.running)
            .field("cap_notice", &self.cap_notice)
            .field("last_old_vp", &self.last_old_vp)
            .field("last_new_vp", &self.last_new_vp)
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Registers the window waker so completed syntax chunks request a frame.
    pub(crate) fn set_syntax_waker(&mut self, waker: WorkerNotify) {
        if let Some(run) = &self.syntax.run {
            run.set_notify(waker.clone());
        }
        self.syntax.notify = Some(waker);
    }

    /// Cancels any in-flight background highlighting without clearing what is currently drawn on
    /// screen (used when starting to load a replacement file).
    pub(crate) fn cancel_syntax(&mut self) {
        if self.syntax.running {
            self.syntax.interrupted = true;
        }
        self.syntax.seq = self.syntax.seq.saturating_add(1);
        self.syntax.running = false;
        self.syntax.last_old_vp = None;
        self.syntax.last_new_vp = None;
        if let Some(run) = &self.syntax.run {
            run.cancel(self.syntax.seq);
        }
    }

    /// Single teardown hook for the active file's syntax highlights: cancels any background work,
    /// drops all cached token chunks and clears any cap notice and signatures.
    pub(crate) fn clear_syntax(&mut self) {
        self.cancel_syntax();
        self.syntax.interrupted = false;
        self.syntax.cap_notice = None;
        self.syntax.last_evict_restart = None;
        self.syntax.old_sig = None;
        self.syntax.new_sig = None;
        self.syntax.source_sig = None;
        self.syntax.old_complete = false;
        self.syntax.new_complete = false;
        self.syntax.source_complete = false;
        self.old_highlights.clear();
        self.new_highlights.clear();
        self.source_highlights.clear();
    }

    /// Resumes background highlighting for the still-shown file if a replacement load failed
    /// after cancelling its in-flight run.
    pub(crate) fn resume_syntax_if_interrupted(&mut self) {
        if !self.syntax.interrupted {
            return;
        }
        self.syntax.interrupted = false;
        match self.main_view_mode {
            MainViewMode::Diff => self.start_syntax_for_focused_inner(true, true),
            MainViewMode::Source => self.start_syntax_for_source_inner(true, true),
        }
    }

    /// Status sentence shown when the file in the pane exceeds [`MAX_HIGHLIGHT_BYTES`].
    pub fn syntax_cap_notice(&self) -> Option<&str> {
        self.syntax.cap_notice.as_deref()
    }

    /// Whether incremental background highlighting is still running for the shown file.
    pub fn is_highlighting(&self) -> bool {
        self.syntax.running
    }

    /// Starts (or reuses) incremental background highlighting for the currently loaded `focused`
    /// diff. When `same_file` is `true`, unchanged sides keep their cached colors with zero plain
    /// flicker, and changed sides retain previous colors until overwritten.
    pub(crate) fn start_syntax_for_focused(&mut self, same_file: bool) {
        self.start_syntax_for_focused_inner(same_file, false);
    }

    fn start_syntax_for_focused_inner(&mut self, same_file: bool, force_evict_restart: bool) {
        let Some(focused) = &self.focused else {
            self.clear_syntax();
            return;
        };
        if focused.blobs.is_binary || focused.blobs.truncated || focused.has_no_lines() {
            self.clear_syntax();
            return;
        }
        let path = focused.stat.path.clone();
        let Some(lang) = resolve_language(&path) else {
            self.clear_syntax();
            return;
        };
        if focused.blobs.old_text.len() > MAX_HIGHLIGHT_BYTES
            || focused.blobs.new_text.len() > MAX_HIGHLIGHT_BYTES
        {
            let already_noticed = same_file && self.syntax.cap_notice.is_some();
            self.clear_syntax();
            self.syntax.cap_notice = Some(CAP_FALLBACK_SENTENCE.to_string());
            if !already_noticed && !self.preview.active {
                self.status_message = Some(CAP_FALLBACK_SENTENCE.to_string());
            }
            return;
        }

        let has_old = !focused.blobs.old_text.is_empty();
        let has_new = !focused.blobs.new_text.is_empty();
        if !has_old && !has_new {
            self.clear_syntax();
            return;
        }

        let old_sig = has_old.then(|| DocSignature::compute(&path, &lang, &focused.blobs.old_text));
        let new_sig = has_new.then(|| DocSignature::compute(&path, &lang, &focused.blobs.new_text));
        let (old_vp, new_vp) = self.visible_diff_chunks();

        let side_budget = if has_old && has_new {
            MAX_FILE_TOKEN_CACHE_BYTES / 2
        } else {
            MAX_FILE_TOKEN_CACHE_BYTES
        };

        // Check whether each side can reuse its cached highlights without re-lexing.
        let old_reusable = same_file
            && !force_evict_restart
            && self.syntax.cap_notice.is_none()
            && self.syntax.old_sig == old_sig
            && (!has_old
                || ((self.syntax.old_complete || self.syntax.running)
                    && !self.old_highlights.evicted_any()));
        let new_reusable = same_file
            && !force_evict_restart
            && self.syntax.cap_notice.is_none()
            && self.syntax.new_sig == new_sig
            && (!has_new
                || ((self.syntax.new_complete || self.syntax.running)
                    && !self.new_highlights.evicted_any()));

        if old_reusable && new_reusable {
            self.syntax.interrupted = false;
            self.old_highlights.set_budget(side_budget);
            self.new_highlights.set_budget(side_budget);
            if self.syntax.running {
                self.sync_syntax_viewport();
            }
            return;
        }

        let preserve_old = same_file
            && self
                .syntax
                .old_sig
                .as_ref()
                .is_some_and(|s| s.same_doc(&path, &lang));
        let preserve_new = same_file
            && self
                .syntax
                .new_sig
                .as_ref()
                .is_some_and(|s| s.same_doc(&path, &lang));

        let (old_text, new_text) = match &self.focused {
            Some(focused) => (
                focused.blobs.old_text.clone(),
                focused.blobs.new_text.clone(),
            ),
            None => return,
        };

        let need_old = has_old
            && (force_evict_restart
                || !same_file
                || self.syntax.old_sig != old_sig
                || !self.syntax.old_complete
                || self.old_highlights.evicted_any());
        let need_new = has_new
            && (force_evict_restart
                || !same_file
                || self.syntax.new_sig != new_sig
                || !self.syntax.new_complete
                || self.new_highlights.evicted_any());

        self.cancel_syntax();
        self.syntax.interrupted = false;
        self.syntax.cap_notice = None;
        if !force_evict_restart {
            self.syntax.last_evict_restart = None;
        }

        self.source_highlights.clear();
        self.syntax.source_sig = None;
        self.syntax.source_complete = false;

        if !has_old {
            self.old_highlights.clear();
            self.syntax.old_complete = true;
        } else if need_old {
            if preserve_old {
                self.old_highlights.set_budget(side_budget);
            } else {
                self.old_highlights.reset(side_budget);
            }
            self.syntax.old_complete = false;
        } else {
            self.old_highlights.set_budget(side_budget);
        }

        if !has_new {
            self.new_highlights.clear();
            self.syntax.new_complete = true;
        } else if need_new {
            if preserve_new {
                self.new_highlights.set_budget(side_budget);
            } else {
                self.new_highlights.reset(side_budget);
            }
            self.syntax.new_complete = false;
        } else {
            self.new_highlights.set_budget(side_budget);
        }

        self.syntax.old_sig = old_sig;
        self.syntax.new_sig = new_sig;

        let mut sides = Vec::with_capacity(2);
        if need_new {
            sides.push(HighlightSideJob {
                side: HighlightSide::New,
                text: new_text,
                viewport: new_vp.clone(),
            });
        }
        if need_old {
            sides.push(HighlightSideJob {
                side: HighlightSide::Old,
                text: old_text,
                viewport: old_vp.clone(),
            });
        }
        if sides.is_empty() {
            return;
        }

        let seq = self.syntax.seq;
        self.syntax.last_old_vp = has_old.then_some(old_vp);
        self.syntax.last_new_vp = has_new.then_some(new_vp);
        self.launch_syntax_job(HighlightJob { seq, lang, sides });
    }

    /// Starts (or reuses) incremental background highlighting for the currently loaded
    /// `source_view`. When `same_file` is `true`, unchanged content keeps its cached highlights
    /// with zero flicker.
    pub(crate) fn start_syntax_for_source(&mut self, same_file: bool) {
        self.start_syntax_for_source_inner(same_file, false);
    }

    fn start_syntax_for_source_inner(&mut self, same_file: bool, force_evict_restart: bool) {
        let Some(sv) = &self.source_view else {
            self.clear_syntax();
            return;
        };
        if sv.blob.is_binary || sv.blob.truncated || sv.blob.text.is_empty() {
            self.clear_syntax();
            return;
        }
        let path = sv.path.clone();
        let Some(lang) = resolve_language(&path) else {
            self.clear_syntax();
            return;
        };
        if sv.blob.text.len() > MAX_HIGHLIGHT_BYTES {
            let already_noticed = same_file && self.syntax.cap_notice.is_some();
            self.clear_syntax();
            self.syntax.cap_notice = Some(CAP_FALLBACK_SENTENCE.to_string());
            if !already_noticed && !self.preview.active {
                self.status_message = Some(CAP_FALLBACK_SENTENCE.to_string());
            }
            return;
        }

        let sig = DocSignature::compute(&path, &lang, &sv.blob.text);
        let reusable = same_file
            && !force_evict_restart
            && self.syntax.cap_notice.is_none()
            && self.syntax.source_sig.as_ref() == Some(&sig)
            && (self.syntax.source_complete || self.syntax.running)
            && !self.source_highlights.evicted_any();
        if reusable {
            self.syntax.interrupted = false;
            if self.syntax.running {
                self.sync_syntax_viewport();
            }
            return;
        }

        let preserve = same_file
            && self
                .syntax
                .source_sig
                .as_ref()
                .is_some_and(|s| s.same_doc(&path, &lang));
        let vp = self.visible_source_chunks();
        let text = match &self.source_view {
            Some(sv) => sv.blob.text.clone(),
            None => return,
        };

        self.cancel_syntax();
        self.syntax.interrupted = false;
        self.syntax.cap_notice = None;
        if !force_evict_restart {
            self.syntax.last_evict_restart = None;
        }
        self.old_highlights.clear();
        self.new_highlights.clear();
        self.syntax.old_sig = None;
        self.syntax.new_sig = None;
        self.syntax.old_complete = false;
        self.syntax.new_complete = false;

        if preserve {
            self.source_highlights
                .set_budget(MAX_FILE_TOKEN_CACHE_BYTES);
        } else {
            self.source_highlights.reset(MAX_FILE_TOKEN_CACHE_BYTES);
        }
        self.syntax.source_sig = Some(sig);
        self.syntax.source_complete = false;

        let seq = self.syntax.seq;
        self.syntax.last_new_vp = Some(vp.clone());
        let sides = vec![HighlightSideJob {
            side: HighlightSide::Source,
            text,
            viewport: vp,
        }];
        self.launch_syntax_job(HighlightJob { seq, lang, sides });
    }

    fn launch_syntax_job(&mut self, job: HighlightJob) {
        self.syntax.running = true;
        self.syntax.interrupted = false;
        let waker = self
            .syntax
            .notify
            .clone()
            .or_else(|| self.repository.waker());
        let run = self
            .syntax
            .run
            .get_or_insert_with(|| HighlightRun::start(waker));
        run.request(job);
        if self.background.waits() {
            self.settle_syntax();
        }
    }

    /// Blocks until the active syntax highlighting job completes, applying all chunks.
    /// Used in synchronous headless/scene renders and deterministic tests.
    pub fn settle_syntax(&mut self) {
        let target_seq = self.syntax.seq;
        while self.syntax.running {
            let Some(batch) = self.syntax.run.as_ref().and_then(HighlightRun::recv) else {
                self.syntax.running = false;
                self.syntax.run = None;
                break;
            };
            if batch.seq == target_seq {
                self.apply_syntax_batch(batch);
            }
        }
    }

    /// Drains any completed syntax chunks from the background thread. Returns `true` only when
    /// at least one arrived chunk is in or adjacent to the visible + cursor chunk set (so
    /// distant background chunks do not trigger unnecessary redraws).
    pub fn poll_syntax(&mut self) -> bool {
        let Some(outcome) = self.syntax.run.as_ref().map(HighlightRun::poll) else {
            return false;
        };
        let mut visible_changed = false;
        for batch in outcome.batches {
            if batch.seq != self.syntax.seq {
                continue;
            }
            if self.apply_syntax_batch(batch) {
                visible_changed = true;
            }
        }
        if outcome.disconnected {
            // The background thread exited unexpectedly; drop the handle so the next file load
            // spawns a fresh thread cleanly instead of staying stuck in `running == true`.
            self.syntax.run = None;
            self.syntax.running = false;
        }
        visible_changed
    }

    fn apply_syntax_batch(&mut self, batch: HighlightBatch) -> bool {
        if batch.side_done {
            match batch.side {
                HighlightSide::Old => {
                    self.syntax.old_complete = true;
                    if batch.total_chunks > 0 {
                        self.old_highlights.retain_below(batch.total_chunks);
                    }
                }
                HighlightSide::New => {
                    self.syntax.new_complete = true;
                    if batch.total_chunks > 0 {
                        self.new_highlights.retain_below(batch.total_chunks);
                    }
                }
                HighlightSide::Source => {
                    self.syntax.source_complete = true;
                    if batch.total_chunks > 0 {
                        self.source_highlights.retain_below(batch.total_chunks);
                    }
                }
            }
        }
        if batch.done {
            self.syntax.running = false;
        }
        if batch.chunks.is_empty() {
            return false;
        }
        let visible_chunks = match batch.side {
            HighlightSide::Old => self.visible_diff_chunks().0,
            HighlightSide::New => self.visible_diff_chunks().1,
            HighlightSide::Source => self.visible_source_chunks(),
        };

        let cache = match batch.side {
            HighlightSide::Old => &mut self.old_highlights,
            HighlightSide::New => &mut self.new_highlights,
            HighlightSide::Source => &mut self.source_highlights,
        };

        let mut overlaps_visible = false;
        for (chunk_idx, chunk) in batch.chunks {
            let inserted = cache.insert_chunk(chunk_idx, chunk, &visible_chunks);
            if inserted && visible_chunks.near(chunk_idx) {
                overlaps_visible = true;
            }
        }
        overlaps_visible
    }

    /// Pushes the reader's current visible + cursor chunk set(s) to the background highlighter so
    /// scrolling or jumping to a far part highlights that region first. When scrolling back to a
    /// chunk previously evicted by the token cache budget, restarts highlighting centered on the
    /// new viewport (at most once per viewport to guarantee no restart loop).
    pub fn sync_syntax_viewport(&mut self) {
        if self.syntax.cap_notice.is_some() {
            return;
        }
        match self.main_view_mode {
            MainViewMode::Source => {
                if self.source_view.is_none() {
                    return;
                }
                let vp = self.visible_source_chunks();
                if self.syntax.running {
                    if self.syntax.last_new_vp.as_ref() != Some(&vp) {
                        self.syntax.last_new_vp = Some(vp.clone());
                        if let Some(run) = &self.syntax.run {
                            run.update_viewport(self.syntax.seq, None, Some(vp));
                        }
                    }
                } else if self.source_highlights.evicted_any()
                    && viewport_missing_chunk(&self.source_highlights, &vp)
                {
                    let restart_key = (ChunkViewport::empty(), vp);
                    if self.syntax.last_evict_restart.as_ref() != Some(&restart_key) {
                        self.syntax.last_evict_restart = Some(restart_key);
                        self.start_syntax_for_source_inner(true, true);
                    }
                }
            }
            MainViewMode::Diff => {
                if self.focused.is_none() {
                    return;
                }
                let (old_vp, new_vp) = self.visible_diff_chunks();
                if self.syntax.running {
                    let old_changed = self.syntax.last_old_vp.is_some()
                        && !old_vp.is_empty()
                        && self.syntax.last_old_vp.as_ref() != Some(&old_vp);
                    let new_changed = self.syntax.last_new_vp.is_some()
                        && !new_vp.is_empty()
                        && self.syntax.last_new_vp.as_ref() != Some(&new_vp);
                    if old_changed || new_changed {
                        if old_changed {
                            self.syntax.last_old_vp = Some(old_vp);
                        }
                        if new_changed {
                            self.syntax.last_new_vp = Some(new_vp);
                        }
                        if let Some(run) = &self.syntax.run {
                            run.update_viewport(
                                self.syntax.seq,
                                self.syntax.last_old_vp.clone(),
                                self.syntax.last_new_vp.clone(),
                            );
                        }
                    }
                } else {
                    let old_missing = self.old_highlights.evicted_any()
                        && viewport_missing_chunk(&self.old_highlights, &old_vp);
                    let new_missing = self.new_highlights.evicted_any()
                        && viewport_missing_chunk(&self.new_highlights, &new_vp);
                    if old_missing || new_missing {
                        let restart_key = (old_vp, new_vp);
                        if self.syntax.last_evict_restart.as_ref() != Some(&restart_key) {
                            self.syntax.last_evict_restart = Some(restart_key);
                            self.start_syntax_for_focused_inner(true, true);
                        }
                    }
                }
            }
        }
    }

    /// Visible chunks for Source view: union of the rows reported by `on_visible_rows` (with
    /// overscan) and a window around `active_diff_cursor` (so programmatic jumps prioritize and
    /// repaint even when Rune skips a visible-rows report).
    fn visible_source_chunks(&self) -> ChunkViewport {
        let total_lines = self.source_lines().len();
        if total_lines == 0 {
            return ChunkViewport::empty();
        }
        let in_view = self.main_rows_in_view();
        let from_view = if !in_view.is_empty() {
            let start = in_view.start.saturating_sub(VIEWPORT_OVERSCAN_LINES);
            let end = in_view
                .end
                .saturating_add(VIEWPORT_OVERSCAN_LINES)
                .min(total_lines);
            ChunkViewport::from_lines(start..end.max(start + 1).min(total_lines))
        } else {
            ChunkViewport::empty()
        };
        let from_cursor = if let Some((_, line, _)) = self.active_diff_cursor {
            let center = (line.saturating_sub(1) as usize).min(total_lines - 1);
            let start = center.saturating_sub(CURSOR_WINDOW_LINES);
            let end = center
                .saturating_add(CURSOR_WINDOW_LINES * 2)
                .min(total_lines);
            ChunkViewport::from_lines(start..end.max(start + 1).min(total_lines))
        } else {
            ChunkViewport::empty()
        };
        let combined = from_view.union(&from_cursor);
        if combined.is_empty() {
            ChunkViewport::from_lines(0..CHUNK_LINES.min(total_lines))
        } else {
            combined
        }
    }

    /// Visible chunks per side for Diff view: exact chunks touched by the visible rows (and a
    /// window around `active_diff_cursor`), never spanning collapsed gaps between far-apart hunks.
    /// When a side has no visible lines on screen, retains its last known viewport instead of
    /// jumping back to chunk 0.
    fn visible_diff_chunks(&self) -> (ChunkViewport, ChunkViewport) {
        let Some(focused) = &self.focused else {
            return (ChunkViewport::empty(), ChunkViewport::empty());
        };
        let rows = self.diff_rows();
        if rows.is_empty() {
            return (
                ChunkViewport::from_chunks([0]),
                ChunkViewport::from_chunks([0]),
            );
        }

        let mut row_ranges: Vec<Range<usize>> = Vec::with_capacity(2);
        let in_view = self.main_rows_in_view();
        if !in_view.is_empty() {
            let start = in_view.start.saturating_sub(VIEWPORT_OVERSCAN_LINES);
            let end = in_view
                .end
                .saturating_add(VIEWPORT_OVERSCAN_LINES)
                .min(rows.len());
            if start < end {
                row_ranges.push(start..end);
            }
        }
        if let Some((side, line, _)) = self.active_diff_cursor
            && let Some(row) = rows.row_of_line(side, line)
        {
            let start = row.saturating_sub(CURSOR_WINDOW_DIFF_ROWS);
            let end = row
                .saturating_add(CURSOR_WINDOW_DIFF_ROWS * 2)
                .min(rows.len());
            if start < end {
                row_ranges.push(start..end);
            }
        }
        if row_ranges.is_empty() {
            row_ranges.push(0..rows.len().min(96));
        }

        let mut old_chunks = Vec::new();
        let mut new_chunks = Vec::new();
        for range in row_ranges {
            collect_diff_row_chunks(focused, &rows, range, &mut old_chunks, &mut new_chunks);
        }

        let old_vp = if !old_chunks.is_empty() {
            ChunkViewport::from_chunks(old_chunks)
        } else if let Some(prev) = &self.syntax.last_old_vp {
            prev.clone()
        } else {
            first_diff_side_chunk(focused, &rows, DiffSide::Old)
        };
        let new_vp = if !new_chunks.is_empty() {
            ChunkViewport::from_chunks(new_chunks)
        } else if let Some(prev) = &self.syntax.last_new_vp {
            prev.clone()
        } else {
            first_diff_side_chunk(focused, &rows, DiffSide::New)
        };
        (old_vp, new_vp)
    }
}

fn collect_diff_row_chunks(
    focused: &FocusedFileView,
    rows: &DiffRows,
    row_range: Range<usize>,
    old_chunks: &mut Vec<usize>,
    new_chunks: &mut Vec<usize>,
) {
    for r in row_range {
        let Some(DiffRow::Line { hunk, line }) = rows.get(r) else {
            continue;
        };
        let Some(h) = focused.diff.hunks.get(hunk) else {
            continue;
        };
        let (old_ln, new_ln) = match rows.layout() {
            DiffLayoutMode::Unified => h
                .lines
                .get(line)
                .map_or((None, None), |l| (l.old_line, l.new_line)),
            DiffLayoutMode::SideBySide => h.side_by_side.get(line).map_or((None, None), |p| {
                (
                    p.left.as_ref().and_then(|l| l.old_line),
                    p.right.as_ref().and_then(|l| l.new_line),
                )
            }),
        };
        if let Some(n) = old_ln.filter(|&n| n > 0) {
            old_chunks.push(((n - 1) as usize) / CHUNK_LINES);
        }
        if let Some(n) = new_ln.filter(|&n| n > 0) {
            new_chunks.push(((n - 1) as usize) / CHUNK_LINES);
        }
    }
}

fn first_diff_side_chunk(
    focused: &FocusedFileView,
    rows: &DiffRows,
    side: DiffSide,
) -> ChunkViewport {
    for h in &focused.diff.hunks {
        match rows.layout() {
            DiffLayoutMode::Unified => {
                for l in &h.lines {
                    let ln = match side {
                        DiffSide::Old => l.old_line,
                        DiffSide::New => l.new_line,
                    };
                    if let Some(n) = ln.filter(|&n| n > 0) {
                        return ChunkViewport::from_chunks([((n - 1) as usize) / CHUNK_LINES]);
                    }
                }
            }
            DiffLayoutMode::SideBySide => {
                for p in &h.side_by_side {
                    let ln = match side {
                        DiffSide::Old => p.left.as_ref().and_then(|l| l.old_line),
                        DiffSide::New => p.right.as_ref().and_then(|l| l.new_line),
                    };
                    if let Some(n) = ln.filter(|&n| n > 0) {
                        return ChunkViewport::from_chunks([((n - 1) as usize) / CHUNK_LINES]);
                    }
                }
            }
        }
    }
    ChunkViewport::empty()
}

fn viewport_missing_chunk(cache: &FileHighlights, viewport: &ChunkViewport) -> bool {
    viewport
        .as_slice()
        .iter()
        .any(|&chunk| !cache.has_chunk(chunk))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn sample_rust_lines(count: usize) -> String {
        let mut out = String::with_capacity(count * 52);
        for i in 0..count {
            out.push_str(&format!(
                "pub fn func_{i}(x: usize) -> usize {{ x + {i} }} // line {i}\n"
            ));
        }
        out
    }

    #[test]
    fn highlight_run_emits_visible_viewport_chunk_first_on_far_scroll() {
        let run = HighlightRun::start(None);
        let text = sample_rust_lines(2048); // 16 chunks (+1 trailing empty line -> chunk 16)
        let target_vp = ChunkViewport::from_lines(1500..1560); // chunks 11 and 12
        run.request(HighlightJob {
            seq: 1,
            lang: "rust".to_string(),
            sides: vec![HighlightSideJob {
                side: HighlightSide::Source,
                text,
                viewport: target_vp,
            }],
        });

        let mut seen = Vec::new();
        loop {
            let batch = run.recv().expect("batch before completion");
            assert_eq!(batch.seq, 1);
            for (chunk_idx, chunk) in batch.chunks {
                assert!(chunk.line_count() > 0);
                seen.push(chunk_idx);
            }
            if batch.done {
                break;
            }
        }
        assert!(!seen.is_empty());
        assert_eq!(
            seen[0],
            11,
            "first emitted chunk should be the visible viewport chunk 11, got {:?}",
            &seen[..seen.len().min(5)]
        );
        assert_eq!(
            seen[1], 12,
            "second emitted chunk should finish the viewport"
        );
        let unique: HashSet<usize> = seen.iter().copied().collect();
        assert_eq!(unique.len(), seen.len(), "no duplicate chunks emitted");
        assert!(
            unique.contains(&0),
            "background pass covers top of file too"
        );
    }

    #[test]
    fn highlight_run_cancels_in_flight_job_when_replaced() {
        let run = HighlightRun::start(None);
        let large = sample_rust_lines(36_000);
        run.request(HighlightJob {
            seq: 1,
            lang: "rust".to_string(),
            sides: vec![HighlightSideJob {
                side: HighlightSide::Source,
                text: large,
                viewport: ChunkViewport::from_lines(0..64),
            }],
        });

        let small = "pub fn replaced() -> bool { true }\n".to_string();
        run.request(HighlightJob {
            seq: 2,
            lang: "rust".to_string(),
            sides: vec![HighlightSideJob {
                side: HighlightSide::Source,
                text: small,
                viewport: ChunkViewport::from_lines(0..1),
            }],
        });

        let mut seq2_chunks = 0usize;
        let mut seq1_completed = false;
        loop {
            let batch = run.recv().expect("batch");
            if batch.seq == 1 && batch.done {
                seq1_completed = true;
            }
            if batch.seq == 2 {
                seq2_chunks += batch.chunks.len();
                if batch.done {
                    break;
                }
            }
        }
        assert!(seq2_chunks >= 1, "replacement job must complete");
        assert!(
            !seq1_completed,
            "superseded large job should cancel before finishing"
        );
    }

    #[test]
    fn highlight_run_covers_both_diff_sides_visible_first() {
        let run = HighlightRun::start(None);
        let old_text = sample_rust_lines(1024);
        let new_text = sample_rust_lines(1024);
        run.request(HighlightJob {
            seq: 7,
            lang: "rust".to_string(),
            sides: vec![
                HighlightSideJob {
                    side: HighlightSide::New,
                    text: new_text,
                    viewport: ChunkViewport::from_lines(700..740), // chunk 5
                },
                HighlightSideJob {
                    side: HighlightSide::Old,
                    text: old_text,
                    viewport: ChunkViewport::from_lines(680..720), // chunk 5
                },
            ],
        });

        let mut first_new = None;
        let mut first_old = None;
        let mut new_chunks = HashSet::new();
        let mut old_chunks = HashSet::new();
        loop {
            let batch = run.recv().expect("batch");
            assert_eq!(batch.seq, 7);
            for (idx, _) in batch.chunks {
                match batch.side {
                    HighlightSide::New => {
                        first_new.get_or_insert(idx);
                        new_chunks.insert(idx);
                    }
                    HighlightSide::Old => {
                        first_old.get_or_insert(idx);
                        old_chunks.insert(idx);
                    }
                    HighlightSide::Source => unreachable!(),
                }
            }
            if batch.done {
                break;
            }
        }
        assert_eq!(first_new, Some(5));
        assert_eq!(first_old, Some(5));
        assert!(new_chunks.contains(&0) && old_chunks.contains(&0));
    }

    #[test]
    fn highlight_run_reprioritizes_when_viewport_moves_mid_run() {
        let run = HighlightRun::start(None);
        let text = sample_rust_lines(24_576);
        run.request(HighlightJob {
            seq: 11,
            lang: "rust".to_string(),
            sides: vec![HighlightSideJob {
                side: HighlightSide::Source,
                text,
                viewport: ChunkViewport::from_lines(0..64),
            }],
        });

        let first = run.recv().expect("initial visible batch");
        assert_eq!(first.seq, 11);
        assert!(first.chunks.iter().any(|(idx, _)| *idx == 0));

        let far_start = 160 * CHUNK_LINES;
        run.update_viewport(
            11,
            None,
            Some(ChunkViewport::from_lines(far_start..far_start + 64)),
        );

        let mut order = Vec::new();
        let mut done = first.done;
        while !done {
            let batch = run.recv().expect("batch");
            assert_eq!(batch.seq, 11);
            for (idx, _) in batch.chunks {
                order.push(idx);
            }
            done = batch.done;
        }
        let pos_160 = order
            .iter()
            .position(|&idx| idx == 160)
            .expect("chunk 160 must be emitted");
        let pos_100 = order
            .iter()
            .position(|&idx| idx == 100)
            .expect("chunk 100 must be emitted");
        assert!(
            pos_160 < pos_100,
            "far viewport chunk 160 (pos {pos_160}) should be emitted ahead of off-screen chunk 100 (pos {pos_100})"
        );
    }

    #[test]
    fn highlight_run_handles_lone_cr_crlf_and_no_trailing_newline() {
        use rune_kit::syntax::{Paint, Syntax};

        let run = HighlightRun::start(None);
        // Line 0 contains a standalone `\r`; line 1 must still be aligned at index 1 (`pub fn`).
        let cases = [
            ("lone_cr", "let a = \"x\ry\";\npub fn after_cr() {}\n"),
            ("crlf", "let a = 1;\r\npub fn after_crlf() {}\r\n"),
            ("no_eof_nl", "let a = 1;\npub fn no_newline() {}"),
        ];
        for (i, (label, text)) in cases.into_iter().enumerate() {
            let seq = (i as u64) + 20;
            run.request(HighlightJob {
                seq,
                lang: "rust".to_string(),
                sides: vec![HighlightSideJob {
                    side: HighlightSide::Source,
                    text: text.to_string(),
                    viewport: ChunkViewport::from_lines(0..2),
                }],
            });
            let mut cache = FileHighlights::default();
            let vp = ChunkViewport::from_chunks([0]);
            loop {
                let batch = run.recv().expect("batch");
                if batch.seq != seq {
                    continue;
                }
                for (idx, chunk) in batch.chunks {
                    cache.insert_chunk(idx, chunk, &vp);
                }
                if batch.done {
                    break;
                }
            }
            let line1 = cache.line_highlights(1);
            assert!(
                line1
                    .iter()
                    .any(|(r, p)| r.start == 0 && r.end >= 3 && *p == Paint::Kind(Syntax::Keyword)),
                "{label}: expected leading `pub` keyword on line 1, got {line1:?}"
            );
            assert!(
                line1
                    .iter()
                    .any(|(r, p)| r.start == 7 && *p == Paint::Kind(Syntax::Function)),
                "{label}: expected function name starting at byte 7 on line 1, got {line1:?}"
            );
        }
    }
}
