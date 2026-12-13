//! Comparing the two pictures of a changed image in Preview mode: side by side (2-up), with a
//! divider between them (Swipe), one faded over the other (Onion Skin), and as the pixels that
//! differ (Difference).
//!
//! Swipe and Onion Skin are drawn from the two pictures the preview already holds, clipped and
//! faded by the renderer: no blended or cropped copy of an image is made. Only Difference
//! needs an image of its own, which `glintdiff-core` computes on a background thread; it is
//! held while Difference is the mode on screen and dropped when the mode or the file changes
//! or the preview is hidden. A reload of the same file keeps it: unchanged when both versions
//! are the blobs they were, and on screen until the new one is computed otherwise.
//!
//! The two pictures are compared at their own pixel sizes, aligned at the top left: neither
//! is scaled against the other. Where their sizes differ each one's bounds are framed in its
//! colour, so the area only one of them covers lies visibly outside the other's frame.
//!
//! Swipe, Onion Skin and Difference share one stage, one zoom and one pan, so changing between
//! them keeps the place; 2-up has a stage per picture, as it had before there were modes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, Weak};

use glintdiff_core::image_diff::{
    DifferenceStats, ImageDifference, compare_images, difference_unavailable,
};
use glintdiff_core::preview::BlobPreview;
use rune::{Color, Cursor, Drag, El, ImageFilter, Phase, Pixels, Tx, Waker, col, el, row, text};
use rune_kit::{Kit, SegmentedControl, Slider, Stage, StageZoom};

use crate::preview::{Picture, checkerboard_tile};
use crate::theme::GuiTheme;
use crate::{AppState, MainViewMode};

/// The bar under a changed image that holds the mode switch.
pub const COMPARE_BAR_KEY: &str = "compare-bar";
/// The mode switch; its segments are `compare-modes/segment0` to `segment3`.
pub const COMPARE_MODES_KEY: &str = "compare-modes";
/// The line of the bar that says what the mode shows.
pub const COMPARE_DETAIL_KEY: &str = "compare-detail";
/// The divider of Swipe, which a drag moves.
pub const COMPARE_DIVIDER_KEY: &str = "compare-divider";
/// The opacity slider of Onion Skin.
pub const COMPARE_OPACITY_KEY: &str = "compare-opacity";
/// The element that holds both pictures on the shared stage.
pub const COMPARE_CANVAS_KEY: &str = "compare-canvas";
/// The outline around the pixels that differ, in Difference.
pub const COMPARE_BOUNDS_KEY: &str = "compare-bounds";

/// How far `<` and `>` move the divider or the opacity.
const KEY_STEP: f32 = 0.05;
/// Width in points of the strip around the divider that takes a drag.
const DIVIDER_GRIP: f32 = 20.0;
/// Size in points of the knob in the middle of the divider.
const DIVIDER_KNOB: [f32; 2] = [10.0, 30.0];
/// Least height of the bar, so that it is the same in every mode.
const BAR_MIN_HEIGHT: f32 = 44.0;

/// How the two pictures of a changed image are compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompareMode {
    /// Old and new next to each other.
    #[default]
    TwoUp,
    /// Old left of a divider, new right of it.
    Swipe,
    /// New over old, at an opacity the reader sets.
    OnionSkin,
    /// The pixels that differ.
    Difference,
}

impl CompareMode {
    pub const ALL: [Self; 4] = [Self::TwoUp, Self::Swipe, Self::OnionSkin, Self::Difference];

    pub fn label(self) -> &'static str {
        match self {
            Self::TwoUp => "2-up",
            Self::Swipe => "Swipe",
            Self::OnionSkin => "Onion Skin",
            Self::Difference => "Difference",
        }
    }

    pub fn next(self) -> Self {
        let at = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(at + 1) % Self::ALL.len()]
    }

    /// Whether both pictures are on one stage: every mode but 2-up.
    pub fn is_stacked(self) -> bool {
        self != Self::TwoUp
    }
}

/// The blob ids of the two versions a difference image is of. A version in the working tree
/// has none.
type Versions = (Option<String>, Option<String>);

/// The two encoded images of a comparison. The state of the pane owns them and the comparison
/// thread only knows where they are: a comparison nobody waits for any more gives them up at
/// once, also while it still waits for its turn.
pub(crate) struct Request {
    pub old_path: String,
    pub old: Vec<u8>,
    pub new_path: String,
    pub new: Vec<u8>,
}

/// The difference image of the file in the pane.
enum Difference {
    /// Being computed on its own thread. Dropping this drops the request, which tells the
    /// thread that nobody waits.
    Computing {
        answer: Receiver<Result<ImageDifference, String>>,
        _request: Arc<Request>,
        of: Versions,
        /// Existing GPU-only handle being refilled in place after Rune evicted or invalidated it.
        reload_into: Option<(Pixels, Arc<AtomicBool>)>,
    },
    Ready {
        pixels: Pixels,
        stats: DifferenceStats,
        of: Versions,
        /// Set by `Pixels::on_reload` when Rune needs the CPU pixels back after GPU upload.
        reload_requested: Arc<AtomicBool>,
    },
    Unavailable(String),
}

/// One comparison is computed at a time, so that paging through large changed images never
/// holds the decoded pixels of more than one pair.
static COMPARING: Mutex<()> = Mutex::new(());

/// Registers the GPU-only reload callback on `pixels` without capturing a strong `Pixels` handle.
fn attach_reload_hook(pixels: &Pixels, flag: &Arc<AtomicBool>, waker: Option<Waker>) {
    let flag = Arc::clone(flag);
    pixels.on_reload(move |_| {
        flag.store(true, Ordering::Release);
        if let Some(wake) = &waker {
            wake();
        }
    });
}

/// Comparison state of the picture preview.
pub struct CompareUi {
    /// The mode a changed image is compared in, as last chosen this session.
    pub mode: CompareMode,
    /// Where the divider of Swipe is, as a fraction of the width: old is left of it.
    swipe: f32,
    /// How opaque the new picture is in Onion Skin; the old one is as much less.
    onion: f32,
    /// Zoom and pan of the stage Swipe, Onion Skin and Difference share.
    pub zoom: StageZoom,
    /// Laid-out size in points of that stage.
    pub stage_size: [f32; 2],
    difference: Option<Difference>,
    /// The difference image of the version of this file that was in the pane before a reload,
    /// which stays on screen until the one of the version now in the pane is computed.
    until_compared: Option<(Pixels, DifferenceStats)>,
}

impl Default for CompareUi {
    fn default() -> Self {
        Self {
            mode: CompareMode::default(),
            swipe: 0.5,
            onion: 0.5,
            zoom: StageZoom::default(),
            stage_size: [0.0; 2],
            difference: None,
            until_compared: None,
        }
    }
}

impl CompareUi {
    /// Where the divider of Swipe is, from 0 (all new) to 1 (all old).
    pub fn swipe(&self) -> f32 {
        self.swipe
    }

    /// How opaque the new picture is in Onion Skin, from 0 (old alone) to 1 (new alone).
    pub fn onion(&self) -> f32 {
        self.onion
    }

    pub fn set_swipe(&mut self, at: f32) {
        self.swipe = unit(at, self.swipe);
    }

    pub fn set_onion(&mut self, opacity: f32) {
        self.onion = unit(opacity, self.onion);
    }

    /// What Difference found, once it is computed.
    pub fn difference_stats(&self) -> Option<&DifferenceStats> {
        self.shown_difference().map(|(_, stats)| stats)
    }

    /// Whether a difference image is held or on its way.
    pub fn holds_difference(&self) -> bool {
        self.difference.is_some() || self.until_compared.is_some()
    }

    /// Whether a comparison is running or waiting for its turn.
    pub fn is_comparing(&self) -> bool {
        matches!(self.difference, Some(Difference::Computing { .. }))
    }

    /// The difference image the pane shows: the one of the file in it, or until that is
    /// computed the one of the version it showed before.
    fn shown_difference(&self) -> Option<(&Pixels, &DifferenceStats)> {
        match &self.difference {
            Some(Difference::Ready { pixels, stats, .. }) => Some((pixels, stats)),
            Some(Difference::Unavailable(_)) => None,
            Some(Difference::Computing { .. }) | None => self
                .until_compared
                .as_ref()
                .map(|(pixels, stats)| (pixels, stats)),
        }
    }

    /// The GPU-only pixel handle of the difference image currently shown, if any.
    #[cfg(test)]
    pub(crate) fn difference_pixels(&self) -> Option<&Pixels> {
        self.shown_difference().map(|(pixels, _)| pixels)
    }

    /// Simulates Rune firing `Pixels::on_reload` on the ready difference image (tests).
    #[cfg(test)]
    pub(crate) fn trigger_difference_reload(&self) -> bool {
        let Some(Difference::Ready {
            reload_requested, ..
        }) = &self.difference
        else {
            return false;
        };
        reload_requested.store(true, Ordering::Release);
        true
    }

    /// Forgets what belongs to the file that was in the pane. The mode and the positions of
    /// the divider and the slider stay: they are the reader's, not the file's.
    pub(crate) fn clear_file(&mut self) {
        self.zoom = StageZoom::default();
        self.drop_difference();
    }

    /// Drops the difference image and gives up a comparison that is on its way.
    pub(crate) fn drop_difference(&mut self) {
        self.difference = None;
        self.until_compared = None;
    }

    /// Re-attaches the window waker to any active GPU-only reload callback.
    pub(crate) fn set_waker(&mut self, waker: Option<Waker>) {
        match &self.difference {
            Some(Difference::Ready {
                pixels,
                reload_requested,
                ..
            }) => attach_reload_hook(pixels, reload_requested, waker),
            Some(Difference::Computing {
                reload_into: Some((pixels, reload_requested)),
                ..
            }) => attach_reload_hook(pixels, reload_requested, waker),
            _ => {}
        }
    }

    /// Whether Rune evicted or invalidated the GPU-only difference texture and asked for its
    /// pixels to be recomputed. Clears both the callback flag and Rune's reload latch.
    pub(crate) fn take_reload_requested(&self) -> bool {
        let Some(Difference::Ready {
            pixels,
            reload_requested,
            ..
        }) = &self.difference
        else {
            return false;
        };
        let fired = reload_requested.swap(false, Ordering::AcqRel);
        let latched = pixels.take_reload_requested();
        fired || latched
    }

    /// The file in the pane was loaded again, as `now`. The zoom stays, and so does what the
    /// pane shows: a difference image of the same two blobs is still right, and one of other
    /// content, or of a file on disk that may have changed, is shown until it is computed
    /// again.
    pub(crate) fn file_reloaded(&mut self, now: &Versions) {
        let same = |of: &Versions| of.0.is_some() && of.1.is_some() && of == now;
        match self.difference.take() {
            Some(Difference::Ready {
                pixels,
                stats,
                of,
                reload_requested,
            }) if same(&of) => {
                self.difference = Some(Difference::Ready {
                    pixels,
                    stats,
                    of,
                    reload_requested,
                });
            }
            Some(Difference::Ready { pixels, stats, .. }) => {
                self.until_compared = Some((pixels, stats));
            }
            Some(computing @ Difference::Computing { .. }) => {
                if let Difference::Computing { of, .. } = &computing
                    && same(of)
                {
                    self.difference = Some(computing);
                }
            }
            Some(Difference::Unavailable(_)) | None => {}
        }
    }

    /// Takes the answer of the comparison thread, if it has arrived. Returns whether the
    /// state changed.
    pub(crate) fn poll(&mut self, waker: Option<Waker>) -> bool {
        let Some(Difference::Computing { answer, .. }) = &self.difference else {
            return false;
        };
        let result = match answer.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("the comparison stopped".to_string()),
        };
        self.settle(result, waker);
        true
    }

    /// Blocks until the comparison thread has answered. For headless frames and tests.
    pub(crate) fn wait(&mut self, waker: Option<Waker>) {
        if let Some(Difference::Computing { answer, .. }) = &self.difference {
            let result = answer
                .recv()
                .unwrap_or_else(|_| Err("the comparison stopped".to_string()));
            self.settle(result, waker);
        }
    }

    fn settle(&mut self, result: Result<ImageDifference, String>, waker: Option<Waker>) {
        let (of, reload_into) = match self.difference.take() {
            Some(Difference::Computing {
                of, reload_into, ..
            }) => (of, reload_into),
            _ => ((None, None), None),
        };
        self.until_compared = None;
        // An answer that arrives after the reader left Difference is not kept.
        self.difference = match result {
            _ if self.mode != CompareMode::Difference => None,
            Ok(diff) => {
                let stats = diff.stats;
                let image = diff.image;
                let (pixels, reload_requested) = match reload_into {
                    Some((pixels, reload_requested)) => {
                        reload_requested.store(false, Ordering::Release);
                        pixels.set_gpu_only(image.width, image.height, image.rgba);
                        (pixels, reload_requested)
                    }
                    None => {
                        let pixels =
                            Pixels::from_rgba_gpu_only(image.width, image.height, image.rgba);
                        let reload_requested = Arc::new(AtomicBool::new(false));
                        attach_reload_hook(&pixels, &reload_requested, waker);
                        (pixels, reload_requested)
                    }
                };
                Some(Difference::Ready {
                    pixels,
                    stats,
                    of,
                    reload_requested,
                })
            }
            Err(reason) => Some(Difference::Unavailable(reason)),
        };
    }
}

/// `value` within 0 to 1, or `fallback` when it is not a number.
fn unit(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

impl AppState {
    /// Whether the main pane shows a changed image with two pictures to compare, which is
    /// when the mode switch shows and the comparison keys apply.
    pub fn comparison_showing(&self) -> bool {
        self.main_view_mode == MainViewMode::Diff
            && self.picture_preview_showing()
            && self
                .focused
                .as_ref()
                .is_some_and(|f| f.preview.is_comparable())
    }

    /// Whether both pictures are on the one shared stage now.
    pub(crate) fn comparison_is_stacked(&self) -> bool {
        self.preview.compare.mode.is_stacked() && self.comparison_showing()
    }

    /// Chooses how a changed image is compared, for this file and the ones after it.
    pub fn set_compare_mode(&mut self, mode: CompareMode) {
        let compare = &mut self.preview.compare;
        if compare.mode == mode {
            return;
        }
        compare.mode = mode;
        // The difference image is for Difference alone. One still on its way is left to
        // arrive: its answer is dropped unless the reader is back by then.
        if mode != CompareMode::Difference {
            compare.until_compared = None;
            if !compare.is_comparing() {
                compare.difference = None;
            }
        }
        self.load_comparison();
    }

    /// `I`: the next comparison mode.
    pub fn cycle_compare_mode(&mut self) {
        self.set_compare_mode(self.preview.compare.mode.next());
    }

    /// `<` / `>`: moves the divider of Swipe left or right, or lowers or raises the opacity of
    /// the new picture in Onion Skin, by `steps` steps. Returns whether the mode has such a
    /// control.
    pub fn step_comparison(&mut self, steps: f32) -> bool {
        let compare = &mut self.preview.compare;
        match compare.mode {
            CompareMode::Swipe => compare.set_swipe(compare.swipe + steps * KEY_STEP),
            CompareMode::OnionSkin => compare.set_onion(compare.onion + steps * KEY_STEP),
            CompareMode::TwoUp | CompareMode::Difference => return false,
        }
        true
    }

    /// Starts what the comparison mode on screen needs beyond the two pictures: the
    /// difference image, in Difference. Called when the mode changes and when a file loads.
    pub(crate) fn load_comparison(&mut self) {
        if self.preview.compare.mode != CompareMode::Difference
            || self.preview.compare.difference.is_some()
            || !self.comparison_showing()
        {
            return;
        }
        self.start_comparison(None);
    }

    /// Re-runs the off-thread difference computation if Rune evicted or invalidated the GPU-only
    /// difference texture (`Pixels::on_reload`). Returns whether a reload was started.
    ///
    /// Visibility is checked before consuming the reload latch so an eviction while the stage is
    /// hidden or covered (Source view, Home, or the Review Queue page) is neither lost nor
    /// eagerly recomputed until the Difference canvas is visible again.
    pub(crate) fn poll_comparison_reload(&mut self) -> bool {
        if self.preview.compare.mode != CompareMode::Difference
            || !self.comparison_showing()
            || self.start_page_open
            || self.queue.page.open
        {
            return false;
        }
        if !self.preview.compare.take_reload_requested() {
            return false;
        }
        let Some(Difference::Ready {
            pixels,
            stats,
            reload_requested,
            ..
        }) = self.preview.compare.difference.take()
        else {
            return false;
        };
        // Keep the stats visible while pixels are recomputed into the same `Pixels` handle.
        self.preview.compare.until_compared = Some((pixels.clone(), stats));
        self.start_comparison(Some((pixels, reload_requested)));
        true
    }

    fn start_comparison(&mut self, reload_into: Option<(Pixels, Arc<AtomicBool>)>) {
        let Some(focused) = &self.focused else {
            self.preview.compare.until_compared = None;
            return;
        };
        if let Some(reason) = difference_unavailable(&focused.preview) {
            self.preview.compare.until_compared = None;
            self.preview.compare.difference = Some(Difference::Unavailable(reason));
            return;
        }
        let (Some(old), Some(new)) = (
            focused.blobs.old_bytes.clone(),
            focused.blobs.new_bytes.clone(),
        ) else {
            self.preview.compare.until_compared = None;
            return;
        };
        let new_path = focused.stat.path.clone();
        let request = Arc::new(Request {
            old_path: focused
                .stat
                .old_path
                .clone()
                .unwrap_or_else(|| new_path.clone()),
            old,
            new_path,
            new,
        });
        let of = (focused.stat.old_oid.clone(), focused.stat.new_oid.clone());

        let waker = self.preview.waker();
        let waiting = Arc::downgrade(&request);
        let (send, answer) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("glintdiff-image-diff".to_string())
            .spawn(move || {
                let _ = send.send(compare_off_thread(&waiting));
                if let Some(wake) = waker {
                    wake();
                }
            });
        self.preview.compare.difference = Some(match spawned {
            Ok(_) => Difference::Computing {
                answer,
                _request: request,
                of,
                reload_into,
            },
            Err(e) => {
                self.preview.compare.until_compared = None;
                Difference::Unavailable(format!("could not start the comparison ({e})"))
            }
        });
    }
}

/// Compares the two encoded images of `request` and returns the decoded difference image.
/// Runs on the comparison thread.
///
/// The thread holds the images only while it compares them. A request that was given up
/// before its turn costs nothing, and one given up meanwhile returns nothing.
pub(crate) fn compare_off_thread(request: &Weak<Request>) -> Result<ImageDifference, String> {
    let given_up = || Err("the comparison is no longer needed".to_string());
    let _one_at_a_time = COMPARING.lock().unwrap_or_else(|e| e.into_inner());
    let difference = {
        // The reader may have gone on to another file while this one waited its turn.
        let Some(request) = request.upgrade() else {
            return given_up();
        };
        compare_images(
            &request.old_path,
            &request.old,
            &request.new_path,
            &request.new,
        )?
    };
    if request.strong_count() == 0 {
        return given_up();
    }
    Ok(difference)
}

// ---------------------------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------------------------

/// The colours the old and the new picture are named and framed in: those of removed and
/// added lines, so a changed image reads like the rest of the diff.
pub fn side_colors(theme: &GuiTheme) -> [Color; 2] {
    [theme.del_sign, theme.add_sign]
}

/// The bar under a changed image: the mode switch, and what the mode on screen shows or the
/// control it has. It is as tall in every mode, so changing the mode moves nothing above it.
pub fn render_bar(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let compare = &s.preview.compare;
    let mode = compare.mode;
    let labels = CompareMode::ALL.map(CompareMode::label);
    let selected = CompareMode::ALL.iter().position(|m| *m == mode);
    let switch = SegmentedControl::new(&labels, selected)
        .label("Image comparison mode")
        .fit()
        .on_pick(|st: &mut AppState, index, _tx: &mut Tx| {
            if let Some(mode) = CompareMode::ALL.get(index) {
                st.set_compare_mode(*mode);
            }
        })
        .build(kit);

    let mut bar = row()
        .key(COMPARE_BAR_KEY)
        .w_full()
        .min_h(BAR_MIN_HEIGHT)
        .px(12.0)
        .py(6.0)
        .gap(12.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
        .child(row().key(COMPARE_MODES_KEY).child(switch));

    let (detail, color) = match mode {
        CompareMode::TwoUp => (
            "Old and new side by side · I for the next mode".to_string(),
            theme.muted,
        ),
        CompareMode::Swipe => (
            format!(
                "Old left of the divider, new right, at {:.0}% · drag it, or < and >",
                compare.swipe * 100.0
            ),
            theme.muted,
        ),
        CompareMode::OnionSkin => {
            let opacity = compare.onion;
            bar = bar.child(
                Slider::new(COMPARE_OPACITY_KEY, opacity)
                    .range(0.0..=1.0)
                    .width(160.0)
                    .label("Opacity of the new image")
                    .hide_label()
                    .value_text(format!("{:.0}%", opacity * 100.0))
                    .on_change(|st: &mut AppState, value, _done| {
                        st.preview.compare.set_onion(value);
                    })
                    .build(kit),
            );
            (
                format!("New at {:.0}% over old · drag, or < and >", opacity * 100.0),
                theme.muted,
            )
        }
        CompareMode::Difference => match (compare.shown_difference(), &compare.difference) {
            (Some((_, stats)), _) => (stats.describe(), theme.ink),
            (None, Some(Difference::Unavailable(reason))) => {
                (format!("No difference image: {reason}."), theme.warn)
            }
            (None, _) => ("Comparing the pixels…".to_string(), theme.muted),
        },
    };
    bar.child(
        col().grow(1.0).min_w(0.0).child(
            text(detail)
                .key(COMPARE_DETAIL_KEY)
                .truncate()
                .font(theme.small(kit))
                .color(color),
        ),
    )
}

/// The line above the shared stage that names both pictures, each in its colour: the place
/// the captions of 2-up have, so the stage starts where it does there.
pub fn render_captions(old: &BlobPreview, new: &BlobPreview, theme: &GuiTheme, kit: &Kit) -> El {
    let [old_color, new_color] = side_colors(theme);
    let caption = |key: &'static str, label: &str, info: &BlobPreview, color: Color| {
        row()
            .w(0.0)
            .grow(1.0)
            .min_w(0.0)
            .px(12.0)
            .py(5.0)
            .gap(8.0)
            .center_y()
            .child(
                text(format!("{label} · {}", info.describe()))
                    .key(key)
                    .truncate()
                    .font(theme.small(kit))
                    .color(color),
            )
    };
    row()
        .key("compare-captions")
        .w_full()
        .child(caption("preview-caption-old", "Old", old, old_color))
        .child(caption("preview-caption-new", "New", new, new_color))
}

/// What the shared stage shows in place of the pictures, when it cannot show them.
fn stage_note(message: String, color: Color, theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .key("compare-note")
        .w_full()
        .grow(1.0)
        .padding(16.0)
        .child(text(message).font(theme.ui(kit)).color(color))
}

/// The stage Swipe, Onion Skin and Difference share: both pictures at one zoom and pan.
pub fn render_stage(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let content = stage_content(s, theme, kit);
    // The stage fits the pictures to its own size, which only layout knows.
    col()
        .key("compare-stage")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        // What is compared is where it is at once: a divider that trails the pointer, an
        // opacity that eases in or a picture that grows into its size would show the reader
        // something neither picture holds.
        .instant_changes()
        .on_layout(move |st: &mut AppState, [_, _, w, h]| {
            st.preview.compare.stage_size = [w, h];
        })
        .child(content)
}

fn stage_content(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let compare = &s.preview.compare;
    let (Some(old), Some(new)) = (s.preview.old.as_ref(), s.preview.new.as_ref()) else {
        return stage_note("No preview.".to_string(), theme.muted, theme, kit);
    };
    if let Some(error) = old.image.error().or(new.image.error()) {
        return stage_note(
            format!("No preview: could not decode the image ({error})."),
            theme.warn,
            theme,
            kit,
        );
    }
    let sizes = old.natural_size().zip(new.natural_size());
    let Some((old_size, new_size)) = sizes.filter(|_| old.image.is_ready() && new.image.is_ready())
    else {
        return stage_note("Decoding image…".to_string(), theme.muted, theme, kit);
    };
    let pair = Pair {
        old,
        new,
        old_size,
        new_size,
        canvas: canvas_size(old_size, new_size),
    };

    let canvas = match compare.mode {
        CompareMode::Difference => match (compare.shown_difference(), &compare.difference) {
            (Some((pixels, stats)), _) if pixels.size() != (0, 0) => {
                difference_canvas(pixels, stats, theme)
            }
            (None, Some(Difference::Unavailable(reason))) => {
                return stage_note(
                    format!("No difference image: {reason}."),
                    theme.warn,
                    theme,
                    kit,
                );
            }
            _ => {
                return stage_note("Comparing the pixels…".to_string(), theme.muted, theme, kit);
            }
        },
        CompareMode::OnionSkin => onion_canvas(&pair, compare.onion, theme),
        // 2-up has its own stages; should it ever get here it shows what Swipe shows.
        CompareMode::Swipe | CompareMode::TwoUp => swipe_canvas(&pair, compare.swipe, theme),
    };

    let size = compare.stage_size;
    let [w, h] = pair.canvas;
    if size[0] <= 0.0 || size[1] <= 0.0 {
        // The first frame, before layout has measured the stage: draw the pictures at their
        // own size (or the room there is) so no frame lacks them.
        return col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(24.0)
            .center()
            .child(canvas.w_full().max_w(w).aspect_ratio(w / h.max(1.0)));
    }
    let stage = Stage::new(
        |st: &mut AppState| &mut st.preview.compare.zoom,
        pair.canvas,
        canvas,
    )
    .grows(old.scalable && new.scalable)
    .icons(
        &crate::preview::ZOOM_IN,
        &crate::preview::ZOOM_OUT,
        &crate::preview::ZOOM_FIT,
    )
    .build(&compare.zoom, kit, size);
    col().w_full().grow(1.0).min_h(0.0).child(stage)
}

/// The size in points of the area both pictures cover together, aligned at the top left.
pub(crate) fn canvas_size(old: [f32; 2], new: [f32; 2]) -> [f32; 2] {
    [old[0].max(new[0]).max(1.0), old[1].max(new[1]).max(1.0)]
}

/// The two pictures of a comparison and where they lie on the shared canvas.
struct Pair<'a> {
    old: &'a Picture,
    new: &'a Picture,
    old_size: [f32; 2],
    new_size: [f32; 2],
    canvas: [f32; 2],
}

impl Pair<'_> {
    /// The part of the canvas a picture of `size` covers, as fractions of its sides.
    fn share(&self, size: [f32; 2]) -> [f32; 2] {
        [size[0] / self.canvas[0], size[1] / self.canvas[1]]
    }

    /// An element over the part of the canvas a picture of `size` covers.
    fn area(&self, size: [f32; 2]) -> El {
        let [w, h] = self.share(size);
        el().absolute(0.0, 0.0).w_frac(w).h_frac(h)
    }

    /// The checkerboard a picture's transparency shows over, under its own area only.
    fn checker(&self, size: [f32; 2], theme: &GuiTheme) -> El {
        let (tile, side) = checkerboard_tile(theme.dark);
        self.area(size)
            .pixels_tile(&tile, [side, side])
            .image_filter(ImageFilter::Nearest)
    }

    /// One picture over its own checkerboard.
    fn layer(&self, picture: &Picture, size: [f32; 2], theme: &GuiTheme) -> El {
        self.checker(size, theme)
            .child(el().w_full().h_full().pixels(picture.image.pixels()))
    }

    /// The bounds of each picture. Two pictures of one size have one frame; where the sizes
    /// differ each has its own, in its colour, the new one's over the old one's.
    fn frames(&self, theme: &GuiTheme) -> Vec<El> {
        let frame = |key: &'static str, size: [f32; 2], color: Color| {
            self.area(size).key(key).outline(1.0, 0.0, color)
        };
        if self.old_size == self.new_size {
            return vec![frame("compare-frame", self.canvas, theme.border)];
        }
        let [old_color, new_color] = side_colors(theme);
        vec![
            frame("compare-frame-old", self.old_size, old_color),
            frame("compare-frame-new", self.new_size, new_color),
        ]
    }
}

fn canvas() -> El {
    el().key(COMPARE_CANVAS_KEY)
}

/// Swipe: the old picture left of the divider and the new one right of it, each cut off at
/// the divider, which a drag moves.
fn swipe_canvas(pair: &Pair, at: f32, theme: &GuiTheme) -> El {
    let mut canvas = canvas();
    // A side is clipped by a box that ends at the divider, and inside it a box as large as
    // the whole canvas again puts the picture where it lies without the clip.
    if at > 0.001 {
        canvas = canvas.child(
            el().key("compare-swipe-old")
                .absolute(0.0, 0.0)
                .w_frac(at)
                .h_full()
                .clip_soft(0.0)
                .child(
                    el().absolute(0.0, 0.0)
                        .w_frac(1.0 / at)
                        .h_full()
                        .child(pair.layer(pair.old, pair.old_size, theme)),
                ),
        );
    }
    if at < 0.999 {
        canvas = canvas.child(
            el().key("compare-swipe-new")
                .pin(None, Some(0.0), Some(0.0), Some(0.0))
                .w_frac(1.0 - at)
                .clip_soft(0.0)
                .child(
                    el().pin(None, Some(0.0), Some(0.0), Some(0.0))
                        .w_frac(1.0 / (1.0 - at))
                        .child(pair.layer(pair.new, pair.new_size, theme)),
                ),
        );
    }
    for frame in pair.frames(theme) {
        canvas = canvas.child(frame);
    }

    // The divider is as tall as the canvas, which tells a drag how wide the canvas is drawn.
    let aspect = pair.canvas[0] / pair.canvas[1];
    let line = |color: Color, width: f32| el().w(width).h_full().fill(color);
    let over = |content: El| {
        row()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .child(content)
    };
    let divider = el()
        .key(COMPARE_DIVIDER_KEY)
        .role("slider")
        .label("Swipe divider")
        .w(DIVIDER_GRIP)
        .ml(-DIVIDER_GRIP / 2.0)
        .h_full()
        .cursor(Cursor::ResizeColumn)
        .on_drag(move |st: &mut AppState, d: &mut Drag, _tx: &mut Tx| {
            let compare = &mut st.preview.compare;
            let width = d.h * aspect;
            match d.phase {
                Phase::Down => d.data = compare.swipe,
                Phase::Move | Phase::Up if d.cancelled() => compare.set_swipe(d.data),
                Phase::Move | Phase::Up if width > 0.0 => compare.set_swipe(d.data + d.dx / width),
                Phase::Move | Phase::Up => {}
            }
        })
        // A line in the accent colour between two in the background colour shows on any
        // picture, and so does the knob in its middle.
        .child(over(
            row()
                .h_full()
                .child(line(theme.bg, 1.0))
                .child(line(theme.accent, 2.0))
                .child(line(theme.bg, 1.0)),
        ))
        .child(over(
            el().size(DIVIDER_KNOB[0], DIVIDER_KNOB[1])
                .radius(DIVIDER_KNOB[0] / 2.0)
                .fill(theme.accent)
                .border(1.0, theme.bg),
        ));
    canvas.child(
        row()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .child(el().w_frac(at).h_full())
            .child(divider),
    )
}

/// Onion Skin: the old picture at `1 - opacity` and the new one at `opacity`, added up and
/// then laid over the checkerboard. Added up, two pixels that are the same stay exactly what
/// they are at every opacity, so the checkerboard never shows through an unchanged pixel and
/// cannot be taken for something in the picture; at the ends only one picture is drawn.
fn onion_canvas(pair: &Pair, opacity: f32, theme: &GuiTheme) -> El {
    let picture = |key: &'static str, picture: &Picture, size: [f32; 2], opacity: f32| {
        pair.area(size)
            .key(key)
            .pixels(picture.image.pixels())
            .opacity(opacity)
    };
    let mut canvas = canvas()
        .child(pair.checker(pair.old_size, theme))
        .child(pair.checker(pair.new_size, theme))
        .child(
            el().key("compare-onion")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .dissolve()
                .child(picture(
                    "compare-onion-old",
                    pair.old,
                    pair.old_size,
                    1.0 - opacity,
                ))
                .child(picture(
                    "compare-onion-new",
                    pair.new,
                    pair.new_size,
                    opacity,
                )),
        );
    for frame in pair.frames(theme) {
        canvas = canvas.child(frame);
    }
    canvas
}

/// Difference: the difference image, which is as large as the canvas, with an outline around
/// the pixels that differ so that a single one is found at any zoom.
fn difference_canvas(pixels: &Pixels, stats: &DifferenceStats, theme: &GuiTheme) -> El {
    let mut canvas = canvas()
        .child(el().absolute(0.0, 0.0).w_full().h_full().pixels(pixels))
        .child(
            el().key("compare-frame")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .outline(1.0, 0.0, theme.border),
        );
    let Some(bounds) = stats.bounds else {
        return canvas;
    };
    let (pw, ph) = pixels.size();
    let [w, h] = [pw.max(1) as f32, ph.max(1) as f32];
    // Rows and columns of fractions place the outline without knowing the zoom.
    canvas = canvas.child(
        col()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .child(el().w_full().h_frac(bounds.y as f32 / h))
            .child(
                row()
                    .w_full()
                    .h_frac(bounds.height as f32 / h)
                    .child(el().w_frac(bounds.x as f32 / w).h_full())
                    .child(
                        el().key(COMPARE_BOUNDS_KEY)
                            .w_frac(bounds.width as f32 / w)
                            .h_full()
                            .outline(1.5, 3.0, theme.accent),
                    ),
            ),
    );
    canvas
}
