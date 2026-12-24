//! The difference between the two versions of a changed image, pixel by pixel, for both
//! frontends: which pixels differ, how many, and where.
//!
//! The two images are compared as they are stored: each at its own pixel size, aligned at the
//! top left, neither scaled against the other. A pixel that only one of them covers differs,
//! because the image changed size there. The comparison is exact: no tolerance, so a change of
//! one step in one channel of one pixel is reported. What is compared are the values the
//! decoder gives, 8 bits per channel and with no colour profile applied: a display that
//! manages colour can draw two images differently that are equal here.
//!
//! Like [`crate::preview`], nothing here reads the repository: it works on bytes a bounded
//! read already produced, and the caps of the preview bound what it decodes and allocates.

use crate::preview::{
    DecodedImage, DiffPreview, ImageInfo, MAX_IMAGE_PIXELS, PreviewKind, checked_image_info,
    decode_image,
};

/// The colour of a pixel that differs, in the difference image. Unchanged pixels are light
/// greys, so it stands out by lightness as well as by hue.
pub const DIFFERENCE_COLOR: [u8; 3] = [230, 0, 180];

/// How much of an unchanged pixel's darkness the difference image keeps: enough to recognise
/// the picture, little enough that the differing pixels are what the eye finds.
const UNCHANGED_STRENGTH: f32 = 0.25;

/// A rectangle of pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// What comparing two images found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DifferenceStats {
    /// Pixel size of each image.
    pub old_size: (u32, u32),
    pub new_size: (u32, u32),
    /// Pixels at least one of the images covers.
    pub compared: u64,
    /// Pixels that differ, those only one image covers included.
    pub differing: u64,
    /// The smallest rectangle that holds every differing pixel.
    pub bounds: Option<PixelRect>,
}

impl DifferenceStats {
    /// Whether the two images have different pixel sizes.
    pub fn sizes_differ(&self) -> bool {
        self.old_size != self.new_size
    }

    /// One line for the reader: `1,204 of 307,200 pixels differ (0.4%), within 40×12 px at
    /// 100,20`. When the sizes differ it says what that does to the count.
    pub fn describe(&self) -> String {
        let Some(bounds) = self.bounds else {
            return format!(
                "No pixel differs: all {} are the same",
                group_digits(self.compared)
            );
        };
        let mut line = format!(
            "{} of {} pixels differ ({}), within {}×{} px at {},{}",
            group_digits(self.differing),
            group_digits(self.compared),
            percentage(self.differing, self.compared),
            bounds.width,
            bounds.height,
            bounds.x,
            bounds.y
        );
        if self.sizes_differ() {
            line.push_str("; the area only one image covers counts as differing");
        }
        line
    }
}

/// `1234567` as `1,234,567`.
pub(crate) fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `part` of `whole` as a percentage with one decimal; a part too small to show as `0.1%` is
/// `<0.1%`, never `0.0%`.
fn percentage(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "0%".to_string();
    }
    let percent = part as f64 * 100.0 / whole as f64;
    if part > 0 && percent < 0.1 {
        "<0.1%".to_string()
    } else if part < whole && percent > 99.9 {
        ">99.9%".to_string()
    } else {
        format!("{percent:.1}%")
    }
}

/// The difference image of two images and what was found.
///
/// The image is as large as both images together (the wider width, the taller height).
/// An unchanged pixel is a light grey of the new image, a differing one is
/// [`DIFFERENCE_COLOR`], and a pixel neither image covers is transparent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageDifference {
    pub image: DecodedImage,
    pub stats: DifferenceStats,
}

impl ImageDifference {
    /// The difference image scaled down to fit `max_width` × `max_height`, for a display that
    /// cannot zoom. A difference never disappears in it: a pixel of the result is in the
    /// difference colour when any pixel it stands for differs. Never scales up: an image
    /// that fits is copied, and is then no larger than what it is fitted to.
    pub fn fitted(&self, max_width: u32, max_height: u32) -> DecodedImage {
        let (w, h) = (self.image.width, self.image.height);
        let (max_width, max_height) = (max_width.max(1), max_height.max(1));
        if w == 0 || h == 0 || (w <= max_width && h <= max_height) {
            return self.image.clone();
        }
        let scale = (f64::from(max_width) / f64::from(w)).min(f64::from(max_height) / f64::from(h));
        let fit = |side: u32| ((f64::from(side) * scale).round() as u32).clamp(1, side);
        let (dw, dh) = (fit(w), fit(h));

        // Per pixel of the result: whether a difference falls in it, the sum of its greys, and
        // how many of its pixels are opaque and how many there are.
        let cells = dw as usize * dh as usize;
        let mut differs = vec![false; cells];
        let mut grey = vec![0u64; cells];
        let mut opaque = vec![0u32; cells];
        let mut total = vec![0u32; cells];
        for y in 0..h {
            let dy = (u64::from(y) * u64::from(dh) / u64::from(h)) as usize;
            let row = &self.image.rgba[(y as usize * w as usize * 4)..][..w as usize * 4];
            for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                let dx = (x as u64 * u64::from(dw) / u64::from(w)) as usize;
                let cell = dy * dw as usize + dx;
                total[cell] += 1;
                if px[3] == 0 {
                    continue;
                }
                opaque[cell] += 1;
                if px[..3] == DIFFERENCE_COLOR {
                    differs[cell] = true;
                } else {
                    grey[cell] += u64::from(px[0]);
                }
            }
        }

        let mut rgba = Vec::with_capacity(cells * 4);
        for cell in 0..cells {
            if differs[cell] {
                rgba.extend_from_slice(&DIFFERENCE_COLOR);
                rgba.push(255);
            } else if opaque[cell] == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let value = (grey[cell] / u64::from(opaque[cell])) as u8;
                let alpha = (u64::from(opaque[cell]) * 255 / u64::from(total[cell].max(1))) as u8;
                rgba.extend_from_slice(&[value, value, value, alpha]);
            }
        }
        DecodedImage {
            width: dw,
            height: dh,
            rgba,
            source_width: w,
            source_height: h,
        }
    }
}

/// Compares two decoded images, aligned at the top left.
pub fn difference_image(old: &DecodedImage, new: &DecodedImage) -> ImageDifference {
    let (width, height) = (old.width.max(new.width), old.height.max(new.height));
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    let mut compared = 0u64;
    let mut differing = 0u64;
    // The differing pixels' smallest and largest column and row.
    let mut span: Option<(u32, u32, u32, u32)> = None;

    let pixel = |image: &DecodedImage, x: u32, y: u32| -> Option<[u8; 4]> {
        if x >= image.width || y >= image.height {
            return None;
        }
        let at = (y as usize * image.width as usize + x as usize) * 4;
        image.rgba.get(at..at + 4)?.try_into().ok()
    };

    for y in 0..height {
        let out_row = &mut rgba[(y as usize * width as usize * 4)..][..width as usize * 4];
        for (x, out) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x as u32;
            let same = match (pixel(old, x, y), pixel(new, x, y)) {
                // Neither image is here: the corner between a wider and a taller one.
                (None, None) => continue,
                // Two fully transparent pixels look the same whatever colour they carry.
                (Some(a), Some(b)) => (a == b || (a[3] == 0 && b[3] == 0)).then_some(b),
                _ => None,
            };
            compared += 1;
            match same {
                Some(px) => {
                    let value = unchanged_grey(px);
                    *out = [value, value, value, 255];
                }
                None => {
                    differing += 1;
                    out[..3].copy_from_slice(&DIFFERENCE_COLOR);
                    out[3] = 255;
                    span = Some(match span {
                        None => (x, y, x, y),
                        Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                    });
                }
            }
        }
    }

    ImageDifference {
        image: DecodedImage {
            width,
            height,
            rgba,
            source_width: width,
            source_height: height,
        },
        stats: DifferenceStats {
            old_size: (old.width, old.height),
            new_size: (new.width, new.height),
            compared,
            differing,
            bounds: span.map(|(x0, y0, x1, y1)| PixelRect {
                x: x0,
                y: y0,
                width: x1 - x0 + 1,
                height: y1 - y0 + 1,
            }),
        },
    }
}

/// The grey an unchanged pixel is drawn in: its lightness on white, faded towards white.
/// Always lighter than the difference colour, so never mistaken for it.
fn unchanged_grey([r, g, b, a]: [u8; 4]) -> u8 {
    let alpha = f32::from(a) / 255.0;
    let on_white = |c: u8| f32::from(c) * alpha + 255.0 * (1.0 - alpha);
    let lightness = 0.299 * on_white(r) + 0.587 * on_white(g) + 0.114 * on_white(b);
    (255.0 - (255.0 - lightness) * UNCHANGED_STRENGTH).round() as u8
}

/// Why the two sides of a changed file have no difference image, from their headers alone:
/// nothing is decoded to find out. `None` when [`compare_images`] can be asked for one.
pub fn difference_unavailable(preview: &DiffPreview) -> Option<String> {
    let (Some(old), Some(new)) = (&preview.old, &preview.new) else {
        return Some("it needs an old and a new image".to_string());
    };
    if let Some(reason) = old.unavailable.as_ref().or(new.unavailable.as_ref()) {
        return Some(reason.clone());
    }
    match (old.kind, new.kind, old.image, new.image) {
        (PreviewKind::Image(old_fmt), PreviewKind::Image(new_fmt), Some(a), Some(b)) => {
            if !new_fmt.supports_pixel_decode() {
                Some(format!(
                    "pixel-by-pixel comparison is not available for {} images",
                    new_fmt.label()
                ))
            } else if !old_fmt.supports_pixel_decode() {
                Some(format!(
                    "pixel-by-pixel comparison is not available for {} images",
                    old_fmt.label()
                ))
            } else {
                canvas_cap_reason(a, b)
            }
        }
        _ => Some("only images made of pixels can be compared pixel by pixel".to_string()),
    }
}

/// Why two images together are too large to compare, if they are: the difference image is as
/// wide as the wider and as tall as the taller one.
fn canvas_cap_reason(old: ImageInfo, new: ImageInfo) -> Option<String> {
    let (width, height) = (old.width.max(new.width), old.height.max(new.height));
    (u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS).then(|| {
        format!(
            "the two images together span {width}×{height} px; a difference image is limited \
             to {} megapixels",
            MAX_IMAGE_PIXELS / 1_000_000
        )
    })
}

/// Decodes both versions of an image (the first frame of an animation) at their full size and
/// compares them.
///
/// Every cap of the preview is enforced from the headers before a pixel is decoded, and so is
/// the size of the difference image. Call it off the UI thread. While it runs it holds both
/// decoded images and the difference image; it returns the difference image alone.
pub fn compare_images(
    old_path: &str,
    old_bytes: &[u8],
    new_path: &str,
    new_bytes: &[u8],
) -> Result<ImageDifference, String> {
    let old_info = checked_image_info(old_path, old_bytes)?;
    let new_info = checked_image_info(new_path, new_bytes)?;
    if !new_info.format.supports_pixel_decode() {
        return Err(format!(
            "pixel-by-pixel comparison is not available for {} images",
            new_info.format.label()
        ));
    }
    if !old_info.format.supports_pixel_decode() {
        return Err(format!(
            "pixel-by-pixel comparison is not available for {} images",
            old_info.format.label()
        ));
    }
    if let Some(reason) = canvas_cap_reason(old_info, new_info) {
        return Err(reason);
    }
    let old = decode_image(old_path, old_bytes, old_info.width, old_info.height)?;
    let new = decode_image(new_path, new_bytes, new_info.width, new_info.height)?;
    Ok(difference_image(&old, &new))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::{encode_png, inspect_blob};

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> DecodedImage {
        DecodedImage {
            width,
            height,
            rgba: rgba
                .iter()
                .copied()
                .cycle()
                .take((width * height * 4) as usize)
                .collect(),
            source_width: width,
            source_height: height,
        }
    }

    fn set(image: &mut DecodedImage, x: u32, y: u32, rgba: [u8; 4]) {
        let at = ((y * image.width + x) * 4) as usize;
        image.rgba[at..at + 4].copy_from_slice(&rgba);
    }

    fn at(image: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * image.width + x) * 4) as usize;
        image.rgba[at..at + 4].try_into().unwrap()
    }

    const MARK: [u8; 4] = [
        DIFFERENCE_COLOR[0],
        DIFFERENCE_COLOR[1],
        DIFFERENCE_COLOR[2],
        255,
    ];

    #[test]
    fn identical_images_have_no_difference() {
        let image = solid(6, 4, [10, 120, 200, 255]);
        let diff = difference_image(&image, &image.clone());
        assert_eq!(diff.stats.differing, 0);
        assert_eq!(diff.stats.compared, 24);
        assert_eq!(diff.stats.bounds, None);
        assert_eq!(
            diff.stats.describe(),
            "No pixel differs: all 24 are the same"
        );
        // Every pixel is an opaque grey, and none is the mark.
        for px in diff.image.rgba.as_chunks::<4>().0 {
            assert_eq!(px[3], 255);
            assert!(px[0] == px[1] && px[1] == px[2]);
            assert_ne!(*px, MARK);
        }
    }

    #[test]
    fn one_changed_channel_of_one_pixel_is_found() {
        let old = solid(100, 50, [10, 120, 200, 255]);
        let mut new = old.clone();
        set(&mut new, 40, 7, [10, 121, 200, 255]);
        let diff = difference_image(&old, &new);
        assert_eq!(diff.stats.differing, 1);
        assert_eq!(
            diff.stats.bounds,
            Some(PixelRect {
                x: 40,
                y: 7,
                width: 1,
                height: 1
            })
        );
        assert_eq!(at(&diff.image, 40, 7), MARK);
        assert_ne!(at(&diff.image, 41, 7), MARK);
        assert_eq!(
            diff.stats.describe(),
            "1 of 5,000 pixels differ (<0.1%), within 1×1 px at 40,7"
        );
    }

    #[test]
    fn the_bounds_hold_every_differing_pixel() {
        let old = solid(20, 20, [0, 0, 0, 255]);
        let mut new = old.clone();
        set(&mut new, 3, 5, [255, 0, 0, 255]);
        set(&mut new, 12, 9, [255, 0, 0, 255]);
        let diff = difference_image(&old, &new);
        assert_eq!(diff.stats.differing, 2);
        assert_eq!(
            diff.stats.bounds,
            Some(PixelRect {
                x: 3,
                y: 5,
                width: 10,
                height: 5
            })
        );
    }

    #[test]
    fn transparency_is_compared_as_it_looks() {
        // Fully transparent pixels are the same whatever colour they carry.
        let old = solid(2, 2, [255, 0, 0, 0]);
        let new = solid(2, 2, [0, 0, 255, 0]);
        assert_eq!(difference_image(&old, &new).stats.differing, 0);

        // A change of alpha alone is a change.
        let old = solid(2, 2, [50, 50, 50, 255]);
        let new = solid(2, 2, [50, 50, 50, 254]);
        assert_eq!(difference_image(&old, &new).stats.differing, 4);

        // A pixel that became transparent differs, and an unchanged transparent one is drawn
        // as what it looks like on white.
        let old = solid(2, 1, [0, 0, 0, 0]);
        let mut new = old.clone();
        set(&mut new, 1, 0, [0, 0, 0, 255]);
        let diff = difference_image(&old, &new);
        assert_eq!(diff.stats.differing, 1);
        assert_eq!(at(&diff.image, 0, 0), [255, 255, 255, 255]);
        assert_eq!(at(&diff.image, 1, 0), MARK);
    }

    #[test]
    fn images_of_different_sizes_are_aligned_at_the_top_left() {
        // The new image is wider, the old one taller: nothing is scaled, the area one of them
        // covers alone differs, and the corner neither covers is left out.
        let old = solid(4, 6, [9, 9, 9, 255]);
        let new = solid(8, 3, [9, 9, 9, 255]);
        let diff = difference_image(&old, &new);
        assert_eq!((diff.image.width, diff.image.height), (8, 6));
        assert_eq!(diff.stats.old_size, (4, 6));
        assert_eq!(diff.stats.new_size, (8, 3));
        assert!(diff.stats.sizes_differ());
        // Shared 4×3 is unchanged; 4×3 only new and 4×3 only old differ; 4×3 is neither.
        assert_eq!(diff.stats.compared, 36);
        assert_eq!(diff.stats.differing, 24);
        assert_ne!(at(&diff.image, 3, 2), MARK);
        assert_eq!(at(&diff.image, 4, 0), MARK);
        assert_eq!(at(&diff.image, 0, 3), MARK);
        assert_eq!(at(&diff.image, 7, 5), [0, 0, 0, 0]);
        assert_eq!(
            diff.stats.bounds,
            Some(PixelRect {
                x: 0,
                y: 0,
                width: 8,
                height: 6
            })
        );
        assert_eq!(
            diff.stats.describe(),
            "24 of 36 pixels differ (66.7%), within 8×6 px at 0,0; the area only one image \
             covers counts as differing"
        );
    }

    #[test]
    fn unchanged_pixels_are_always_lighter_than_the_mark() {
        let mark_lightness = 0.299 * f32::from(DIFFERENCE_COLOR[0])
            + 0.587 * f32::from(DIFFERENCE_COLOR[1])
            + 0.114 * f32::from(DIFFERENCE_COLOR[2]);
        // Black is the darkest an unchanged pixel can be.
        assert!(f32::from(unchanged_grey([0, 0, 0, 255])) > mark_lightness + 60.0);
        assert_eq!(unchanged_grey([255, 255, 255, 255]), 255);
    }

    #[test]
    fn a_difference_survives_scaling_down() {
        let old = solid(400, 200, [30, 30, 30, 255]);
        let mut new = old.clone();
        set(&mut new, 250, 120, [31, 30, 30, 255]);
        let diff = difference_image(&old, &new);

        let small = diff.fitted(40, 40);
        assert_eq!((small.width, small.height), (40, 20));
        assert_eq!((small.source_width, small.source_height), (400, 200));
        let marked: Vec<usize> = small
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, px)| **px == MARK)
            .map(|(i, _)| i)
            .collect();
        // One pixel of the result, where the changed pixel falls.
        assert_eq!(marked, vec![12 * 40 + 25]);

        // An image that fits is returned as it is.
        assert_eq!(diff.fitted(400, 200), diff.image);
        assert_eq!(diff.fitted(4000, 2000), diff.image);
    }

    #[test]
    fn compares_encoded_images_and_enforces_the_caps_first() {
        let png =
            |image: &DecodedImage| encode_png(image.width, image.height, &image.rgba).unwrap();
        let old = solid(16, 8, [1, 2, 3, 255]);
        let mut new = old.clone();
        set(&mut new, 2, 2, [9, 9, 9, 255]);
        let diff = compare_images("a.png", &png(&old), "a.png", &png(&new)).unwrap();
        assert_eq!(diff.stats.differing, 1);

        // Two images that each pass the caps but together span more than the pixel cap.
        let wide = png(&solid(8000, 1, [0, 0, 0, 255]));
        let tall = png(&solid(1, 8000, [0, 0, 0, 255]));
        let reason = compare_images("a.png", &wide, "a.png", &tall).unwrap_err();
        assert!(reason.contains("8000×8000"), "{reason}");
        assert!(reason.contains("24 megapixels"), "{reason}");

        // The headers alone say so, before anything is decoded.
        let pair = DiffPreview {
            old: inspect_blob("a.png", Some(&wide), wide.len() as u64, false),
            new: inspect_blob("a.png", Some(&tall), tall.len() as u64, false),
        };
        assert!(
            difference_unavailable(&pair)
                .unwrap()
                .contains("24 megapixels")
        );

        // Not an image at all.
        assert!(compare_images("a.png", b"nope", "a.png", &png(&old)).is_err());
    }

    #[test]
    fn only_pixel_images_have_a_difference() {
        let image = encode_png(4, 4, &solid(4, 4, [0, 0, 0, 255]).rgba).unwrap();
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'/>";
        let png_side = || inspect_blob("a.png", Some(&image), image.len() as u64, false);
        let svg_side = || inspect_blob("a.svg", Some(svg), svg.len() as u64, false);

        let both = DiffPreview {
            old: png_side(),
            new: png_side(),
        };
        assert_eq!(difference_unavailable(&both), None);

        let drawings = DiffPreview {
            old: svg_side(),
            new: svg_side(),
        };
        assert!(
            difference_unavailable(&drawings)
                .unwrap()
                .contains("made of pixels")
        );

        let added = DiffPreview {
            old: None,
            new: png_side(),
        };
        assert!(difference_unavailable(&added).is_some());
    }

    #[test]
    fn digits_are_grouped_and_percentages_never_round_to_nothing() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1,000");
        assert_eq!(group_digits(1_234_567), "1,234,567");
        assert_eq!(percentage(1, 10_000_000), "<0.1%");
        assert_eq!(percentage(9_999_999, 10_000_000), ">99.9%");
        assert_eq!(percentage(5, 10), "50.0%");
        assert_eq!(percentage(10, 10), "100.0%");
    }

    #[test]
    fn compares_jxl_and_exr_and_reports_avif_pixel_diff_unavailable() {
        use crate::preview::sample;

        // JXL: identical pair has zero differing pixels; changed pair reports exact bounds.
        let same_jxl =
            compare_images("a.jxl", sample::JXL_RGB_3X2, "a.jxl", sample::JXL_RGB_3X2).unwrap();
        assert_eq!(same_jxl.stats.differing, 0);
        assert_eq!(same_jxl.stats.compared, 6);

        let diff_jxl =
            compare_images("a.jxl", sample::JXL_RGB_3X2, "a.jxl", sample::JXL_RGBA_2X2).unwrap();
        assert!(diff_jxl.stats.differing > 0);
        assert!(diff_jxl.stats.sizes_differ());
        assert_eq!(diff_jxl.stats.old_size, (3, 2));
        assert_eq!(diff_jxl.stats.new_size, (2, 2));

        // OpenEXR: 128×96 pair differs only inside the 56×48 badge at (36, 24).
        let (exr_old, exr_new) = sample::exr_pair();
        let diff_exr = compare_images("render.exr", &exr_old, "render.exr", &exr_new).unwrap();
        assert_eq!(diff_exr.stats.differing, 56 * 48);
        assert_eq!(
            diff_exr.stats.bounds,
            Some(PixelRect {
                x: 36,
                y: 24,
                width: 56,
                height: 48,
            })
        );
        let pair_exr = DiffPreview {
            old: inspect_blob("render.exr", Some(&exr_old), exr_old.len() as u64, false),
            new: inspect_blob("render.exr", Some(&exr_new), exr_new.len() as u64, false),
        };
        assert_eq!(difference_unavailable(&pair_exr), None);

        // AVIF: headers probe cleanly, but pixel-by-pixel Difference degrades with a clear reason.
        let pair_avif = DiffPreview {
            old: inspect_blob(
                "banner.avif",
                Some(sample::AVIF_OLD),
                sample::AVIF_OLD.len() as u64,
                false,
            ),
            new: inspect_blob(
                "banner.avif",
                Some(sample::AVIF_NEW),
                sample::AVIF_NEW.len() as u64,
                false,
            ),
        };
        assert!(pair_avif.is_comparable());
        let reason = difference_unavailable(&pair_avif).unwrap();
        assert!(reason.contains("AVIF"), "{reason}");
        let err = compare_images(
            "banner.avif",
            sample::AVIF_OLD,
            "banner.avif",
            sample::AVIF_NEW,
        )
        .unwrap_err();
        assert!(err.contains("AVIF"), "{err}");
    }
}
