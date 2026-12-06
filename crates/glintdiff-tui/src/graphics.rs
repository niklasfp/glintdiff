//! Terminal graphics protocols for the image preview: Kitty, iTerm2 inline images and Sixel.
//!
//! Everything here is pure: detection reads an environment lookup it is handed, and the
//! encoders turn already-decoded pixels into the bytes a terminal draws. The runtime writes
//! those bytes after a frame, so the renderer and its `TestBackend` snapshots never see them.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ratatui::layout::Rect;

use glintdiff_core::preview::{DecodedImage, encode_png_fast};

/// A protocol the terminal draws images with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GraphicsProtocol {
    Kitty,
    Iterm2,
    Sixel,
}

impl GraphicsProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Kitty => "Kitty graphics",
            Self::Iterm2 => "iTerm2 inline images",
            Self::Sixel => "Sixel",
        }
    }

    /// Detects the protocol of the terminal this process runs in, from its environment.
    pub fn detect() -> Option<Self> {
        Self::from_env(|name| std::env::var(name).ok())
    }

    /// Picks a protocol from environment variables. `GLINTDIFF_IMAGE_PROTOCOL` (`kitty`,
    /// `iterm2`, `sixel`, `none`) overrides detection. Inside a multiplexer (tmux, screen,
    /// Zellij) no protocol is used: the outer terminal's variables are still set there, but
    /// the sequences do not reach it by default.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let var = |name: &str| get(name).filter(|v| !v.is_empty());
        if let Some(forced) = var("GLINTDIFF_IMAGE_PROTOCOL") {
            return match forced.trim().to_ascii_lowercase().as_str() {
                "kitty" => Some(Self::Kitty),
                "iterm2" | "iterm" => Some(Self::Iterm2),
                "sixel" => Some(Self::Sixel),
                _ => None,
            };
        }

        let term = var("TERM").unwrap_or_default().to_ascii_lowercase();
        if var("TMUX").is_some()
            || var("ZELLIJ").is_some()
            || term.starts_with("screen")
            || term.starts_with("tmux")
        {
            return None;
        }
        let program = var("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();

        if var("KITTY_WINDOW_ID").is_some()
            || term.contains("kitty")
            || term.contains("ghostty")
            || program == "ghostty"
        {
            return Some(Self::Kitty);
        }
        if matches!(program.as_str(), "iterm.app" | "wezterm" | "mintty")
            || var("LC_TERMINAL").is_some_and(|v| v.eq_ignore_ascii_case("iterm2"))
        {
            return Some(Self::Iterm2);
        }
        if term.contains("sixel")
            || term.starts_with("foot")
            || term.starts_with("mlterm")
            || term.starts_with("contour")
        {
            return Some(Self::Sixel);
        }
        None
    }

    /// The bytes that remove every image this protocol drew AND free any stored image data in
    /// the terminal, when it needs any. iTerm2 and Sixel images are part of the cell grid and
    /// go away when the cells are repainted.
    pub fn clear_sequence(self) -> &'static [u8] {
        match self {
            Self::Kitty => b"\x1b_Ga=d,d=A,q=2\x1b\\",
            Self::Iterm2 | Self::Sixel => b"",
        }
    }

    /// The bytes that hide every visible image placement without freeing stored image data in
    /// the terminal, so previously uploaded images can be placed again without re-transmitting
    /// their bytes.
    pub fn clear_placements_sequence(self) -> &'static [u8] {
        match self {
            Self::Kitty => b"\x1b_Ga=d,d=a,q=2\x1b\\",
            Self::Iterm2 | Self::Sixel => b"",
        }
    }
}

/// Terminal window geometry reported by `TIOCGWINSZ`: cell grid and pixel dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowGeometry {
    pub columns: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

impl WindowGeometry {
    /// Builds a validated window geometry. Returns `None` when the terminal reports no pixel
    /// size or a zero cell dimension.
    pub fn new(columns: u16, rows: u16, pixel_width: u16, pixel_height: u16) -> Option<Self> {
        CellSize::from_window(columns, rows, pixel_width, pixel_height)?;
        Some(Self {
            columns,
            rows,
            pixel_width,
            pixel_height,
        })
    }

    /// Pixel size of one terminal cell derived from this geometry.
    pub fn cell_size(self) -> CellSize {
        CellSize::from_window(self.columns, self.rows, self.pixel_width, self.pixel_height)
            .unwrap_or(CellSize::ASSUMED)
    }
}

/// Pixel size of one terminal cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CellSize {
    pub width: u16,
    pub height: u16,
}

impl CellSize {
    /// A typical cell, assumed when the terminal does not report its pixel size. Only the
    /// protocols that scale an image to a cell rectangle may use it.
    pub const ASSUMED: Self = Self {
        width: 10,
        height: 20,
    };

    /// The cell size of a window of `columns` × `rows` cells and `width` × `height` pixels.
    /// `None` when the terminal reports no pixel size.
    pub fn from_window(columns: u16, rows: u16, width: u16, height: u16) -> Option<Self> {
        if columns == 0 || rows == 0 || width == 0 || height == 0 {
            return None;
        }
        let cell = Self {
            width: width / columns,
            height: height / rows,
        };
        (cell.width > 0 && cell.height > 0).then_some(cell)
    }
}

/// Where an image goes: a rectangle of whole cells and the pixels it is scaled to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Placement {
    pub columns: u16,
    pub rows: u16,
    /// Pixel size of the scaled image inside the cell rectangle.
    pub pixel_width: u32,
    pub pixel_height: u32,
}

/// Fits an image of `image_width` × `image_height` pixels into `area`, keeping its aspect
/// ratio and never enlarging it. Returns `None` when there is no room or nothing to draw.
pub fn fit(image_width: u32, image_height: u32, area: Rect, cell: CellSize) -> Option<Placement> {
    if image_width == 0 || image_height == 0 || area.width == 0 || area.height == 0 {
        return None;
    }
    let (cell_w, cell_h) = (u64::from(cell.width.max(1)), u64::from(cell.height.max(1)));
    let (max_w, max_h) = (
        u64::from(area.width) * cell_w,
        u64::from(area.height) * cell_h,
    );
    let (iw, ih) = (u64::from(image_width), u64::from(image_height));

    // Scale by the tighter of the two limits, in integers: w = iw * num / den.
    let (num, den) = if iw <= max_w && ih <= max_h {
        (1, 1)
    } else if iw * max_h >= ih * max_w {
        (max_w, iw)
    } else {
        (max_h, ih)
    };
    let pixel_width = (iw * num / den).clamp(1, max_w);
    let pixel_height = (ih * num / den).clamp(1, max_h);
    Some(Placement {
        columns: pixel_width.div_ceil(cell_w).min(u64::from(area.width)) as u16,
        rows: pixel_height.div_ceil(cell_h).min(u64::from(area.height)) as u16,
        pixel_width: pixel_width as u32,
        pixel_height: pixel_height as u32,
    })
}

/// Encodes `image` for `protocol`, to be written with the cursor at the placement's top-left
/// cell. The image is padded to the whole cell rectangle so no protocol has to stretch it.
/// `background` fills the padding and shows through transparency where a protocol has no
/// alpha channel (Sixel).
pub fn encode(
    protocol: GraphicsProtocol,
    image: &DecodedImage,
    placement: Placement,
    cell: CellSize,
    background: [u8; 3],
) -> Result<Vec<u8>, String> {
    let canvas_width = u32::from(placement.columns) * u32::from(cell.width.max(1));
    let canvas_height = u32::from(placement.rows) * u32::from(cell.height.max(1));
    let canvas = pad_to_canvas(image, canvas_width, canvas_height);
    match protocol {
        GraphicsProtocol::Kitty => {
            let png = encode_png_fast(canvas_width, canvas_height, &canvas)?;
            Ok(encode_kitty(&png, placement.columns, placement.rows))
        }
        GraphicsProtocol::Iterm2 => {
            let png = encode_png_fast(canvas_width, canvas_height, &canvas)?;
            Ok(encode_iterm2(&png, placement.columns, placement.rows))
        }
        GraphicsProtocol::Sixel => Ok(encode_sixel(
            &canvas,
            canvas_width,
            canvas_height,
            background,
        )),
    }
}

/// Encodes `image` as a Kitty transmit-only (`a=t,i=<id>`) PNG payload without cell padding,
/// so the terminal stores it once and [`encode_kitty_place`] can display or resize it at any
/// cell rectangle without re-decoding or re-transmitting.
pub fn encode_kitty_transmit(image: &DecodedImage, image_id: u32) -> Result<Vec<u8>, String> {
    let png = encode_png_fast(image.width, image.height, &image.rgba)?;
    Ok(encode_kitty_id_chunks(&png, image_id))
}

/// Encodes `image` padded to `placement`'s exact cell rectangle as a Kitty transmit-only
/// (`a=t,i=<id>`) PNG payload, for images that are fitted per-size (such as a pixel diff) yet
/// still reused across overlay toggles without re-transmitting.
pub fn encode_kitty_transmit_padded(
    image: &DecodedImage,
    placement: Placement,
    cell: CellSize,
    image_id: u32,
) -> Result<Vec<u8>, String> {
    let canvas_width = u32::from(placement.columns) * u32::from(cell.width.max(1));
    let canvas_height = u32::from(placement.rows) * u32::from(cell.height.max(1));
    let canvas = pad_to_canvas(image, canvas_width, canvas_height);
    let png = encode_png_fast(canvas_width, canvas_height, &canvas)?;
    Ok(encode_kitty_id_chunks(&png, image_id))
}

/// Kitty placement command (`a=p`) for a previously transmitted image (`image_id`) whose natural
/// pixel size is `image_width` × `image_height`, fitted into `area` without stretching and
/// without enlarging. Uses exact `window` pixel geometry to choose the binding axis (`c=` or
/// `r=`) so integer cell-size rounding never overflows `area`.
pub fn encode_kitty_place(
    image_id: u32,
    image_width: u32,
    image_height: u32,
    downscaled: bool,
    area: Rect,
    window: WindowGeometry,
) -> Option<Vec<u8>> {
    if image_id == 0 || image_width == 0 || image_height == 0 || area.width == 0 || area.height == 0
    {
        return None;
    }
    let area_w_scaled = u128::from(area.width) * u128::from(window.pixel_width);
    let area_h_scaled = u128::from(area.height) * u128::from(window.pixel_height);
    let fits_w = u128::from(image_width) * u128::from(window.columns) <= area_w_scaled;
    let fits_h = u128::from(image_height) * u128::from(window.rows) <= area_h_scaled;

    let cmd = if fits_w && fits_h {
        if downscaled {
            // The transmitted copy was capped smaller than the image's natural size, while the
            // pane has grown large enough to hold the natural size: place at natural width.
            let cols = fit(image_width, image_height, area, window.cell_size())
                .map_or(area.width, |p| p.columns.min(area.width));
            format!("\x1b_Ga=p,i={image_id},q=2,C=1,c={cols}\x1b\\")
        } else {
            // Fits naturally at 1:1 pixels: omit c and r so the terminal never enlarges it.
            format!("\x1b_Ga=p,i={image_id},q=2,C=1\x1b\\")
        }
    } else {
        // Width-limited iff image_width / image_height >= area_real_w / area_real_h.
        let lhs = u128::from(image_width)
            * u128::from(area.height)
            * u128::from(window.pixel_height)
            * u128::from(window.columns);
        let rhs = u128::from(image_height)
            * u128::from(area.width)
            * u128::from(window.pixel_width)
            * u128::from(window.rows);
        if lhs >= rhs {
            format!("\x1b_Ga=p,i={image_id},q=2,C=1,c={}\x1b\\", area.width)
        } else {
            format!("\x1b_Ga=p,i={image_id},q=2,C=1,r={}\x1b\\", area.height)
        }
    };
    Some(cmd.into_bytes())
}

/// Kitty placement command (`a=p`) displaying a previously transmitted, cell-padded image at an
/// exact `columns` × `rows` rectangle.
pub fn encode_kitty_place_exact(image_id: u32, columns: u16, rows: u16) -> Vec<u8> {
    format!("\x1b_Ga=p,i={image_id},q=2,C=1,c={columns},r={rows}\x1b\\").into_bytes()
}

/// Copies `image` into the top-left of a transparent `width` × `height` RGBA canvas.
pub(crate) fn pad_to_canvas(image: &DecodedImage, width: u32, height: u32) -> Vec<u8> {
    let mut canvas = vec![0u8; width as usize * height as usize * 4];
    let copy_w = image.width.min(width) as usize;
    let copy_h = image.height.min(height) as usize;
    for y in 0..copy_h {
        let src = y * image.width as usize * 4;
        let dst = y * width as usize * 4;
        canvas[dst..dst + copy_w * 4].copy_from_slice(&image.rgba[src..src + copy_w * 4]);
    }
    canvas
}

/// Kitty graphics protocol: transmit a PNG under `image_id` without displaying it (`a=t`).
/// Subsequent [`encode_kitty_place`] / [`encode_kitty_place_exact`] calls display it instantly.
fn encode_kitty_id_chunks(png: &[u8], image_id: u32) -> Vec<u8> {
    const CHUNK: usize = 4096;
    let payload = STANDARD.encode(png);
    let chunks: Vec<&[u8]> = payload.as_bytes().chunks(CHUNK).collect();
    let mut out = Vec::with_capacity(payload.len() + chunks.len() * 16 + 64);
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        out.extend_from_slice(b"\x1b_G");
        if i == 0 {
            out.extend_from_slice(format!("a=t,f=100,i={image_id},q=2,m={more}").as_bytes());
        } else {
            out.extend_from_slice(format!("m={more}").as_bytes());
        }
        out.push(b';');
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// Kitty graphics protocol: transmit a PNG and display it over `columns` × `rows` cells
/// without moving the cursor. `q=2` keeps the terminal from answering on stdin.
fn encode_kitty(png: &[u8], columns: u16, rows: u16) -> Vec<u8> {
    const CHUNK: usize = 4096;
    let payload = STANDARD.encode(png);
    let chunks: Vec<&[u8]> = payload.as_bytes().chunks(CHUNK).collect();
    let mut out = Vec::with_capacity(payload.len() + chunks.len() * 16 + 64);
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        out.extend_from_slice(b"\x1b_G");
        if i == 0 {
            out.extend_from_slice(
                format!("a=T,f=100,q=2,C=1,c={columns},r={rows},m={more}").as_bytes(),
            );
        } else {
            out.extend_from_slice(format!("m={more}").as_bytes());
        }
        out.push(b';');
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// iTerm2 inline image: the PNG scaled to exactly `columns` × `rows` cells.
fn encode_iterm2(png: &[u8], columns: u16, rows: u16) -> Vec<u8> {
    let payload = STANDARD.encode(png);
    let mut out = format!(
        "\x1b]1337;File=inline=1;size={};width={columns};height={rows};preserveAspectRatio=0:",
        png.len()
    )
    .into_bytes();
    out.extend_from_slice(payload.as_bytes());
    out.push(0x07);
    out
}

/// Levels per channel of the Sixel palette: a 6 × 6 × 6 colour cube, 216 registers.
const SIXEL_LEVELS: u32 = 6;

/// 4 × 4 ordered-dither thresholds, so gradients do not band on the fixed palette.
const BAYER: [[u32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// Sixel: RGBA composited over `background`, dithered onto a fixed colour cube.
fn encode_sixel(rgba: &[u8], width: u32, height: u32, background: [u8; 3]) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    // Palette register of every pixel.
    let mut indexed = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let p = &rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
            let alpha = u32::from(p[3]);
            let threshold = BAYER[y % 4][x % 4];
            let mut register = 0u32;
            for (channel, bg) in background.iter().enumerate() {
                let value = (u32::from(p[channel]) * alpha + u32::from(*bg) * (255 - alpha)) / 255;
                // Scale 0..=255 to 0..=(levels-1) with the dither threshold deciding the rounding.
                let scaled = value * (SIXEL_LEVELS - 1) * 16 / 255 + threshold;
                register = register * SIXEL_LEVELS + (scaled / 16).min(SIXEL_LEVELS - 1);
            }
            indexed[y * w + x] = register as u8;
        }
    }

    let mut out = Vec::with_capacity(w * h / 2 + 4096);
    // P2=1: pixels a band does not set keep what is on screen; raster attributes: 1:1 pixels.
    out.extend_from_slice(format!("\x1bP0;1;0q\"1;1;{width};{height}").as_bytes());

    let registers = (SIXEL_LEVELS * SIXEL_LEVELS * SIXEL_LEVELS) as usize;
    let mut used = vec![false; registers];
    for &register in &indexed {
        used[register as usize] = true;
    }
    for (register, _) in used.iter().enumerate().filter(|(_, used)| **used) {
        let r = register as u32 / (SIXEL_LEVELS * SIXEL_LEVELS);
        let g = register as u32 / SIXEL_LEVELS % SIXEL_LEVELS;
        let b = register as u32 % SIXEL_LEVELS;
        let pct = |level: u32| level * 100 / (SIXEL_LEVELS - 1);
        out.extend_from_slice(format!("#{register};2;{};{};{}", pct(r), pct(g), pct(b)).as_bytes());
    }

    let mut in_band = vec![false; registers];
    for band_top in (0..h).step_by(6) {
        let band_rows = (h - band_top).min(6);
        in_band.fill(false);
        for row in 0..band_rows {
            for &register in &indexed[(band_top + row) * w..(band_top + row + 1) * w] {
                in_band[register as usize] = true;
            }
        }

        let mut first = true;
        for (register, _) in in_band.iter().enumerate().filter(|(_, present)| **present) {
            if !first {
                // Back to the start of the band for the next colour.
                out.push(b'$');
            }
            first = false;
            out.extend_from_slice(format!("#{register}").as_bytes());

            let mut run_char = 0u8;
            let mut run_len = 0usize;
            for x in 0..w {
                let mut bits = 0u8;
                for row in 0..band_rows {
                    if indexed[(band_top + row) * w + x] as usize == register {
                        bits |= 1 << row;
                    }
                }
                let ch = 63 + bits;
                if ch == run_char {
                    run_len += 1;
                } else {
                    push_sixel_run(&mut out, run_char, run_len);
                    run_char = ch;
                    run_len = 1;
                }
            }
            // A trailing run of empty columns draws nothing and can be left out.
            if run_char != 63 {
                push_sixel_run(&mut out, run_char, run_len);
            }
        }
        out.push(b'-');
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

fn push_sixel_run(out: &mut Vec<u8>, ch: u8, len: usize) {
    match len {
        0 => {}
        1..=3 => out.extend(std::iter::repeat_n(ch, len)),
        _ => {
            out.extend_from_slice(format!("!{len}").as_bytes());
            out.push(ch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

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

    const CELL: CellSize = CellSize {
        width: 8,
        height: 16,
    };

    #[test]
    fn detects_the_protocol_from_the_terminal_environment() {
        use GraphicsProtocol::*;
        type Vars = &'static [(&'static str, &'static str)];
        let cases: &[(Vars, Option<GraphicsProtocol>)] = &[
            (&[("TERM", "xterm-kitty")], Some(Kitty)),
            (
                &[("TERM", "xterm-256color"), ("KITTY_WINDOW_ID", "3")],
                Some(Kitty),
            ),
            (&[("TERM", "xterm-ghostty")], Some(Kitty)),
            (
                &[("TERM", "xterm-256color"), ("TERM_PROGRAM", "ghostty")],
                Some(Kitty),
            ),
            (&[("TERM_PROGRAM", "iTerm.app")], Some(Iterm2)),
            (&[("TERM_PROGRAM", "WezTerm")], Some(Iterm2)),
            (
                &[("LC_TERMINAL", "iTerm2"), ("TERM", "xterm-256color")],
                Some(Iterm2),
            ),
            (&[("TERM", "foot")], Some(Sixel)),
            (&[("TERM", "xterm-sixel")], Some(Sixel)),
            // Windows Terminal draws Sixel, but reports no cell size to size one with.
            (&[("WT_SESSION", "abc"), ("TERM", "xterm-256color")], None),
            (&[("TERM", "xterm-256color")], None),
            (
                &[
                    ("TERM", "xterm-256color"),
                    ("TERM_PROGRAM", "Apple_Terminal"),
                ],
                None,
            ),
            (&[], None),
        ];
        for (vars, expected) in cases {
            assert_eq!(GraphicsProtocol::from_env(env(vars)), *expected, "{vars:?}");
        }
    }

    #[test]
    fn multiplexers_disable_graphics_and_the_override_wins() {
        use GraphicsProtocol::*;
        assert_eq!(
            GraphicsProtocol::from_env(env(&[("TERM", "xterm-kitty"), ("TMUX", "/tmp/tmux-1")])),
            None
        );
        assert_eq!(
            GraphicsProtocol::from_env(env(&[
                ("TERM", "screen-256color"),
                ("KITTY_WINDOW_ID", "1")
            ])),
            None
        );
        assert_eq!(
            GraphicsProtocol::from_env(env(&[("TERM", "xterm-ghostty"), ("ZELLIJ", "0")])),
            None
        );
        assert_eq!(
            GraphicsProtocol::from_env(env(&[
                ("GLINTDIFF_IMAGE_PROTOCOL", "sixel"),
                ("TERM", "xterm-kitty"),
            ])),
            Some(Sixel)
        );
        assert_eq!(
            GraphicsProtocol::from_env(env(&[
                ("GLINTDIFF_IMAGE_PROTOCOL", "none"),
                ("TERM", "xterm-kitty"),
            ])),
            None
        );
        assert_eq!(
            GraphicsProtocol::from_env(env(&[("GLINTDIFF_IMAGE_PROTOCOL", "ITerm2")])),
            Some(Iterm2)
        );
    }

    #[test]
    fn cell_size_comes_from_the_window_or_is_unknown() {
        assert_eq!(
            CellSize::from_window(100, 40, 900, 720),
            Some(CellSize {
                width: 9,
                height: 18
            })
        );
        assert_eq!(CellSize::from_window(100, 40, 0, 0), None);
        assert_eq!(CellSize::from_window(0, 0, 900, 720), None);
    }

    #[test]
    fn fits_an_image_into_cells_keeping_its_aspect_ratio() {
        let area = Rect::new(0, 0, 40, 10); // 320 × 160 px
        // Small images keep their size and take only the cells they cover.
        assert_eq!(
            fit(20, 20, area, CELL),
            Some(Placement {
                columns: 3,
                rows: 2,
                pixel_width: 20,
                pixel_height: 20
            })
        );
        // Wide image: limited by width.
        assert_eq!(
            fit(640, 160, area, CELL),
            Some(Placement {
                columns: 40,
                rows: 5,
                pixel_width: 320,
                pixel_height: 80
            })
        );
        // Tall image: limited by height.
        assert_eq!(
            fit(160, 640, area, CELL),
            Some(Placement {
                columns: 5,
                rows: 10,
                pixel_width: 40,
                pixel_height: 160
            })
        );
        assert_eq!(fit(0, 10, area, CELL), None);
        assert_eq!(fit(10, 10, Rect::new(0, 0, 0, 5), CELL), None);
    }

    #[test]
    fn kitty_sends_a_chunked_png_that_stays_silent_and_keeps_the_cursor() {
        let image = solid(64, 64, [255, 0, 0, 255]);
        let placement = fit(64, 64, Rect::new(0, 0, 40, 10), CELL).unwrap();
        let out = encode(GraphicsProtocol::Kitty, &image, placement, CELL, [0, 0, 0]).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.starts_with("\x1b_Ga=T,f=100,q=2,C=1,c=8,r=4,m="),
            "{}",
            &text[..40]
        );
        assert!(text.ends_with("\x1b\\"));
        // Every chunk is one APC sequence; only the last says there is no more.
        let chunks: Vec<&str> = text.split("\x1b\\").filter(|c| !c.is_empty()).collect();
        assert!(chunks.iter().all(|c| c.starts_with("\x1b_G")));
        assert!(chunks.last().unwrap().contains("m=0;"));
        for chunk in &chunks[..chunks.len() - 1] {
            assert!(chunk.contains("m=1;"), "{chunk}");
        }
        let payload: String = chunks
            .iter()
            .map(|c| c.split_once(';').unwrap().1)
            .collect();
        let png = STANDARD.decode(payload).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_large_kitty_payload_is_split_into_4096_byte_chunks() {
        // Noise does not compress, so the PNG spans several chunks.
        let mut image = solid(96, 96, [0, 0, 0, 255]);
        let mut state = 0x2545_F491u32;
        for byte in &mut image.rgba {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = state as u8;
        }
        let placement = fit(96, 96, Rect::new(0, 0, 40, 10), CELL).unwrap();
        let out = encode(GraphicsProtocol::Kitty, &image, placement, CELL, [0, 0, 0]).unwrap();
        let text = String::from_utf8(out).unwrap();
        let chunks: Vec<&str> = text.split("\x1b\\").filter(|c| !c.is_empty()).collect();
        assert!(chunks.len() > 1, "expected several chunks");
        for chunk in &chunks {
            assert!(chunk.split_once(';').unwrap().1.len() <= 4096);
        }
        assert!(chunks[1].starts_with("\x1b_Gm="));
    }

    #[test]
    fn iterm2_sends_one_inline_file_sized_in_cells() {
        let image = solid(16, 16, [0, 255, 0, 255]);
        let placement = fit(16, 16, Rect::new(0, 0, 40, 10), CELL).unwrap();
        let out = encode(GraphicsProtocol::Iterm2, &image, placement, CELL, [0, 0, 0]).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b]1337;File=inline=1;size="), "{text}");
        assert!(text.contains(";width=2;height=1;preserveAspectRatio=0:"));
        assert!(text.ends_with('\x07'));
        let payload = text.split_once(':').unwrap().1.trim_end_matches('\x07');
        assert!(STANDARD.decode(payload).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn sixel_declares_its_size_and_only_the_colours_it_uses() {
        let image = solid(8, 16, [255, 0, 0, 255]);
        let placement = fit(8, 16, Rect::new(0, 0, 40, 10), CELL).unwrap();
        let out = encode(GraphicsProtocol::Sixel, &image, placement, CELL, [0, 0, 0]).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1bP0;1;0q\"1;1;8;16"), "{text}");
        assert!(text.ends_with("\x1b\\"));
        // Pure red is register 5·36 = 180 at 100% red.
        assert!(text.contains("#180;2;100;0;0"), "{text}");
        assert_eq!(text.matches(";2;").count(), 1, "one palette entry: {text}");
        // 16 rows are three bands; the full bands are eight columns of all six pixels.
        assert_eq!(text.matches('-').count(), 3);
        assert!(text.contains("#180!8~"), "{text}");
    }

    #[test]
    fn sixel_shows_the_background_through_transparency() {
        let image = solid(8, 6, [255, 255, 255, 0]);
        let placement = Placement {
            columns: 1,
            rows: 1,
            pixel_width: 8,
            pixel_height: 6,
        };
        let cell = CellSize {
            width: 8,
            height: 6,
        };
        let out = encode(
            GraphicsProtocol::Sixel,
            &image,
            placement,
            cell,
            [0, 0, 255],
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        // Fully transparent white over blue is blue: register 5.
        assert!(text.contains("#5;2;0;0;100"), "{text}");
        assert_eq!(text.matches(";2;").count(), 1, "{text}");
    }

    #[test]
    fn the_image_is_padded_to_whole_cells_not_stretched() {
        let image = solid(10, 10, [9, 9, 9, 255]);
        let canvas = pad_to_canvas(&image, 16, 16);
        assert_eq!(canvas.len(), 16 * 16 * 4);
        assert_eq!(&canvas[..4], &[9, 9, 9, 255]);
        // Right of and below the image the canvas is transparent.
        assert_eq!(&canvas[10 * 4..11 * 4], &[0, 0, 0, 0]);
        assert_eq!(&canvas[10 * 16 * 4..10 * 16 * 4 + 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn only_kitty_needs_an_explicit_clear() {
        assert!(!GraphicsProtocol::Kitty.clear_sequence().is_empty());
        assert_eq!(
            GraphicsProtocol::Kitty.clear_sequence(),
            b"\x1b_Ga=d,d=A,q=2\x1b\\"
        );
        assert_eq!(
            GraphicsProtocol::Kitty.clear_placements_sequence(),
            b"\x1b_Ga=d,d=a,q=2\x1b\\"
        );
        assert!(GraphicsProtocol::Iterm2.clear_sequence().is_empty());
        assert!(
            GraphicsProtocol::Iterm2
                .clear_placements_sequence()
                .is_empty()
        );
        assert!(GraphicsProtocol::Sixel.clear_sequence().is_empty());
        assert!(
            GraphicsProtocol::Sixel
                .clear_placements_sequence()
                .is_empty()
        );
    }

    #[test]
    fn kitty_transmit_and_place_reuse_image_ids_without_stretching() {
        let image = solid(64, 32, [20, 140, 220, 255]);
        let tx = encode_kitty_transmit(&image, 7).unwrap();
        let text = String::from_utf8(tx).unwrap();
        assert!(text.starts_with("\x1b_Ga=t,f=100,i=7,q=2,m="), "{text}");
        assert!(text.ends_with("\x1b\\"));

        let window = WindowGeometry::new(100, 40, 1000, 800).unwrap(); // 10×20 px cells

        // Fits naturally without shrinking -> omit c and r so the terminal never enlarges it.
        let natural =
            encode_kitty_place(7, 64, 32, false, Rect::new(0, 0, 40, 10), window).unwrap();
        assert_eq!(natural, b"\x1b_Ga=p,i=7,q=2,C=1\x1b\\");

        // Width-limited (wide image) -> specify only c so height preserves exact aspect ratio.
        let wide =
            encode_kitty_place(7, 1200, 300, false, Rect::new(0, 0, 40, 20), window).unwrap();
        assert_eq!(wide, b"\x1b_Ga=p,i=7,q=2,C=1,c=40\x1b\\");

        // Height-limited (tall image) -> specify only r so width preserves exact aspect ratio.
        let tall =
            encode_kitty_place(7, 300, 1200, false, Rect::new(0, 0, 40, 20), window).unwrap();
        assert_eq!(tall, b"\x1b_Ga=p,i=7,q=2,C=1,r=20\x1b\\");

        // Exact fractional cell width: window 1890×1440 over 100×40 (18.9×36 px/cell).
        // Area 100×40 is 1890×1440 (ratio 1.3125); a larger image of ratio 1.25 (3600×2880) is
        // taller than the area and must bind on r=40 (not c=100, which would overflow 2 rows).
        let frac = WindowGeometry::new(100, 40, 1890, 1440).unwrap();
        let bounded =
            encode_kitty_place(7, 3600, 2880, false, Rect::new(0, 0, 100, 40), frac).unwrap();
        assert_eq!(bounded, b"\x1b_Ga=p,i=7,q=2,C=1,r=40\x1b\\");

        // Exact cell-padded placement (used by Difference mode across overlay toggles).
        assert_eq!(
            encode_kitty_place_exact(9, 40, 20),
            b"\x1b_Ga=p,i=9,q=2,C=1,c=40,r=20\x1b\\"
        );
    }
}
