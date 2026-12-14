//! Off-UI-thread background update check runner shared by `glintdiff-tui` and `glintdiff-gui`.
//!
//! Dropping [`UpdateCheckRun`] stops delivery and cancels the handle cleanly; a monotonic `seq`
//! lets frontends ignore stale answers if another check supersedes an older one.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;

use super::UpdateError;
use super::fetch::{UpdateCheckRequest, check_for_updates};
use super::state::UpdateCheckOutcome;

/// Result emitted by [`UpdateCheckRun`] when a background check settles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateCheckEvent {
    pub seq: u64,
    pub result: Result<UpdateCheckOutcome, UpdateError>,
}

/// Handle to one in-flight background update check thread.
pub struct UpdateCheckRun {
    seq: u64,
    cancelled: Arc<AtomicBool>,
    rx: Receiver<UpdateCheckEvent>,
    _handle: Option<JoinHandle<()>>,
}

impl UpdateCheckRun {
    /// Spawns `glintdiff-update-check` to run [`check_for_updates`] off the UI thread.
    pub fn start(
        seq: u64,
        request: UpdateCheckRequest,
        notify: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let (tx, rx) = mpsc::channel();
        let spawn_tx = tx.clone();
        let notify: Option<Arc<dyn Fn() + Send + Sync>> = notify.map(Arc::from);
        let notify_thread = notify.clone();
        let handle = match std::thread::Builder::new()
            .name("glintdiff-update-check".to_string())
            .spawn(move || {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    check_for_updates(&request)
                })) {
                    Ok(res) => res,
                    Err(_) => Err(UpdateError::io("update check worker panicked unexpectedly")),
                };
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let _ = spawn_tx.send(UpdateCheckEvent { seq, result });
                if let Some(wake) = notify_thread {
                    wake();
                }
            }) {
            Ok(h) => Some(h),
            Err(err) => {
                let _ = tx.send(UpdateCheckEvent {
                    seq,
                    result: Err(UpdateError::io(format!(
                        "could not start update check thread: {err}"
                    ))),
                });
                if let Some(wake) = notify {
                    wake();
                }
                None
            }
        };
        Self {
            seq,
            cancelled,
            rx,
            _handle: handle,
        }
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Non-blocking poll for completion.
    pub fn try_recv(&self) -> Option<UpdateCheckEvent> {
        self.rx.try_recv().ok()
    }
}

impl Drop for UpdateCheckRun {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
