//! Preview mode for the main pane: a previewable file rendered as what it is instead of as
//! text. Images are decoded by Rune's image cache (off the UI thread) and shown on a zoomable
//! stage; Markdown is laid out by `rune_kit::Markdown` from native text and layout widgets.
//!
//! The preview takes the place of the file body in a full-file view: the Source view, or a
//! diff with Full File context. A binary diff has no hunks, so a changed image is always whole.
//!
//! Nothing here reaches the network. Images a Markdown file links to are read from the
//! repository at the reviewed revision through `glintdiff-core`; any other link shows its alt
//! text.
//!
//! A preview reads whatever a file holds, so an error of ours in one must not end the review: a
//! panic while a preview is prepared ([`AppState::guard_preview`]) or drawn ([`render_body`]) is
//! caught, the pane says so and the rest of the window goes on. The panic hook has written its
//! crash report by then, and that report is kept ([`failure_note`]). Rows that are built only
//! when they scroll into view (those of a CSV or TSV table, of a long table in Markdown and of
//! an HTML file) are built by Rune outside the view and are not covered.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use glintdiff_core::crash::keep_report_of_caught_panic;
use glintdiff_core::font_settings::ResolvedFonts;
use glintdiff_core::markdown::{
    MdBlock, MdBlockKind, MdSpan, alert_segments, parse_markdown_file, resolve_repo_link,
};
use glintdiff_core::preview::{
    BlobPreview, PreviewDefaults, PreviewKind, PreviewMode, TableFormat, decoder_input,
    inspect_blob,
};
use glintdiff_core::preview_html::parse_html;
use glintdiff_core::preview_markdown::{self, normalize_mermaid_source};
use glintdiff_core::preview_table::{TablePreview, display_cell, parse_table};
use glintdiff_core::store::DiffSide;
use rune::{
    Color, Cursor, El, Icon, Image, ImageCache, ImageFilter, Pixels, ScrollPos, ScrollSource,
    ScrollSpec, TextStyle, Tx, Waker, col, el, row, text,
};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, Markdown, MarkdownStyle, ScrollBar, ScrollBarStyle, Stage, StageZoom};

use crate::compare_ui::{self, CompareUi};
use crate::front_matter_ui::{self, FrontMatterCard};
use crate::markdown_ui;
use crate::mermaid_ui::{self, DiagramId, DiagramViews, DiagramZoom, LookKey, PreparedDiagram};
use crate::theme::GuiTheme;
use crate::{AppState, MainViewMode};

/// Rune key of what the pane shows in place of a preview that panicked.
pub const PREVIEW_FAILED_KEY: &str = "preview-failed";
/// Scroll viewport of the rendered Markdown / HTML / table preview.
pub const PREVIEW_SCROLL_KEY: &str = "preview-scroll";
/// Scroll viewport of the Source view's text.
pub const SOURCE_SCROLL_KEY: &str = "source-scroll";
/// Scroll viewport of the diff.
pub const DIFF_SCROLL_KEY: &str = "diff-scroll";
/// Element key of the note a picture preview shows when the file has comments.
pub const COMMENTS_NOTE_KEY: &str = "preview-comments-note";

/// Most images of one Markdown file that are read from the repository, and most bytes read
/// for them. A document linking more shows the rest as their alt text.
const MAX_MARKDOWN_IMAGES: usize = 32;
const MAX_MARKDOWN_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// Longest side, in points, an image inside a Markdown preview or an SVG is rasterised to.
const INLINE_IMAGE_POINTS: f32 = 2048.0;

/// Size in points of one square of the checkerboard behind a transparent image.
const CHECKER_SQUARE: f32 = 8.0;

static ZOOM_IN: Icon = Icon {
    name: "glintdiff-zoom-in",
    view: 20.0,
    body: r#"<path d="M10 5V15M5 10H15" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"/>"#,
};
static ZOOM_OUT: Icon = Icon {
    name: "glintdiff-zoom-out",
    view: 20.0,
    body: r#"<path d="M5 10H15" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"/>"#,
};
static ZOOM_FIT: Icon = Icon {
    name: "glintdiff-zoom-fit",
    view: 20.0,
    body: r#"<path d="M5 8V5H8M12 5H15V8M15 12V15H12M8 15H5V12" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// What the focused file can be previewed as in the current view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewSubject {
    pub kind: PreviewKind,
    /// Why no preview can be shown right now. `None` when one can.
    pub unavailable: Option<String>,
}

/// One decoded (or decoding) picture of the focused file.
pub struct Picture {
    pub image: Image,
    /// The pixel size read from the file's header; an SVG's comes from the decoded drawing.
    header_size: Option<[f32; 2]>,
    /// An SVG has no pixels of its own, so fitting it may enlarge it.
    pub scalable: bool,
}

impl Picture {
    /// The picture's own size in points: one point per image pixel.
    pub fn natural_size(&self) -> Option<[f32; 2]> {
        self.header_size
            .or_else(|| self.image.intrinsic_size())
            .or_else(|| self.image.size().map(|[w, h]| [w as f32, h as f32]))
    }
}

/// A step of the image stage's zoom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomStep {
    In,
    Out,
    Fit,
    ActualSize,
}

/// What the Markdown preview of the focused file was found to hold when it loaded.
struct MarkdownPreview {
    /// Length of the text this was read from. The text of another length is another text,
    /// and is drawn whole until it has been read.
    source_len: usize,
    /// The front matter the file opens with, drawn above the document.
    front_matter: Option<FrontMatterCard>,
    /// Where the document starts in the file: after its front matter.
    body_start: usize,
    /// The document as the Markdown component draws it (`glintdiff_core::preview_markdown`).
    body: String,
    /// The document cut at its alerts.
    document: markdown_ui::Document,
    /// Images the document shows, by link as written in the file.
    images: Rc<HashMap<String, Image>>,
    /// Where pressing an image goes, by its link as written: the link it stands alone in.
    image_links: Rc<HashMap<String, String>>,
    /// The picture each `:name:` in the document stands for, by name: an image in a heading,
    /// a table cell, emphasis or a link, which the component draws on the line instead.
    inline_images: Rc<HashMap<String, String>>,
    /// Whether the document contained any image links at all; used to skip reloading when the
    /// repository file list arrives for image-free documents.
    has_image_links: bool,
    /// Fenced ```` ```mermaid ```` blocks prepared at document load time, keyed by normalised
    /// source. Drawn in frames without re-parsing.
    mermaid_diagrams: Rc<HashMap<String, PreparedDiagram>>,
    /// Theme and font metrics `mermaid_diagrams` were prepared for.
    mermaid_look: LookKey,
}

/// Inputs that determine a Mermaid diagram's resolved `LookKey`, cached so steady-state polls
/// skip rebuilding `GuiTheme` and `Kit` when neither theme nor fonts changed.
#[derive(Clone, PartialEq)]
struct MermaidThemeInputs {
    theme_spec: String,
    system_dark: bool,
    fonts: glintdiff_core::config::FontConfig,
    overrides: Option<glintdiff_core::theme::ThemeOverride>,
}

/// What a standalone `.mmd` / `.mermaid` file preview prepared when it loaded.
struct MermaidPreview {
    /// Length of the file text this was read from.
    source_len: usize,
    /// The prepared diagram (or parse / cap error), never parsed in a frame.
    diagram: PreparedDiagram,
    /// Theme and font metrics `diagram` was prepared for.
    look: LookKey,
}

/// What an inert `.html` / `.htm` file preview prepared when it loaded.
struct HtmlPreviewState {
    source_len: usize,
    markdown: String,
    /// [`markdown_ui::may_look_for_addresses`] of `markdown`.
    look_for_addresses: bool,
    truncated_notice: Option<String>,
    is_empty: bool,
}

/// What a `.csv` / `.tsv` table preview prepared when it loaded.
struct TablePreviewState {
    source_len: usize,
    table: Rc<TablePreview>,
    version: u64,
}

/// Preview state of the main pane.
pub struct PreviewUi {
    /// The mode each class of file opens in, as last chosen this session.
    pub modes: PreviewDefaults,
    /// Whether the main pane shows the preview now.
    pub active: bool,
    /// Preparing the preview of the file in the pane panicked: there is nothing to draw.
    failed: bool,
    /// Raised each time a preview is prepared, so that one whose drawing panicked is drawn again
    /// from the new content.
    prepared: u64,
    /// Whether the panic the pane tells about left a crash report. `None` until that is asked,
    /// once for each panic.
    report_kept: Cell<Option<bool>>,
    /// Makes drawing the preview of the file in the pane panic, for the scene and the tests of
    /// what the pane says then.
    pub(crate) panics_when_drawn: bool,
    /// Makes preparing a preview panic, for the tests.
    #[cfg(test)]
    pub(crate) panics_when_prepared: bool,

    waker: Option<Waker>,
    cache: Option<ImageCache>,
    pub old: Option<Picture>,
    pub new: Option<Picture>,
    pub old_zoom: StageZoom,
    pub new_zoom: StageZoom,
    /// How the two pictures of a changed image are compared.
    pub compare: CompareUi,
    /// The Markdown preview of the focused file, once it was loaded: the file is parsed
    /// for it once, not in every frame.
    markdown: Option<MarkdownPreview>,
    /// The standalone Mermaid file preview (`.mmd` / `.mermaid`), parsed once on load.
    mermaid: Option<MermaidPreview>,
    /// The inert HTML preview (`.html` / `.htm`), parsed once on load.
    html: Option<HtmlPreviewState>,
    /// The CSV/TSV table preview, parsed once on load.
    table: Option<TablePreviewState>,
    /// Monotonic stamp bumped each time a new table preview loads, for `virtual_rows_version`.
    table_version: u64,
    /// Fenced Mermaid diagrams in the active Markdown preview currently showing their source
    /// instead of the rendered diagram, keyed by `(segment_index, block_index)`.
    mermaid_source_shown: HashSet<(usize, usize)>,
    /// Scale and pan of each diagram on screen. Cleared with the file; layout is not redone.
    pub(crate) diagram_views: DiagramViews,
    /// Last theme/font inputs checked by `refresh_mermaid_theme`, so idle polls skip rebuilding
    /// `GuiTheme` and `Kit`.
    mermaid_theme_inputs: Option<MermaidThemeInputs>,
    /// Decoded images counted at the last poll, to notice when one finishes.
    ready_seen: usize,

    /// Where the text view and the preview are scrolled to, reported by their viewports.
    text_scroll: Rc<Cell<ScrollPos>>,
    preview_scroll: Rc<Cell<ScrollPos>>,
    /// Whether the reader's hand was what last moved the diff or source view.
    text_moved_by_hand: Rc<Cell<bool>>,
    /// Set right before a user-driven rail scroll (`tx.scroll_to_y` / `scroll_into_view_in`) so
    /// Rune's `ScrollSource::Programmatic` callback keeps `text_moved_by_hand` armed.
    manual_programmatic_scroll: Rc<Cell<bool>>,
    /// A viewport to scroll to a fraction of its height once it has been laid out.
    pending_scroll: Option<(&'static str, f32)>,
}

impl PreviewUi {
    pub fn new(modes: PreviewDefaults) -> Self {
        Self {
            modes,
            active: false,
            failed: false,
            prepared: 0,
            report_kept: Cell::new(None),
            panics_when_drawn: false,
            #[cfg(test)]
            panics_when_prepared: false,
            waker: None,
            cache: None,
            old: None,
            new: None,
            old_zoom: StageZoom::default(),
            new_zoom: StageZoom::default(),
            compare: CompareUi::default(),
            markdown: None,
            mermaid: None,
            html: None,
            table: None,
            table_version: 0,
            mermaid_source_shown: HashSet::new(),
            diagram_views: DiagramViews::default(),
            mermaid_theme_inputs: None,
            ready_seen: 0,
            text_scroll: Rc::default(),
            preview_scroll: Rc::default(),
            text_moved_by_hand: Rc::default(),
            manual_programmatic_scroll: Rc::default(),
            pending_scroll: None,
        }
    }

    /// How far down the diff or source view is scrolled, as its viewport last reported.
    pub(crate) fn text_scroll_offset(&self) -> f32 {
        self.text_scroll.get().offset[1]
    }

    /// Whether the diff or source view was last moved by the reader (wheel, scroll bar,
    /// overview rail, drag) and not by a key, a click or a jump that showed a line.
    pub(crate) fn text_moved_by_hand(&self) -> bool {
        self.text_moved_by_hand.get()
    }

    /// Marks the next programmatic scroll on the main pane as reader-driven (e.g. an overview
    /// rail jump or drag) so the off-screen cursor guard stays armed.
    pub(crate) fn mark_manual_scroll(&self) {
        self.manual_programmatic_scroll.set(true);
        self.text_moved_by_hand.set(true);
    }

    /// Clears any pending reader-driven scroll flag before a cursor-following scroll.
    pub(crate) fn clear_manual_scroll(&self) {
        self.manual_programmatic_scroll.set(false);
    }

    /// How wide the diff or source view is, as its viewport last reported: 0 before it has
    /// been laid out.
    pub(crate) fn text_viewport_width(&self) -> f32 {
        self.text_scroll.get().viewport[0]
    }

    /// Offset, range and height of the diff or source view, as its viewport last reported.
    pub(crate) fn text_scroll_pos(&self) -> ScrollPos {
        self.text_scroll.get()
    }

    /// Shared handle to the main pane's last reported [`ScrollPos`], for live-drawn chrome.
    pub(crate) fn text_scroll_handle(&self) -> Rc<Cell<ScrollPos>> {
        self.text_scroll.clone()
    }

    /// Offset, range and height of the rendered document, as its viewport last reported.
    pub(crate) fn preview_scroll_pos(&self) -> ScrollPos {
        self.preview_scroll.get()
    }

    /// Hands over the waker decoder threads use to ask for a frame when an image is ready.
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker.clone());
        // A cache made before the window existed cannot wake it.
        self.cache = None;
        self.compare.set_waker(Some(waker));
    }

    fn cache(&mut self) -> &ImageCache {
        let waker = self.waker.clone();
        self.cache
            .get_or_insert_with(|| ImageCache::new(waker.unwrap_or_else(|| Arc::new(|| {}))))
    }

    /// The waker a background thread asks for a frame with, once the window has handed it over.
    pub(crate) fn waker(&self) -> Option<Waker> {
        self.waker.clone()
    }

    fn images(&self) -> impl Iterator<Item = &Image> {
        self.old
            .iter()
            .chain(self.new.iter())
            .map(|p| &p.image)
            .chain(self.markdown.iter().flat_map(|m| m.images.values()))
    }

    /// Whether an image finished decoding since the last call, so the view shows it.
    pub fn poll(&mut self) -> bool {
        // A comparison of two pictures answers from its own thread.
        let compared = self.compare.poll(self.waker.clone());
        let ready = self.images().filter(|i| i.is_ready()).count();
        let changed = ready != self.ready_seen;
        self.ready_seen = ready;
        changed || compared
    }

    /// Blocks until every image of the preview is decoded. For headless frames and tests,
    /// where no window is there to be woken.
    pub fn wait_for_images(&mut self) {
        self.compare.wait(self.waker.clone());
        for image in self.images() {
            if image.wait().is_ok() {
                // Without a live GPU uploader, `Image::wait` can return as soon as the decode
                // slot is set and just before the worker flips `is_ready()`. Yield until that
                // flag lands so headless frames and tests never observe a half-published image.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while !image.is_ready() && std::time::Instant::now() < deadline {
                    std::thread::yield_now();
                }
            }
        }
        self.ready_seen = self.images().filter(|i| i.is_ready()).count();
    }

    /// Number of repository images the Markdown preview shows.
    pub fn markdown_image_count(&self) -> usize {
        self.markdown.as_ref().map_or(0, |m| m.images.len())
    }

    /// The repository images of the Markdown preview by their link as written (tests).
    #[cfg(test)]
    pub(crate) fn markdown_images(&self) -> Option<&HashMap<String, Image>> {
        self.markdown.as_ref().map(|m| m.images.as_ref())
    }

    /// The document as the Markdown component draws it, once the preview was read (tests).
    #[cfg(test)]
    pub(crate) fn markdown_body(&self) -> Option<&str> {
        self.markdown.as_ref().map(|m| m.body.as_str())
    }

    /// How many `:name:` pictures the Markdown preview draws on a line (tests).
    #[cfg(test)]
    pub(crate) fn markdown_inline_image_count(&self) -> usize {
        self.markdown.as_ref().map_or(0, |m| m.inline_images.len())
    }

    /// The front matter the previewed Markdown file opens with, if it has any.
    pub fn front_matter(&self) -> Option<&glintdiff_core::front_matter::FrontMatter> {
        let card = self.markdown.as_ref()?.front_matter.as_ref()?;
        Some(card.front_matter())
    }

    /// Toggles whether a fenced Mermaid diagram in the active Markdown preview shows its
    /// source instead of the rendered diagram.
    pub fn toggle_mermaid_source(&mut self, fence_id: (usize, usize)) {
        if !self.mermaid_source_shown.remove(&fence_id) {
            self.mermaid_source_shown.insert(fence_id);
        }
    }

    /// Whether a fenced Mermaid diagram is currently showing its source.
    #[cfg(test)]
    pub(crate) fn mermaid_source_is_shown(&self, fence_id: (usize, usize)) -> bool {
        self.mermaid_source_shown.contains(&fence_id)
    }

    /// Number of prepared Mermaid diagrams in the active Markdown preview (tests).
    #[cfg(test)]
    pub(crate) fn markdown_mermaid_count(&self) -> usize {
        self.markdown
            .as_ref()
            .map_or(0, |m| m.mermaid_diagrams.len())
    }

    /// Prepared standalone Mermaid diagram for the focused `.mmd` / `.mermaid` file (tests).
    #[cfg(test)]
    pub(crate) fn standalone_mermaid(&self) -> Option<&PreparedDiagram> {
        self.mermaid.as_ref().map(|m| &m.diagram)
    }

    /// What was loaded for the Markdown preview of `source`. `None` for any other text.
    fn markdown_of(&self, source: &str) -> Option<&MarkdownPreview> {
        self.markdown
            .as_ref()
            .filter(|m| m.source_len == source.len() && source.is_char_boundary(m.body_start))
    }

    /// What was loaded for the standalone Mermaid preview of `source`. `None` for any other text.
    fn mermaid_of(&self, source: &str) -> Option<&MermaidPreview> {
        self.mermaid
            .as_ref()
            .filter(|m| m.source_len == source.len())
    }

    /// What was loaded for the inert HTML preview of `source`. `None` for any other text.
    fn html_of(&self, source: &str) -> Option<&HtmlPreviewState> {
        self.html.as_ref().filter(|h| h.source_len == source.len())
    }

    /// What was loaded for the CSV/TSV table preview of `source`. `None` for any other text.
    fn table_of(&self, source: &str) -> Option<&TablePreviewState> {
        self.table.as_ref().filter(|t| t.source_len == source.len())
    }

    /// The lowered inert Markdown of the active HTML preview (tests).
    #[cfg(test)]
    pub(crate) fn html_markdown(&self) -> Option<&str> {
        self.html.as_ref().map(|h| h.markdown.as_str())
    }

    /// The parsed table of the active CSV/TSV preview (tests).
    #[cfg(test)]
    pub(crate) fn table_preview(&self) -> Option<&TablePreview> {
        self.table.as_ref().map(|t| t.table.as_ref())
    }

    /// Zooms the diagram under the pointer, or the focused one when the pointer is elsewhere.
    pub(crate) fn zoom_mermaid_at_pointer(&mut self, step: DiagramZoom, tx: &Tx) -> bool {
        let standalone = self.mermaid.is_some();
        let Some(id) = self
            .diagram_views
            .target(tx, &self.mermaid_source_shown, standalone)
        else {
            return false;
        };
        self.diagram_views.zoom(id, step)
    }

    /// Sets a diagram's scale and pan before the first frame, for a headless scene.
    pub(crate) fn seed_mermaid_zoom(&self, id: DiagramId, scale: f32, offset: [f32; 2]) {
        self.diagram_views.seed(id, scale, offset);
    }

    fn clear_file(&mut self, keep_diagram_view: bool) {
        self.clear_content();
        self.failed = false;
        self.panics_when_drawn = false;
        start_fitted(&mut self.old_zoom);
        start_fitted(&mut self.new_zoom);
        // A reload of the file on screen keeps each diagram's zoom and which fences show
        // their source. Another file starts fitted.
        if !keep_diagram_view {
            self.mermaid_source_shown.clear();
            self.diagram_views.clear();
        }
        self.mermaid_theme_inputs = None;
        self.ready_seen = 0;
        self.pending_scroll = None;
    }

    /// Drops everything that was prepared for the file.
    fn clear_content(&mut self) {
        self.old = None;
        self.new = None;
        self.markdown = None;
        self.mermaid = None;
        self.html = None;
        self.table = None;
    }

    /// Scrolls a freshly shown viewport to where the one it replaced was, once it knows its
    /// own height. Returns whether a scroll was requested.
    pub fn apply_pending_scroll(&mut self, tx: &mut Tx) -> bool {
        let Some((key, fraction)) = self.pending_scroll else {
            return false;
        };
        let pos = if key == PREVIEW_SCROLL_KEY {
            self.preview_scroll.get()
        } else {
            self.text_scroll.get()
        };
        // Not laid out yet: its viewport reports a size once it is.
        if pos.viewport[1] <= 0.0 {
            return false;
        }
        self.pending_scroll = None;
        if pos.max[1] <= 0.0 {
            return false;
        }
        tx.scroll_to_instant(key, 0.0, fraction * pos.max[1]);
        true
    }

    /// How far down the rendered preview is scrolled, as a fraction of its height.
    pub(crate) fn preview_fraction(&self) -> f32 {
        match self.pending_scroll {
            // Still on its way there.
            Some((PREVIEW_SCROLL_KEY, fraction)) => fraction,
            _ => scroll_fraction(self.preview_scroll.get()),
        }
    }

    /// The rendered preview opens `fraction` of its height down, once it has been laid out.
    pub(crate) fn return_to_fraction(&mut self, fraction: f32) {
        self.preview_scroll.set(ScrollPos::default());
        self.pending_scroll = Some((PREVIEW_SCROLL_KEY, fraction));
    }

    /// The fraction of its height the pending scroll will move a viewport to, if one waits.
    pub fn pending_scroll(&self) -> Option<(&'static str, f32)> {
        self.pending_scroll
    }
}

/// Back to the fit for another file. The zoom keeps the size it measured its stage at: the
/// stage can stay where it is while the file in it changes, and is then not measured again.
pub(crate) fn start_fitted(zoom: &mut StageZoom) {
    // What the zoom asks of a handler's commit is to land at once, and there is none here.
    zoom.fit(&mut Tx::default());
}

/// Shows one image pixel per point, from the middle of the picture.
fn show_actual_size(zoom: &mut StageZoom, picture: Option<([f32; 2], bool)>, tx: &mut Tx) {
    zoom.fit(tx);
    let Some((natural, scalable)) = picture else {
        return;
    };
    // The picture can be newer than the last view, which is what the zoom knows the fit of.
    if let Some(size) = zoom.measured_size() {
        zoom.measure(size, natural, scalable);
    }
    zoom.actual_size(tx);
}

/// The zoomable stage of one picture of `natural` points (or of two on one canvas), filling the
/// room it gets. The stage measures that room itself, which only layout knows.
pub(crate) fn picture_stage(
    lens: impl for<'a> Fn(&'a mut AppState) -> &'a mut StageZoom + 'static,
    zoom: &StageZoom,
    natural: [f32; 2],
    scalable: bool,
    picture: El,
    kit: &Kit,
) -> El {
    // The first frame, before the stage has been measured: the picture is drawn over it at its
    // own size (or the width there is, cut at the stage's edge), so no frame lacks it.
    let (staged, unmeasured) = match zoom.measured_size() {
        Some(_) => (picture, None),
        None => (el(), Some(picture)),
    };
    let stage = Stage::new(lens, natural, staged)
        .grows(scalable)
        .icons(&ZOOM_IN, &ZOOM_OUT, &ZOOM_FIT)
        .build_auto(zoom, kit);
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(stage)
        .children(unmeasured.map(|picture| {
            col()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .padding(24.0)
                .center()
                .clip_soft(0.0)
                .child(
                    picture
                        .w_full()
                        .max_w(natural[0])
                        .aspect_ratio(natural[0] / natural[1].max(1.0)),
                )
        }))
}

/// How far down a viewport is scrolled, from 0 (top) to 1 (bottom).
fn scroll_fraction(pos: ScrollPos) -> f32 {
    if pos.max[1] > 0.0 {
        (pos.offset[1] / pos.max[1]).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

impl AppState {
    /// What the focused file can be previewed as in the current view, if anything.
    pub fn preview_subject(&self) -> Option<PreviewSubject> {
        match self.main_view_mode {
            MainViewMode::Source => {
                let preview = self.source_view.as_ref()?.preview.as_ref()?;
                Some(PreviewSubject {
                    kind: preview.kind,
                    unavailable: preview.unavailable.clone(),
                })
            }
            MainViewMode::Diff => {
                let focused = self.focused.as_ref()?;
                let kind = focused.preview.kind()?;
                let unavailable = if !kind.has_source_form() {
                    // A binary diff has no hunks: a changed image is always whole.
                    focused.preview.unavailable().map(str::to_string)
                } else if focused.preview.new.is_none() {
                    Some("the file is deleted, so there is nothing to render".to_string())
                } else if !self.diff_opts.expand_all_context {
                    Some(
                        "it needs the whole file (turn on Full File, or open the Source view)"
                            .to_string(),
                    )
                } else {
                    focused
                        .preview
                        .new
                        .as_ref()
                        .and_then(|p| p.unavailable.clone())
                };
                Some(PreviewSubject { kind, unavailable })
            }
        }
    }

    /// Whether loading `path` into `mode` reloads the file whose preview is showing, which
    /// keeps the preview showing. Call before the load changes the selection.
    pub fn preview_kept(&self, path: &str, mode: MainViewMode) -> bool {
        self.preview.active && self.main_view_mode == mode && self.shown_path() == Some(path)
    }

    /// Settles the preview after a file was loaded into the main pane.
    pub fn sync_preview_after_load(&mut self, kept: bool) {
        // Of the same file, the pictures of a comparison stay until the ones of the new load
        // are asked for: the image cache then hands back those whose content is unchanged
        // instead of decoding them again, and the comparison keeps its place.
        let comparing = self
            .focused
            .as_ref()
            .filter(|_| kept && self.main_view_mode == MainViewMode::Diff)
            .filter(|f| f.preview.is_comparable())
            .map(|f| (f.stat.old_oid.clone(), f.stat.new_oid.clone()));
        let _held = comparing
            .is_some()
            .then(|| (self.preview.old.take(), self.preview.new.take()));
        match &comparing {
            Some(versions) => self.preview.compare.file_reloaded(versions),
            None => self.preview.compare.clear_file(),
        }
        self.preview.clear_file(kept);
        let (active, fallback_notice) = match self.preview_subject() {
            Some(subject) if subject.unavailable.is_none() => {
                // A changed text file keeps its text diff as the primary view.
                let opens_rendered = self.preview.modes.mode(subject.kind.class())
                    == PreviewMode::Preview
                    && (self.main_view_mode == MainViewMode::Source
                        || !subject.kind.has_source_form());
                (kept || opens_rendered, None)
            }
            Some(subject)
                if matches!(subject.kind, PreviewKind::Table(_))
                    && (kept
                        || (self.preview.modes.mode(subject.kind.class())
                            == PreviewMode::Preview
                            && self.main_view_mode == MainViewMode::Source)) =>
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
        self.preview.active = active;
        if let Some(notice) = fallback_notice {
            self.status_message = Some(notice);
        }
        if active {
            self.load_preview_content();
        }
    }

    /// Toggles between the source and the rendered preview of the focused file, remembering
    /// the choice for files of the same class.
    pub fn toggle_preview(&mut self) {
        let Some(subject) = self.preview_subject() else {
            self.status_message = Some("This file has no preview.".to_string());
            return;
        };
        if let Some(reason) = subject.unavailable {
            self.preview.active = false;
            self.status_message = Some(format!("Preview unavailable: {reason}."));
            return;
        }

        // Carry the reading position over: the new viewport opens as far down as the old one.
        let text_key = match self.main_view_mode {
            MainViewMode::Source => SOURCE_SCROLL_KEY,
            MainViewMode::Diff => DIFF_SCROLL_KEY,
        };
        let (from, to, target) = if self.preview.active {
            (
                &self.preview.preview_scroll,
                &self.preview.text_scroll,
                text_key,
            )
        } else {
            (
                &self.preview.text_scroll,
                &self.preview.preview_scroll,
                PREVIEW_SCROLL_KEY,
            )
        };
        let fraction = scroll_fraction(from.get());
        // Forget the target's last report: it has to lay out again before it can be scrolled.
        to.set(ScrollPos::default());

        self.preview.active = !self.preview.active;
        let mode = if self.preview.active {
            PreviewMode::Preview
        } else {
            PreviewMode::Source
        };
        self.preview.modes.set_mode(subject.kind.class(), mode);
        if self.preview.active {
            self.load_preview_content();
        } else {
            // The difference image is held while it is on screen, and computed again when
            // the preview comes back.
            self.preview.compare.drop_difference();
        }
        // Pictures are fitted to the pane, not scrolled.
        self.preview.pending_scroll =
            (!subject.kind.is_picture() && fraction > 0.0).then_some((target, fraction));
    }

    /// Steps the zoom of the image stages: the one both pictures share while they are
    /// compared on one stage, else the stage of each side.
    pub fn zoom_preview(&mut self, step: ZoomStep, tx: &mut Tx) {
        let step_zoom =
            |zoom: &mut StageZoom, picture: Option<([f32; 2], bool)>, tx: &mut Tx| match step {
                ZoomStep::In => zoom.zoom_in(tx),
                ZoomStep::Out => zoom.zoom_out(tx),
                ZoomStep::Fit => zoom.fit(tx),
                ZoomStep::ActualSize => show_actual_size(zoom, picture, tx),
            };
        let stacked = self.comparison_is_stacked();
        let preview = &mut self.preview;
        let staged = |picture: &Option<Picture>| {
            let picture = picture.as_ref()?;
            Some((picture.natural_size()?, picture.scalable))
        };
        let (old, new) = (staged(&preview.old), staged(&preview.new));
        if stacked {
            let both = old
                .zip(new)
                .map(|((old, old_scalable), (new, new_scalable))| {
                    (
                        compare_ui::canvas_size(old, new),
                        old_scalable && new_scalable,
                    )
                });
            step_zoom(&mut preview.compare.zoom, both, tx);
        } else {
            step_zoom(&mut preview.old_zoom, old, tx);
            step_zoom(&mut preview.new_zoom, new, tx);
        }
    }

    /// Whether a rendered document or table preview is what the main pane shows (so the keys
    /// that move the line cursor scroll it instead).
    pub fn markdown_preview_showing(&self) -> bool {
        self.preview.active
            && !self.preview.failed
            && self
                .preview_subject()
                .is_some_and(|s| !s.kind.is_picture() && s.unavailable.is_none())
    }

    /// Whether a CSV/TSV table preview is what the main pane shows (so `h`/`l` scroll sideways).
    pub fn table_preview_showing(&self) -> bool {
        self.preview.active
            && !self.preview.failed
            && self
                .preview_subject()
                .is_some_and(|s| matches!(s.kind, PreviewKind::Table(_)) && s.unavailable.is_none())
    }

    /// Whether the picture preview is what the main pane shows (so zoom keys apply).
    pub fn picture_preview_showing(&self) -> bool {
        self.preview.active
            && !self.preview.failed
            && self
                .preview_subject()
                .is_some_and(|s| s.kind.is_picture() && s.unavailable.is_none())
    }

    /// Runs `work`, which prepares what the preview draws. When it panics, what it prepared is
    /// dropped, the pane says that the preview failed, and the app goes on.
    pub(crate) fn guard_preview<T: Default>(&mut self, work: impl FnOnce(&mut Self) -> T) -> T {
        self.preview.failed = false;
        self.preview.prepared = self.preview.prepared.wrapping_add(1);
        // The work only fills in the preview's own content, which goes when it does not finish.
        let work = AssertUnwindSafe(|| {
            #[cfg(test)]
            if self.preview.panics_when_prepared {
                panic!("this preview was asked to fail");
            }
            work(self)
        });
        catch_unwind(work).unwrap_or_else(|_| {
            let report_kept = keep_report_of_caught_panic();
            self.preview.clear_content();
            self.preview.compare.drop_difference();
            self.preview.failed = true;
            self.preview.report_kept.set(Some(report_kept));
            // Another theme or font is worth another try, the same one is not.
            let inputs = self.mermaid_theme_inputs(self.system_dark.get());
            self.preview.mermaid_theme_inputs = Some(inputs);
            T::default()
        })
    }

    /// Loads what the active preview draws: the pictures of the focused file, a Markdown
    /// document (with its images and Mermaid diagrams), or a standalone Mermaid file.
    fn load_preview_content(&mut self) {
        self.guard_preview(Self::prepare_preview_content);
    }

    fn prepare_preview_content(&mut self) {
        let Some(subject) = self.preview_subject() else {
            return;
        };
        if subject.kind.is_picture() {
            let (old, new) = self.picture_sources();
            self.preview.old = old.and_then(|(bytes, info)| self.load_picture(bytes, &info));
            self.preview.new = new.and_then(|(bytes, info)| self.load_picture(bytes, &info));
            self.load_comparison();
        } else if subject.kind == PreviewKind::Mermaid {
            if self.preview.mermaid.is_none() {
                self.load_mermaid_preview();
            }
        } else if subject.kind == PreviewKind::Html {
            if self.preview.html.is_none() {
                self.load_html_preview();
            }
        } else if let PreviewKind::Table(format) = subject.kind {
            if self.preview.table.is_none() {
                self.load_table_preview(format);
            }
        } else if self.preview.markdown.is_none() {
            self.load_markdown_preview();
        }
    }

    /// The bytes and preview facts of each side of the focused picture that can be shown.
    #[allow(clippy::type_complexity)]
    fn picture_sources(
        &self,
    ) -> (
        Option<(Vec<u8>, BlobPreview)>,
        Option<(Vec<u8>, BlobPreview)>,
    ) {
        let side = |bytes: Option<&Vec<u8>>, preview: Option<&BlobPreview>| {
            let preview = preview.filter(|p| p.is_available())?;
            Some((bytes?.clone(), preview.clone()))
        };
        match self.main_view_mode {
            MainViewMode::Source => (
                None,
                self.source_view
                    .as_ref()
                    .and_then(|sv| side(sv.blob.bytes.as_ref(), sv.preview.as_ref())),
            ),
            MainViewMode::Diff => match &self.focused {
                Some(f) => (
                    side(f.blobs.old_bytes.as_ref(), f.preview.old.as_ref()),
                    side(f.blobs.new_bytes.as_ref(), f.preview.new.as_ref()),
                ),
                None => (None, None),
            },
        }
    }

    /// Hands one picture to the image cache, which decodes it off the UI thread. `info` has
    /// already passed the byte and pixel caps in `glintdiff-core`.
    fn load_picture(&mut self, bytes: Vec<u8>, info: &BlobPreview) -> Option<Picture> {
        let cache = self.preview.cache();
        match info.kind {
            PreviewKind::Image(_) => {
                let size = info.image?;
                // Never enlarged, and only the first frame of an animation: the caps bound
                // one frame, not a whole animation.
                let side = size.width.max(size.height) as f32;
                Some(Picture {
                    image: cache.load_scaled(decoder_input(info, bytes), side, 1.0),
                    header_size: Some([size.width as f32, size.height as f32]),
                    scalable: false,
                })
            }
            PreviewKind::Svg => Some(Picture {
                image: cache.load_scaled(bytes, INLINE_IMAGE_POINTS, 1.0),
                header_size: None,
                scalable: true,
            }),
            PreviewKind::Markdown
            | PreviewKind::Mermaid
            | PreviewKind::Html
            | PreviewKind::Table(_) => None,
        }
    }

    /// The Markdown the preview renders: the file in the Source view, or the new side of a
    /// diff.
    pub fn preview_markdown_source(&self) -> Option<(&str, &str)> {
        match self.main_view_mode {
            MainViewMode::Source => self
                .source_view
                .as_ref()
                .map(|sv| (sv.path.as_str(), sv.blob.text.as_str())),
            MainViewMode::Diff => self
                .focused
                .as_ref()
                .map(|f| (f.stat.path.as_str(), f.blobs.new_text.as_str())),
        }
    }

    /// The repository file a link written in the previewed Markdown file names, if it names
    /// one. A link that resolves outside the repository, or to a path that is not one of its
    /// files (ignored, missing, or reached through a directory symlink), names none.
    fn repo_link_target(&mut self, link: &str) -> Option<String> {
        let (base, _) = self.preview_markdown_source()?;
        let path = resolve_repo_link(base, link)?;
        self.ensure_repo_files_loaded();
        self.repo_files.binary_search(&path).is_ok().then_some(path)
    }

    /// Reads what the Markdown preview draws besides the text: the front matter the file
    /// opens with, and the images it links to, from the repository at the reviewed revision.
    /// Links that are not files of the repository are left alone: the preview shows their
    /// alt text and never fetches them.
    fn load_markdown_preview(&mut self) {
        let Some((_, source)) = self.preview_markdown_source() else {
            return;
        };
        let source_len = source.len();
        let doc = parse_markdown_file(source);
        let body_start = doc.front_matter.as_ref().map_or(0, |f| f.body_start);
        let body = source[body_start..].to_string();
        let mut links = Vec::new();
        collect_image_links(&doc.blocks, &mut links);
        let has_image_links = !links.is_empty();

        let mut images = HashMap::new();
        let mut budget = MAX_MARKDOWN_IMAGE_BYTES;
        for link in links {
            if images.len() >= MAX_MARKDOWN_IMAGES || budget == 0 {
                break;
            }
            if images.contains_key(&link) {
                continue;
            }
            let Some(repo_path) = self.repo_link_target(&link) else {
                continue;
            };
            let Some(ws) = &self.workspace else {
                break;
            };
            // Read no more than the budget has left: a file over it is not read at all, so the
            // links of one document read at most the budget between them.
            let within = usize::try_from(budget).unwrap_or(usize::MAX);
            let Ok(blob) =
                ws.git
                    .read_repo_file_within(&ws.context, &self.repo_target(), &repo_path, within)
            else {
                continue;
            };
            let Some(bytes) = blob.bytes else {
                continue;
            };
            // Same caps as a previewed image file; anything else stays alt text. An image is
            // read up to the image preview cap, past the load limit, and bytes read are whole.
            let Some(info) = inspect_blob(&repo_path, Some(&bytes), blob.size, false)
                .filter(|p| p.kind.is_picture() && p.is_available())
            else {
                continue;
            };
            if blob.size > budget {
                continue;
            }
            budget -= blob.size;
            let image = self.preview.cache().load_scaled(
                decoder_input(&info, bytes),
                INLINE_IMAGE_POINTS,
                1.0,
            );
            images.insert(link, image);
        }
        // What the component draws: HTML as the text it is written as, an image from an address
        // as a placeholder, a linked image of the repository on a line of its own as that image.
        let prepared = preview_markdown::prepare(&body, |src| images.contains_key(src));
        let document =
            markdown_ui::Document::new(&prepared.markdown, alert_segments(&prepared.markdown));
        let (theme, kit) = self.preview_theme_and_kit(self.system_dark.get());
        let mermaid_look = LookKey::from_theme(&theme, &kit, mermaid_ui::FENCE_MAX_WIDTH);
        // Reuse already-prepared Mermaid diagrams when reloading the same body under the same
        // theme (e.g. when the repository file list arrives to resolve image links).
        let mermaid_diagrams = self
            .preview
            .markdown
            .as_ref()
            .filter(|m| m.body == prepared.markdown && m.mermaid_look == mermaid_look)
            .map(|m| m.mermaid_diagrams.clone())
            .unwrap_or_else(|| {
                let style = mermaid_ui::diagram_style(&theme, &kit, mermaid_ui::FENCE_MAX_WIDTH);
                Rc::new(mermaid_ui::prepare_document(
                    &prepared.markdown,
                    &style,
                    mermaid_ui::FENCE_MAX_WIDTH,
                ))
            });
        self.preview.mermaid_theme_inputs = Some(self.mermaid_theme_inputs(self.system_dark.get()));
        self.preview.markdown = Some(MarkdownPreview {
            source_len,
            front_matter: doc.front_matter.map(FrontMatterCard::new),
            body_start,
            body: prepared.markdown,
            document,
            images: Rc::new(images),
            image_links: Rc::new(prepared.image_links),
            inline_images: Rc::new(prepared.inline_images),
            has_image_links,
            mermaid_diagrams,
            mermaid_look,
        });
    }

    /// Parses and lays out a standalone `.mmd` / `.mermaid` file once when its preview loads.
    fn load_mermaid_preview(&mut self) {
        let Some((_, source)) = self.preview_markdown_source() else {
            return;
        };
        let source_len = source.len();
        let source_owned = source.to_string();
        let (theme, kit) = self.preview_theme_and_kit(self.system_dark.get());
        let look = LookKey::from_theme(&theme, &kit, mermaid_ui::STANDALONE_MAX_WIDTH);
        let style = mermaid_ui::diagram_style(&theme, &kit, mermaid_ui::STANDALONE_MAX_WIDTH);
        let diagram =
            mermaid_ui::prepare_one(&source_owned, &style, mermaid_ui::STANDALONE_MAX_WIDTH);
        self.preview.mermaid_theme_inputs = Some(self.mermaid_theme_inputs(self.system_dark.get()));
        self.preview.mermaid = Some(MermaidPreview {
            source_len,
            diagram,
            look,
        });
    }

    /// Parses an `.html` / `.htm` file into inert Markdown once when its preview loads.
    fn load_html_preview(&mut self) {
        let Some((_, source)) = self.preview_markdown_source() else {
            return;
        };
        let source_len = source.len();
        let parsed = parse_html(source);
        self.preview.html = Some(HtmlPreviewState {
            source_len,
            is_empty: parsed.is_empty(),
            look_for_addresses: markdown_ui::may_look_for_addresses(&parsed.markdown),
            markdown: parsed.markdown,
            truncated_notice: parsed.truncated_notice,
        });
    }

    /// Parses a `.csv` / `.tsv` file once when its table preview loads.
    fn load_table_preview(&mut self, format: TableFormat) {
        let Some((_, source)) = self.preview_markdown_source() else {
            return;
        };
        let source_len = source.len();
        match parse_table(source, format) {
            Ok(table) => {
                self.preview.table_version = self.preview.table_version.wrapping_add(1);
                self.preview.table = Some(TablePreviewState {
                    source_len,
                    table: Rc::new(table),
                    version: self.preview.table_version,
                });
            }
            Err(reason) => {
                self.preview.active = false;
                self.status_message = Some(format!("Preview unavailable: {reason}."));
            }
        }
    }

    fn mermaid_theme_inputs(&self, system_dark: bool) -> MermaidThemeInputs {
        MermaidThemeInputs {
            theme_spec: self.theme_spec.clone(),
            system_dark,
            fonts: self.effective_fonts(),
            overrides: self.app_config.ui.theme_overrides.clone(),
        }
    }

    /// Resolves the active `GuiTheme` and `Kit` for preparing theme-dependent preview diagrams
    /// outside a frame.
    fn preview_theme_and_kit(&self, system_dark: bool) -> (GuiTheme, Kit) {
        let core_theme = self.resolved_theme(system_dark);
        let theme = GuiTheme::from_core(&core_theme)
            .with_fonts(ResolvedFonts::from_config(&self.effective_fonts()));
        let kit = theme.kit();
        (theme, kit)
    }

    /// Re-prepares any loaded Mermaid diagrams if the active theme or font metrics changed, and
    /// a preview that failed, since a diagram is laid out for a theme and a font. Returns
    /// whether the pane shows something else now, also that the preview failed. Called on
    /// theme/font mutations and in `poll_state` when the OS appearance flips under `auto`,
    /// never during `view`.
    pub(crate) fn refresh_mermaid_theme(&mut self, system_dark: bool) -> bool {
        let has_markdown_mermaid = self
            .preview
            .markdown
            .as_ref()
            .is_some_and(|m| !m.mermaid_diagrams.is_empty());
        let has_standalone_mermaid = self.preview.mermaid.is_some();
        let failed = self.preview.active && self.preview.failed;
        if !has_markdown_mermaid && !has_standalone_mermaid && !failed {
            return false;
        }
        let inputs = self.mermaid_theme_inputs(system_dark);
        if self.preview.mermaid_theme_inputs.as_ref() == Some(&inputs) {
            return false;
        }
        self.preview.mermaid_theme_inputs = Some(inputs);
        if failed {
            self.load_preview_content();
            return true;
        }
        let rebuilt = self.guard_preview(|s| s.prepare_mermaid_again(system_dark));
        rebuilt || self.preview.failed
    }

    /// Lays the loaded Mermaid diagrams out for the theme and fonts there are now. Returns
    /// whether anything was rebuilt.
    fn prepare_mermaid_again(&mut self, system_dark: bool) -> bool {
        let (theme, kit) = self.preview_theme_and_kit(system_dark);
        let mut rebuilt = false;
        if let Some(md) = self.preview.markdown.as_mut()
            && !md.mermaid_diagrams.is_empty()
        {
            let next_look = LookKey::from_theme(&theme, &kit, mermaid_ui::FENCE_MAX_WIDTH);
            if md.mermaid_look != next_look {
                let style = mermaid_ui::diagram_style(&theme, &kit, mermaid_ui::FENCE_MAX_WIDTH);
                md.mermaid_diagrams = Rc::new(mermaid_ui::prepare_document(
                    &md.body,
                    &style,
                    mermaid_ui::FENCE_MAX_WIDTH,
                ));
                md.mermaid_look = next_look;
                rebuilt = true;
            }
        }
        if let Some(mmd_look) = self.preview.mermaid.as_ref().map(|m| m.look) {
            let next_look = LookKey::from_theme(&theme, &kit, mermaid_ui::STANDALONE_MAX_WIDTH);
            if mmd_look != next_look
                && let Some((_, source)) = self.preview_markdown_source()
            {
                let source_owned = source.to_string();
                let style =
                    mermaid_ui::diagram_style(&theme, &kit, mermaid_ui::STANDALONE_MAX_WIDTH);
                let diagram = mermaid_ui::prepare_one(
                    &source_owned,
                    &style,
                    mermaid_ui::STANDALONE_MAX_WIDTH,
                );
                if let Some(mmd) = self.preview.mermaid.as_mut() {
                    mmd.diagram = diagram;
                    mmd.look = next_look;
                    rebuilt = true;
                }
            }
        }
        rebuilt
    }

    /// The list of the repository's files arrived: a Markdown preview that was opened before
    /// it could not tell which of its image links name a file, and reads them now.
    pub(crate) fn repo_files_arrived(&mut self) {
        let markdown = self
            .preview_subject()
            .is_some_and(|s| s.kind == PreviewKind::Markdown && s.unavailable.is_none());
        let needs_images = self
            .preview
            .markdown
            .as_ref()
            .is_none_or(|m| m.has_image_links && m.images.is_empty());
        if self.preview.active && markdown && needs_images {
            self.guard_preview(Self::load_markdown_preview);
        }
    }

    /// Follows a link clicked in the Markdown preview: a file of the repository opens in the
    /// Source view, a web address in the browser.
    pub fn open_preview_link(&mut self, url: &str, tx: &mut Tx) {
        let names_a_path = self
            .preview_markdown_source()
            .is_some_and(|(base, _)| resolve_repo_link(base, url).is_some());
        if names_a_path && !self.repo_files_loaded {
            // Which paths are files of the repository is not known yet.
            self.ensure_repo_files_loaded();
            if !self.repo_files_loaded {
                self.status_message = Some(
                    "Still listing the repository's files. Follow the link again in a moment."
                        .to_string(),
                );
                return;
            }
        }
        if let Some(repo_path) = self.repo_link_target(url) {
            self.open_repo_file(&repo_path, true);
        } else if glintdiff_core::references::is_http_url(url) {
            self.open_link(url, tx);
        } else {
            self.status_message = Some(format!("Not opening {url}: not a file of this repository"));
        }
    }
}

fn collect_image_links(blocks: &[MdBlock], out: &mut Vec<String>) {
    fn of_spans(spans: &[MdSpan], out: &mut Vec<String>) {
        out.extend(spans.iter().filter_map(|s| s.image.clone()));
    }
    for block in blocks {
        match &block.kind {
            MdBlockKind::Heading { text, .. } | MdBlockKind::Paragraph { text } => {
                of_spans(text, out);
            }
            MdBlockKind::Table { head, rows, .. } => {
                for cell in head.iter().chain(rows.iter().flatten()) {
                    of_spans(cell, out);
                }
            }
            MdBlockKind::List { items, .. } => {
                for item in items {
                    collect_image_links(&item.blocks, out);
                }
            }
            MdBlockKind::Quote { blocks, .. } => collect_image_links(blocks, out),
            MdBlockKind::CodeBlock { .. } | MdBlockKind::Rule | MdBlockKind::Html { .. } => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------------------------

/// The `Source | Preview` toggle of a file header, when the focused file has a preview kind.
pub fn toggle_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let subject = s.preview_subject()?;
    let on = s.preview.active;
    let available = subject.unavailable.is_none();
    let (fill, border, ink) = if on {
        (theme.selected_bg, theme.accent, theme.accent)
    } else if available {
        (theme.bar, theme.border_subtle, theme.ink)
    } else {
        (theme.bar, theme.border_subtle, theme.muted)
    };
    Some(
        row()
            .key("btn-toggle-preview")
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(fill)
            .border(1.0, border)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState| st.toggle_preview())
            .child(text("Preview").font(theme.small(kit)).color(ink)),
    )
}

/// Facts about a previewable file shown under the binary placeholder: what each side is, how
/// a changed image changed, and why no preview is offered when none is.
pub fn placeholder_notes(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let Some(subject) = s.preview_subject() else {
        return Vec::new();
    };
    if !subject.kind.is_picture() {
        return Vec::new();
    }
    let mut lines: Vec<(String, Color)> = Vec::new();
    match s.main_view_mode {
        MainViewMode::Source => {
            if let Some(p) = s.source_view.as_ref().and_then(|sv| sv.preview.as_ref()) {
                lines.push((p.describe(), theme.ink));
            }
        }
        MainViewMode::Diff => {
            if let Some(f) = &s.focused {
                match (&f.preview.old, &f.preview.new) {
                    (Some(old), Some(new)) => {
                        lines.push((format!("Old: {}", old.describe()), theme.ink));
                        lines.push((format!("New: {}", new.describe()), theme.ink));
                        if let Some(change) = f.preview.describe_change() {
                            lines.push((format!("Change: {change}"), theme.ink));
                        }
                    }
                    (None, Some(new)) => {
                        lines.push((format!("Added: {}", new.describe()), theme.ink))
                    }
                    (Some(old), None) => {
                        lines.push((format!("Deleted: {}", old.describe()), theme.ink));
                    }
                    (None, None) => {}
                }
            }
        }
    }
    if let Some(reason) = &subject.unavailable {
        lines.push((format!("No preview: {reason}."), theme.warn));
    }
    lines
        .into_iter()
        .enumerate()
        .map(|(i, (line, color))| {
            text(line)
                .key(format!("preview-note-{i}"))
                .font(theme.ui(kit))
                .color(color)
        })
        .collect()
}

/// A scroll viewport that reports where it is scrolled to, so toggling the preview can open
/// the other view at the same place.
pub fn track_text_scroll(viewport: El, s: &AppState) -> El {
    let by_hand = s.preview.text_moved_by_hand.clone();
    let manual_prog = s.preview.manual_programmatic_scroll.clone();
    let notify_rail = s.overview_rail.scroll_notifier();
    track_scroll(viewport, s, s.preview.text_scroll.clone(), move |pos| {
        notify_rail(pos);
        match pos.source {
            // A report of a layout, not of a move.
            ScrollSource::None => {}
            ScrollSource::Programmatic => {
                if manual_prog.replace(false) {
                    by_hand.set(true);
                } else {
                    by_hand.set(false);
                }
            }
            _ => {
                manual_prog.set(false);
                by_hand.set(true);
            }
        }
    })
}

/// `moved` hears each scroll report of the viewport.
fn track_scroll(
    viewport: El,
    s: &AppState,
    into: Rc<Cell<ScrollPos>>,
    moved: impl Fn(ScrollPos) + 'static,
) -> El {
    // A viewport waiting to be scrolled asks for one more frame once it knows its height.
    let wake = s
        .preview
        .pending_scroll
        .and_then(|_| s.preview.waker.clone());
    viewport.on_scroll_offset(move |pos| {
        let first_report = into.get().viewport[1] <= 0.0;
        into.set(pos);
        moved(pos);
        if first_report && let Some(wake) = &wake {
            wake();
        }
    })
}

/// The body of the main pane while the preview shows. A panic while it is built puts
/// [`failure_note`] in its place, which stays until another file, another version of this one
/// or another way to compare it is shown, it is prepared again, or the preview is closed.
pub fn render_body(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> El {
    if s.preview.failed {
        return failure_note(s, theme, kit);
    }
    rune::panic_boundary(
        "preview-boundary",
        (
            s.main_rows_stamp(),
            s.preview.prepared,
            s.preview.compare.mode as u8,
        ),
        || build_body(s, theme, kit, syn),
        |_| failure_note(s, theme, kit),
    )
}

/// What the pane shows in place of a preview that panicked. The crash report the panic hook
/// wrote is kept, also when the app quits normally, so the next start offers it.
fn failure_note(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let has_source = s
        .preview_subject()
        .is_some_and(|subject| subject.kind.has_source_form());
    let mut lines = vec!["An error in GlintDiff stopped this preview.".to_string()];
    lines.push(if has_source {
        "Press M to read the file's source instead.".to_string()
    } else {
        "Press M to close the preview.".to_string()
    });
    let report_kept = s.preview.report_kept.get().unwrap_or_else(|| {
        let kept = keep_report_of_caught_panic();
        s.preview.report_kept.set(Some(kept));
        kept
    });
    if report_kept {
        lines.push(
            "A crash report was saved on this computer; nothing has been sent. The next start \
             offers it."
                .to_string(),
        );
    }
    col()
        .key(PREVIEW_FAILED_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(24.0)
        .gap(8.0)
        .fill(theme.bg)
        .children(lines.into_iter().enumerate().map(|(i, line)| {
            text(line)
                .key(format!("preview-failed-{i}"))
                .wrap()
                .font(theme.ui(kit))
                .color(if i == 0 { theme.warn } else { theme.ink })
        }))
}

fn build_body(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> El {
    s.preview.report_kept.set(None);
    if s.preview.panics_when_drawn {
        panic!("this preview was asked to fail");
    }
    match s.preview_subject().map(|subject| subject.kind) {
        Some(PreviewKind::Markdown) => render_markdown(s, theme, kit, syn),
        Some(PreviewKind::Mermaid) => render_mermaid_file(s, theme, kit),
        Some(PreviewKind::Html) => render_html(s, theme, kit, syn),
        Some(PreviewKind::Table(format)) => render_table(s, format, theme, kit),
        Some(_) => render_pictures(s, theme, kit),
        None => el().key("preview-body").grow(1.0),
    }
}

fn render_html(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> El {
    let (_, source) = s.preview_markdown_source().unwrap_or(("", ""));
    let loaded = s.preview.html_of(source);
    let style = markdown_style(theme, kit, syn);

    let mut page = col()
        .key("preview-html")
        .w_full()
        .max_w(920.0)
        .px(28.0)
        .py(20.0)
        .gap(12.0)
        .selection_group(true);

    if let Some(notice) = loaded.and_then(|h| h.truncated_notice.as_deref()) {
        page = page.child(
            row()
                .key("preview-html-notice")
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(6.0)
                .fill(theme.panel)
                .border(1.0, theme.border_subtle)
                .child(
                    text(notice.to_string())
                        .font(theme.small(kit))
                        .color(theme.warn),
                ),
        );
    }

    let content = match loaded {
        Some(html) if !html.is_empty => Markdown::new(html.markdown.as_str())
            .autolink(html.look_for_addresses)
            .windowed(true)
            .tasks_read_only()
            .selectable(true)
            .images(|_| None)
            .diagram_renderer(|_, _| None)
            .on_link_tx(|st: &mut AppState, url, tx| st.open_preview_link(url, tx))
            .style(style)
            .build(kit)
            .selection_group(false),
        _ => text("This HTML file has no text content to preview.")
            .key("preview-html-empty")
            .font(theme.ui(kit))
            .color(theme.muted),
    };
    page = page.child(content);

    let viewport = col()
        .key(PREVIEW_SCROLL_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(page);
    kit.scroll_bar(track_scroll(
        viewport,
        s,
        s.preview.preview_scroll.clone(),
        |_| {},
    ))
}

fn render_table(s: &AppState, format: TableFormat, theme: &GuiTheme, kit: &Kit) -> El {
    let (_, source) = s.preview_markdown_source().unwrap_or(("", ""));
    let loaded = s.preview.table_of(source);

    let mut body = col()
        .key("preview-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(theme.bg);

    let Some(state) = loaded else {
        return body.child(
            col().padding(24.0).child(
                text(format!("Loading {} preview…", format.label()))
                    .font(theme.ui(kit))
                    .color(theme.muted),
            ),
        );
    };

    let table = Rc::clone(&state.table);
    let mut bar = row()
        .key("preview-table-bar")
        .w_full()
        .px(12.0)
        .py(6.0)
        .gap(12.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            text(table.summary())
                .key("preview-table-facts")
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        );
    if let Some(notice) = table.truncation_notice() {
        bar = bar.child(
            col().grow(1.0).min_w(0.0).child(
                text(notice)
                    .key("preview-table-notice")
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.warn),
            ),
        );
    }
    body = body.child(bar);

    if table.is_empty() {
        return body.child(
            col().padding(24.0).child(
                text(format!("This {} file is empty.", format.label()))
                    .key("preview-table-empty")
                    .font(theme.ui(kit))
                    .color(theme.muted),
            ),
        );
    }

    let cell_font = theme.mono(kit);
    let mut header_font = cell_font;
    header_font.weight = 650.0;
    let char_w = (cell_font.size * 0.62).max(6.5);
    let cell_pad_x = 10.0;
    let row_h = (cell_font.line_height + 10.0).round().max(26.0);
    let header_h = (header_font.line_height + 12.0).round().max(30.0);

    let gutter_digits = table.row_count().max(1).to_string().len().max(2);
    let gutter_w = ((gutter_digits as f32) * char_w + cell_pad_x * 2.0)
        .ceil()
        .max(44.0);
    let col_px_widths: Rc<Vec<f32>> = Rc::new(
        table
            .col_widths
            .iter()
            .map(|&chars| {
                ((chars as f32) * char_w + cell_pad_x * 2.0)
                    .ceil()
                    .clamp(72.0, 320.0)
            })
            .collect(),
    );
    let total_w = gutter_w + col_px_widths.iter().sum::<f32>();

    let sel_color = kit.selection();
    let ink = theme.ink;
    let muted = theme.muted;
    let border_subtle = theme.border_subtle;
    let panel = theme.panel;

    // Pinned header row (sticks to the top of the vertical viewport while scrolling sideways
    // with the data columns).
    let mut header_row = row()
        .key("preview-table-header")
        .role("row")
        .w(total_w)
        .h(header_h)
        .fill(panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
        .sticky_top(0.0)
        .child(
            row()
                .w(gutter_w)
                .h_full()
                .px(cell_pad_x)
                .center_y()
                .justify_end()
                .border_sides([0.0, 1.0, 0.0, 0.0], border_subtle)
                .child(text("#").font(header_font).color(muted).selectable(false)),
        );
    for (c, heading) in table.headers.iter().enumerate() {
        let w = col_px_widths[c];
        let mut cell = row().w(w).h_full().px(cell_pad_x).center_y().clip_x();
        if c + 1 < table.headers.len() {
            cell = cell.border_sides([0.0, 1.0, 0.0, 0.0], border_subtle);
        }
        cell = cell.child(
            text(display_cell(heading).into_owned())
                .truncate()
                .font(header_font)
                .color(ink)
                .selectable(true)
                .selection_color(sel_color),
        );
        header_row = header_row.child(cell);
    }

    // Virtualized body rows: `El::virtual_rows` inside `.scroll_x()` binds to the enclosing
    // vertical viewport (`PREVIEW_SCROLL_KEY`) and mounts only visible rows + overscan.
    let row_count = table.row_count();
    let version = s.list_version(state.version);
    let table_for_rows = Rc::clone(&table);
    let widths_for_rows = Rc::clone(&col_px_widths);
    let vrows = col()
        .key("preview-table-rows")
        .role("rowgroup")
        .w(total_w)
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            row_count,
            row_h,
            move |_: &AppState, i| Cow::Owned(format!("table-row-{i}")),
            move |_: &AppState, i| {
                let mut r = row()
                    .role("row")
                    .w(total_w)
                    .h(row_h)
                    .border_sides([0.0, 0.0, 1.0, 0.0], border_subtle)
                    .child(
                        row()
                            .w(gutter_w)
                            .h_full()
                            .px(cell_pad_x)
                            .center_y()
                            .justify_end()
                            .border_sides([0.0, 1.0, 0.0, 0.0], border_subtle)
                            .child(
                                text((i + 1).to_string())
                                    .font(cell_font)
                                    .color(muted)
                                    .selectable(false),
                            ),
                    );
                if let Some(cells) = table_for_rows.rows.get(i) {
                    let cols = widths_for_rows.len();
                    for (c, &w) in widths_for_rows.iter().enumerate() {
                        let raw = cells.get(c).map(String::as_str).unwrap_or("");
                        let numeric = table_for_rows.col_numeric.get(c).copied().unwrap_or(false);
                        let mut cell = row().w(w).h_full().px(cell_pad_x).center_y().clip_x();
                        if numeric {
                            cell = cell.justify_end();
                        }
                        if c + 1 < cols {
                            cell = cell.border_sides([0.0, 1.0, 0.0, 0.0], border_subtle);
                        }
                        cell = cell.child(
                            text(display_cell(raw).into_owned())
                                .truncate()
                                .font(cell_font)
                                .color(ink)
                                .selectable(true)
                                .selection_color(sel_color),
                        );
                        r = r.child(cell);
                    }
                }
                r
            },
        )
        .virtual_rows_version(version);

    let table_frame = col()
        .key("preview-table-frame")
        .w(total_w)
        .radius(6.0)
        .border(1.0, border_subtle)
        .fill(theme.bg)
        .child(header_row)
        .child(col().w(total_w).child(vrows));

    let page = col()
        .key("preview-table-page")
        .w(total_w + 32.0)
        .px(16.0)
        .pt(12.0)
        .pb(20.0)
        .selection_group(true)
        .child(table_frame);

    let viewport = col()
        .key(PREVIEW_SCROLL_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll_xy()
        .child(page);
    let v_bar = ScrollBarStyle::from_kit(kit)
        .thumb(theme.muted)
        .thumb_hover(theme.ink_secondary);
    let h_bar = ScrollBarStyle::from_kit(kit)
        .horizontal()
        .always_visible()
        .track(theme.panel)
        .track_border(1.0, theme.border_subtle)
        .thumb(theme.muted)
        .thumb_hover(theme.ink_secondary);
    body.child(
        track_scroll(viewport, s, s.preview.preview_scroll.clone(), |_| {})
            .scroll_bars_xy_styled(v_bar, h_bar),
    )
}

fn render_mermaid_file(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let (_, source) = s.preview_markdown_source().unwrap_or(("", ""));
    let loaded = s.preview.mermaid_of(source);
    let content = match loaded {
        Some(mmd) => mermaid_ui::render_standalone(
            source,
            &mmd.diagram,
            theme,
            kit,
            &s.preview.diagram_views,
        ),
        None => col().padding(16.0).child(
            text(source.to_string())
                .font(theme.mono(kit))
                .color(theme.ink)
                .selectable(true)
                .selection_color(kit.selection()),
        ),
    };
    let page = col()
        .key("preview-mermaid")
        .w_full()
        .max_w(1040.0)
        .px(28.0)
        .py(20.0)
        .selection_group(true)
        .child(content);
    let viewport = col()
        .key(PREVIEW_SCROLL_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(page);
    kit.scroll_bar(track_scroll(
        viewport,
        s,
        s.preview.preview_scroll.clone(),
        |_| {},
    ))
}

fn render_markdown(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> El {
    let (_, source) = s.preview_markdown_source().unwrap_or(("", ""));
    // The front matter is drawn as a card of its own; the document is what follows it.
    let loaded = s.preview.markdown_of(source);
    let body = loaded.map_or(source, |m| m.body.as_str());
    let images = loaded.map(|m| m.images.clone()).unwrap_or_default();
    let image_links = loaded.map(|m| m.image_links.clone()).unwrap_or_default();
    let inline_images = loaded.map(|m| m.inline_images.clone()).unwrap_or_default();
    let mermaid_diagrams = loaded
        .map(|m| m.mermaid_diagrams.clone())
        .unwrap_or_default();
    let mermaid_views = s.preview.diagram_views.clone();
    let mermaid_ctx = (!mermaid_diagrams.is_empty()).then(|| {
        (
            mermaid_diagrams,
            Rc::new(s.preview.mermaid_source_shown.clone()),
            Rc::new(theme.clone()),
            Rc::new(kit.clone()),
            mermaid_views,
        )
    });
    let style = markdown_style(theme, kit, syn);
    // A text that has not been read yet is drawn whole, its alerts as the quotes they are
    // written as.
    let uncut = markdown_ui::Document::default();
    let look_for_addresses = loaded.is_some_and(|m| m.document.look_for_addresses());
    let look = markdown_ui::Look {
        style: &style,
        body: body_font(theme, kit),
    };
    let document = markdown_ui::render(
        body,
        loaded.map_or(&uncut, |m| &m.document),
        &look,
        theme,
        kit,
        |seg_idx, markdown| {
            let images = images.clone();
            let image_links = image_links.clone();
            let inline_images = inline_images.clone();
            let emoji_images = images.clone();
            let mut md = Markdown::new(markdown)
                .tasks_read_only()
                .selectable(true)
                // A long table builds only the rows in view.
                .windowed(true)
                // A web address in the text is a link, also in inline code.
                .autolink(look_for_addresses)
                .autolink_code(look_for_addresses)
                .images(move |src| images.get(src).cloned())
                .image_frame(move |image, frame| match image_links.get(frame.src) {
                    Some(url) => linked_image(image, url.clone()),
                    None => image,
                })
                .on_link_tx(|st: &mut AppState, url, tx| st.open_preview_link(url, tx));
            if let Some((
                diagrams,
                source_shown,
                theme_for_mermaid,
                kit_for_mermaid,
                diagram_views,
            )) = mermaid_ctx.clone()
            {
                md = md.diagram_renderer(move |src, ctx| {
                    let key = normalize_mermaid_source(src);
                    let prepared = diagrams.get(key)?;
                    let fence_id = (seg_idx, ctx.index);
                    let show_source = source_shown.contains(&fence_id);
                    Some(mermaid_ui::render_fence(
                        fence_id,
                        src,
                        prepared,
                        show_source,
                        &theme_for_mermaid,
                        &kit_for_mermaid,
                        &diagram_views,
                    ))
                });
            } else {
                // Documents without prepared Mermaid fences still bypass Rune's built-in
                // diagram renderer so nothing ever parses Mermaid during a frame.
                md = md.diagram_renderer(|_, _| None);
            }
            // An image in a heading, a table cell, emphasis or a link is a `:name:` in the
            // prepared text; draw it on the line, as tall as the line. A text with none is
            // drawn exactly as before.
            if !inline_images.is_empty() {
                md = md.emoji(move |name| {
                    inline_images
                        .get(name)
                        .and_then(|src| emoji_images.get(src))
                        .map(|image| image.pixels().clone())
                });
            }
            md
        },
    );

    // The front matter and the document are one selection: a drag runs from the properties
    // into the text, and `⌘A` takes both.
    let mut page = col()
        .key("preview-markdown")
        .w_full()
        .max_w(920.0)
        .px(28.0)
        .py(20.0)
        .selection_group(true);
    if let Some(card) = loaded.and_then(|m| m.front_matter.as_ref()) {
        page = page.child(front_matter_ui::render(card, theme, kit, style));
    }
    let viewport = col()
        .key(PREVIEW_SCROLL_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(page.child(document.selection_group(false)));
    kit.scroll_bar(track_scroll(
        viewport,
        s,
        s.preview.preview_scroll.clone(),
        |_| {},
    ))
}

/// An image of the repository that stood alone in a link: pressing it follows the link, as
/// pressing its alt text did, and it is named as a link.
fn linked_image(image: El, url: String) -> El {
    image
        .role("link")
        .help(url.clone())
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState, tx: &mut Tx| st.open_preview_link(&url, tx))
}

/// A Markdown style in the theme's colours and the configured fonts: body text in the
/// interface font, code in the code font, headings scaled from the interface size.
fn markdown_style(theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> MarkdownStyle {
    let body = body_font(theme, kit);
    let heading = |scale: f32| TextStyle {
        size: (body.size * scale).round(),
        line_height: (body.size * scale * 1.3).round(),
        weight: 600.0,
        ..body
    };
    MarkdownStyle::from_kit(kit)
        .text(theme.ink)
        .muted(theme.muted)
        .link(theme.accent)
        .body_font(body)
        .heading_font(1, heading(1.7))
        .heading_font(2, heading(1.35))
        .heading_font(3, heading(1.15))
        .code_block_font(theme.mono(kit))
        .code_block(theme.panel, theme.border_subtle)
        .rule(theme.border)
        .syntax_theme(*syn)
}

/// The font of a previewed document's running text.
fn body_font(theme: &GuiTheme, kit: &Kit) -> TextStyle {
    let ui = theme.ui(kit);
    // Prose reads better with more air than interface labels have.
    TextStyle {
        size: (ui.size * 1.08).round(),
        line_height: (ui.size * 1.08 * 1.6).round(),
        ..ui
    }
}

/// What there is to do with a picture besides comparing it: its comments, and its own size.
pub(crate) fn picture_tools(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let mut tools = Vec::new();
    // The preview shows the picture only, so the bar says that the file has comments and opens
    // them beside it.
    if s.main_view_mode == MainViewMode::Diff
        && let Some(note) = s.focused.as_ref().and_then(|f| f.comments_note())
    {
        tools.push(
            row()
                .role("button")
                .help("Show the comments beside the picture")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(theme.comment_bg)
                .border(1.0, theme.border_subtle)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState, tx: &mut Tx| st.show_comments_of_file(tx))
                .child(
                    text(note)
                        .key(COMMENTS_NOTE_KEY)
                        .font(theme.small(kit))
                        .color(theme.ink),
                ),
        );
    }
    // Every stage has buttons of its own to zoom in and out and to fit its picture again.
    tools.push(
        row()
            .key("btn-zoom-actual")
            .role("button")
            .help("Show the picture at its own size (*)")
            .px(8.0)
            .py(3.0)
            .radius(5.0)
            .fill(theme.bar)
            .border(1.0, theme.border_subtle)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState, tx: &mut Tx| st.zoom_preview(ZoomStep::ActualSize, tx))
            .child(text("100%").font(theme.small(kit)).color(theme.ink)),
    );
    tools
}

fn render_pictures(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    // Facts of each side come from the file's header, so they show before it is decoded.
    let (old_info, new_info) = match s.main_view_mode {
        MainViewMode::Source => {
            let shown = s.source_view.as_ref();
            (None, shown.and_then(|sv| sv.preview.as_ref()))
        }
        MainViewMode::Diff => match &s.focused {
            Some(f) => (f.preview.old.as_ref(), f.preview.new.as_ref()),
            None => (None, None),
        },
    };
    let both = old_info.is_some() && new_info.is_some();
    let label = |side: DiffSide| match (both, s.main_view_mode, side) {
        (true, _, DiffSide::Old) => "Old",
        (true, _, DiffSide::New) => "New",
        (false, MainViewMode::Diff, DiffSide::Old) => "Deleted",
        (false, MainViewMode::Diff, DiffSide::New) => "Added",
        (false, MainViewMode::Source, _) => "",
    };

    let mut body = col()
        .key("preview-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(theme.bg);

    // A changed image with two pictures to compare has a mode switch under it, with what else
    // there is to do. Every mode but 2-up puts both pictures on one stage, under one line that
    // names them.
    let comparing = s.comparison_showing();
    if let (true, Some(old), Some(new)) = (s.comparison_is_stacked(), old_info, new_info) {
        return body
            .child(compare_ui::render_captions(old, new, theme, kit))
            .child(compare_ui::render_stage(s, theme, kit))
            .child(compare_ui::render_bar(s, theme, kit));
    }
    if !comparing {
        let facts = old_info.or(new_info).filter(|_| !both).map(|info| {
            let (key, facts) = match (s.main_view_mode, new_info) {
                (MainViewMode::Source, _) => ("preview-image-facts", info.describe()),
                (_, Some(_)) => (
                    "preview-caption-new",
                    format!("{} · {}", label(DiffSide::New), info.describe()),
                ),
                (_, None) => (
                    "preview-caption-old",
                    format!("{} · {}", label(DiffSide::Old), info.describe()),
                ),
            };
            text(facts)
                .key(key)
                .truncate()
                .font(theme.small(kit))
                .color(theme.ink)
        });
        body = body.child(
            row()
                .key("preview-image-bar")
                .w_full()
                .px(12.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
                .child(col().grow(1.0).min_w(0.0).children(facts))
                .children(picture_tools(s, theme, kit)),
        );
    }

    let mut stages = row().key("preview-stages").w_full().grow(1.0).min_h(0.0);
    let sides = [
        (DiffSide::Old, old_info, s.preview.old.as_ref()),
        (DiffSide::New, new_info, s.preview.new.as_ref()),
    ];
    let mut first = true;
    for (side, info, picture) in sides {
        let Some(info) = info else {
            continue;
        };
        if !first {
            stages = stages.child(el().w(1.0).h_full().fill(theme.border_subtle));
        }
        first = false;
        stages = stages.child(render_stage(
            s,
            side,
            if both { label(side) } else { "" },
            info,
            picture,
            theme,
            kit,
        ));
    }
    body = body.child(stages);
    if comparing {
        body = body.child(compare_ui::render_bar(s, theme, kit));
    }
    body
}

/// One side of the picture preview: its caption and, under it, the zoomable image or the
/// reason there is none.
fn render_stage(
    s: &AppState,
    side: DiffSide,
    label: &str,
    info: &BlobPreview,
    picture: Option<&Picture>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let (name, index) = match side {
        DiffSide::Old => ("old", 0),
        DiffSide::New => ("new", 1),
    };
    // Old and new of a comparison are named and framed in their colours.
    let side_color = s
        .comparison_showing()
        .then(|| compare_ui::side_colors(theme)[index]);
    let mut column = col()
        .key(format!("preview-side-{name}"))
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .h_full();
    if !label.is_empty() {
        column = column.child(
            row().w_full().px(12.0).py(5.0).gap(8.0).center_y().child(
                text(format!("{label} · {}", info.describe()))
                    .key(format!("preview-caption-{name}"))
                    .truncate()
                    .font(theme.small(kit))
                    .color(side_color.unwrap_or(theme.ink)),
            ),
        );
    }

    let note = |message: String, color: Color| {
        col()
            .key(format!("preview-note-{name}"))
            .w_full()
            .grow(1.0)
            .padding(16.0)
            .child(text(message).wrap().font(theme.ui(kit)).color(color))
    };

    // The reason comes from the header checks, or from the decoder once it has run.
    let failure = info
        .unavailable
        .clone()
        .or_else(|| picture.and_then(|p| p.image.error()).map(decode_failure));
    let content = match (failure, picture) {
        (Some(reason), _) => note(format!("No preview: {reason}."), theme.warn),
        (None, None) => note("No preview.".to_string(), theme.muted),
        (None, Some(picture)) => match picture.natural_size() {
            Some(natural) if picture.image.is_ready() => {
                let (tile, tile_side) = checkerboard_tile(theme.dark);
                let mut image = el()
                    .key(format!("preview-image-{name}"))
                    .pixels_tile(&tile, [tile_side, tile_side])
                    .image_filter(ImageFilter::Nearest)
                    .child(el().w_full().h_full().pixels(picture.image.pixels()));
                if let Some(color) = side_color {
                    // Around the picture, not over its outermost pixels.
                    image = image.outline(1.0, 0.0, color);
                }
                let scalable = picture.scalable;
                match side {
                    DiffSide::Old => picture_stage(
                        |st| &mut st.preview.old_zoom,
                        &s.preview.old_zoom,
                        natural,
                        scalable,
                        image,
                        kit,
                    ),
                    DiffSide::New => picture_stage(
                        |st| &mut st.preview.new_zoom,
                        &s.preview.new_zoom,
                        natural,
                        scalable,
                        image,
                        kit,
                    ),
                }
            }
            _ => note("Decoding image…".to_string(), theme.muted),
        },
    };

    column.child(
        col()
            .key(format!("preview-stage-{name}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(content),
    )
}

/// Why the decoder drew nothing. macOS decodes AVIF itself; elsewhere Rune loads a decoder the
/// system has, and a system without one is told what to install.
pub(crate) fn decode_failure(error: &rune::image::ImageError) -> String {
    let no_decoder = error.0.starts_with("AVIF codec unavailable");
    match std::env::consts::OS {
        "windows" if no_decoder => "AVIF images need the AV1 Video Extension from the Microsoft \
             Store, which is not installed"
            .to_string(),
        "linux" if no_decoder => "AVIF images need libdav1d 7 (libdav1d.so.7) or libheif with an \
             AV1 decoder, and neither is installed"
            .to_string(),
        _ => format!("could not decode the image ({error})"),
    }
}

/// The checkerboard shown behind an image so its transparency is visible: a tile of two by
/// two squares, and the side in points one copy of it is drawn at.
pub(crate) fn checkerboard_tile(dark: bool) -> (Pixels, f32) {
    (checkerboard(dark), CHECKER_SQUARE * 2.0)
}

fn checkerboard(dark: bool) -> Pixels {
    thread_local! {
        static TILES: [Pixels; 2] = [checker_tile([255, 255, 255], [214, 214, 214]),
            checker_tile([58, 58, 58], [38, 38, 38])];
    }
    TILES.with(|tiles| tiles[usize::from(dark)].clone())
}

fn checker_tile(a: [u8; 3], b: [u8; 3]) -> Pixels {
    let mut rgba = Vec::with_capacity(16);
    for colour in [a, b, b, a] {
        rgba.extend_from_slice(&colour);
        rgba.push(255);
    }
    let pixels = Pixels::new();
    pixels.set(2, 2, rgba);
    pixels
}
