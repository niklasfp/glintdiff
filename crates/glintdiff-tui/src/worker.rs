//! The TUI's side of the background worker in `glintdiff_core::worker`: syntax tokens as the
//! terminal renderer draws them, and encoding images for the terminal's graphics protocol.

use glintdiff_core::ast::{SyntaxSpan, tokenize_lines};
use glintdiff_core::worker::{self, WorkerFrontend};

use crate::graphics::{CellSize, GraphicsProtocol};
use crate::preview::{ImageKey, ImageSource, PreparedImage, prepare};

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
