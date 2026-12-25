//! File previews: which blobs can be shown as what they are (an image, rendered Markdown)
//! instead of as text, and the caps that keep decoding them bounded.
//!
//! Both frontends take the decision from here, so a file is previewable in the TUI exactly when
//! it is in the GUI. Nothing in this module reads the repository, the working tree or the
//! network: it only looks at bytes a bounded read already produced.

use std::io::Cursor;
use std::path::Path;

use image::metadata::Orientation;
use image::{ImageDecoder, ImageReader};
use serde::{Deserialize, Serialize};

use crate::MAX_FILE_BYTES;
use crate::git::is_binary_bytes;
use crate::preview_codecs;
#[doc(hidden)]
pub use crate::preview_codecs::sample;

/// Largest encoded image a preview decodes, even after an explicit "Load anyway" (16 MiB).
pub const MAX_IMAGE_PREVIEW_BYTES: usize = 16 * 1024 * 1024;

/// Longest image side a preview decodes, in pixels.
pub const MAX_IMAGE_SIDE: u32 = 8192;

/// Most pixels a preview decodes (24 megapixels, about 96 MiB as RGBA).
pub const MAX_IMAGE_PIXELS: u64 = 24_000_000;

/// Largest Markdown file rendered as a preview (1 MiB).
pub const MAX_MARKDOWN_PREVIEW_BYTES: usize = 1024 * 1024;

/// Largest HTML file rendered as an inert preview (1 MiB).
pub const MAX_HTML_PREVIEW_BYTES: usize = MAX_MARKDOWN_PREVIEW_BYTES;

/// Largest CSV/TSV file rendered as a table preview (1 MiB).
pub const MAX_TABLE_PREVIEW_BYTES: usize = MAX_MARKDOWN_PREVIEW_BYTES;

/// Largest Mermaid diagram source rendered as a diagram, whether a standalone `.mmd` / `.mermaid`
/// file or a fenced ```` ```mermaid ```` block in Markdown (64 KiB).
pub const MAX_MERMAID_SOURCE_BYTES: usize = 64 * 1024;

/// Most parsed items (nodes, edges, participants, subgraphs) a rendered Mermaid diagram may hold.
pub const MAX_MERMAID_ITEMS: usize = 400;

/// Most Mermaid diagrams rendered in one Markdown document. Fences beyond this show their source
/// with a note.
pub const MAX_MERMAID_DIAGRAMS_PER_DOC: usize = 32;

/// Memory the image decoder may allocate for one image, intermediate buffers included.
pub(crate) const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

/// Raster image formats a preview can recognise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    WebP,
    Bmp,
    Ico,
    Avif,
    Jxl,
    Exr,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::WebP => "WebP",
            Self::Bmp => "BMP",
            Self::Ico => "ICO",
            Self::Avif => "AVIF",
            Self::Jxl => "JPEG XL",
            Self::Exr => "OpenEXR",
        }
    }

    /// Whether `glintdiff-core` can decode this format to RGBA pixels itself (for terminal image
    /// previews and pixel-by-pixel diffs). AVIF is header-probed in core and decoded by the
    /// system's decoder, through Rune, in `glintdiff-gui`.
    pub fn supports_pixel_decode(self) -> bool {
        self != Self::Avif
    }

    fn from_extension(ext: &str) -> Option<Self> {
        match ext {
            "png" | "apng" => Some(Self::Png),
            "jpg" | "jpeg" | "jpe" | "jfif" => Some(Self::Jpeg),
            "gif" => Some(Self::Gif),
            "webp" => Some(Self::WebP),
            "bmp" | "dib" => Some(Self::Bmp),
            "ico" => Some(Self::Ico),
            "avif" => Some(Self::Avif),
            "jxl" => Some(Self::Jxl),
            "exr" => Some(Self::Exr),
            _ => None,
        }
    }

    /// Recognises a format from its leading bytes. BMP and ICO start with two to four bytes
    /// that ordinary data also starts with, so they are only trusted when `extension` agrees.
    fn sniff(bytes: &[u8], extension: Option<Self>) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
            Some(Self::WebP)
        } else if preview_codecs::is_avif_magic(bytes) {
            Some(Self::Avif)
        } else if preview_codecs::is_jxl_magic(bytes, extension == Some(Self::Jxl)) {
            Some(Self::Jxl)
        } else if preview_codecs::is_exr_magic(bytes) {
            Some(Self::Exr)
        } else if extension == Some(Self::Bmp) && bytes.starts_with(b"BM") {
            Some(Self::Bmp)
        } else if extension == Some(Self::Ico) && bytes.starts_with(&[0, 0, 1, 0]) {
            Some(Self::Ico)
        } else {
            None
        }
    }

    fn decoder_format(self) -> Option<image::ImageFormat> {
        match self {
            Self::Png => Some(image::ImageFormat::Png),
            Self::Jpeg => Some(image::ImageFormat::Jpeg),
            Self::Gif => Some(image::ImageFormat::Gif),
            Self::WebP => Some(image::ImageFormat::WebP),
            Self::Bmp => Some(image::ImageFormat::Bmp),
            Self::Ico => Some(image::ImageFormat::Ico),
            Self::Avif | Self::Jxl | Self::Exr => None,
        }
    }
}

/// Delimited table formats a preview can render.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableFormat {
    Csv,
    Tsv,
}

impl TableFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
        }
    }

    pub fn delimiter(self) -> u8 {
        match self {
            Self::Csv => b',',
            Self::Tsv => b'\t',
        }
    }
}

/// What a blob can be previewed as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreviewKind {
    /// A raster image.
    Image(ImageFormat),
    /// An SVG drawing: text, so it has a useful source form, and a picture once rasterised.
    Svg,
    Markdown,
    /// A Mermaid diagram file (`.mmd` / `.mermaid`): text in the terminal, rendered as a diagram
    /// in the desktop app.
    Mermaid,
    /// An HTML document (`.html` / `.htm`), rendered inert with no fetches or script execution.
    Html,
    /// A delimited table file (`.csv` / `.tsv`).
    Table(TableFormat),
}

impl PreviewKind {
    /// The group whose remembered open mode this kind follows.
    pub fn class(self) -> PreviewClass {
        match self {
            Self::Image(_) => PreviewClass::Image,
            Self::Svg => PreviewClass::Svg,
            Self::Markdown | Self::Mermaid => PreviewClass::Markdown,
            Self::Html => PreviewClass::Html,
            Self::Table(_) => PreviewClass::Table,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Image(format) => format.label(),
            Self::Svg => "SVG",
            Self::Markdown => "Markdown",
            Self::Mermaid => "Mermaid",
            Self::Html => "HTML",
            Self::Table(format) => format.label(),
        }
    }

    /// Whether the preview is a picture (raster or SVG) and not rendered text.
    pub fn is_picture(self) -> bool {
        matches!(self, Self::Image(_) | Self::Svg)
    }

    /// Whether the file is text with a useful source form. Such a file is reviewed as a text
    /// diff, so in a diff its preview needs the whole file; a raster image is always whole.
    pub fn has_source_form(self) -> bool {
        matches!(
            self,
            Self::Svg | Self::Markdown | Self::Mermaid | Self::Html | Self::Table(_)
        )
    }
}

/// Preview kinds that share one remembered open mode (`[diff.preview]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PreviewClass {
    Image,
    Svg,
    Markdown,
    Html,
    Table,
}

impl PreviewClass {
    pub const ALL: [Self; 5] = [
        Self::Image,
        Self::Svg,
        Self::Markdown,
        Self::Html,
        Self::Table,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Images",
            Self::Svg => "SVG",
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
            Self::Table => "CSV / TSV",
        }
    }

    /// The key of this class in `[diff.preview]`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Svg => "svg",
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Table => "table",
        }
    }
}

/// How a previewable file is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMode {
    /// The file as text (or the binary placeholder).
    #[default]
    Source,
    /// The file rendered as what it is.
    Preview,
}

impl PreviewMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Source => Self::Preview,
            Self::Preview => Self::Source,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Preview => "Preview",
        }
    }
}

/// The mode each preview class opens in (`[diff.preview]`). Images have no useful source form, so
/// they open as a preview; text formats (SVG, Markdown, HTML, CSV/TSV) open as source first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PreviewDefaults {
    pub image: PreviewMode,
    pub svg: PreviewMode,
    pub markdown: PreviewMode,
    pub html: PreviewMode,
    pub table: PreviewMode,
}

impl Default for PreviewDefaults {
    fn default() -> Self {
        Self {
            image: PreviewMode::Preview,
            svg: PreviewMode::Source,
            markdown: PreviewMode::Source,
            html: PreviewMode::Source,
            table: PreviewMode::Source,
        }
    }
}

impl PreviewDefaults {
    pub fn mode(&self, class: PreviewClass) -> PreviewMode {
        match class {
            PreviewClass::Image => self.image,
            PreviewClass::Svg => self.svg,
            PreviewClass::Markdown => self.markdown,
            PreviewClass::Html => self.html,
            PreviewClass::Table => self.table,
        }
    }

    pub fn set_mode(&mut self, class: PreviewClass, mode: PreviewMode) {
        match class {
            PreviewClass::Image => self.image = mode,
            PreviewClass::Svg => self.svg = mode,
            PreviewClass::Markdown => self.markdown = mode,
            PreviewClass::Html => self.html = mode,
            PreviewClass::Table => self.table = mode,
        }
    }
}

/// Format and pixel size read from an image's header, without decoding it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
}

/// The preview decision for one blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobPreview {
    pub kind: PreviewKind,
    /// Size of the whole blob in bytes, also when it was too large to load.
    pub byte_size: u64,
    /// Header facts of a raster image whose header could be read.
    pub image: Option<ImageInfo>,
    /// Why the preview cannot be shown. `None` when it can.
    pub unavailable: Option<String>,
}

impl BlobPreview {
    pub fn is_available(&self) -> bool {
        self.unavailable.is_none()
    }

    /// One line of facts about the blob: `PNG image · 640×480 · 12.3 KiB`.
    pub fn describe(&self) -> String {
        let name = match self.kind {
            PreviewKind::Image(format) => format!("{} image", format.label()),
            PreviewKind::Svg => "SVG image".to_string(),
            PreviewKind::Markdown => "Markdown".to_string(),
            PreviewKind::Mermaid => "Mermaid".to_string(),
            PreviewKind::Html => "HTML".to_string(),
            PreviewKind::Table(format) => format.label().to_string(),
        };
        match self.image {
            Some(info) => format!(
                "{name} · {}×{} · {}",
                info.width,
                info.height,
                format_byte_size(self.byte_size)
            ),
            None => format!("{name} · {}", format_byte_size(self.byte_size)),
        }
    }
}

/// The preview decisions for the two sides of a changed file. A side is `None` when the file
/// does not exist there (added, deleted) or is not previewable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffPreview {
    pub old: Option<BlobPreview>,
    pub new: Option<BlobPreview>,
}

impl DiffPreview {
    /// The side a single preview shows: the new one, or the old one of a deleted file.
    pub fn primary(&self) -> Option<&BlobPreview> {
        self.new.as_ref().or(self.old.as_ref())
    }

    pub fn kind(&self) -> Option<PreviewKind> {
        self.primary().map(|p| p.kind)
    }

    /// Whether at least one side can be shown.
    pub fn is_available(&self) -> bool {
        self.old.as_ref().is_some_and(BlobPreview::is_available)
            || self.new.as_ref().is_some_and(BlobPreview::is_available)
    }

    /// Why no side can be shown, when that is the case.
    pub fn unavailable(&self) -> Option<&str> {
        if self.is_available() {
            return None;
        }
        self.primary().and_then(|p| p.unavailable.as_deref())
    }

    /// Whether there are two pictures to compare: an old and a new side that can both be
    /// shown. An added or a deleted image has one picture and nothing to compare it with.
    pub fn is_comparable(&self) -> bool {
        let shown = |side: &Option<BlobPreview>| {
            side.as_ref()
                .is_some_and(|p| p.kind.is_picture() && p.is_available())
        };
        shown(&self.old) && shown(&self.new)
    }

    /// The change in pixel size and byte size between the two sides of a changed image:
    /// `640×480 → 800×600 · 12.3 KiB → 20.1 KiB (+7.8 KiB)`.
    pub fn describe_change(&self) -> Option<String> {
        let (old, new) = (self.old.as_ref()?, self.new.as_ref()?);
        let sizes = format!(
            "{} → {} ({})",
            format_byte_size(old.byte_size),
            format_byte_size(new.byte_size),
            format_byte_delta(old.byte_size, new.byte_size)
        );
        Some(match (old.image, new.image) {
            (Some(a), Some(b)) if (a.width, a.height) == (b.width, b.height) => {
                format!("{}×{} (unchanged) · {sizes}", a.width, a.height)
            }
            (Some(a), Some(b)) => format!(
                "{}×{} → {}×{} · {sizes}",
                a.width, a.height, b.width, b.height
            ),
            _ => sizes,
        })
    }
}

/// Classifies a blob by its path and leading bytes. `bytes` is `None` when the blob was not
/// loaded (too large); the path alone then decides.
pub fn classify(path: &str, bytes: Option<&[u8]>) -> Option<PreviewKind> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let ext = ext.as_deref().unwrap_or("");
    let by_ext = ImageFormat::from_extension(ext);

    if let Some(bytes) = bytes {
        // Content wins over the name: a `.png` that holds a JPEG decodes as a JPEG.
        if let Some(format) = ImageFormat::sniff(bytes, by_ext) {
            return Some(PreviewKind::Image(format));
        }
        if let Some(format) = by_ext {
            // Named like an image but not one: still an image to the reviewer, with a preview
            // that reports why it cannot be shown.
            return Some(PreviewKind::Image(format));
        }
        if is_binary_bytes(bytes) {
            return None;
        }
    } else if let Some(format) = by_ext {
        return Some(PreviewKind::Image(format));
    }

    match ext {
        "svg" => Some(PreviewKind::Svg),
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" => Some(PreviewKind::Markdown),
        "mmd" | "mermaid" => Some(PreviewKind::Mermaid),
        "html" | "htm" => Some(PreviewKind::Html),
        "csv" => Some(PreviewKind::Table(TableFormat::Csv)),
        "tsv" => Some(PreviewKind::Table(TableFormat::Tsv)),
        _ => None,
    }
}

/// Decides whether and how one blob can be previewed.
///
/// `bytes` is what the bounded read produced, `size` the blob's full size, and `truncated`
/// whether the read stopped at its cap and left no bytes: [`MAX_FILE_BYTES`] for most files,
/// [`MAX_IMAGE_PREVIEW_BYTES`] for a file named like a picture. Returns `None` for a blob with
/// no preview.
pub fn inspect_blob(
    path: &str,
    bytes: Option<&[u8]>,
    size: u64,
    truncated: bool,
) -> Option<BlobPreview> {
    // No bytes and nothing cut off: there is no such blob, so there is nothing to preview.
    if bytes.is_none() && !truncated {
        return None;
    }
    let loaded = if truncated { None } else { bytes };
    let kind = classify(path, loaded)?;
    let mut preview = BlobPreview {
        kind,
        byte_size: size,
        image: None,
        unavailable: None,
    };

    let Some(bytes) = loaded else {
        // A picture is read up to the largest one a preview decodes, so one that was not read
        // is over that; loading it whole would not make it previewable.
        let (what, limit) = match kind {
            PreviewKind::Image(_) => ("image", MAX_IMAGE_PREVIEW_BYTES),
            PreviewKind::Svg => ("SVG", MAX_IMAGE_PREVIEW_BYTES),
            PreviewKind::Markdown => ("Markdown", MAX_MARKDOWN_PREVIEW_BYTES),
            PreviewKind::Mermaid => ("Mermaid diagram", MAX_MERMAID_SOURCE_BYTES),
            PreviewKind::Html => ("HTML", MAX_HTML_PREVIEW_BYTES),
            PreviewKind::Table(format) => (format.label(), MAX_TABLE_PREVIEW_BYTES),
        };
        preview.unavailable = Some(if size > limit as u64 {
            format!(
                "{what} is {}; previews are limited to {}",
                format_byte_size(size),
                format_byte_size(limit as u64)
            )
        } else {
            format!(
                "file is {}, over the {} load limit; load it to preview",
                format_byte_size(size),
                format_byte_size(MAX_FILE_BYTES as u64)
            )
        });
        return Some(preview);
    };

    match kind {
        PreviewKind::Image(format) => match probe_image_checked(bytes, format) {
            Ok((info, extra_cap)) => {
                preview.image = Some(info);
                preview.unavailable =
                    image_cap_reason(bytes.len(), info.width, info.height).or(extra_cap);
            }
            Err(reason) => preview.unavailable = Some(reason),
        },
        PreviewKind::Svg => {
            if std::str::from_utf8(bytes).is_err() {
                preview.unavailable = Some("SVG is not valid UTF-8 text".to_string());
            }
        }
        PreviewKind::Markdown => {
            if bytes.len() > MAX_MARKDOWN_PREVIEW_BYTES {
                preview.unavailable = Some(format!(
                    "Markdown is {}; previews are limited to {}",
                    format_byte_size(bytes.len() as u64),
                    format_byte_size(MAX_MARKDOWN_PREVIEW_BYTES as u64)
                ));
            }
        }
        PreviewKind::Mermaid => {
            if std::str::from_utf8(bytes).is_err() {
                preview.unavailable = Some("Mermaid file is not valid UTF-8 text".to_string());
            } else if bytes.len() > MAX_MERMAID_SOURCE_BYTES {
                preview.unavailable = Some(format!(
                    "Mermaid diagram is {}; previews are limited to {}",
                    format_byte_size(bytes.len() as u64),
                    format_byte_size(MAX_MERMAID_SOURCE_BYTES as u64)
                ));
            }
        }
        PreviewKind::Html => {
            if std::str::from_utf8(bytes).is_err() {
                preview.unavailable = Some("HTML file is not valid UTF-8 text".to_string());
            } else if bytes.len() > MAX_HTML_PREVIEW_BYTES {
                preview.unavailable = Some(format!(
                    "HTML is {}; previews are limited to {}",
                    format_byte_size(bytes.len() as u64),
                    format_byte_size(MAX_HTML_PREVIEW_BYTES as u64)
                ));
            }
        }
        PreviewKind::Table(format) => match std::str::from_utf8(bytes) {
            Err(_) => {
                preview.unavailable =
                    Some(format!("{} file is not valid UTF-8 text", format.label()));
            }
            Ok(text) => {
                if bytes.len() > MAX_TABLE_PREVIEW_BYTES {
                    preview.unavailable = Some(format!(
                        "{} is {}; previews are limited to {}",
                        format.label(),
                        format_byte_size(bytes.len() as u64),
                        format_byte_size(MAX_TABLE_PREVIEW_BYTES as u64)
                    ));
                } else if let Err(reason) = crate::preview_table::validate_table(text, format) {
                    preview.unavailable = Some(reason);
                }
            }
        },
    }
    Some(preview)
}

/// Why an image of this encoded size and pixel size is over the decoding caps, if it is.
pub(crate) fn image_cap_reason(encoded_len: usize, width: u32, height: u32) -> Option<String> {
    if encoded_len > MAX_IMAGE_PREVIEW_BYTES {
        return Some(format!(
            "image is {}; previews are limited to {}",
            format_byte_size(encoded_len as u64),
            format_byte_size(MAX_IMAGE_PREVIEW_BYTES as u64)
        ));
    }
    if width == 0 || height == 0 {
        return Some("image has no pixels".to_string());
    }
    if width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Some(format!(
            "image is {width}×{height} px; previews are limited to {MAX_IMAGE_SIDE} px per side"
        ));
    }
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Some(format!(
            "image is {width}×{height} px; previews are limited to {} megapixels",
            MAX_IMAGE_PIXELS / 1_000_000
        ));
    }
    None
}

/// Reads an image's pixel size from its header. Decodes no pixel data. The size is the one
/// the image is shown at: EXIF, AVIF `irot`/`imir`, and JPEG XL orientation are applied, as
/// every viewer applies them.
pub fn probe_image(bytes: &[u8], format: ImageFormat) -> Result<ImageInfo, String> {
    probe_image_checked(bytes, format).map(|(info, _)| info)
}

fn probe_image_checked(
    bytes: &[u8],
    format: ImageFormat,
) -> Result<(ImageInfo, Option<String>), String> {
    match format {
        ImageFormat::Avif => {
            let outcome = preview_codecs::probe_avif(bytes)?;
            Ok((
                ImageInfo {
                    format,
                    width: outcome.width,
                    height: outcome.height,
                },
                outcome.extra_cap_reason,
            ))
        }
        ImageFormat::Jxl => {
            let outcome = preview_codecs::probe_jxl(bytes)?;
            Ok((
                ImageInfo {
                    format,
                    width: outcome.width,
                    height: outcome.height,
                },
                outcome.extra_cap_reason,
            ))
        }
        ImageFormat::Exr => {
            let outcome = preview_codecs::probe_exr(bytes)?;
            Ok((
                ImageInfo {
                    format,
                    width: outcome.width,
                    height: outcome.height,
                },
                outcome.extra_cap_reason,
            ))
        }
        _ => {
            let decoder_fmt = format
                .decoder_format()
                .ok_or_else(|| format!("not a readable {} image", format.label()))?;
            let unreadable =
                |e: image::ImageError| format!("not a readable {} image: {e}", format.label());
            let mut decoder = ImageReader::with_format(Cursor::new(bytes), decoder_fmt)
                .into_decoder()
                .map_err(unreadable)?;
            let (width, height) = oriented_size(decoder.dimensions(), orientation_of(&mut decoder));
            Ok((
                ImageInfo {
                    format,
                    width,
                    height,
                },
                None,
            ))
        }
    }
}

fn orientation_of(decoder: &mut impl ImageDecoder) -> Orientation {
    decoder.orientation().unwrap_or(Orientation::NoTransforms)
}

/// The pixel size after `orientation` is applied: a quarter turn swaps the sides.
fn oriented_size((width, height): (u32, u32), orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

/// The header facts of a raster image that passes every decoding cap, or why it does not.
/// Decodes no pixel data.
pub(crate) fn checked_image_info(path: &str, bytes: &[u8]) -> Result<ImageInfo, String> {
    let Some(PreviewKind::Image(format)) = classify(path, Some(bytes)) else {
        return Err("not a raster image".to_string());
    };
    let (info, extra_cap) = probe_image_checked(bytes, format)?;
    match image_cap_reason(bytes.len(), info.width, info.height).or(extra_cap) {
        Some(reason) => Err(reason),
        None => Ok(info),
    }
}

/// A decoded image as straight-alpha RGBA, 4 bytes per pixel, rows top to bottom.
#[derive(Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Pixel size of the image as stored, before it was scaled down to fit.
    pub source_width: u32,
    pub source_height: u32,
}

impl std::fmt::Debug for DecodedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("source_width", &self.source_width)
            .field("source_height", &self.source_height)
            .finish_non_exhaustive()
    }
}

/// The bytes of an available picture as a decoder outside this crate is to get them. A JPEG XL
/// container is reduced to its codestream: its other boxes are not needed for the picture, and a
/// decoder would unpack compressed ones without a limit. A PNG ends with its end marker: browsers
/// and this crate's own decoder ignore what follows, a strict decoder refuses the file for it. Any
/// other picture stays as it is.
pub fn decoder_input(info: &BlobPreview, mut bytes: Vec<u8>) -> Vec<u8> {
    match info.kind {
        PreviewKind::Image(ImageFormat::Jxl) => match preview_codecs::jxl_codestream(&bytes) {
            Ok(codestream) if codestream.len() < bytes.len() => codestream.into_owned(),
            Ok(_) => bytes,
            Err(_) => Vec::new(),
        },
        PreviewKind::Image(ImageFormat::Png) => {
            if let Some(end) = png_end(&bytes) {
                bytes.truncate(end);
            }
            bytes
        }
        _ => bytes,
    }
}

/// Where the end marker of a PNG ends, or `None` when `bytes` are no PNG or their chunks do not
/// lead to a well-formed one. Reads the length and the name of each chunk and nothing else.
fn png_end(bytes: &[u8]) -> Option<usize> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    /// The length and the name before a chunk's data, and the checksum after it.
    const CHUNK_FRAME_LEN: usize = 4 + 4 + 4;
    if !bytes.starts_with(SIGNATURE) {
        return None;
    }
    let mut at = SIGNATURE.len();
    loop {
        let header = bytes.get(at..at.checked_add(8)?)?;
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let end = at
            .checked_add(usize::try_from(len).ok()?)?
            .checked_add(CHUNK_FRAME_LEN)?;
        if end > bytes.len() {
            return None;
        }
        if &header[4..] == b"IEND" {
            return (len == 0).then_some(end);
        }
        at = end;
    }
}

/// Decodes a raster image (the first frame of an animation) and scales it down to fit
/// `max_width` × `max_height`, keeping its aspect ratio. Never scales up.
///
/// Enforces [`MAX_IMAGE_PREVIEW_BYTES`], [`MAX_IMAGE_SIDE`] and [`MAX_IMAGE_PIXELS`] before any
/// pixel is decoded, and caps what the decoder may allocate. Call it off the UI thread: a large
/// image takes tens of milliseconds.
pub fn decode_image(
    path: &str,
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<DecodedImage, String> {
    let info = checked_image_info(path, bytes)?;
    let format = info.format;

    let decoded = match format {
        ImageFormat::Avif => {
            return Err("AVIF images are drawn only by glintdiff-gui".to_string());
        }
        ImageFormat::Jxl => image::DynamicImage::ImageRgba8(preview_codecs::decode_jxl(bytes)?),
        ImageFormat::Exr => image::DynamicImage::ImageRgba8(preview_codecs::decode_exr(bytes)?),
        _ => {
            let decoder_fmt = format
                .decoder_format()
                .ok_or_else(|| format!("could not decode {} image", format.label()))?;
            let undecodable =
                |e: image::ImageError| format!("could not decode {} image: {e}", format.label());
            let mut reader = ImageReader::with_format(Cursor::new(bytes), decoder_fmt);
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(MAX_IMAGE_SIDE);
            limits.max_image_height = Some(MAX_IMAGE_SIDE);
            limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
            reader.limits(limits);
            let mut decoder = reader.into_decoder().map_err(undecodable)?;
            let orientation = orientation_of(&mut decoder);
            let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(undecodable)?;
            decoded.apply_orientation(orientation);
            decoded
        }
    };

    let (source_width, source_height) = (decoded.width(), decoded.height());
    let (max_width, max_height) = (max_width.max(1), max_height.max(1));
    let fitted = if source_width > max_width || source_height > max_height {
        decoded.thumbnail(max_width, max_height)
    } else {
        decoded
    };
    let rgba = fitted.into_rgba8();
    Ok(DecodedImage {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
        source_width,
        source_height,
    })
}

/// Scales an already-decoded RGBA image down to fit `max_width` × `max_height`, keeping its
/// aspect ratio. Never scales up: an image that already fits is cloned as-is.
pub fn scale_decoded_image(image: &DecodedImage, max_width: u32, max_height: u32) -> DecodedImage {
    let (max_width, max_height) = (max_width.max(1), max_height.max(1));
    if image.width == 0
        || image.height == 0
        || (image.width <= max_width && image.height <= max_height)
    {
        return image.clone();
    }
    let Some(view) = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(
        image.width,
        image.height,
        &image.rgba,
    ) else {
        return image.clone();
    };
    let (w, h) = (u64::from(image.width), u64::from(image.height));
    let (mw, mh) = (u64::from(max_width), u64::from(max_height));
    let (num, den) = if w * mh >= h * mw { (mw, w) } else { (mh, h) };
    let target_w = (w * num / den).clamp(1, mw) as u32;
    let target_h = (h * num / den).clamp(1, mh) as u32;
    let resized = image::imageops::thumbnail(&view, target_w, target_h);
    DecodedImage {
        width: resized.width(),
        height: resized.height(),
        rgba: resized.into_raw(),
        source_width: image.source_width,
        source_height: image.source_height,
    }
}

/// Encodes straight-alpha RGBA pixels as a PNG.
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("could not encode PNG: {e}"))?;
    Ok(out)
}

/// Encodes straight-alpha RGBA pixels as a PNG optimised for low encoding latency rather than
/// smallest file size (fast deflate + Sub row filter). Intended for transient terminal graphics
/// payloads.
pub fn encode_png_fast(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("could not encode PNG: {e}"))?;
    Ok(out)
}

/// A byte count in binary units: `812 B`, `12.3 KiB`, `4.0 MiB`.
pub fn format_byte_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KIB {
        format!("{bytes} B")
    } else if b < KIB * KIB {
        format!("{:.1} KiB", b / KIB)
    } else if b < KIB * KIB * KIB {
        format!("{:.1} MiB", b / (KIB * KIB))
    } else {
        format!("{:.1} GiB", b / (KIB * KIB * KIB))
    }
}

/// The size of a file before and after a change, `12.3 KiB → 20.1 KiB`, or the one size there is:
/// the file was added, was deleted or is as large as before.
pub fn sizes_text(old: u64, new: u64) -> String {
    match (old, new) {
        (0, size) | (size, 0) => format_byte_size(size),
        (old, new) if old == new => format_byte_size(new),
        (old, new) => format!("{} → {}", format_byte_size(old), format_byte_size(new)),
    }
}

/// Said in place of the text of a file that is over [`crate::MAX_FILE_BYTES`] and was not
/// loaded for that.
pub fn not_loaded_note(old: u64, new: u64) -> String {
    let sizes = sizes_text(old, new);
    format!("This file is large ({sizes}), so its text was not loaded.")
}

/// What a row says where the counts of its lines would be, for a file whose lines were not
/// counted: what it is, or how large. `None` for a file that has counts, and for one whose
/// counts are on their way.
pub fn in_place_of_counts(stat: &crate::git::FileChangeStat) -> Option<String> {
    if stat.is_submodule() || !stat.has_counts() || !(stat.is_binary || stat.truncated) {
        return None;
    }
    let is_picture = matches!(classify(&stat.path, None), Some(PreviewKind::Image(_)));
    Some(match stat.new_size {
        _ if is_picture => "Image".to_string(),
        _ if stat.is_binary => "Binary".to_string(),
        0 => format_byte_size(stat.old_size),
        size => format_byte_size(size),
    })
}

/// What changed in a file, after its badge in a line of text: its line counts or what stands
/// in their place ([`in_place_of_counts`]), and the short commit ids of a submodule. `…` while
/// the counts are on their way.
pub fn changed_text(stat: &crate::git::FileChangeStat) -> String {
    if !stat.has_counts() {
        return "…".to_string();
    }
    let counts = || format!("+{} -{}", stat.additions, stat.deletions);
    let lines = (!stat.is_submodule()).then(|| in_place_of_counts(stat).unwrap_or_else(counts));
    let pointer = stat.submodule.as_ref().map(|pointer| pointer.compact());
    let parts: Vec<String> = lines.into_iter().chain(pointer).collect();
    parts.join(" ")
}

/// The signed difference between two byte counts: `+7.8 KiB`, `-812 B`, `±0 B`.
pub fn format_byte_delta(old: u64, new: u64) -> String {
    match new.cmp(&old) {
        std::cmp::Ordering::Equal => "±0 B".to_string(),
        std::cmp::Ordering::Greater => format!("+{}", format_byte_size(new - old)),
        std::cmp::Ordering::Less => format!("-{}", format_byte_size(old - new)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_counted_lines_says_what_it_is() {
        use crate::git::FileChangeStat;
        let said = |path: &str, is_binary, truncated, sizes: (u64, u64)| {
            in_place_of_counts(&FileChangeStat {
                path: path.into(),
                is_binary,
                truncated,
                old_size: sizes.0,
                new_size: sizes.1,
                net_diff_hash: "hash".into(),
                ..Default::default()
            })
        };
        assert_eq!(said("a.png", true, false, (5, 9)).unwrap(), "Image");
        assert_eq!(said("a.png", false, true, (5, 9 << 20)).unwrap(), "Image");
        assert_eq!(said("a.bin", true, false, (5, 9)).unwrap(), "Binary");
        assert_eq!(said("a.rs", false, true, (5, 3 << 20)).unwrap(), "3.0 MiB");
        assert_eq!(said("a.rs", false, true, (4 << 20, 0)).unwrap(), "4.0 MiB");
        assert_eq!(said("a.rs", false, false, (5, 9)), None);
        assert_eq!(said("a.svg", false, false, (5, 9)), None);
    }

    #[test]
    fn a_line_of_text_says_what_changed_in_each_kind_of_file() {
        use crate::git::{FileChangeKind, FileChangeStat, SubmoduleChange};
        let file = FileChangeStat {
            path: "tool".into(),
            kind: FileChangeKind::Deleted,
            deletions: 2,
            net_diff_hash: "hash".into(),
            ..Default::default()
        };
        assert_eq!(changed_text(&file), "+0 -2");
        let replaced = FileChangeStat {
            submodule: Some(SubmoduleChange {
                old_commit: None,
                new_commit: Some("1".repeat(40)),
            }),
            ..file.clone()
        };
        assert_eq!(changed_text(&replaced), "+0 -2 +1111111");
        let submodule = FileChangeStat {
            kind: FileChangeKind::Submodule,
            ..replaced.clone()
        };
        assert_eq!(changed_text(&submodule), "+1111111");
        let binary = FileChangeStat {
            is_binary: true,
            ..file.clone()
        };
        assert_eq!(changed_text(&binary), "Binary");
        let pending = FileChangeStat {
            stats_pending: true,
            net_diff_hash: String::new(),
            ..file
        };
        assert_eq!(changed_text(&pending), "…");
    }

    /// A solid-colour RGBA image encoded as PNG.
    fn png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let pixels: Vec<u8> = rgba
            .iter()
            .copied()
            .cycle()
            .take((width * height * 4) as usize)
            .collect();
        encode_png(width, height, &pixels).unwrap()
    }

    fn encode(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
        // JPEG has no alpha channel; ICO requires one.
        let img = if format == image::ImageFormat::Jpeg {
            image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                width,
                height,
                image::Rgb([200, 40, 40]),
            ))
        } else {
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                width,
                height,
                image::Rgba([200, 40, 40, 255]),
            ))
        };
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn classifies_raster_images_by_content_and_extension() {
        let data = png(2, 2, [1, 2, 3, 255]);
        assert_eq!(
            classify("assets/logo.png", Some(&data)),
            Some(PreviewKind::Image(ImageFormat::Png))
        );
        // Content decides when the name is wrong or says nothing.
        assert_eq!(
            classify("assets/logo.jpg", Some(&data)),
            Some(PreviewKind::Image(ImageFormat::Png))
        );
        assert_eq!(
            classify("assets/logo", Some(&data)),
            Some(PreviewKind::Image(ImageFormat::Png))
        );
        assert_eq!(
            classify("a.jpeg", Some(&encode(3, 2, image::ImageFormat::Jpeg))),
            Some(PreviewKind::Image(ImageFormat::Jpeg))
        );
        assert_eq!(
            classify("a.gif", Some(&encode(3, 2, image::ImageFormat::Gif))),
            Some(PreviewKind::Image(ImageFormat::Gif))
        );
        assert_eq!(
            classify("a.bmp", Some(&encode(3, 2, image::ImageFormat::Bmp))),
            Some(PreviewKind::Image(ImageFormat::Bmp))
        );
        assert_eq!(
            classify("a.ico", Some(&encode(3, 2, image::ImageFormat::Ico))),
            Some(PreviewKind::Image(ImageFormat::Ico))
        );
        assert_eq!(
            classify("a.webp", Some(b"RIFF\x1a\0\0\0WEBPVP8L")),
            Some(PreviewKind::Image(ImageFormat::WebP))
        );
        // An unloaded blob is classified by its name alone.
        assert_eq!(
            classify("big.webp", None),
            Some(PreviewKind::Image(ImageFormat::WebP))
        );
    }

    #[test]
    fn weak_magic_numbers_need_a_matching_extension() {
        // "BM…" and 00 00 01 00 also open ordinary data files.
        assert_eq!(classify("notes.txt", Some(b"BM is a fine prefix")), None);
        assert_eq!(classify("data.bin", Some(&[0, 0, 1, 0, 9, 9])), None);
    }

    #[test]
    fn classifies_markdown_and_svg_text() {
        assert_eq!(
            classify("README.md", Some(b"# Title\n")),
            Some(PreviewKind::Markdown)
        );
        assert_eq!(
            classify("docs/Guide.MARKDOWN", Some(b"text")),
            Some(PreviewKind::Markdown)
        );
        assert_eq!(
            classify(
                "icon.svg",
                Some(b"<svg xmlns='http://www.w3.org/2000/svg'/>")
            ),
            Some(PreviewKind::Svg)
        );
        assert_eq!(classify("src/main.rs", Some(b"fn main() {}")), None);
        assert_eq!(classify("README", Some(b"# Title\n")), None);
        // Binary content under a text name is not previewable text.
        assert_eq!(classify("README.md", Some(b"\0\0\0\0")), None);
    }

    #[test]
    fn inspects_an_image_and_reads_its_header() {
        let data = png(640, 480, [0, 0, 0, 0]);
        let preview = inspect_blob("shot.png", Some(&data), data.len() as u64, false).unwrap();
        assert!(preview.is_available());
        assert_eq!(
            preview.image,
            Some(ImageInfo {
                format: ImageFormat::Png,
                width: 640,
                height: 480
            })
        );
        assert!(preview.describe().starts_with("PNG image · 640×480 · "));
    }

    #[test]
    fn an_undecodable_image_reports_a_reason() {
        let preview = inspect_blob("broken.png", Some(b"\0not a png\0"), 11, false).unwrap();
        assert_eq!(preview.kind, PreviewKind::Image(ImageFormat::Png));
        assert!(!preview.is_available());
        let reason = preview.unavailable.unwrap();
        assert!(reason.contains("not a readable PNG image"), "{reason}");
    }

    #[test]
    fn a_truncated_blob_is_classified_but_unavailable() {
        let preview = inspect_blob("huge.png", Some(&[]), 20 * 1024 * 1024, true).unwrap();
        assert_eq!(preview.kind, PreviewKind::Image(ImageFormat::Png));
        assert_eq!(preview.byte_size, 20 * 1024 * 1024);
        let reason = preview.unavailable.unwrap();
        assert_eq!(
            reason,
            "image is 20.0 MiB; previews are limited to 16.0 MiB"
        );

        // Markdown over the load limit is over its own, smaller preview cap too.
        let preview = inspect_blob("big.md", None, 3 * 1024 * 1024, true).unwrap();
        let reason = preview.unavailable.unwrap();
        assert_eq!(
            reason,
            "Markdown is 3.0 MiB; previews are limited to 1.0 MiB"
        );
        assert!(!reason.contains("load"), "{reason}");
    }

    #[test]
    fn a_blob_that_does_not_exist_has_no_preview() {
        assert_eq!(inspect_blob("README.md", None, 0, false), None);
        assert_eq!(inspect_blob("gone.png", None, 0, false), None);
        // A blob over the load limit has no bytes either, but it exists and says what it is.
        assert!(inspect_blob("huge.png", None, 3 * 1024 * 1024, true).is_some());
    }

    #[test]
    fn pixel_caps_are_enforced_from_the_header() {
        // 9000 px wide: over the per-side cap, yet cheap to build.
        let data = png(9000, 1, [0, 0, 0, 255]);

        let preview = inspect_blob("wide.png", Some(&data), data.len() as u64, false).unwrap();
        let reason = preview.unavailable.clone().unwrap();
        assert!(reason.contains("9000×1"), "{reason}");
        assert!(reason.contains("8192 px per side"), "{reason}");
        assert!(
            decode_image("wide.png", &data, 100, 100)
                .unwrap_err()
                .contains("8192")
        );

        assert!(
            image_cap_reason(10, 8000, 8000)
                .unwrap()
                .contains("megapixels")
        );
        assert!(
            image_cap_reason(MAX_IMAGE_PREVIEW_BYTES + 1, 10, 10)
                .unwrap()
                .contains("16.0 MiB")
        );
        assert_eq!(image_cap_reason(10, 4000, 3000), None);
    }

    #[test]
    fn markdown_over_the_cap_is_unavailable() {
        let big = vec![b'a'; MAX_MARKDOWN_PREVIEW_BYTES + 1];
        let preview = inspect_blob("CHANGELOG.md", Some(&big), big.len() as u64, false).unwrap();
        assert_eq!(preview.kind, PreviewKind::Markdown);
        assert!(preview.unavailable.unwrap().contains("limited to 1.0 MiB"));

        let small = inspect_blob("README.md", Some(b"# Hi\n"), 5, false).unwrap();
        assert!(small.is_available());
        assert_eq!(small.describe(), "Markdown · 5 B");
    }

    #[test]
    fn decodes_and_scales_down_but_never_up() {
        let data = png(400, 200, [10, 20, 30, 255]);
        let fitted = decode_image("a.png", &data, 100, 100).unwrap();
        assert_eq!((fitted.width, fitted.height), (100, 50));
        assert_eq!((fitted.source_width, fitted.source_height), (400, 200));
        assert_eq!(fitted.rgba.len(), 100 * 50 * 4);
        assert_eq!(&fitted.rgba[..4], &[10, 20, 30, 255]);

        let small = decode_image("a.png", &png(8, 4, [1, 2, 3, 4]), 100, 100).unwrap();
        assert_eq!((small.width, small.height), (8, 4));

        // Scaling an already-decoded image matches decode_image's caps and never enlarges.
        let full = decode_image("a.png", &data, 400, 200).unwrap();
        let rescaled = scale_decoded_image(&full, 100, 100);
        assert_eq!((rescaled.width, rescaled.height), (100, 50));
        assert_eq!((rescaled.source_width, rescaled.source_height), (400, 200));
        assert_eq!(&rescaled.rgba[..4], &[10, 20, 30, 255]);
        assert_eq!(scale_decoded_image(&small, 100, 100), small);

        // Fast PNG encoding round-trips pixel-identically.
        let fast = encode_png_fast(small.width, small.height, &small.rgba).unwrap();
        let decoded_fast = decode_image("a.png", &fast, 100, 100).unwrap();
        assert_eq!(decoded_fast.rgba, small.rgba);
    }

    #[test]
    fn a_png_reaches_the_decoder_without_the_bytes_after_its_end() {
        let bare = png(4, 2, [1, 2, 3, 255]);
        let input = |bytes: &[u8]| {
            let info = inspect_blob("a.png", Some(bytes), bytes.len() as u64, false).unwrap();
            assert!(info.is_available(), "{:?}", info.unavailable);
            decoder_input(&info, bytes.to_vec())
        };
        assert_eq!(input(&bare), bare, "a file that ends where it should");
        for tail in [&[0u8; 16][..], b"\n", b"IEND", &bare] {
            assert_eq!(input(&[&bare, tail].concat()), bare);
        }
        // Without a readable end there is nothing to cut: the decoder says what is wrong.
        let cut = &bare[..bare.len() - 5];
        assert_eq!(input(cut), cut);
        let mut endless = bare.clone();
        endless[33..37].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(input(&endless), endless);
        let mut marker_with_data = [&bare[..], b"tail"].concat();
        marker_with_data[bare.len() - 9] = 2;
        assert_eq!(input(&marker_with_data), marker_with_data);
        assert_eq!(png_end(&[b"GIF89a..", &bare[8..]].concat()), None);
        // The name of the end marker inside another chunk is not the end.
        let text = b"Comment\0IEND";
        let mut chunk = (text.len() as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(text);
        chunk.extend_from_slice(&[0; 4]);
        let commented = [&bare[..33], &chunk, &bare[33..]].concat();
        assert_eq!(input(&[&commented[..], b"tail"].concat()), commented);

        // Only a PNG has this end.
        let jpeg = [&encode(4, 2, image::ImageFormat::Jpeg)[..], b"tail"].concat();
        let info = inspect_blob("a.jpg", Some(&jpeg), jpeg.len() as u64, false).unwrap();
        assert_eq!(decoder_input(&info, jpeg.clone()), jpeg);
    }

    #[test]
    fn decodes_every_supported_format() {
        for (name, format) in [
            ("a.jpg", image::ImageFormat::Jpeg),
            ("a.gif", image::ImageFormat::Gif),
            ("a.bmp", image::ImageFormat::Bmp),
            ("a.ico", image::ImageFormat::Ico),
            ("a.webp", image::ImageFormat::WebP),
        ] {
            let data = encode(12, 6, format);
            let preview = inspect_blob(name, Some(&data), data.len() as u64, false).unwrap();
            assert!(preview.is_available(), "{name}: {:?}", preview.unavailable);
            let info = preview.image.unwrap();
            assert_eq!((info.width, info.height), (12, 6), "{name}");
            let decoded = decode_image(name, &data, 64, 64).unwrap();
            assert_eq!((decoded.width, decoded.height), (12, 6), "{name}");
        }
    }

    #[test]
    fn exif_orientation_is_applied_to_the_size_and_the_pixels() {
        // A 12×6 JPEG whose EXIF says "rotate a quarter turn to show" (orientation 6).
        let plain = encode(12, 6, image::ImageFormat::Jpeg);
        let exif: &[u8] = &[
            0xFF, 0xE1, 0x00, 0x22, // APP1, 34 bytes
            b'E', b'x', b'i', b'f', 0, 0, // Exif header
            b'I', b'I', 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00, // little-endian TIFF, IFD at 8
            0x01, 0x00, // one entry
            0x12, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00,
            0x00, // 0x0112 = 6
            0x00, 0x00, 0x00, 0x00, // no further IFD
        ];
        let mut rotated = plain[..2].to_vec();
        rotated.extend_from_slice(exif);
        rotated.extend_from_slice(&plain[2..]);

        let info = probe_image(&rotated, ImageFormat::Jpeg).unwrap();
        assert_eq!((info.width, info.height), (6, 12), "shown upright");
        let decoded = decode_image("phone.jpg", &rotated, 64, 64).unwrap();
        assert_eq!((decoded.width, decoded.height), (6, 12));
        assert_eq!((decoded.source_width, decoded.source_height), (6, 12));

        // Without the tag nothing turns.
        let info = probe_image(&plain, ImageFormat::Jpeg).unwrap();
        assert_eq!((info.width, info.height), (12, 6));
    }

    #[test]
    fn describes_the_change_between_two_images() {
        let old = png(640, 480, [0, 0, 0, 255]);
        let new = png(800, 600, [0, 0, 0, 255]);
        let mut pair = DiffPreview {
            old: inspect_blob("a.png", Some(&old), 12_595, false),
            new: inspect_blob("a.png", Some(&new), 20_582, false),
        };
        assert_eq!(
            pair.describe_change().unwrap(),
            "640×480 → 800×600 · 12.3 KiB → 20.1 KiB (+7.8 KiB)"
        );
        assert_eq!(pair.kind(), Some(PreviewKind::Image(ImageFormat::Png)));
        assert!(pair.is_available());

        pair.new = inspect_blob("a.png", Some(&old), 12_000, false);
        assert_eq!(
            pair.describe_change().unwrap(),
            "640×480 (unchanged) · 12.3 KiB → 11.7 KiB (-595 B)"
        );

        pair.new = None;
        assert_eq!(pair.describe_change(), None);
        assert_eq!(pair.primary().unwrap().byte_size, 12_595);
    }

    #[test]
    fn byte_sizes_use_binary_units() {
        assert_eq!(format_byte_size(0), "0 B");
        assert_eq!(format_byte_size(1023), "1023 B");
        assert_eq!(format_byte_size(1024), "1.0 KiB");
        assert_eq!(sizes_text(1024, 2048), "1.0 KiB → 2.0 KiB");
        assert_eq!(sizes_text(1024, 1024), "1.0 KiB");
        assert_eq!(sizes_text(0, 1024), "1.0 KiB");
        assert_eq!(sizes_text(1024, 0), "1.0 KiB");
        assert_eq!(
            not_loaded_note(0, 3 << 20),
            "This file is large (3.0 MiB), so its text was not loaded."
        );
        assert_eq!(format_byte_size(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_byte_delta(10, 10), "±0 B");
        assert_eq!(format_byte_delta(2048, 1024), "-1.0 KiB");
    }

    #[test]
    fn preview_defaults_open_images_rendered_and_text_as_source() {
        let defaults = PreviewDefaults::default();
        assert_eq!(defaults.mode(PreviewClass::Image), PreviewMode::Preview);
        assert_eq!(defaults.mode(PreviewClass::Markdown), PreviewMode::Source);
        assert_eq!(defaults.mode(PreviewClass::Svg), PreviewMode::Source);
        assert_eq!(defaults.mode(PreviewClass::Html), PreviewMode::Source);
        assert_eq!(defaults.mode(PreviewClass::Table), PreviewMode::Source);

        let mut changed = defaults;
        changed.set_mode(PreviewClass::Markdown, PreviewMode::Preview);
        assert_eq!(changed.mode(PreviewClass::Markdown), PreviewMode::Preview);
        assert_eq!(PreviewMode::Preview.toggle(), PreviewMode::Source);
    }

    #[test]
    fn classifies_and_caps_mermaid_files() {
        assert_eq!(
            classify("docs/flow.mmd", Some(b"flowchart LR\n  A --> B\n")),
            Some(PreviewKind::Mermaid)
        );
        assert_eq!(
            classify("docs/ARCH.MERMAID", Some(b"sequenceDiagram\n  A->>B: hi\n")),
            Some(PreviewKind::Mermaid)
        );
        assert_eq!(classify("docs/flow.mmd", None), Some(PreviewKind::Mermaid));
        assert_eq!(classify("docs/flow.mmd", Some(b"\0\0\0\0")), None);

        assert!(!PreviewKind::Mermaid.is_picture());
        assert!(PreviewKind::Mermaid.has_source_form());
        assert_eq!(PreviewKind::Mermaid.class(), PreviewClass::Markdown);
        assert_eq!(PreviewKind::Mermaid.label(), "Mermaid");

        let ok = inspect_blob("flow.mmd", Some(b"flowchart LR\n  A --> B\n"), 22, false).unwrap();
        assert_eq!(ok.kind, PreviewKind::Mermaid);
        assert!(ok.is_available());
        assert_eq!(ok.describe(), "Mermaid · 22 B");

        let invalid_utf8 = inspect_blob("bad.mmd", Some(&[0xFF, 0xFE, b'A']), 3, false).unwrap();
        assert!(!invalid_utf8.is_available());
        assert!(
            invalid_utf8
                .unavailable
                .unwrap()
                .contains("not valid UTF-8")
        );

        let big = vec![b'a'; MAX_MERMAID_SOURCE_BYTES + 1];
        let capped = inspect_blob("huge.mermaid", Some(&big), big.len() as u64, false).unwrap();
        assert_eq!(capped.kind, PreviewKind::Mermaid);
        assert!(capped.unavailable.unwrap().contains("limited to 64.0 KiB"));

        let truncated = inspect_blob(
            "huge.mmd",
            None,
            (MAX_MERMAID_SOURCE_BYTES + 1024) as u64,
            true,
        )
        .unwrap();
        assert_eq!(truncated.kind, PreviewKind::Mermaid);
        assert!(
            truncated
                .unavailable
                .unwrap()
                .contains("limited to 64.0 KiB")
        );
    }

    #[test]
    fn classifies_and_caps_html_and_table_files() {
        assert_eq!(
            classify("docs/report.html", Some(b"<h1>Report</h1>")),
            Some(PreviewKind::Html)
        );
        assert_eq!(
            classify("docs/INDEX.HTM", Some(b"<p>hi</p>")),
            Some(PreviewKind::Html)
        );
        assert_eq!(classify("docs/page.html", None), Some(PreviewKind::Html));
        assert_eq!(classify("docs/page.html", Some(b"\0\0\0\0")), None);

        assert_eq!(
            classify("data/metrics.csv", Some(b"a,b\n1,2\n")),
            Some(PreviewKind::Table(TableFormat::Csv))
        );
        assert_eq!(
            classify("data/METRICS.TSV", Some(b"a\tb\n1\t2\n")),
            Some(PreviewKind::Table(TableFormat::Tsv))
        );
        assert_eq!(
            classify("data/big.csv", None),
            Some(PreviewKind::Table(TableFormat::Csv))
        );

        assert!(!PreviewKind::Html.is_picture());
        assert!(PreviewKind::Html.has_source_form());
        assert_eq!(PreviewKind::Html.class(), PreviewClass::Html);
        assert_eq!(PreviewKind::Html.label(), "HTML");

        let csv_kind = PreviewKind::Table(TableFormat::Csv);
        assert!(!csv_kind.is_picture());
        assert!(csv_kind.has_source_form());
        assert_eq!(csv_kind.class(), PreviewClass::Table);
        assert_eq!(csv_kind.label(), "CSV");
        assert_eq!(PreviewKind::Table(TableFormat::Tsv).label(), "TSV");

        let html_ok = inspect_blob("index.html", Some(b"<h1>Hi</h1>"), 11, false).unwrap();
        assert!(html_ok.is_available());
        assert_eq!(html_ok.describe(), "HTML · 11 B");

        let html_big = vec![b'a'; MAX_HTML_PREVIEW_BYTES + 1];
        let html_capped =
            inspect_blob("big.html", Some(&html_big), html_big.len() as u64, false).unwrap();
        assert!(
            html_capped
                .unavailable
                .unwrap()
                .contains("limited to 1.0 MiB")
        );

        let csv_ok = inspect_blob("data.csv", Some(b"k,v\n1,2\n"), 8, false).unwrap();
        assert!(csv_ok.is_available());
        assert_eq!(csv_ok.describe(), "CSV · 8 B");

        let csv_bad = inspect_blob("bad.csv", Some(b"k,v\n\"unclosed,2\n"), 15, false).unwrap();
        assert!(!csv_bad.is_available());
        assert!(
            csv_bad
                .unavailable
                .unwrap()
                .contains("unclosed quoted field")
        );

        let csv_big = vec![b'a'; MAX_TABLE_PREVIEW_BYTES + 1];
        let csv_capped =
            inspect_blob("big.csv", Some(&csv_big), csv_big.len() as u64, false).unwrap();
        assert!(
            csv_capped
                .unavailable
                .unwrap()
                .contains("limited to 1.0 MiB")
        );
    }
}
