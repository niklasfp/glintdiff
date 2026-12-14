//! Preview mode for the main pane: a previewable file rendered as what it is instead of as
//! text. Markdown is laid out as styled terminal lines; images are drawn through a terminal
//! graphics protocol when the terminal has one.
//!
//! The preview takes the place of the file body in a full-file view: the Source view, or a
//! diff with full-file context. A binary diff has no hunks, so a changed image is always whole.
//!
//! A changed image has an old and a new picture, and three ways to compare them
//! ([`CompareMode`]): side by side, one in the place of the other, and the pixels that differ.
//! A terminal draws an image whole or not at all, so there is no divider to drag and no
//! opacity: `<` and `>` put the old or the new picture in the same cells instead.

use std::collections::{HashMap, HashSet};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use glintdiff_core::image_diff::{ImageDifference, compare_images, difference_unavailable};
use glintdiff_core::markdown::{MarkdownDoc, parse_markdown_file};
use glintdiff_core::preview::{
    BlobPreview, DecodedImage, DiffPreview, ImageFormat, MAX_IMAGE_SIDE, PreviewDefaults,
    PreviewKind, PreviewMode, TableFormat, decode_image, scale_decoded_image,
};
use glintdiff_core::preview_html::parse_html;
use glintdiff_core::preview_table::{TablePreview, display_cell, parse_table};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::graphics::{self, CellSize, GraphicsProtocol, Placement, WindowGeometry};
use crate::markdown_view::{MdLine, layout_markdown};
use crate::state::{AppModel, DiffVisualRow, FocusPane, MainViewMode, Msg, Overlay};
use crate::view::{
    border_track, bottom_border_track, render_horizontal_scrollbar, render_scrollbar,
};

/// What the focused file can be previewed as in the current view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewSubject {
    pub kind: PreviewKind,
    /// Why no preview can be shown right now. `None` when one can.
    pub unavailable: Option<String>,
}

/// Which blob of the focused file a picture shows. The Source view only has a new side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PictureSide {
    Old,
    #[default]
    New,
}

impl PictureSide {
    fn other(self) -> Self {
        match self {
            Self::Old => Self::New,
            Self::New => Self::Old,
        }
    }
}

/// How the two pictures of a changed image are compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompareMode {
    /// The old picture beside the new one, each fitted into its half of the pane.
    #[default]
    SideBySide,
    /// One picture at a time in the same cells, at one scale: `<` shows the old one, `>` the
    /// new one, and what changed is what moves.
    Flip,
    /// The pixels that differ, counted and marked.
    Difference,
}

impl CompareMode {
    pub const ALL: [Self; 3] = [Self::SideBySide, Self::Flip, Self::Difference];

    pub fn label(self) -> &'static str {
        match self {
            Self::SideBySide => "Side by side",
            Self::Flip => "Flip",
            Self::Difference => "Difference",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::SideBySide => Self::Flip,
            Self::Flip => Self::Difference,
            Self::Difference => Self::SideBySide,
        }
    }
}

/// What one prepared image shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Picture {
    /// One side of the file, fitted into its area by itself.
    Side(PictureSide),
    /// One side of a changed image at the scale the two sides share, so that the other side
    /// drawn in the same area lies exactly over it.
    Flip(PictureSide),
    /// The pixels in which the two sides of a changed image differ.
    Difference,
}

/// Identifies one prepared image: a picture of the file loaded as `generation`, fitted into
/// an area of `columns` × `rows` cells (or `0` × `0` for a size-independent Kitty image scaled
/// at placement time).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub generation: u64,
    pub picture: Picture,
    pub columns: u16,
    pub rows: u16,
}

impl ImageKey {
    /// Key for a size-independent Kitty image transmitted once and placed at any cell rect.
    pub const fn reusable(generation: u64, picture: Picture) -> Self {
        Self {
            generation,
            picture,
            columns: 0,
            rows: 0,
        }
    }

    /// Whether this key holds a size-independent Kitty image.
    pub const fn is_reusable(self) -> bool {
        self.columns == 0 && self.rows == 0
    }
}

/// Metadata for a Kitty image transmitted once under `id` (`a=t,i=<id>`) and displayed via
/// `a=p,i=<id>` without re-transmitting on overlay toggles, flips, or resizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyPrepared {
    /// Positive Kitty image id (`i=<id>`) embedded in `payload`.
    pub id: u32,
    /// Natural pixel size of the image (or shared canvas for `Flip`).
    pub source_width: u32,
    pub source_height: u32,
    /// Whether the transmitted image was capped smaller than `(source_width, source_height)`.
    pub downscaled: bool,
    /// Whether `a=p` can scale this image to any `(columns, rows)` rect (`Side` and `Flip`
    /// with known window pixel geometry). `Difference` is fitted per-size so 1-pixel diffs
    /// never disappear.
    pub resizable: bool,
}

/// An image ready to be written to the terminal.
#[derive(Clone, PartialEq, Eq)]
pub struct PreparedImage {
    pub placement: Placement,
    /// The protocol's escape sequence: written with the cursor at the area's top-left cell, or
    /// transmitted once (`a=t,i=<id>`) when `kitty` is `Some`.
    pub payload: Vec<u8>,
    /// What preparing the image found that the reader should be told: for a difference
    /// image, how many pixels differ and where.
    pub note: Option<String>,
    /// Present for Kitty images transmitted by ID so the runtime can re-place them cheaply.
    pub kitty: Option<KittyPrepared>,
}

/// What the worker makes an image from. It owns the bytes: the file can be replaced in the
/// pane while it works.
#[derive(Debug)]
pub enum ImageSource {
    /// One image, fitted into the area by itself.
    Alone { path: String, bytes: Vec<u8> },
    /// One of the two images of a changed file. `size` is its pixel size and `shared` the
    /// pixel size of the two together (the wider width, the taller height): the image is
    /// scaled as `shared` has to be to fit the area, so both are drawn at one scale.
    Paired {
        path: String,
        bytes: Vec<u8>,
        size: (u32, u32),
        shared: (u32, u32),
    },
    /// Both images of a changed file, to be compared pixel by pixel.
    Difference {
        old_path: String,
        old_bytes: Vec<u8>,
        new_path: String,
        new_bytes: Vec<u8>,
    },
}

impl std::fmt::Debug for PreparedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedImage")
            .field("placement", &self.placement)
            .field("payload_bytes", &self.payload.len())
            .finish()
    }
}

/// What the cells under a drawn image hold: a no-break space, blank like the space around
/// it but different to the terminal diff.
pub const IMAGE_CELL: &str = "\u{a0}";

/// Most image preparations waiting on the worker at once: one per side of a changed image.
pub const MAX_IMAGE_JOBS: usize = 2;

/// Rows a difference image's caption has: the count of differing pixels is a long sentence,
/// and the picture below must not move when it arrives.
const DIFFERENCE_CAPTION_ROWS: u16 = 2;

/// Most prepared images kept for one file: a few pane sizes of both sides.
const MAX_PREPARED_IMAGES: usize = 6;

/// Cells the renderer reserved for one image this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSlot {
    pub picture: Picture,
    pub area: Rect,
    /// Prepared but not drawn: the other picture of a flip, so that the first `<` or `>`
    /// already has it.
    pub hidden: bool,
}

/// Maximum side length (in pixels) used when pre-decoding a reusable Kitty image or caching a
/// decoded side on the image worker. Keeps memory bounded while staying crisp on Retina panes.
const DISPLAY_DECODE_CAP: u32 = 2400;

/// Content fingerprint of the focused file's image bytes so metadata reloads (marking reviewed,
/// adding or resolving comments) keep prepared images instead of re-decoding them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImageFingerprint {
    old: Option<(usize, u64, u64)>,
    new: Option<(usize, u64, u64)>,
}

fn hash_bytes(bytes: &[u8]) -> (usize, u64, u64) {
    // Two independent 64-bit FNV-1a accumulators (forward & strided) give a fast 128-bit
    // content check with zero extra dependencies.
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for (i, &b) in bytes.iter().enumerate() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 ^= u64::from(b).wrapping_add((i as u64).wrapping_mul(31));
        h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (bytes.len(), h1, h2)
}

fn image_fingerprint(model: &AppModel) -> Option<ImageFingerprint> {
    let subject = subject(model)?;
    if !matches!(subject.kind, PreviewKind::Image(_)) {
        return None;
    }
    match model.main_view_mode {
        MainViewMode::Source => {
            let bytes = model.source_view.as_ref()?.blob.bytes.as_deref();
            Some(ImageFingerprint {
                old: None,
                new: bytes.map(hash_bytes),
            })
        }
        MainViewMode::Diff => {
            let focused = model.focused.as_ref()?;
            Some(ImageFingerprint {
                old: focused.blobs.old_bytes.as_deref().map(hash_bytes),
                new: focused.blobs.new_bytes.as_deref().map(hash_bytes),
            })
        }
    }
}

/// What the terminal currently displays for one image placement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawnImage {
    pub key: ImageKey,
    pub area: Rect,
    /// Exact Kitty placement sequence (`a=p,...`) used, when drawn via Kitty image IDs.
    pub placement_cmd: Option<Vec<u8>>,
}

/// Preview state of the main pane.
#[derive(Debug, Default)]
pub struct PreviewState {
    /// The mode each class of file opens in, as last chosen this session.
    pub modes: PreviewDefaults,
    /// Whether the main pane shows the preview now.
    pub active: bool,
    /// First laid-out Markdown line in the viewport.
    pub scroll: usize,
    /// The terminal's graphics protocol, detected at startup. `None` in tests and on
    /// terminals that draw no images.
    pub graphics: Option<GraphicsProtocol>,
    /// Bumped whenever a file's content changes; work prepared for an earlier load is ignored.
    pub generation: u64,
    /// Content fingerprint of the image blobs currently associated with `generation`.
    image_fingerprint: Option<ImageFingerprint>,
    /// How a changed image is compared, as last chosen this session.
    pub compare: CompareMode,
    /// The picture [`CompareMode::Flip`] shows now.
    pub flip_side: PictureSide,

    doc: Option<MarkdownDoc>,
    html_notice: Option<String>,
    lines: Vec<MdLine>,
    lines_width: u16,
    /// Source line the preview should open at once it is laid out.
    pending_line: Option<u32>,

    /// Parsed CSV/TSV table of the focused file, built once per file load.
    table: Option<TablePreview>,
    /// Terminal cell width of each table column, measured once on parse.
    table_col_widths: Vec<usize>,
    /// Horizontal scroll offset of the table preview, in terminal cells.
    pub table_scroll_x: usize,
    /// Maximum horizontal scroll offset of the table preview at the last rendered width.
    table_max_scroll_x: usize,

    /// Image areas of the frame just rendered.
    pub image_slots: Vec<ImageSlot>,
    /// Finished image preparations of the current file.
    pub prepared: HashMap<ImageKey, Result<PreparedImage, String>>,
    /// Preparations of the current file handed to the worker.
    pub requested: HashSet<ImageKey>,
    /// Preparations the worker has not answered yet, of this file or an earlier one. Capped,
    /// so resizing or paging through images never queues more than a couple of decodes.
    pub in_flight: usize,
    /// Images on screen now, as the runtime last wrote them.
    pub drawn: Vec<DrawnImage>,
    /// Next positive Kitty image id to assign (`>= 1`).
    pub next_kitty_id: u32,
    /// Kitty image ids currently stored in the terminal's RAM for `kitty_uploaded_generation`.
    pub kitty_uploaded: HashSet<u32>,
    /// Generation whose Kitty images are currently uploaded in the terminal.
    pub kitty_uploaded_generation: u64,
    /// Draw the next frame with ordinary blank cells where images go, so the frame after it
    /// rewrites those cells and erases what the terminal has there.
    pub blank_images: bool,
    /// Terminal size (columns, rows) the images in `drawn` were written to.
    pub drawn_on: Option<(u16, u16)>,
}

impl PreviewState {
    pub fn new(modes: PreviewDefaults) -> Self {
        Self {
            modes,
            ..Self::default()
        }
    }

    /// Allocates the next positive Kitty image ID (`>= 1`).
    pub fn alloc_kitty_id(&mut self) -> u32 {
        self.next_kitty_id = self.next_kitty_id.wrapping_add(1);
        if self.next_kitty_id == 0 {
            self.next_kitty_id = 1;
        }
        self.next_kitty_id
    }

    /// Keeps a finished image preparation. Each pane size the file is shown at has its own,
    /// so the oldest sizes are dropped once a few have piled up (resizing, toggling panes).
    /// Size-independent reusable Kitty images of the active file are kept until the file changes.
    pub fn remember_prepared(&mut self, key: ImageKey, result: Result<PreparedImage, String>) {
        if !key.is_reusable() && self.prepared.len() >= MAX_PREPARED_IMAGES {
            let shown: Vec<ImageKey> = self.drawn.iter().map(|d| d.key).collect();
            self.prepared
                .retain(|k, _| shown.contains(k) || k.is_reusable());
        }
        self.prepared.insert(key, result);
    }

    /// Number of laid-out Markdown lines (0 until a Markdown preview was rendered).
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The source line of the block at the top of the Markdown viewport.
    pub fn top_source_line(&self) -> Option<u32> {
        self.lines.get(self.scroll).map(|l| l.source_line)
    }
}

/// Whether both sides of the focused changed image have identical pixel dimensions.
/// When true, `Picture::Flip(side)` has the exact same layout as `Picture::Side(side)` and can
/// reuse an already-uploaded Kitty image with zero re-decoding or re-transmission.
pub fn sides_have_same_size(model: &AppModel) -> bool {
    let Some(focused) = &model.focused else {
        return false;
    };
    match (
        focused.preview.old.as_ref().and_then(|p| p.image),
        focused.preview.new.as_ref().and_then(|p| p.image),
    ) {
        (Some(a), Some(b)) => (a.width, a.height) == (b.width, b.height),
        _ => false,
    }
}

/// Finds the prepared key matching `(picture, area)` for the current generation, preferring an
/// exact `(columns, rows)` entry and falling back to a size-independent Kitty image (and
/// sharing `Side(side)` for `Flip(side)` when both sides have equal dimensions).
pub fn lookup_prepared_key(model: &AppModel, picture: Picture, area: Rect) -> Option<ImageKey> {
    let generation = model.preview.generation;
    let exact = ImageKey {
        generation,
        picture,
        columns: area.width,
        rows: area.height,
    };
    if model.preview.prepared.contains_key(&exact) {
        return Some(exact);
    }
    let reusable = ImageKey::reusable(generation, picture);
    if model.preview.prepared.contains_key(&reusable) {
        return Some(reusable);
    }
    if let Picture::Flip(side) = picture
        && sides_have_same_size(model)
    {
        let shared = ImageKey::reusable(generation, Picture::Side(side));
        if model.preview.prepared.contains_key(&shared) {
            return Some(shared);
        }
    }
    None
}

/// Whether the terminal can draw a picture of the file in the pane. In a diff one side is
/// enough: the side it cannot draw says so in its own panel.
fn draws_a_side(model: &AppModel, format: ImageFormat) -> bool {
    let drawable = |side: &Option<BlobPreview>| {
        side.as_ref().is_some_and(|p| {
            p.is_available() && matches!(p.kind, PreviewKind::Image(f) if f.supports_pixel_decode())
        })
    };
    match (model.main_view_mode, &model.focused) {
        (MainViewMode::Diff, Some(f)) => drawable(&f.preview.old) || drawable(&f.preview.new),
        _ => format.supports_pixel_decode(),
    }
}

/// What the focused file can be previewed as in the current view, if anything.
pub fn subject(model: &AppModel) -> Option<PreviewSubject> {
    let (kind, mut unavailable) = match model.main_view_mode {
        MainViewMode::Source => {
            let preview = model.source_view.as_ref()?.preview.as_ref()?;
            (preview.kind, preview.unavailable.clone())
        }
        MainViewMode::Diff => {
            let focused = model.focused.as_ref()?;
            let kind = focused.preview.kind()?;
            let unavailable = if !kind.has_source_form() {
                // A binary diff has no hunks: a changed image is always whole.
                focused.preview.unavailable().map(str::to_string)
            } else if focused.preview.new.is_none() {
                Some("the file is deleted, so there is nothing to render".to_string())
            } else if !model.diff_opts.expand_all_context {
                Some(
                    "it needs the whole file (press F for full-file context or O for Source view)"
                        .to_string(),
                )
            } else {
                focused
                    .preview
                    .new
                    .as_ref()
                    .and_then(|p| p.unavailable.clone())
            };
            (kind, unavailable)
        }
    };

    if unavailable.is_none() {
        unavailable = match kind {
            PreviewKind::Svg => {
                Some("the terminal shows SVG as source; glintdiff-gui renders it".to_string())
            }
            PreviewKind::Mermaid => {
                Some("the terminal shows Mermaid as source; glintdiff-gui renders it".to_string())
            }
            PreviewKind::Image(format) if !draws_a_side(model, format) => Some(format!(
                "the terminal does not decode {}; glintdiff-gui renders it",
                format.label()
            )),
            PreviewKind::Image(_) if model.preview.graphics.is_none() => {
                Some("this terminal has no graphics protocol (Kitty, iTerm2 or Sixel)".to_string())
            }
            _ => None,
        };
    }
    Some(PreviewSubject { kind, unavailable })
}

/// Settles the preview after a file was loaded into the main pane. `kept` says the same file
/// was reloaded in the same view while its preview was showing, which keeps it showing.
/// When the underlying image bytes did not change (e.g. marking reviewed or adding a comment),
/// `generation` and the prepared image cache are preserved so nothing is re-decoded or redrawn.
pub fn on_file_loaded(model: &mut AppModel, kept: bool) {
    let fingerprint = image_fingerprint(model);
    let same_images =
        kept && fingerprint.is_some() && fingerprint == model.preview.image_fingerprint;

    let preview = &mut model.preview;
    preview.doc = None;
    preview.html_notice = None;
    preview.lines.clear();
    preview.lines_width = 0;
    preview.pending_line = None;
    preview.table = None;
    preview.table_col_widths.clear();
    if !same_images {
        preview.generation += 1;
        preview.image_fingerprint = fingerprint;
        preview.image_slots.clear();
        preview.prepared.clear();
        preview.requested.clear();
    }
    if !kept {
        preview.scroll = 0;
        preview.table_scroll_x = 0;
        preview.table_max_scroll_x = 0;
        preview.flip_side = PictureSide::New;
    }

    let (active, fallback_notice) = match subject(model) {
        Some(subject) if subject.unavailable.is_none() => {
            // A changed text file keeps its text diff as the primary view.
            let opens_rendered = model.preview.modes.mode(subject.kind.class())
                == PreviewMode::Preview
                && (model.main_view_mode == MainViewMode::Source
                    || !subject.kind.has_source_form());
            (kept || opens_rendered, None)
        }
        Some(subject)
            if matches!(subject.kind, PreviewKind::Table(_))
                && (kept
                    || (model.preview.modes.mode(subject.kind.class())
                        == PreviewMode::Preview
                        && model.main_view_mode == MainViewMode::Source)) =>
        {
            (
                false,
                subject
                    .unavailable
                    .map(|reason| format!("Showing source: {reason}.")),
            )
        }
        _ => (false, None),
    };
    model.preview.active = active;
    if let Some(notice) = fallback_notice {
        model.status_message = Some(notice);
    }
}

/// Toggles between the source and the rendered preview of the focused file, remembering the
/// choice for files of the same class.
pub fn toggle(model: &mut AppModel) {
    let Some(subject) = subject(model) else {
        model.status_message = Some("This file has no preview.".to_string());
        return;
    };
    if let Some(reason) = subject.unavailable {
        model.preview.active = false;
        model.status_message = Some(format!("Preview unavailable: {reason}."));
        return;
    }

    if model.preview.active {
        sync_cursor_to_preview(model);
        model.preview.active = false;
    } else {
        model.preview.pending_line = top_visible_source_line(model);
        model.preview.active = true;
    }
    let mode = if model.preview.active {
        PreviewMode::Preview
    } else {
        PreviewMode::Source
    };
    model.preview.modes.set_mode(subject.kind.class(), mode);
    model.status_message = Some(format!(
        "{}: opening as {} from now on (M toggles).",
        subject.kind.class().label(),
        mode.label().to_lowercase()
    ));
}

/// Lets the preview handle a message before the ordinary reducer does. Returns `true` when
/// the message was consumed.
pub fn intercept(model: &mut AppModel, msg: &Msg) -> bool {
    if matches!(msg, Msg::TogglePreview) {
        toggle(model);
        return true;
    }
    // The keys of the comparison belong to it alone: without a changed image in the preview
    // they do nothing.
    match msg {
        Msg::CycleImageCompare => {
            if comparing(model) {
                model.preview.compare = model.preview.compare.next();
            }
            return true;
        }
        Msg::ShowImageSide(side) => {
            if comparing(model) && model.preview.compare == CompareMode::Flip {
                model.preview.flip_side = *side;
            }
            return true;
        }
        _ => {}
    }
    if !model.preview.active || model.overlay != Overlay::None {
        return false;
    }
    // These act on a line, from whichever pane has the keyboard. Give them the line the
    // reader is looking at, then let the ordinary reducer handle them.
    if matches!(
        msg,
        Msg::OpenCommentComposer
            | Msg::OpenInEditor
            | Msg::ToggleHunkReviewed
            | Msg::FlagHunk
            | Msg::GoToDefinition
            | Msg::PeekDefinition
    ) {
        sync_cursor_to_preview(model);
        return false;
    }
    if model.focus != FocusPane::Diff {
        return false;
    }
    if matches!(subject(model).map(|s| s.kind), Some(PreviewKind::Table(_))) {
        match msg {
            Msg::MoveRight => {
                model.preview.table_scroll_x = model
                    .preview
                    .table_scroll_x
                    .saturating_add(8)
                    .min(model.preview.table_max_scroll_x);
                return true;
            }
            Msg::MoveLeft => {
                model.preview.table_scroll_x = model.preview.table_scroll_x.saturating_sub(8);
                return true;
            }
            _ => {}
        }
    }
    let scroll = model.preview.scroll;
    let scrolled = match msg {
        Msg::MoveDown => Some(scroll.saturating_add(1)),
        Msg::MoveUp => Some(scroll.saturating_sub(1)),
        Msg::HalfPageDown(step) => Some(scroll.saturating_add(*step)),
        Msg::HalfPageUp(step) => Some(scroll.saturating_sub(*step)),
        Msg::JumpTop => Some(0),
        // Clamped to the last page when the pane is rendered.
        Msg::JumpBottom => Some(usize::MAX),
        _ => None,
    };
    if let Some(scroll) = scrolled {
        model.preview.scroll = scroll;
        // The reader moved: a position still waiting to be applied no longer counts.
        model.preview.pending_line = None;
        return true;
    }
    false
}

/// The first source line shown in the text view, where a preview should open.
fn top_visible_source_line(model: &AppModel) -> Option<u32> {
    model.diff_rows[model.diff_scroll.min(model.diff_rows.len())..]
        .iter()
        .find_map(|row| match row {
            DiffVisualRow::SourceLine { line_no, .. } => Some(*line_no),
            DiffVisualRow::UnifiedLine { line, .. } => line.new_line,
            DiffVisualRow::SplitRow { row, .. } => row.right.as_ref().and_then(|l| l.new_line),
            _ => None,
        })
}

/// Moves the text view's cursor to the source line at the top of the Markdown preview, so
/// leaving the preview (or anchoring a comment from it) lands where the reader was.
fn sync_cursor_to_preview(model: &mut AppModel) {
    let Some(target) = model.preview.top_source_line() else {
        return;
    };
    // The nearest row at or after the target line: a block can start on a line the text
    // view folds away.
    let row = model.diff_rows.iter().position(|row| match row {
        DiffVisualRow::SourceLine { line_no, .. } => *line_no >= target,
        DiffVisualRow::UnifiedLine { line, .. } => line.new_line.is_some_and(|n| n >= target),
        DiffVisualRow::SplitRow { row, .. } => row
            .right
            .as_ref()
            .and_then(|l| l.new_line)
            .is_some_and(|n| n >= target),
        _ => false,
    });
    if let Some(row) = row {
        model.diff_cursor = row;
        model.diff_scroll = row;
    }
}

/// Extra placeholder rows for a previewable file shown as text: what it is, and why it is not
/// (or how it can be) previewed.
pub fn notice_rows(model: &AppModel) -> Vec<DiffVisualRow> {
    let Some(subject) = subject(model) else {
        return Vec::new();
    };
    if !subject.kind.is_picture() {
        return Vec::new();
    }
    let mut rows: Vec<String> = match model.main_view_mode {
        MainViewMode::Source => model
            .source_view
            .as_ref()
            .and_then(|sv| sv.preview.as_ref())
            .map(|p| vec![p.describe()])
            .unwrap_or_default(),
        MainViewMode::Diff => model
            .focused
            .as_ref()
            .map(|f| describe_sides(&f.preview))
            .unwrap_or_default(),
    };
    match subject.unavailable {
        Some(reason) => {
            rows.push(format!("No image preview: {reason}."));
            rows.push("Press e to open the file in your editor.".to_string());
        }
        None => rows.push("Press M to preview the image.".to_string()),
    }
    rows.into_iter()
        .map(|text| DiffVisualRow::Notice { text })
        .collect()
}

/// Whether the preview shows a changed image with an old and a new picture to compare.
pub fn comparing(model: &AppModel) -> bool {
    model.preview.active
        && model.overlay == Overlay::None
        && model.main_view_mode == MainViewMode::Diff
        && model
            .focused
            .as_ref()
            .is_some_and(|f| f.preview.is_comparable())
}

/// What a picture preview says about the comments of the file it shows, when it has any: how
/// many there are and the key that leads to them. Only a changed file's: the Source view
/// shows a file without its comments in either form.
pub fn comments_note(model: &AppModel) -> Option<String> {
    if model.main_view_mode != MainViewMode::Diff {
        return None;
    }
    let note = model.focused.as_ref()?.comments_note()?;
    Some(format!("{note} · M to read"))
}

/// One line per existing side of a changed image, plus the change between them.
fn describe_sides(preview: &DiffPreview) -> Vec<String> {
    let mut rows = Vec::new();
    match (&preview.old, &preview.new) {
        (Some(old), Some(new)) => {
            rows.push(format!("Old: {}", old.describe()));
            rows.push(format!("New: {}", new.describe()));
            if let Some(change) = preview.describe_change() {
                rows.push(format!("Change: {change}"));
            }
        }
        (None, Some(new)) => rows.push(format!("Added: {}", new.describe())),
        (Some(old), None) => rows.push(format!("Deleted: {}", old.describe())),
        (None, None) => {}
    }
    rows
}

/// The main pane's title while the preview shows.
pub fn pane_title(model: &AppModel) -> Option<String> {
    if !model.preview.active {
        return None;
    }
    let subject = subject(model)?;
    let path = model.focused_path.as_deref().unwrap_or("");
    Some(format!(" {path} [Preview · {}] ", subject.kind.label()))
}

/// Renders the preview into the main pane. `area` is the pane with its border, `inner` the
/// space inside it.
pub fn render_preview(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect, inner: Rect) {
    match subject(model).map(|s| s.kind) {
        Some(PreviewKind::Markdown) => render_markdown(model, frame, area, inner),
        Some(PreviewKind::Html) => render_html(model, frame, area, inner),
        Some(PreviewKind::Table(format)) => render_table(model, format, frame, area, inner),
        Some(PreviewKind::Image(_)) => render_pictures(model, frame, inner),
        _ => {}
    }
}

fn markdown_source(model: &AppModel) -> Option<&str> {
    match model.main_view_mode {
        MainViewMode::Source => model.source_view.as_ref().map(|sv| sv.blob.text.as_str()),
        MainViewMode::Diff => model.focused.as_ref().map(|f| f.blobs.new_text.as_str()),
    }
}

fn render_markdown(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect, inner: Rect) {
    let t = model.tui_theme.clone();
    if model.preview.doc.is_none() {
        let doc = markdown_source(model)
            .map(parse_markdown_file)
            .unwrap_or_default();
        model.preview.doc = Some(doc);
        model.preview.lines_width = 0;
    }
    // One column of breathing room on each side of the text.
    let text_area = Rect {
        x: inner.x.saturating_add(1),
        width: inner.width.saturating_sub(2),
        ..inner
    };
    let preview = &mut model.preview;
    if preview.lines_width != text_area.width {
        // Re-wrapping moves every line: keep the block at the top of the viewport there.
        let keep = preview.pending_line.or(preview.top_source_line());
        if let Some(doc) = &preview.doc {
            preview.lines = layout_markdown(doc, text_area.width, &t);
        }
        preview.lines_width = text_area.width;
        preview.pending_line = keep;
    }
    if let Some(target) = preview.pending_line.take() {
        // Open at the start of the block the reader was in: the last block that begins at
        // or before the target line.
        preview.scroll = preview
            .lines
            .iter()
            .rposition(|l| l.source_line <= target)
            .map(|last| {
                let block_line = preview.lines[last].source_line;
                preview.lines[..=last]
                    .iter()
                    .rposition(|l| l.source_line != block_line)
                    .map_or(0, |before| before + 1)
            })
            .unwrap_or(0);
    }

    let height = usize::from(inner.height);
    let max_scroll = preview.lines.len().saturating_sub(height);
    preview.scroll = preview.scroll.min(max_scroll);
    // The document's own links are underlined too, and point where the document says.
    model.links.mark_foreign(text_area);

    if preview.lines.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "This Markdown file is empty.",
                Style::default().fg(t.muted),
            ))
            .style(t.surface_style()),
            text_area,
        );
        return;
    }

    let end = (preview.scroll + height).min(preview.lines.len());
    let visible: Vec<Line<'static>> = preview.lines[preview.scroll..end]
        .iter()
        .map(|l| l.line.clone())
        .collect();
    frame.render_widget(Paragraph::new(visible).style(t.surface_style()), text_area);
    render_scrollbar(
        frame,
        &t,
        border_track(area, inner),
        // The main pane's border, which the track runs on.
        t.border_style(model.focus == FocusPane::Diff),
        preview.lines.len(),
        height,
        preview.scroll,
    );
}

fn render_html(model: &mut AppModel, frame: &mut Frame<'_>, area: Rect, inner: Rect) {
    let t = model.tui_theme.clone();
    if model.preview.doc.is_none() {
        let parsed = markdown_source(model).map(parse_html).unwrap_or_default();
        model.preview.doc = Some(parsed.doc);
        model.preview.html_notice = parsed.truncated_notice;
        model.preview.lines_width = 0;
    }
    let text_area = Rect {
        x: inner.x.saturating_add(1),
        width: inner.width.saturating_sub(2),
        ..inner
    };
    let preview = &mut model.preview;
    if preview.lines_width != text_area.width {
        let keep = preview.pending_line.or(preview.top_source_line());
        if let Some(doc) = &preview.doc {
            preview.lines = layout_markdown(doc, text_area.width, &t);
        }
        preview.lines_width = text_area.width;
        preview.pending_line = keep;
    }
    if let Some(target) = preview.pending_line.take() {
        preview.scroll = preview
            .lines
            .iter()
            .rposition(|l| l.source_line <= target)
            .map(|last| {
                let block_line = preview.lines[last].source_line;
                preview.lines[..=last]
                    .iter()
                    .rposition(|l| l.source_line != block_line)
                    .map_or(0, |before| before + 1)
            })
            .unwrap_or(0);
    }

    let notice_rows = u16::from(preview.html_notice.is_some() && text_area.height > 2);
    let body_area = Rect {
        y: text_area.y.saturating_add(notice_rows),
        height: text_area.height.saturating_sub(notice_rows),
        ..text_area
    };
    if let Some(notice) = preview.html_notice.as_deref()
        && notice_rows > 0
    {
        frame.render_widget(
            Paragraph::new(Line::styled(
                notice.to_string(),
                Style::default().fg(t.warn),
            ))
            .style(t.surface_style()),
            Rect {
                height: 1,
                ..text_area
            },
        );
    }

    let height = usize::from(body_area.height);
    let max_scroll = preview.lines.len().saturating_sub(height);
    preview.scroll = preview.scroll.min(max_scroll);
    model.links.mark_foreign(body_area);

    if preview.lines.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "This HTML file has no text content to preview.",
                Style::default().fg(t.muted),
            ))
            .style(t.surface_style()),
            body_area,
        );
        return;
    }

    let end = (preview.scroll + height).min(preview.lines.len());
    let visible: Vec<Line<'static>> = preview.lines[preview.scroll..end]
        .iter()
        .map(|l| l.line.clone())
        .collect();
    frame.render_widget(Paragraph::new(visible).style(t.surface_style()), body_area);
    render_scrollbar(
        frame,
        &t,
        border_track(area, inner),
        t.border_style(model.focus == FocusPane::Diff),
        preview.lines.len(),
        height,
        preview.scroll,
    );
}

/// Widest terminal cell width a single CSV/TSV column takes in the TUI table preview.
const MAX_TUI_TABLE_COL_WIDTH: usize = 36;
const MIN_TUI_TABLE_COL_WIDTH: usize = 4;

fn render_table(
    model: &mut AppModel,
    format: TableFormat,
    frame: &mut Frame<'_>,
    area: Rect,
    inner: Rect,
) {
    let t = model.tui_theme.clone();
    if model.preview.table.is_none() {
        let source = markdown_source(model).unwrap_or("");
        match parse_table(source, format) {
            Ok(table) => {
                let col_widths = measure_tui_table_widths(&table);
                model.preview.table_col_widths = col_widths;
                model.preview.table = Some(table);
            }
            Err(reason) => {
                let text_area = Rect {
                    x: inner.x.saturating_add(1),
                    width: inner.width.saturating_sub(2),
                    ..inner
                };
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        format!("Preview unavailable: {reason}."),
                        Style::default().fg(t.warn),
                    ))
                    .style(t.surface_style()),
                    text_area,
                );
                return;
            }
        }
    }

    let text_area = Rect {
        x: inner.x.saturating_add(1),
        width: inner.width.saturating_sub(2),
        ..inner
    };
    if text_area.width == 0 || text_area.height == 0 {
        return;
    }

    let preview = &mut model.preview;
    let Some(table) = preview.table.as_ref() else {
        return;
    };

    if table.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("This {} file is empty.", format.label()),
                Style::default().fg(t.muted),
            ))
            .style(t.surface_style()),
            text_area,
        );
        return;
    }

    let col_widths = &preview.table_col_widths;
    let gutter_digits = table.row_count().max(1).to_string().len().max(2);
    let gutter_total = gutter_digits + 3; // digits + " │ "
    let data_viewport_w = usize::from(text_area.width).saturating_sub(gutter_total);
    let total_data_w: usize =
        col_widths.iter().sum::<usize>() + col_widths.len().saturating_sub(1) * 3;
    let max_scroll_x = total_data_w.saturating_sub(data_viewport_w);
    preview.table_max_scroll_x = max_scroll_x;
    preview.table_scroll_x = preview.table_scroll_x.min(max_scroll_x);
    let scroll_x = preview.table_scroll_x;

    let truncation = table.truncation_notice();
    let header_lines = 1usize // summary bar
        + usize::from(truncation.is_some())
        + 2; // pinned column headers + separator rule
    let visible_rows = usize::from(text_area.height).saturating_sub(header_lines);
    let max_scroll = table.row_count().saturating_sub(visible_rows);
    preview.scroll = preview.scroll.min(max_scroll);

    let mut out_lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(text_area.height));

    // Summary line
    let mut summary_spans = vec![Span::styled(
        table.summary(),
        Style::default().fg(t.ink_secondary),
    )];
    if max_scroll_x > 0 {
        summary_spans.push(Span::styled(
            format!(" · ←/→ scroll ({scroll_x}/{max_scroll_x})"),
            Style::default().fg(t.muted),
        ));
    }
    out_lines.push(Line::from(summary_spans));

    if let Some(notice) = truncation {
        out_lines.push(Line::styled(notice, Style::default().fg(t.warn)));
    }

    let border_style = Style::default().fg(t.border);
    let muted_style = Style::default().fg(t.muted);
    let head_style = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let cell_style = Style::default().fg(t.ink);

    // Pinned column header row
    let mut head_line_spans = vec![
        Span::styled(
            format!("{:>width$}", "#", width = gutter_digits),
            muted_style,
        ),
        Span::styled(" │ ", border_style),
    ];
    let head_cells = build_table_row_spans(
        &table.headers,
        col_widths,
        &table.col_numeric,
        head_style,
        border_style,
        true,
    );
    head_line_spans.extend(slice_spans_horizontally(
        &head_cells,
        scroll_x,
        data_viewport_w,
    ));
    out_lines.push(Line::from(head_line_spans));

    // Pinned separator rule
    let mut rule_spans = vec![
        Span::styled("─".repeat(gutter_digits), border_style),
        Span::styled("─┼─", border_style),
    ];
    let mut data_rule = String::with_capacity(total_data_w);
    for (c, &w) in col_widths.iter().enumerate() {
        if c > 0 {
            data_rule.push_str("─┼─");
        }
        data_rule.push_str(&"─".repeat(w));
    }
    let rule_slice = slice_spans_horizontally(
        &[Span::styled(data_rule, border_style)],
        scroll_x,
        data_viewport_w,
    );
    rule_spans.extend(rule_slice);
    out_lines.push(Line::from(rule_spans));

    // Only build the data rows currently in view (`O(viewport)`).
    let end = (preview.scroll + visible_rows).min(table.row_count());
    for (idx, row) in table.rows[preview.scroll..end].iter().enumerate() {
        let row_num = preview.scroll + idx + 1;
        let mut line_spans = vec![
            Span::styled(
                format!("{row_num:>width$}", width = gutter_digits),
                muted_style,
            ),
            Span::styled(" │ ", border_style),
        ];
        let row_cells = build_table_row_spans(
            row,
            col_widths,
            &table.col_numeric,
            cell_style,
            border_style,
            false,
        );
        line_spans.extend(slice_spans_horizontally(
            &row_cells,
            scroll_x,
            data_viewport_w,
        ));
        out_lines.push(Line::from(line_spans));
    }

    frame.render_widget(
        Paragraph::new(out_lines).style(t.surface_style()),
        text_area,
    );
    render_scrollbar(
        frame,
        &t,
        border_track(area, inner),
        t.border_style(model.focus == FocusPane::Diff),
        table.row_count(),
        visible_rows.max(1),
        preview.scroll,
    );
    render_horizontal_scrollbar(
        frame,
        &t,
        bottom_border_track(area, inner),
        t.border_style(model.focus == FocusPane::Diff),
        total_data_w,
        data_viewport_w,
        scroll_x,
    );
}

fn measure_tui_table_widths(table: &TablePreview) -> Vec<usize> {
    let cols = table.column_count();
    let mut widths = vec![MIN_TUI_TABLE_COL_WIDTH; cols];
    for (c, head) in table.headers.iter().enumerate() {
        let w = display_cell(head).width();
        widths[c] = widths[c].max(w).min(MAX_TUI_TABLE_COL_WIDTH);
    }
    // Sample up to the first 1,000 rows so opening a 10,000-row CSV stays instant.
    for row in table.rows.iter().take(1_000) {
        for (c, cell) in row.iter().enumerate() {
            if widths[c] < MAX_TUI_TABLE_COL_WIDTH {
                let w = display_cell(cell).width();
                widths[c] = widths[c].max(w).min(MAX_TUI_TABLE_COL_WIDTH);
            }
        }
    }
    widths
}

fn build_table_row_spans(
    cells: &[String],
    col_widths: &[usize],
    col_numeric: &[bool],
    text_style: Style,
    border_style: Style,
    is_header: bool,
) -> Vec<Span<'static>> {
    let mut spans = Vec::with_capacity(col_widths.len() * 2);
    for (c, &width) in col_widths.iter().enumerate() {
        if c > 0 {
            spans.push(Span::styled(" │ ", border_style));
        }
        let raw = cells.get(c).map(String::as_str).unwrap_or("");
        let shown = display_cell(raw);
        let fitted = fit_cell_to_width(&shown, width);
        let shown_w = fitted.width();
        let pad = width.saturating_sub(shown_w);
        let right_align = !is_header && col_numeric.get(c).copied().unwrap_or(false);
        let cell_text = if right_align {
            format!("{}{fitted}", " ".repeat(pad))
        } else {
            format!("{fitted}{}", " ".repeat(pad))
        };
        spans.push(Span::styled(cell_text, text_style));
    }
    spans
}

fn fit_cell_to_width(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let target = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > target {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// Slices a horizontal sequence of styled spans to `[offset, offset + viewport)` in terminal
/// display cells, keeping style boundaries and wide Unicode glyphs aligned.
fn slice_spans_horizontally(
    spans: &[Span<'static>],
    offset: usize,
    viewport: usize,
) -> Vec<Span<'static>> {
    if viewport == 0 {
        return Vec::new();
    }
    let end = offset.saturating_add(viewport);
    let mut out = Vec::new();
    let mut col = 0usize;
    for span in spans {
        if col >= end {
            break;
        }
        let mut piece = String::new();
        for ch in span.content.chars() {
            let cw = ch.width().unwrap_or(0);
            let next = col + cw;
            if next <= offset {
                col = next;
                continue;
            }
            if col >= end {
                break;
            }
            if col < offset && next > offset {
                // Wide character starts before the left viewport edge: pad with a space.
                piece.push(' ');
            } else if next > end {
                // Wide character would cross the right viewport edge: stop here.
                col = next;
                break;
            } else {
                piece.push(ch);
            }
            col = next;
        }
        if !piece.is_empty() {
            out.push(Span::styled(piece, span.style));
        }
    }
    out
}

/// The sides of the focused file that exist, oldest first, with a label for each when there
/// is more than one thing to tell apart.
fn picture_sides(model: &AppModel) -> Vec<(PictureSide, &'static str, &BlobPreview)> {
    match model.main_view_mode {
        MainViewMode::Source => model
            .source_view
            .as_ref()
            .and_then(|sv| sv.preview.as_ref())
            .map(|p| vec![(PictureSide::New, "", p)])
            .unwrap_or_default(),
        MainViewMode::Diff => {
            let Some(focused) = &model.focused else {
                return Vec::new();
            };
            match (&focused.preview.old, &focused.preview.new) {
                (Some(old), Some(new)) => {
                    vec![
                        (PictureSide::Old, "Old", old),
                        (PictureSide::New, "New", new),
                    ]
                }
                (None, Some(new)) => vec![(PictureSide::New, "Added", new)],
                (Some(old), None) => vec![(PictureSide::Old, "Deleted", old)],
                (None, None) => Vec::new(),
            }
        }
    }
}

/// One picture the pane shows: its caption, and what goes in the area below it.
struct Panel {
    picture: Picture,
    caption: String,
    caption_color: Option<Color>,
    caption_rows: u16,
    unavailable: Option<String>,
    /// What the area says until the picture is ready.
    waiting: &'static str,
    /// Another picture to prepare for the same area without drawing it.
    warm: Option<Picture>,
}

fn render_pictures(model: &mut AppModel, frame: &mut Frame<'_>, inner: Rect) {
    let t = model.tui_theme.clone();
    let muted = Style::default().fg(t.muted);
    let change = match model.main_view_mode {
        MainViewMode::Diff => model
            .focused
            .as_ref()
            .and_then(|f| f.preview.describe_change()),
        MainViewMode::Source => None,
    };
    let mode = comparing(model).then_some(model.preview.compare);

    // What to draw, gathered before the frame borrows the model mutably.
    let caption_of = |label: &str, preview: &BlobPreview| {
        if label.is_empty() {
            preview.describe()
        } else {
            format!("{label} · {}", preview.describe())
        }
    };
    let side_panel = |(side, label, preview): (PictureSide, &str, &BlobPreview)| Panel {
        picture: Picture::Side(side),
        caption: caption_of(label, preview),
        caption_color: None,
        caption_rows: 1,
        unavailable: preview.unavailable.clone().or_else(|| match preview.kind {
            PreviewKind::Image(format) if !format.supports_pixel_decode() => Some(format!(
                "the terminal does not decode {}; glintdiff-gui renders it",
                format.label()
            )),
            _ => None,
        }),
        waiting: "Rendering image…",
        warm: None,
    };
    let sides = picture_sides(model);
    let panels: Vec<Panel> = match mode {
        None | Some(CompareMode::SideBySide) => sides.into_iter().map(side_panel).collect(),
        Some(CompareMode::Flip) => {
            let shown = model.preview.flip_side;
            sides
                .into_iter()
                .filter(|(side, _, _)| *side == shown)
                .map(|(side, label, preview)| Panel {
                    picture: Picture::Flip(side),
                    caption: caption_of(label, preview),
                    caption_color: Some(match side {
                        PictureSide::Old => t.del_sign,
                        PictureSide::New => t.add_sign,
                    }),
                    warm: Some(Picture::Flip(side.other())),
                    ..side_panel((side, label, preview))
                })
                .collect()
        }
        Some(CompareMode::Difference) => vec![Panel {
            picture: Picture::Difference,
            caption: "Difference".to_string(),
            caption_color: None,
            caption_rows: DIFFERENCE_CAPTION_ROWS,
            unavailable: model
                .focused
                .as_ref()
                .and_then(|f| difference_unavailable(&f.preview)),
            waiting: "Comparing the pixels…",
            warm: None,
        }],
    };
    if panels.is_empty() || inner.height == 0 {
        return;
    }

    let mut body = inner;
    if let Some(change) = change {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" Change: ", muted),
                Span::styled(change, Style::default().fg(t.ink)),
            ]))
            .style(t.surface_style()),
            Rect { height: 1, ..body },
        );
        body.y += 1;
        body.height = body.height.saturating_sub(1);
    }
    // The preview shows the picture only: the comments of the file are under the placeholder
    // that `M` leads to, so the pane says that there are some.
    if let Some(note) = comments_note(model)
        && body.height > 1
    {
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!(" {note}"),
                Style::default().fg(t.info),
            ))
            .style(t.surface_style()),
            Rect { height: 1, ..body },
        );
        body.y += 1;
        body.height -= 1;
    }
    // The modes are named on the last row of the pane, whichever is chosen, so the rows
    // above it stay where they are when the mode changes.
    if let Some(mode) = mode
        && body.height > 2
    {
        body.height -= 1;
        frame.render_widget(
            Paragraph::new(mode_line(mode, model.preview.flip_side, &t)).style(t.surface_style()),
            Rect {
                y: body.bottom(),
                height: 1,
                ..body
            },
        );
    }

    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(vec![
            Constraint::Ratio(1, panels.len() as u32);
            panels.len()
        ])
        .split(body);

    // An overlay is drawn in cells an image would cover, so images wait until it closes.
    let images_shown = model.overlay == Overlay::None && !model.preview.blank_images;
    let mut slots = Vec::new();
    for (panel, column) in panels.iter().zip(columns.iter()) {
        if column.height == 0 {
            continue;
        }
        // A one-cell margin keeps the picture off the caption and the pane border.
        let picture = Rect {
            x: column.x.saturating_add(1),
            y: column.y.saturating_add(panel.caption_rows),
            width: column.width.saturating_sub(2),
            height: column.height.saturating_sub(panel.caption_rows),
        };
        let prepared = lookup_prepared_key(model, panel.picture, picture)
            .and_then(|k| model.preview.prepared.get(&k));
        // What preparing the picture found is part of what it is called.
        let caption = match prepared {
            Some(Ok(PreparedImage {
                note: Some(note), ..
            })) => format!("{} · {note}", panel.caption),
            _ => panel.caption.clone(),
        };
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!(" {caption}"),
                Style::default()
                    .fg(panel.caption_color.unwrap_or(t.ink))
                    .add_modifier(Modifier::BOLD),
            ))
            .style(t.surface_style())
            .wrap(Wrap { trim: false }),
            Rect {
                height: panel.caption_rows.min(column.height),
                ..*column
            },
        );
        if picture.width == 0 || picture.height == 0 {
            continue;
        }

        let note = match (&panel.unavailable, prepared) {
            (Some(reason), _) => Some((format!("No preview: {reason}."), t.warn)),
            (None, Some(Err(reason))) => Some((format!("No preview: {reason}."), t.warn)),
            (None, Some(Ok(_))) => None,
            (None, None) => Some((panel.waiting.to_string(), t.muted)),
        };
        if panel.unavailable.is_none() {
            slots.push(ImageSlot {
                picture: panel.picture,
                area: picture,
                hidden: false,
            });
            slots.extend(panel.warm.map(|picture_to_warm| ImageSlot {
                picture: picture_to_warm,
                area: picture,
                hidden: true,
            }));
        }
        if let Some((text, color)) = note {
            // A reason can be longer than half a pane is wide.
            frame.render_widget(
                Paragraph::new(Line::styled(text, Style::default().fg(color)))
                    .style(t.surface_style())
                    .wrap(Wrap { trim: true }),
                picture,
            );
        } else if images_shown {
            // Cells under an image hold a marker instead of a space. The terminal diff then
            // rewrites them, erasing the image, as soon as the area shows anything else.
            let buffer = frame.buffer_mut();
            for y in picture.top()..picture.bottom() {
                for x in picture.left()..picture.right() {
                    if let Some(cell) = buffer.cell_mut((x, y)) {
                        cell.set_symbol(IMAGE_CELL);
                    }
                }
            }
        }
    }
    model.preview.image_slots = slots;
}

/// The row that names the ways to compare a changed image, the chosen one marked, and the
/// keys that act on it.
fn mode_line(mode: CompareMode, shown: PictureSide, t: &crate::theme::TuiTheme) -> Line<'static> {
    let muted = Style::default().fg(t.muted);
    let mut spans = vec![Span::styled(" Compare: ", muted)];
    for (i, candidate) in CompareMode::ALL.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" │ ", muted));
        }
        // Marked by more than colour: a terminal without colours shows the brackets.
        spans.push(if candidate == mode {
            Span::styled(
                format!("[{}]", candidate.label()),
                Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(candidate.label(), muted)
        });
    }
    let keys = match mode {
        CompareMode::Flip => match shown {
            PictureSide::Old => "   I next mode · < old (shown) · > new",
            PictureSide::New => "   I next mode · < old · > new (shown)",
        },
        _ => "   I next mode",
    };
    spans.push(Span::styled(keys, muted));
    Line::from(spans)
}

/// The bytes of one side of the focused file, for the worker to decode.
pub fn image_bytes(model: &AppModel, side: PictureSide) -> Option<(String, Vec<u8>)> {
    match model.main_view_mode {
        MainViewMode::Source => {
            let sv = model.source_view.as_ref()?;
            Some((sv.path.clone(), sv.blob.bytes.clone()?))
        }
        MainViewMode::Diff => {
            let focused = model.focused.as_ref()?;
            match side {
                PictureSide::Old => Some((
                    focused
                        .stat
                        .old_path
                        .clone()
                        .unwrap_or_else(|| focused.stat.path.clone()),
                    focused.blobs.old_bytes.clone()?,
                )),
                PictureSide::New => {
                    Some((focused.stat.path.clone(), focused.blobs.new_bytes.clone()?))
                }
            }
        }
    }
}

/// What the worker needs to prepare `picture` of the focused file: the bytes of the side or
/// sides it is made from, and for a flip the pixel sizes that give both sides one scale.
pub fn image_source(model: &AppModel, picture: Picture) -> Option<ImageSource> {
    match picture {
        Picture::Side(side) => {
            let (path, bytes) = image_bytes(model, side)?;
            Some(ImageSource::Alone { path, bytes })
        }
        Picture::Flip(side) => {
            let (path, bytes) = image_bytes(model, side)?;
            let preview = &model.focused.as_ref()?.preview;
            let size_of = |side: &Option<BlobPreview>| {
                let info = side.as_ref()?.image?;
                Some((info.width, info.height))
            };
            let (old, new) = (size_of(&preview.old)?, size_of(&preview.new)?);
            Some(ImageSource::Paired {
                path,
                bytes,
                size: match side {
                    PictureSide::Old => old,
                    PictureSide::New => new,
                },
                shared: (old.0.max(new.0), old.1.max(new.1)),
            })
        }
        Picture::Difference => {
            let (old_path, old_bytes) = image_bytes(model, PictureSide::Old)?;
            let (new_path, new_bytes) = image_bytes(model, PictureSide::New)?;
            Some(ImageSource::Difference {
                old_path,
                old_bytes,
                new_path,
                new_bytes,
            })
        }
    }
}

/// The pixel size of a terminal cell to prepare an image with.
fn cell_size(cell: Option<CellSize>, protocol: GraphicsProtocol) -> Result<CellSize, String> {
    match (cell, protocol) {
        (Some(cell), _) => Ok(cell),
        // Sixel pixels map one to one onto the screen, so a guessed cell size would draw
        // the image over its neighbours.
        (None, GraphicsProtocol::Sixel) => {
            Err("the terminal does not report its cell size, which Sixel needs".into())
        }
        (None, _) => Ok(CellSize::ASSUMED),
    }
}

/// Decodes an image, fits it into `columns` × `rows` cells and encodes it for `protocol`.
/// Runs on the worker thread: decoding and encoding take tens of milliseconds.
pub fn prepare_image(
    path: &str,
    bytes: &[u8],
    columns: u16,
    rows: u16,
    cell: Option<CellSize>,
    protocol: GraphicsProtocol,
    background: [u8; 3],
) -> Result<PreparedImage, String> {
    prepare(
        ImageSource::Alone {
            path: path.to_string(),
            bytes: bytes.to_vec(),
        },
        columns,
        rows,
        cell,
        protocol,
        background,
    )
}

/// Makes the image `source` describes, fits it into `columns` × `rows` cells and encodes it
/// for `protocol`. Runs on the worker thread. An image is decoded no larger than the area is
/// in pixels, with one exception: a difference is found between the two images as they are
/// stored, so both are decoded whole, within the caps of `glintdiff_core::preview`, and only
/// the fitted difference image is kept.
pub fn prepare(
    source: ImageSource,
    columns: u16,
    rows: u16,
    cell: Option<CellSize>,
    protocol: GraphicsProtocol,
    background: [u8; 3],
) -> Result<PreparedImage, String> {
    let cell = cell_size(cell, protocol)?;
    let area = Rect::new(0, 0, columns, rows);
    let (max_width, max_height) = (
        u32::from(columns) * u32::from(cell.width),
        u32::from(rows) * u32::from(cell.height),
    );
    let no_room = || "there is no room to draw the image".to_string();

    let (decoded, note) = match source {
        ImageSource::Alone { path, bytes } => {
            (decode_image(&path, &bytes, max_width, max_height)?, None)
        }
        ImageSource::Paired {
            path,
            bytes,
            size,
            shared,
        } => {
            // The two images together are fitted into the area, and this one takes its
            // share of that: both sides end up at one scale, each from the top-left cell.
            let fitted = graphics::fit(shared.0, shared.1, area, cell).ok_or_else(no_room)?;
            let share = |side: u32, of: u32, fitted: u32| {
                (u64::from(side) * u64::from(fitted) / u64::from(of.max(1))).max(1) as u32
            };
            let decoded = decode_image(
                &path,
                &bytes,
                share(size.0, shared.0, fitted.pixel_width),
                share(size.1, shared.1, fitted.pixel_height),
            )?;
            (decoded, None)
        }
        ImageSource::Difference {
            old_path,
            old_bytes,
            new_path,
            new_bytes,
        } => {
            let difference = compare_images(&old_path, &old_bytes, &new_path, &new_bytes)?;
            let found = difference.stats.describe();
            (difference.fitted(max_width, max_height), Some(found))
        }
    };
    let placement = graphics::fit(decoded.width, decoded.height, area, cell).ok_or_else(no_room)?;
    let payload = graphics::encode(protocol, &decoded, placement, cell, background)?;
    Ok(PreparedImage {
        placement,
        payload,
        note,
        kitty: None,
    })
}

/// Per-generation decoded/diff cache owned by the background image worker so resizes and mode
/// switches never re-decode source blobs or re-run pixel comparisons. Strictly bounded to the
/// single focused file (cleared whenever `generation` changes).
#[derive(Default)]
pub struct ImageDecodeCache {
    generation: u64,
    decoded_sides: HashMap<PictureSide, DecodedImage>,
    difference: Option<ImageDifference>,
}

impl ImageDecodeCache {
    fn reset_if_stale(&mut self, generation: u64) {
        if self.generation != generation {
            self.generation = generation;
            self.decoded_sides.clear();
            self.difference = None;
        }
    }

    fn decoded_side(
        &mut self,
        side: PictureSide,
        path: &str,
        bytes: &[u8],
        need_w: u32,
        need_h: u32,
    ) -> Result<DecodedImage, String> {
        let need_w = need_w.max(1);
        let need_h = need_h.max(1);
        let sufficient = self.decoded_sides.get(&side).is_some_and(|img| {
            let w_ok = img.width >= need_w || img.width >= img.source_width;
            let h_ok = img.height >= need_h || img.height >= img.source_height;
            w_ok && h_ok
        });
        if !sufficient {
            let cap_w = need_w.clamp(DISPLAY_DECODE_CAP, MAX_IMAGE_SIDE);
            let cap_h = need_h.clamp(DISPLAY_DECODE_CAP, MAX_IMAGE_SIDE);
            let decoded = decode_image(path, bytes, cap_w, cap_h)?;
            self.decoded_sides.insert(side, decoded);
        }
        let cached = self
            .decoded_sides
            .get(&side)
            .expect("decoded side was just inserted");
        Ok(scale_decoded_image(cached, need_w, need_h))
    }
}

/// Fits `width` × `height` into `max_width` × `max_height`, keeping aspect ratio and never
/// scaling up.
fn fit_dimensions(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(max_width.max(1)), u64::from(max_height.max(1)));
    if w == 0 || h == 0 || (w <= mw && h <= mh) {
        return (width.max(1), height.max(1));
    }
    let (num, den) = if w * mh >= h * mw { (mw, w) } else { (mh, h) };
    (
        (w * num / den).clamp(1, mw) as u32,
        (h * num / den).clamp(1, mh) as u32,
    )
}

/// Prepares an image on the background image worker, reusing `cache` across resizes of the same
/// `key.generation` and emitting Kitty transmit-once (`a=t,i=<id>`) payloads when `kitty_id` is
/// supplied.
#[allow(clippy::too_many_arguments)]
pub fn prepare_cached(
    cache: &mut ImageDecodeCache,
    key: ImageKey,
    source: ImageSource,
    window: Option<WindowGeometry>,
    protocol: GraphicsProtocol,
    background: [u8; 3],
    kitty_id: Option<u32>,
) -> Result<PreparedImage, String> {
    cache.reset_if_stale(key.generation);
    let cell = cell_size(window.map(WindowGeometry::cell_size), protocol)?;
    let no_room = || "there is no room to draw the image".to_string();

    // Size-independent Kitty transmit-once path for `Side` and `Flip`: decode once up to the
    // window/display cap, transmit under `id`, and let Kitty place & scale it at any rect.
    if let (GraphicsProtocol::Kitty, Some(id), true) = (protocol, kitty_id, key.is_reusable()) {
        let cap_w = window
            .map_or(DISPLAY_DECODE_CAP, |w| u32::from(w.pixel_width))
            .clamp(DISPLAY_DECODE_CAP, MAX_IMAGE_SIDE);
        let cap_h = window
            .map_or(DISPLAY_DECODE_CAP, |w| u32::from(w.pixel_height))
            .clamp(DISPLAY_DECODE_CAP, MAX_IMAGE_SIDE);
        let side = match key.picture {
            Picture::Side(s) | Picture::Flip(s) => s,
            Picture::Difference => PictureSide::New,
        };
        let (image, source_width, source_height) = match source {
            ImageSource::Alone { path, bytes } => {
                let decoded = cache.decoded_side(side, &path, &bytes, cap_w, cap_h)?;
                let (sw, sh) = (decoded.source_width, decoded.source_height);
                (decoded, sw, sh)
            }
            ImageSource::Paired {
                path,
                bytes,
                size,
                shared,
            } => {
                let (canvas_w, canvas_h) = fit_dimensions(shared.0, shared.1, cap_w, cap_h);
                let share = |s: u32, of: u32, fitted: u32| {
                    (u64::from(s) * u64::from(fitted) / u64::from(of.max(1))).max(1) as u32
                };
                let target_w = share(size.0, shared.0, canvas_w);
                let target_h = share(size.1, shared.1, canvas_h);
                let decoded = cache.decoded_side(side, &path, &bytes, target_w, target_h)?;
                let image = if decoded.width == canvas_w && decoded.height == canvas_h {
                    decoded
                } else {
                    DecodedImage {
                        width: canvas_w,
                        height: canvas_h,
                        rgba: graphics::pad_to_canvas(&decoded, canvas_w, canvas_h),
                        source_width: shared.0,
                        source_height: shared.1,
                    }
                };
                (image, shared.0, shared.1)
            }
            ImageSource::Difference { .. } => {
                return Err("difference image requires an exact viewport size".to_string());
            }
        };
        let payload = graphics::encode_kitty_transmit(&image, id)?;
        let downscaled = image.width < source_width || image.height < source_height;
        let placement = Placement {
            columns: 0,
            rows: 0,
            pixel_width: image.width,
            pixel_height: image.height,
        };
        return Ok(PreparedImage {
            placement,
            payload,
            note: None,
            kitty: Some(KittyPrepared {
                id,
                source_width,
                source_height,
                downscaled,
                resizable: true,
            }),
        });
    }

    // Per-size path: Difference mode (so 1-pixel diffs survive downscaling), Sixel, iTerm2, or
    // Kitty without reported window pixel geometry.
    let area = Rect::new(0, 0, key.columns, key.rows);
    let (max_width, max_height) = (
        u32::from(key.columns) * u32::from(cell.width),
        u32::from(key.rows) * u32::from(cell.height),
    );
    let side = match key.picture {
        Picture::Side(s) | Picture::Flip(s) => s,
        Picture::Difference => PictureSide::New,
    };
    let (decoded, note) = match source {
        ImageSource::Alone { path, bytes } => (
            cache.decoded_side(side, &path, &bytes, max_width, max_height)?,
            None,
        ),
        ImageSource::Paired {
            path,
            bytes,
            size,
            shared,
        } => {
            let fitted = graphics::fit(shared.0, shared.1, area, cell).ok_or_else(no_room)?;
            let share = |s: u32, of: u32, fitted: u32| {
                (u64::from(s) * u64::from(fitted) / u64::from(of.max(1))).max(1) as u32
            };
            let decoded = cache.decoded_side(
                side,
                &path,
                &bytes,
                share(size.0, shared.0, fitted.pixel_width),
                share(size.1, shared.1, fitted.pixel_height),
            )?;
            (decoded, None)
        }
        ImageSource::Difference {
            old_path,
            old_bytes,
            new_path,
            new_bytes,
        } => {
            if cache.difference.is_none() {
                let diff = compare_images(&old_path, &old_bytes, &new_path, &new_bytes)?;
                cache.difference = Some(diff);
            }
            let diff = cache
                .difference
                .as_ref()
                .expect("difference was just computed");
            let found = diff.stats.describe();
            (diff.fitted(max_width, max_height), Some(found))
        }
    };
    let placement = graphics::fit(decoded.width, decoded.height, area, cell).ok_or_else(no_room)?;
    if let (GraphicsProtocol::Kitty, Some(id)) = (protocol, kitty_id) {
        let payload = graphics::encode_kitty_transmit_padded(&decoded, placement, cell, id)?;
        return Ok(PreparedImage {
            placement,
            payload,
            note,
            kitty: Some(KittyPrepared {
                id,
                source_width: decoded.width,
                source_height: decoded.height,
                downscaled: false,
                resizable: false,
            }),
        });
    }
    let payload = graphics::encode(protocol, &decoded, placement, cell, background)?;
    Ok(PreparedImage {
        placement,
        payload,
        note,
        kitty: None,
    })
}

/// The RGB of a theme colour, for protocols that need an opaque background.
pub fn rgb_of(color: Color) -> [u8; 3] {
    match color {
        Color::Rgb(r, g, b) => [r, g, b],
        Color::White | Color::Gray => [255, 255, 255],
        _ => [0, 0, 0],
    }
}
