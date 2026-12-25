//! Terminal UI for GlintDiff (`ratatui` 0.30 + `crossterm`).
//!
//! Architecture:
//! - `state`: pure MVU model, messages, and effect-returning reducer
//! - `view`: $O(\text{viewport})$ responsive 2-pane + right-inspector renderer
//! - `assistant_view`: review assistant inspector tab and question box
//! - `symbols_view`: the AST Symbols inspector tab (filter row, rows in view, activation)
//! - `preview`: rendered preview of the focused file (`markdown_view` lays Markdown out,
//!   `graphics` encodes images for the Kitty, iTerm2 and Sixel protocols)
//! - `worker`: background worker thread for non-blocking Git/diff/AST/syntax work
//! - `mouse`: hit regions of the frame on screen, and what a click or the wheel does there
//! - `queue_view`: the Review Queue, as the overlay over a review and the `glintdiff queue`
//!   picker
//! - `runtime`: `crossterm` event loop, watcher integration, and `$EDITOR` handoff
#![forbid(unsafe_code)]

pub mod about_view;
pub mod activity_view;
pub mod assistant_view;
pub mod blame_view;
pub mod branches_view;
mod cells;
pub mod code_mode_view;
pub mod comment_view;
mod config_save;
pub mod crash_view;
mod filter_help;
pub mod graphics;
pub mod history_view;
pub mod link_card;
pub mod links;
pub mod markdown_view;
pub mod mouse;
pub mod pr_view;
pub mod preview;
pub mod queue_detail_view;
pub mod queue_picker;
mod queue_runs;
pub mod queue_view;
pub mod runtime;
pub mod settings;
pub mod state;
pub mod symbols_view;
pub mod theme;
pub mod view;
pub mod worker;

pub use runtime::{CRASH_APP, restore_terminal_after_panic, run_queue, run_tui};
pub use settings::{SettingsOverlayState, SettingsSection};
pub use state::{
    AppModel, DiffLayoutPref, DiffVisualRow, Effect, FocusPane, InspectorTab, MainViewMode, Msg,
    NavFilter, NavRow, NavScope, NavSubView, NavViewMode, Overlay, PUBLISHED_LOCK_STATUS,
    WorkspaceView, update,
};
pub use theme::{ColorSupport, TuiTheme};
pub use view::render;
