//! Pure-Rust header probing and bounded decoding for AVIF, JPEG XL, and OpenEXR raster images.
//!
//! All three formats enforce the byte, dimension, pixel, and allocation caps of [`crate::preview`]
//! before allocating pixel buffers:
//! - **JPEG XL** (`jxl-oxide`, no rayon, `moxcms` color management): header probing reads bare
//!   codestreams (`FF 0A`) and ISO-BMFF containers (`JXL `) without decoding frame pixels, and
//!   decoding renders still images or frame 0 of animated JPEG XL into straight-alpha sRGB RGBA8.
//! - **OpenEXR** (`exr`, no rayon): header probing validates `displayWindow`, `dataWindow` and the
//!   channel list, and bounds the memory of the largest block across all channels, without decoding
//!   pixel blocks. Decoding goes block by block straight into sRGB RGBA8, so no float copy of the
//!   picture is made: linear samples are unpremultiplied, clamped to `[0, 1]` and encoded.
//! - **AVIF** (`avif-parse` + bounded container/AV1 OBU/orientation preflight): probes still
//!   images (with `irot`/`imir` orientation) and rejects animated AVIF (`avis`) cleanly without
//!   pulling a decoder or `unsafe` into `glintdiff-core`. `glintdiff-gui` shows AVIF with the
//!   system's decoder, through Rune.

// The AVIF container and AV1 header checks, the JPEG XL header and pixel streaming code and the
// OpenEXR header checks are adapted from the `rune-image` crate of Anomaly Rune, under this licence:
//
// MIT License
//
// Copyright (c) 2026 Anomaly
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

use std::borrow::Cow;
use std::io::Cursor;

use image::RgbaImage;
use jxl_bitstream::{Bitstream, ContainerParser, ParseEvent};
use jxl_oxide::color::{ColourEncoding, ColourSpace, Primaries, TransferFunction, WhitePoint};
use jxl_oxide::{
    AllocTracker, EnumColourEncoding, ImageHeader, ImageStream, InitializeResult, JxlImage,
    JxlThreadPool, RenderingIntent,
};
use jxl_oxide_common::Bundle;

use crate::preview::{
    MAX_DECODE_ALLOC_BYTES, MAX_IMAGE_PREVIEW_BYTES, format_byte_size, image_cap_reason,
};

/// Result of header-only probing for a raster format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProbeOutcome {
    /// Upright display width in pixels.
    pub width: u32,
    /// Upright display height in pixels.
    pub height: u32,
    /// Why an image whose `(encoded_len, width, height)` fit is refused all the same: an EXR
    /// `dataWindow`, float buffer or block over `MAX_DECODE_ALLOC_BYTES`, an AVIF bitstream or
    /// alpha item over the caps despite a smaller `ispe` box, or a tiled AVIF.
    pub extra_cap_reason: Option<String>,
}

/// Checks whether a `(width, height)` buffer at `bytes_per_pixel` fits all decoding caps.
fn check_buffer_caps(width: u32, height: u32, bytes_per_pixel: u64) -> Option<String> {
    if let Some(reason) = image_cap_reason(0, width, height) {
        return Some(reason);
    }
    let alloc = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(bytes_per_pixel));
    if alloc.is_none_or(|n| n > MAX_DECODE_ALLOC_BYTES) {
        return Some(format!(
            "image is {width}×{height} px; decoded buffer exceeds {}",
            format_byte_size(MAX_DECODE_ALLOC_BYTES)
        ));
    }
    None
}

fn bytes_at<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes_at(bytes, at)?))
}

fn be_u64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(bytes_at(bytes, at)?))
}

// -------------------------------------------------------------------------------------------------
// AVIF (header sniffing, bounded container + AV1 OBU + orientation probing, rejecting `avis`)
// -------------------------------------------------------------------------------------------------

/// Maximum ISO-BMFF container nesting depth inspected while probing AVIF headers.
const MAX_AVIF_BOX_DEPTH: usize = 8;
/// Maximum total ISO-BMFF boxes visited during one AVIF header probe.
const MAX_AVIF_BOXES: usize = 4_096;
/// Maximum `ipco` item properties collected during one AVIF header probe.
const MAX_AVIF_PROPERTIES: usize = 4_096;
/// Maximum `ipma` entries and associations visited during one AVIF header probe.
const MAX_AVIF_ASSOCIATIONS: usize = 4_096;
/// Maximum `iloc` extents collected for the primary and the alpha item together. Each extent is
/// looked up among the `mdat` boxes, so this bounds that work on a hostile file.
const MAX_AVIF_EXTENTS: usize = 1_024;
/// Most channels a `pixi` property may describe.
const MAX_AVIF_CHANNELS: u8 = 16;
/// Auxiliary type URN identifying an alpha plane in AVIF/HEIF.
const ALPHA_AUX_URN: &[u8] = b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AvifBrand {
    Still,
    Sequence,
}

fn avif_ftyp_brands(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size = be_u32(bytes, 0)?;
    let (header, end) = match size {
        0 => (8usize, bytes.len()),
        1 => {
            let wide = usize::try_from(be_u64(bytes, 8)?).ok()?;
            if wide < 16 {
                return None;
            }
            (16, wide.min(bytes.len()))
        }
        s if s < 8 => return None,
        s => (8, (s as usize).min(bytes.len())),
    };
    let body = bytes.get(header..end)?;
    Some((body.get(..4)?, body.get(8..)?))
}

/// Recognises an AVIF `ftyp` box from its major brand or first 32 compatible brands.
/// `avis` takes precedence over `avif` so animated sequences are always rejected cleanly.
fn avif_ftyp_brand(bytes: &[u8]) -> Option<AvifBrand> {
    let (major, compatible) = avif_ftyp_brands(bytes)?;
    let has = |brand: &[u8; 4]| {
        major == brand
            || compatible
                .as_chunks::<4>()
                .0
                .iter()
                .take(32)
                .any(|b| b == brand)
    };
    if has(b"avis") {
        Some(AvifBrand::Sequence)
    } else if has(b"avif") {
        Some(AvifBrand::Still)
    } else {
        None
    }
}

pub(crate) fn is_avif_magic(bytes: &[u8]) -> bool {
    avif_ftyp_brand(bytes).is_some()
}

/// Composed dihedral (`D4`) transform from AVIF `irot` and `imir` properties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AvifOrientation {
    cw_turns: u8,
    flip_h: bool,
}

impl AvifOrientation {
    fn apply_irot(&mut self, angle: u8) {
        let cw = (4 - (angle & 0x03)) & 0x03;
        self.cw_turns = if self.flip_h {
            (self.cw_turns + 4 - cw) & 0x03
        } else {
            (self.cw_turns + cw) & 0x03
        };
    }

    fn apply_imir(&mut self, axis: u8) {
        if (axis & 0x01) == 0 {
            self.cw_turns = (self.cw_turns + 2) & 0x03;
        }
        self.flip_h = !self.flip_h;
    }

    const fn upright_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if (self.cw_turns & 1) == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }
}

struct AvifScanBudget {
    boxes_left: usize,
    assocs_left: usize,
}

struct AvifBox<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    file_offset: u64,
}

fn next_avif_box<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    base: u64,
    budget: &mut AvifScanBudget,
) -> Result<Option<AvifBox<'a>>, String> {
    if *pos == bytes.len() {
        return Ok(None);
    }
    if *pos > bytes.len() || budget.boxes_left == 0 {
        return Err("AVIF container exceeds header box limit".to_string());
    }
    budget.boxes_left -= 1;

    let hdr_end = pos
        .checked_add(8)
        .ok_or_else(|| "truncated AVIF box header".to_string())?;
    let header = bytes
        .get(*pos..hdr_end)
        .ok_or_else(|| "truncated AVIF box header".to_string())?;
    let size32 = be_u32(header, 0).ok_or_else(|| "truncated AVIF box header".to_string())?;
    let kind: [u8; 4] =
        bytes_at(header, 4).ok_or_else(|| "truncated AVIF box header".to_string())?;

    let (mut payload_start, end) = match size32 {
        0 => (hdr_end, bytes.len()),
        1 => {
            let wide_end = pos
                .checked_add(16)
                .ok_or_else(|| "truncated AVIF wide box".to_string())?;
            let size64 =
                be_u64(bytes, hdr_end).ok_or_else(|| "truncated AVIF wide box".to_string())?;
            if size64 < 16 {
                return Err("malformed AVIF wide box size".to_string());
            }
            let size =
                usize::try_from(size64).map_err(|_| "AVIF box size exceeds input".to_string())?;
            let end = pos
                .checked_add(size)
                .filter(|&e| e <= bytes.len())
                .ok_or_else(|| "AVIF box extends past end of file".to_string())?;
            (wide_end, end)
        }
        2..=7 => return Err("malformed AVIF box size".to_string()),
        s => {
            let end = pos
                .checked_add(s as usize)
                .filter(|&e| e <= bytes.len())
                .ok_or_else(|| "AVIF box extends past end of file".to_string())?;
            (hdr_end, end)
        }
    };

    if kind == *b"uuid" {
        payload_start = payload_start
            .checked_add(16)
            .filter(|&p| p <= end)
            .ok_or_else(|| "truncated AVIF uuid box".to_string())?;
    }
    let file_offset = base + payload_start as u64;
    let data = &bytes[payload_start..end];
    *pos = end;
    Ok(Some(AvifBox {
        kind,
        data,
        file_offset,
    }))
}

fn split_fullbox(data: &[u8]) -> Result<(u8, u32, &[u8]), String> {
    let (head, rest) = data
        .split_at_checked(4)
        .ok_or_else(|| "truncated AVIF full box".to_string())?;
    let flags = (u32::from(head[1]) << 16) | (u32::from(head[2]) << 8) | u32::from(head[3]);
    Ok((head[0], flags, rest))
}

fn read_u8_cursor(data: &mut &[u8]) -> Result<u8, String> {
    let (&b, rest) = data
        .split_first()
        .ok_or_else(|| "unexpected end of AVIF metadata".to_string())?;
    *data = rest;
    Ok(b)
}

fn read_u16_cursor(data: &mut &[u8]) -> Result<u16, String> {
    let (head, rest) = data
        .split_at_checked(2)
        .ok_or_else(|| "unexpected end of AVIF metadata".to_string())?;
    *data = rest;
    Ok(u16::from_be_bytes([head[0], head[1]]))
}

fn read_u32_cursor(data: &mut &[u8]) -> Result<u32, String> {
    let (head, rest) = data
        .split_at_checked(4)
        .ok_or_else(|| "unexpected end of AVIF metadata".to_string())?;
    *data = rest;
    Ok(u32::from_be_bytes([head[0], head[1], head[2], head[3]]))
}

fn read_var_u64_cursor(data: &mut &[u8], bytes: u8) -> Result<u64, String> {
    match bytes {
        0 => Ok(0),
        4 => Ok(u64::from(read_u32_cursor(data)?)),
        8 => {
            let (head, rest) = data
                .split_at_checked(8)
                .ok_or_else(|| "unexpected end of AVIF metadata".to_string())?;
            *data = rest;
            let raw: [u8; 8] =
                bytes_at(head, 0).ok_or_else(|| "unexpected end of AVIF metadata".to_string())?;
            Ok(u64::from_be_bytes(raw))
        }
        _ => Err("invalid AVIF iloc field size".to_string()),
    }
}

#[derive(Clone, Copy)]
enum AvifProperty {
    Ispe(u32, u32),
    Irot(u8),
    Imir(u8),
    AlphaAux,
    Other,
}

struct AvifMeta<'a> {
    primary_item_id: Option<u32>,
    /// Items stored as a grid of separately coded tiles (`infe` item type `grid`).
    grid_items: Vec<u32>,
    iloc: Option<&'a [u8]>,
    auxl_refs: Vec<(u32, u32)>,
    properties: Vec<AvifProperty>,
    associations: Vec<(u32, usize)>,
}

impl AvifMeta<'_> {
    fn has_alpha_aux(&self, item_id: u32) -> bool {
        self.associations.iter().any(|&(id, prop_idx)| {
            id == item_id && matches!(self.properties.get(prop_idx), Some(AvifProperty::AlphaAux))
        })
    }
}

fn parse_avif_meta<'a>(
    data: &'a [u8],
    depth: usize,
    budget: &mut AvifScanBudget,
) -> Result<AvifMeta<'a>, String> {
    if depth >= MAX_AVIF_BOX_DEPTH {
        return Err("AVIF container nesting exceeds limit".to_string());
    }
    let (version, flags, rest) = split_fullbox(data)?;
    if version != 0 || flags != 0 {
        return Err("unsupported AVIF meta header".to_string());
    }
    let mut meta = AvifMeta {
        primary_item_id: None,
        grid_items: Vec::new(),
        iloc: None,
        auxl_refs: Vec::new(),
        properties: Vec::new(),
        associations: Vec::new(),
    };
    let mut pos = 0usize;
    while let Some(b) = next_avif_box(rest, &mut pos, 0, budget)? {
        match &b.kind {
            b"pitm" => {
                if meta.primary_item_id.is_some() {
                    return Err("duplicate AVIF pitm box".to_string());
                }
                let (v, f, mut d) = split_fullbox(b.data)?;
                if f != 0 {
                    return Err("unexpected AVIF pitm flags".to_string());
                }
                let id = match v {
                    0 => u32::from(read_u16_cursor(&mut d)?),
                    1 => read_u32_cursor(&mut d)?,
                    _ => return Err("unsupported AVIF pitm version".to_string()),
                };
                meta.primary_item_id = Some(id);
            }
            b"iinf" => {
                // Reject inflated entry counts before `avif-parse` allocates.
                let (v, f, mut d) = split_fullbox(b.data)?;
                if f != 0 {
                    return Err("unexpected AVIF iinf flags".to_string());
                }
                let count = match v {
                    0 => usize::from(read_u16_cursor(&mut d)?),
                    1 => usize::try_from(read_u32_cursor(&mut d)?)
                        .map_err(|_| "AVIF iinf count overflow".to_string())?,
                    _ => return Err("unsupported AVIF iinf version".to_string()),
                };
                if count > d.len() / 12 {
                    return Err("AVIF iinf entry count exceeds box size".to_string());
                }
                let mut ipos = 0usize;
                while let Some(entry) = next_avif_box(d, &mut ipos, 0, budget)? {
                    if &entry.kind == b"infe"
                        && let Some((id, kind)) = parse_avif_infe(entry.data)?
                        && &kind == b"grid"
                    {
                        meta.grid_items.push(id);
                    }
                }
            }
            b"iloc" => {
                if meta.iloc.is_some() {
                    return Err("duplicate AVIF iloc box".to_string());
                }
                meta.iloc = Some(b.data);
            }
            b"iref" => parse_avif_iref(b.data, depth + 1, budget, &mut meta.auxl_refs)?,
            b"iprp" => parse_avif_iprp(
                b.data,
                depth + 1,
                budget,
                &mut meta.properties,
                &mut meta.associations,
            )?,
            _ => {}
        }
    }
    Ok(meta)
}

/// The id and type of an item from its `infe` entry; `None` for the old versions without a type.
fn parse_avif_infe(data: &[u8]) -> Result<Option<(u32, [u8; 4])>, String> {
    let (version, _, mut d) = split_fullbox(data)?;
    let id = match version {
        2 => u32::from(read_u16_cursor(&mut d)?),
        3 => read_u32_cursor(&mut d)?,
        _ => return Ok(None),
    };
    let _protection = read_u16_cursor(&mut d)?;
    Ok(Some((id, read_u32_cursor(&mut d)?.to_be_bytes())))
}

fn parse_avif_iref(
    data: &[u8],
    depth: usize,
    budget: &mut AvifScanBudget,
    auxl_refs: &mut Vec<(u32, u32)>,
) -> Result<(), String> {
    if depth >= MAX_AVIF_BOX_DEPTH {
        return Err("AVIF container nesting exceeds limit".to_string());
    }
    let (version, flags, rest) = split_fullbox(data)?;
    if version > 1 || flags != 0 {
        return Err("unsupported AVIF iref header".to_string());
    }
    let mut pos = 0usize;
    while let Some(b) = next_avif_box(rest, &mut pos, 0, budget)? {
        let mut d = b.data;
        let from = if version == 0 {
            u32::from(read_u16_cursor(&mut d)?)
        } else {
            read_u32_cursor(&mut d)?
        };
        let count = usize::from(read_u16_cursor(&mut d)?);
        let id_bytes = if version == 0 { 2usize } else { 4 };
        if count > d.len() / id_bytes || count > MAX_AVIF_ASSOCIATIONS {
            return Err("AVIF iref count exceeds box size".to_string());
        }
        for _ in 0..count {
            let to = if version == 0 {
                u32::from(read_u16_cursor(&mut d)?)
            } else {
                read_u32_cursor(&mut d)?
            };
            if from == to {
                return Err("self-referential AVIF iref".to_string());
            }
            if &b.kind == b"auxl" {
                auxl_refs.push((from, to));
            }
        }
    }
    Ok(())
}

fn parse_avif_iprp(
    data: &[u8],
    depth: usize,
    budget: &mut AvifScanBudget,
    properties: &mut Vec<AvifProperty>,
    associations: &mut Vec<(u32, usize)>,
) -> Result<(), String> {
    if depth >= MAX_AVIF_BOX_DEPTH {
        return Err("AVIF container nesting exceeds limit".to_string());
    }
    let mut pos = 0usize;
    let mut saw_ipco = false;
    while let Some(b) = next_avif_box(data, &mut pos, 0, budget)? {
        match &b.kind {
            b"ipco" => {
                if saw_ipco {
                    return Err("duplicate AVIF ipco box".to_string());
                }
                saw_ipco = true;
                let mut ppos = 0usize;
                while let Some(p) = next_avif_box(b.data, &mut ppos, 0, budget)? {
                    if properties.len() >= MAX_AVIF_PROPERTIES {
                        return Err("AVIF property count exceeds limit".to_string());
                    }
                    let prop = match &p.kind {
                        b"ispe" => {
                            let (v, f, mut d) = split_fullbox(p.data)?;
                            if v != 0 || f != 0 {
                                return Err("unsupported AVIF ispe header".to_string());
                            }
                            let w = read_u32_cursor(&mut d)?;
                            let h = read_u32_cursor(&mut d)?;
                            AvifProperty::Ispe(w, h)
                        }
                        b"irot" => {
                            let &[byte] = p.data else {
                                return Err("malformed AVIF irot property".to_string());
                            };
                            AvifProperty::Irot(byte & 0x03)
                        }
                        b"imir" => {
                            let &[byte] = p.data else {
                                return Err("malformed AVIF imir property".to_string());
                            };
                            AvifProperty::Imir(byte & 0x01)
                        }
                        // `avif-parse` asserts this limit in a debug build.
                        b"pixi" => {
                            let (_, _, mut d) = split_fullbox(p.data)?;
                            if read_u8_cursor(&mut d)? > MAX_AVIF_CHANNELS {
                                return Err("AVIF channel count exceeds limit".to_string());
                            }
                            AvifProperty::Other
                        }
                        b"auxC" => {
                            let (v, f, d) = split_fullbox(p.data)?;
                            if v != 0 || f != 0 {
                                return Err("unsupported AVIF auxC header".to_string());
                            }
                            let urn = d.split(|&byte| byte == 0).next().unwrap_or(d);
                            if urn == ALPHA_AUX_URN {
                                AvifProperty::AlphaAux
                            } else {
                                AvifProperty::Other
                            }
                        }
                        _ => AvifProperty::Other,
                    };
                    properties.push(prop);
                }
            }
            b"ipma" => {
                let (v, f, mut d) = split_fullbox(b.data)?;
                if v > 1 {
                    return Err("unsupported AVIF ipma version".to_string());
                }
                let entry_count = usize::try_from(read_u32_cursor(&mut d)?)
                    .map_err(|_| "AVIF ipma count overflow".to_string())?;
                let min_entry = if v == 0 { 3usize } else { 5 };
                if entry_count > d.len() / min_entry {
                    return Err("AVIF ipma entry count exceeds box size".to_string());
                }
                if entry_count > budget.assocs_left {
                    return Err("AVIF property associations exceed limit".to_string());
                }
                let assoc_bytes = if (f & 1) != 0 { 2usize } else { 1 };
                for _ in 0..entry_count {
                    if budget.assocs_left == 0 {
                        return Err("AVIF property associations exceed limit".to_string());
                    }
                    budget.assocs_left -= 1;
                    let item_id = if v == 0 {
                        u32::from(read_u16_cursor(&mut d)?)
                    } else {
                        read_u32_cursor(&mut d)?
                    };
                    let assoc_count = usize::from(read_u8_cursor(&mut d)?);
                    if assoc_count > d.len() / assoc_bytes {
                        return Err("AVIF ipma association count exceeds box size".to_string());
                    }
                    if assoc_count > budget.assocs_left {
                        return Err("AVIF property associations exceed limit".to_string());
                    }
                    for _ in 0..assoc_count {
                        budget.assocs_left -= 1;
                        let prop_index = if (f & 1) != 0 {
                            read_u16_cursor(&mut d)? & 0x7fff
                        } else {
                            u16::from(read_u8_cursor(&mut d)? & 0x7f)
                        };
                        if prop_index != 0 {
                            associations.push((item_id, usize::from(prop_index - 1)));
                        }
                    }
                }
            }
            _ => return Err("unexpected AVIF iprp child box".to_string()),
        }
    }
    Ok(())
}

struct AvifExtent {
    start: u64,
    len: Option<u64>,
}

struct AvifMdat<'a> {
    offset: u64,
    data: &'a [u8],
}

fn parse_avif_iloc(
    data: &[u8],
    primary_id: u32,
    alpha_id: Option<u32>,
) -> Result<(Vec<AvifExtent>, Vec<AvifExtent>), String> {
    let (v, f, mut d) = split_fullbox(data)?;
    if v > 2 || f != 0 {
        return Err("unsupported AVIF iloc header".to_string());
    }
    let b0 = read_u8_cursor(&mut d)?;
    let b1 = read_u8_cursor(&mut d)?;
    let field_size = |n: u8| match n {
        0 | 4 | 8 => Ok(n),
        _ => Err("invalid AVIF iloc field size".to_string()),
    };
    let offset_size = field_size(b0 >> 4)?;
    let length_size = field_size(b0 & 0x0f)?;
    let base_offset_size = field_size(b1 >> 4)?;
    let index_size = if v == 0 { 0 } else { field_size(b1 & 0x0f)? };
    let item_count = if v < 2 {
        u32::from(read_u16_cursor(&mut d)?)
    } else {
        read_u32_cursor(&mut d)?
    };
    let min_item = match v {
        0 => 6usize,
        1 => 8,
        _ => 10,
    };
    if usize::try_from(item_count)
        .ok()
        .is_none_or(|n| n > d.len() / min_item)
    {
        return Err("AVIF iloc item count exceeds box size".to_string());
    }

    let mut extents_left = MAX_AVIF_EXTENTS;
    let mut primary = Vec::new();
    let mut alpha = Vec::new();
    for _ in 0..item_count {
        let item_id = if v < 2 {
            u32::from(read_u16_cursor(&mut d)?)
        } else {
            read_u32_cursor(&mut d)?
        };
        let method = if v == 0 {
            0
        } else {
            read_u16_cursor(&mut d)? & 0x0f
        };
        let data_ref = read_u16_cursor(&mut d)?;
        if data_ref != 0 {
            return Err("external AVIF iloc references are not supported".to_string());
        }
        let base_offset = read_var_u64_cursor(&mut d, base_offset_size)?;
        let extent_count = read_u16_cursor(&mut d)?;
        if extent_count == 0 {
            return Err("AVIF iloc item has zero extents".to_string());
        }
        let mut target = if item_id == primary_id {
            Some(&mut primary)
        } else if Some(item_id) == alpha_id {
            Some(&mut alpha)
        } else {
            None
        };
        if target.is_some() && method != 0 {
            return Err("unsupported AVIF iloc construction method".to_string());
        }
        let extent_bytes =
            usize::from(index_size) + usize::from(offset_size) + usize::from(length_size);
        if extent_bytes == 0 && extent_count > 1 {
            return Err("AVIF iloc extent count exceeds box size".to_string());
        }
        if extent_bytes > 0 && usize::from(extent_count) > d.len() / extent_bytes {
            return Err("AVIF iloc extent count exceeds box size".to_string());
        }
        for _ in 0..extent_count {
            let _ = read_var_u64_cursor(&mut d, index_size)?;
            let offset = read_var_u64_cursor(&mut d, offset_size)?;
            let length = read_var_u64_cursor(&mut d, length_size)?;
            let start = base_offset
                .checked_add(offset)
                .ok_or_else(|| "AVIF iloc offset overflow".to_string())?;
            if length != 0 {
                start
                    .checked_add(length)
                    .ok_or_else(|| "AVIF iloc end overflow".to_string())?;
            }
            if let Some(out) = &mut target {
                extents_left = extents_left
                    .checked_sub(1)
                    .ok_or_else(|| "AVIF iloc extent count exceeds limit".to_string())?;
                out.push(AvifExtent {
                    start,
                    len: (length != 0).then_some(length),
                });
            }
        }
    }
    if !d.is_empty() {
        return Err("trailing bytes in AVIF iloc".to_string());
    }
    Ok((primary, alpha))
}

fn resolve_avif_extents<'a>(
    extents: &[AvifExtent],
    mdats: &[AvifMdat<'a>],
    max_len: usize,
) -> Result<Cow<'a, [u8]>, String> {
    if extents.is_empty() {
        return Err("AVIF item has no iloc extents".to_string());
    }
    let slice_of = |ext: &AvifExtent| -> Result<&'a [u8], String> {
        for m in mdats {
            let Some(rel) = ext.start.checked_sub(m.offset) else {
                continue;
            };
            let Ok(rel) = usize::try_from(rel) else {
                continue;
            };
            if rel >= m.data.len() {
                continue;
            }
            return match ext.len {
                None => Ok(&m.data[rel..]),
                Some(len) => {
                    let len =
                        usize::try_from(len).map_err(|_| "AVIF extent exceeds mdat".to_string())?;
                    let end = rel
                        .checked_add(len)
                        .filter(|&end| end <= m.data.len())
                        .ok_or_else(|| "AVIF extent crosses mdat boundary".to_string())?;
                    Ok(&m.data[rel..end])
                }
            };
        }
        Err("AVIF iloc extent is not in mdat".to_string())
    };
    if extents.len() == 1 {
        return Ok(Cow::Borrowed(slice_of(&extents[0])?));
    }
    let mut total = 0usize;
    for ext in extents {
        total = total.saturating_add(slice_of(ext)?.len());
        if total > max_len {
            return Err("AVIF item exceeds input size".to_string());
        }
    }
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| "AVIF item allocation failed".to_string())?;
    for ext in extents {
        out.extend_from_slice(slice_of(ext)?);
    }
    Ok(Cow::Owned(out))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Av1AdaptiveBool {
    Off,
    On,
    Adaptive,
}

struct Av1SeqHdr {
    reduced: bool,
    decoder_model_info_present: bool,
    equal_picture_interval: bool,
    buffer_removal_delay_length: u8,
    frame_presentation_delay_length: u8,
    operating_points: Vec<(u16, bool)>,
    width_bits: u8,
    height_bits: u8,
    max_width: u32,
    max_height: u32,
    frame_id_numbers_present: bool,
    delta_frame_id_bits: u8,
    frame_id_bits: u8,
    order_hint: bool,
    order_hint_bits: u8,
    screen_content_tools: Av1AdaptiveBool,
    force_integer_mv: Av1AdaptiveBool,
    high_bit_depth: bool,
    monochrome: bool,
}

struct Av1Bits<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> Av1Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Result<bool, String> {
        let byte = *self
            .bytes
            .get(self.bit_pos / 8)
            .ok_or_else(|| "truncated AV1 header".to_string())?;
        let bit = (byte >> (7 - (self.bit_pos % 8))) & 1 != 0;
        self.bit_pos += 1;
        Ok(bit)
    }

    fn read_u32(&mut self, n: u8) -> Result<u32, String> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.read_bit()?);
        }
        Ok(v)
    }

    fn skip(&mut self, n: usize) -> Result<(), String> {
        let next = self
            .bit_pos
            .checked_add(n)
            .ok_or_else(|| "truncated AV1 header".to_string())?;
        if next > self.bytes.len().saturating_mul(8) {
            return Err("truncated AV1 header".to_string());
        }
        self.bit_pos = next;
        Ok(())
    }

    fn read_uvlc(&mut self) -> Result<u32, String> {
        let mut zeros = 0u8;
        while !self.read_bit()? {
            zeros += 1;
            if zeros >= 32 {
                return Err("invalid AV1 uvlc".to_string());
            }
        }
        let val = self.read_u32(zeros)?;
        Ok(val + ((1u32 << zeros) - 1))
    }
}

fn read_av1_leb128(data: &mut &[u8]) -> Result<usize, String> {
    let mut val = 0u64;
    for i in 0..8u32 {
        let b = read_u8_cursor(data)?;
        val |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            if val > u64::from(u32::MAX) {
                return Err("AV1 OBU size overflow".to_string());
            }
            return usize::try_from(val).map_err(|_| "AV1 OBU size overflow".to_string());
        }
    }
    Err("unterminated AV1 LEB128".to_string())
}

fn parse_av1_seq_hdr(payload: &[u8]) -> Result<Av1SeqHdr, String> {
    let mut b = Av1Bits::new(payload);
    let profile = b.read_u32(3)? as u8;
    if profile > 2 {
        return Err("invalid AV1 profile".to_string());
    }
    let still_picture = b.read_bit()?;
    let reduced = b.read_bit()?;
    if reduced && !still_picture {
        return Err("invalid AV1 reduced still header".to_string());
    }

    let mut decoder_model_info_present = false;
    let mut equal_picture_interval = false;
    let mut buffer_removal_delay_length = 0u8;
    let mut frame_presentation_delay_length = 0u8;
    let mut operating_points = Vec::new();
    if reduced {
        b.skip(5)?;
    } else {
        let mut buffer_delay_length = 0u8;
        if b.read_bit()? {
            b.skip(64)?;
            equal_picture_interval = b.read_bit()?;
            if equal_picture_interval {
                let _ = b.read_uvlc()?;
            }
            decoder_model_info_present = b.read_bit()?;
            if decoder_model_info_present {
                buffer_delay_length = b.read_u32(5)? as u8 + 1;
                b.skip(32)?;
                buffer_removal_delay_length = b.read_u32(5)? as u8 + 1;
                frame_presentation_delay_length = b.read_u32(5)? as u8 + 1;
            }
        }
        let display_model_info_present = b.read_bit()?;
        let op_count = b.read_u32(5)? as usize + 1;
        operating_points.reserve(op_count);
        for _ in 0..op_count {
            let idc = b.read_u32(12)? as u16;
            let level = b.read_u32(5)? as u8;
            if level > 7 {
                b.skip(1)?;
            }
            let op_decoder_model = if decoder_model_info_present {
                b.read_bit()?
            } else {
                false
            };
            if op_decoder_model {
                b.skip(usize::from(buffer_delay_length) * 2 + 1)?;
            }
            if display_model_info_present && b.read_bit()? {
                b.skip(4)?;
            }
            operating_points.push((idc, op_decoder_model));
        }
    }

    let width_bits = b.read_u32(4)? as u8 + 1;
    let height_bits = b.read_u32(4)? as u8 + 1;
    let max_width = b.read_u32(width_bits)? + 1;
    let max_height = b.read_u32(height_bits)? + 1;

    let (frame_id_numbers_present, delta_frame_id_bits, frame_id_bits) =
        if !reduced && b.read_bit()? {
            let delta = b.read_u32(4)? as u8 + 2;
            let id_bits = b.read_u32(3)? as u8 + delta + 1;
            (true, delta, id_bits)
        } else {
            (false, 0, 0)
        };
    b.skip(3)?;
    let (order_hint, order_hint_bits, screen_content_tools, force_integer_mv) = if reduced {
        (
            false,
            0,
            Av1AdaptiveBool::Adaptive,
            Av1AdaptiveBool::Adaptive,
        )
    } else {
        b.skip(4)?;
        let order_hint = b.read_bit()?;
        if order_hint {
            b.skip(2)?;
        }
        let sct = if b.read_bit()? {
            Av1AdaptiveBool::Adaptive
        } else if b.read_bit()? {
            Av1AdaptiveBool::On
        } else {
            Av1AdaptiveBool::Off
        };
        let fimv = if sct != Av1AdaptiveBool::Off {
            if b.read_bit()? {
                Av1AdaptiveBool::Adaptive
            } else if b.read_bit()? {
                Av1AdaptiveBool::On
            } else {
                Av1AdaptiveBool::Off
            }
        } else {
            Av1AdaptiveBool::Adaptive
        };
        let oh_bits = if order_hint {
            b.read_u32(3)? as u8 + 1
        } else {
            0
        };
        (order_hint, oh_bits, sct, fimv)
    };
    b.skip(3)?;
    let mut hbd = u8::from(b.read_bit()?);
    if profile == 2 && hbd != 0 {
        hbd += u8::from(b.read_bit()?);
    }
    let monochrome = if profile != 1 { b.read_bit()? } else { false };

    Ok(Av1SeqHdr {
        reduced,
        decoder_model_info_present,
        equal_picture_interval,
        buffer_removal_delay_length,
        frame_presentation_delay_length,
        operating_points,
        width_bits,
        height_bits,
        max_width,
        max_height,
        frame_id_numbers_present,
        delta_frame_id_bits,
        frame_id_bits,
        order_hint,
        order_hint_bits,
        screen_content_tools,
        force_integer_mv,
        high_bit_depth: hbd != 0,
        monochrome,
    })
}

fn check_av1_frame_hdr(
    payload: &[u8],
    seq: &Av1SeqHdr,
    temporal_id: u8,
    spatial_id: u8,
    bpp: u64,
) -> Result<Option<String>, String> {
    if seq.reduced {
        return Ok(None);
    }
    let mut b = Av1Bits::new(payload);
    if b.read_bit()? {
        return Ok(None);
    }
    let frame_type = b.read_u32(2)? as u8;
    let show_frame = b.read_bit()?;
    if show_frame {
        if seq.decoder_model_info_present && !seq.equal_picture_interval {
            b.skip(usize::from(seq.frame_presentation_delay_length))?;
        }
    } else {
        b.skip(1)?;
    }
    let error_resilient = (frame_type == 0 && show_frame) || frame_type == 3 || b.read_bit()?;
    b.skip(1)?;
    let allow_screen_content = match seq.screen_content_tools {
        Av1AdaptiveBool::Adaptive => b.read_bit()?,
        Av1AdaptiveBool::On => true,
        Av1AdaptiveBool::Off => false,
    };
    if allow_screen_content && seq.force_integer_mv == Av1AdaptiveBool::Adaptive {
        b.skip(1)?;
    }
    if seq.frame_id_numbers_present {
        b.skip(usize::from(seq.frame_id_bits))?;
    }
    let frame_size_override = if frame_type == 3 { true } else { b.read_bit()? };
    if !frame_size_override {
        return Ok(None);
    }

    if seq.order_hint {
        b.skip(usize::from(seq.order_hint_bits))?;
    }
    let is_inter_or_switch = frame_type == 1 || frame_type == 3;
    if !error_resilient && is_inter_or_switch {
        b.skip(3)?;
    }
    if seq.decoder_model_info_present && b.read_bit()? {
        for &(idc, param_present) in &seq.operating_points {
            if param_present
                && (idc == 0
                    || (((idc >> temporal_id) & 1 != 0) && ((idc >> (spatial_id + 8)) & 1 != 0)))
            {
                b.skip(usize::from(seq.buffer_removal_delay_length))?;
            }
        }
    }
    if !is_inter_or_switch {
        let refresh = if frame_type == 0 && show_frame {
            0xff
        } else {
            b.read_u32(8)? as u8
        };
        if refresh != 0xff && error_resilient && seq.order_hint {
            b.skip(8 * usize::from(seq.order_hint_bits))?;
        }
    } else {
        if frame_type != 3 {
            b.skip(8)?;
        }
        if error_resilient && seq.order_hint {
            b.skip(8 * usize::from(seq.order_hint_bits))?;
        }
        let short_signaling = seq.order_hint && b.read_bit()?;
        if short_signaling {
            b.skip(6)?;
        }
        for _ in 0..7 {
            if !short_signaling {
                b.skip(3)?;
            }
            if seq.frame_id_numbers_present {
                b.skip(usize::from(seq.delta_frame_id_bits))?;
            }
        }
        if !error_resilient {
            for _ in 0..7 {
                if b.read_bit()? {
                    return Ok(None);
                }
            }
        }
    }
    let w = b.read_u32(seq.width_bits)? + 1;
    let h = b.read_u32(seq.height_bits)? + 1;
    Ok(check_buffer_caps(w, h, bpp))
}

/// Scans AV1 OBUs in an AVIF item, returning its first sequence header dimensions and any cap
/// violation found in a sequence header or `frame_size_override` frame header.
fn inspect_av1_bitstream(
    mut data: &[u8],
    is_alpha: bool,
    has_alpha: bool,
) -> Result<((u32, u32), Option<String>), String> {
    let mut seq: Option<(Av1SeqHdr, u64)> = None;
    let mut first_dims: Option<(u32, u32)> = None;
    let mut cap_reason: Option<String> = None;

    while !data.is_empty() {
        let b0 = read_u8_cursor(&mut data)?;
        if b0 & 0x80 != 0 {
            return Err("invalid AV1 OBU forbidden bit".to_string());
        }
        let obu_type = (b0 >> 3) & 0x0f;
        let has_extension = b0 & 0x04 != 0;
        let has_size = b0 & 0x02 != 0;
        let (temporal_id, spatial_id) = if has_extension {
            let ext = read_u8_cursor(&mut data)?;
            ((ext >> 5) & 0x07, (ext >> 3) & 0x03)
        } else {
            (0, 0)
        };
        let obu_size = if has_size {
            read_av1_leb128(&mut data)?
        } else {
            data.len()
        };
        let payload = data
            .get(..obu_size)
            .ok_or_else(|| "truncated AV1 OBU".to_string())?;
        data = &data[obu_size..];

        match obu_type {
            1 => {
                let hdr = parse_av1_seq_hdr(payload)?;
                let sample_bytes = if hdr.high_bit_depth { 2u64 } else { 1 };
                let plane_channels = if hdr.monochrome { 1u64 } else { 3 };
                let bpp = if is_alpha {
                    plane_channels * sample_bytes
                } else {
                    ((plane_channels + u64::from(has_alpha)) * sample_bytes).max(4)
                };
                if first_dims.is_none() {
                    first_dims = Some((hdr.max_width, hdr.max_height));
                }
                if cap_reason.is_none() {
                    cap_reason = check_buffer_caps(hdr.max_width, hdr.max_height, bpp);
                }
                seq = Some((hdr, bpp));
            }
            3 | 6 | 7 => {
                let (hdr, bpp) = seq
                    .as_ref()
                    .ok_or_else(|| "AV1 frame before sequence header".to_string())?;
                if let Some(reason) =
                    check_av1_frame_hdr(payload, hdr, temporal_id, spatial_id, *bpp)?
                    && cap_reason.is_none()
                {
                    cap_reason = Some(reason);
                }
            }
            _ => {}
        }
    }
    let dims = first_dims.ok_or_else(|| "missing AV1 sequence header".to_string())?;
    Ok((dims, cap_reason))
}

/// Probes an AVIF image without decoding pixels: validates container bounds, rejects animated
/// AVIF (`avis`), checks `ispe` + `irot`/`imir` orientation + AV1 sequence/frame headers, and
/// confirms container integrity with `avif-parse`.
pub(crate) fn probe_avif(bytes: &[u8]) -> Result<ProbeOutcome, String> {
    let unreadable = |msg: &str| format!("not a readable AVIF image: {msg}");

    if bytes.is_empty() {
        return Err(unreadable("empty file"));
    }
    let mut budget = AvifScanBudget {
        boxes_left: MAX_AVIF_BOXES,
        assocs_left: MAX_AVIF_ASSOCIATIONS,
    };
    let mut pos = 0usize;
    let first = next_avif_box(bytes, &mut pos, 0, &mut budget)
        .map_err(|e| unreadable(&e))?
        .ok_or_else(|| unreadable("empty file"))?;
    if &first.kind != b"ftyp" {
        return Err(unreadable("ftyp box must occur first"));
    }
    let major = first
        .data
        .get(..4)
        .ok_or_else(|| unreadable("truncated ftyp box"))?;
    if major == b"avis" || avif_ftyp_brand(bytes) == Some(AvifBrand::Sequence) {
        return Err("animated AVIF images are not supported".to_string());
    }
    if major != b"avif" {
        // Rune's decoder refuses these as well, so accepting them here would only fail later.
        return Err(
            "AVIF files that do not name avif as their main brand are not supported".into(),
        );
    }

    let mut meta = None;
    let mut mdats = Vec::new();
    while let Some(b) =
        next_avif_box(bytes, &mut pos, 0, &mut budget).map_err(|e| unreadable(&e))?
    {
        match &b.kind {
            b"meta" => {
                if meta.is_some() {
                    return Err(unreadable("duplicate meta box"));
                }
                meta = Some(parse_avif_meta(b.data, 1, &mut budget).map_err(|e| unreadable(&e))?);
            }
            b"mdat" if !b.data.is_empty() => mdats.push(AvifMdat {
                offset: b.file_offset,
                data: b.data,
            }),
            _ => {}
        }
    }
    let meta = meta.ok_or_else(|| unreadable("missing meta box"))?;
    let primary_id = meta
        .primary_item_id
        .ok_or_else(|| unreadable("missing pitm box"))?;
    let alpha_id = meta
        .auxl_refs
        .iter()
        .filter(|&&(_, to)| to == primary_id)
        .map(|&(from, _)| from)
        .find(|&id| meta.has_alpha_aux(id));

    let mut primary_ispe: Option<(u32, u32)> = None;
    let mut orientation = AvifOrientation::default();
    let mut extra_cap_reason: Option<String> = None;

    for &(item_id, prop_idx) in &meta.associations {
        if item_id != primary_id && Some(item_id) != alpha_id {
            continue;
        }
        match meta.properties.get(prop_idx) {
            Some(&AvifProperty::Ispe(w, h)) => {
                if item_id == primary_id {
                    primary_ispe = Some((w, h));
                } else if extra_cap_reason.is_none() {
                    extra_cap_reason = check_buffer_caps(w, h, 4);
                }
            }
            Some(&AvifProperty::Irot(angle)) if item_id == primary_id => {
                orientation.apply_irot(angle);
            }
            Some(&AvifProperty::Imir(axis)) if item_id == primary_id => {
                orientation.apply_imir(axis);
            }
            _ => {}
        }
    }

    // A picture made of separately coded tiles has no bitstream of its own to check, and Rune
    // does not put tiles together.
    if let Some((w, h)) = primary_ispe
        && (meta.grid_items.contains(&primary_id)
            || alpha_id.is_some_and(|id| meta.grid_items.contains(&id)))
    {
        let (width, height) = orientation.upright_dimensions(w, h);
        return Ok(ProbeOutcome {
            width,
            height,
            extra_cap_reason: Some("tiled AVIF images are not supported".to_string()),
        });
    }

    let iloc = meta.iloc.ok_or_else(|| unreadable("missing iloc box"))?;
    let (primary_extents, alpha_extents) =
        parse_avif_iloc(iloc, primary_id, alpha_id).map_err(|e| unreadable(&e))?;
    let primary_av1 =
        resolve_avif_extents(&primary_extents, &mdats, bytes.len()).map_err(|e| unreadable(&e))?;
    let alpha_av1 = (!alpha_extents.is_empty())
        .then(|| resolve_avif_extents(&alpha_extents, &mdats, bytes.len()))
        .transpose()
        .map_err(|e| unreadable(&e))?;

    let (seq_dims, primary_cap) = inspect_av1_bitstream(&primary_av1, false, alpha_av1.is_some())
        .map_err(|e| unreadable(&e))?;
    if extra_cap_reason.is_none() {
        extra_cap_reason = primary_cap;
    }
    if let Some(alpha_bytes) = &alpha_av1 {
        let (_, alpha_cap) =
            inspect_av1_bitstream(alpha_bytes, true, false).map_err(|e| unreadable(&e))?;
        if extra_cap_reason.is_none() {
            extra_cap_reason = alpha_cap;
        }
    }

    // Validate the container with `avif-parse` after the bounded preflight above so container
    // validity matches `rune-image` (e.g. rejecting missing/corrupt items before handing off to
    // Rune). Skip when the file itself already exceeds the preview byte cap so oversized files
    // still report their dimensions cleanly without extra copies.
    if bytes.len() <= MAX_IMAGE_PREVIEW_BYTES {
        let mut cursor = Cursor::new(bytes);
        let parsed = avif_parse::read_avif(&mut cursor).map_err(|e| unreadable(&e.to_string()))?;
        if parsed.primary_item.is_empty() {
            return Err(unreadable("empty primary AV1 item"));
        }
    }

    let (raw_w, raw_h) = primary_ispe.unwrap_or(seq_dims);
    let (width, height) = orientation.upright_dimensions(raw_w, raw_h);
    Ok(ProbeOutcome {
        width,
        height,
        extra_cap_reason,
    })
}

// -------------------------------------------------------------------------------------------------
// JPEG XL (sniffing, header probing without pixel decode, bounded sRGB decoding via `jxl-oxide`)
// -------------------------------------------------------------------------------------------------

/// 12-byte JPEG XL ISO-BMFF container signature box (ISO/IEC 18181-2).
const JXL_CONTAINER_SIG: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
];
/// Chunk size fed to `jxl-oxide` while reading the header and frame 0.
const JXL_FEED_CHUNK: usize = 64 * 1024;
/// Largest embedded ICC profile, encoded and unpacked.
const MAX_JXL_ICC_BYTES: u64 = 4 * 1024 * 1024;
/// Most bytes of commands an embedded profile is unpacked with. One byte can stand for 36 bytes of
/// the profile, and the decoder compares the result with the declared size only at the end.
const MAX_JXL_ICC_COMMANDS: u64 = 256 * 1024;
/// Contexts of the entropy code of an embedded profile.
const JXL_ICC_CONTEXTS: u32 = 41;
/// Most bytes of a codestream before its first frame. The desktop app's decoder starts over from
/// the first byte for each chunk it is fed until the header is whole, so a long one takes minutes.
const MAX_JXL_HEADER_BYTES: usize = 4 * 1024 * 1024;
const JXL_CODESTREAM_SIG: [u8; 2] = [0xff, 0x0a];
/// Scratch buffer length (divisible by 1, 2, 3, and 4) for streaming decoded channels to RGBA8.
const JXL_STREAM_SCRATCH: usize = 3072;

struct JxlBits<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> JxlBits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read(&mut self, n: usize) -> Option<u32> {
        debug_assert!(n <= 30);
        let end = self.bit_pos.checked_add(n)?;
        if end > self.bytes.len().saturating_mul(8) {
            return None;
        }
        let mut val = 0u32;
        for i in 0..n {
            let pos = self.bit_pos + i;
            let bit = (self.bytes[pos / 8] >> (pos % 8)) & 1;
            val |= u32::from(bit) << i;
        }
        self.bit_pos = end;
        Some(val)
    }

    fn read_u2s(&mut self) -> Option<u32> {
        let bits = match self.read(2)? {
            0 => 9,
            1 => 13,
            2 => 18,
            _ => 30,
        };
        self.read(bits)
    }
}

/// Parses the declared `(width, height)` from a bare JPEG XL codestream `SizeHeader`.
fn parse_jxl_codestream_size(bytes: &[u8]) -> Result<(u32, u32), String> {
    let invalid = || "invalid JPEG XL header".to_string();
    if !bytes.starts_with(&[0xff, 0x0a]) {
        return Err(invalid());
    }
    let mut bits = JxlBits::new(&bytes[2..]);
    let small = bits.read(1).ok_or_else(invalid)? != 0;
    let ysize = if small {
        (bits.read(5).ok_or_else(invalid)? + 1) * 8
    } else {
        bits.read_u2s().ok_or_else(invalid)? + 1
    };
    let ratio = bits.read(3).ok_or_else(invalid)?;
    let xsize: u64 = match ratio {
        0 => {
            if small {
                u64::from(bits.read(5).ok_or_else(invalid)? + 1) * 8
            } else {
                u64::from(bits.read_u2s().ok_or_else(invalid)? + 1)
            }
        }
        1 => u64::from(ysize),
        2 => u64::from(ysize) * 12 / 10,
        3 => u64::from(ysize) * 4 / 3,
        4 => u64::from(ysize) * 3 / 2,
        5 => u64::from(ysize) * 16 / 9,
        6 => u64::from(ysize) * 5 / 4,
        _ => u64::from(ysize) * 2,
    };
    let w = u32::try_from(xsize).unwrap_or(u32::MAX);
    Ok((w, ysize))
}

/// The codestream of a JPEG XL file: the file itself, or what the codestream boxes of a container
/// hold, put together by the parser the decoder uses. Only this is ever decoded. The other boxes of
/// a container (metadata, what it takes to write the original JPEG file again) are not needed for
/// the picture, and the decoder would unpack compressed ones without a limit.
pub(crate) fn jxl_codestream(bytes: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    let mut codestream = Cow::Borrowed(&[][..]);
    if bytes.starts_with(&JXL_CODESTREAM_SIG) {
        codestream = Cow::Borrowed(bytes);
    } else if bytes.starts_with(&JXL_CONTAINER_SIG) {
        for event in ContainerParser::new().feed_bytes(bytes) {
            let event = event.map_err(|e| format!("invalid JPEG XL container: {e}"))?;
            match event {
                ParseEvent::Codestream(part) if codestream.is_empty() => {
                    codestream = Cow::Borrowed(part);
                }
                ParseEvent::Codestream(part) => codestream.to_mut().extend_from_slice(part),
                _ => {}
            }
        }
    }
    if codestream.starts_with(&JXL_CODESTREAM_SIG) {
        Ok(codestream)
    } else {
        Err("invalid JPEG XL header".to_string())
    }
}

/// Checks how large the colour profile embedded in a codestream says it is. The decoder allocates
/// what the profile declares, outside of its memory limit, and a few bytes can declare 256 MiB.
/// Reads the same fields in the same way as the decoder, and nothing after them.
fn check_jxl_icc(codestream: &[u8]) -> Result<Option<String>, String> {
    let mut bits = Bitstream::new(codestream);
    let header = ImageHeader::parse(&mut bits, ()).map_err(|e| e.to_string())?;
    if !header.metadata.colour_encoding.want_icc() {
        return Ok(None);
    }
    let too_large = || {
        Some(format!(
            "the color profile of this JPEG XL image is larger than {}",
            format_byte_size(MAX_JXL_ICC_BYTES)
        ))
    };
    let encoded = bits.read_u64().map_err(|e| e.to_string())?;
    if encoded > MAX_JXL_ICC_BYTES {
        return Ok(too_large());
    }
    let mut decoder = jxl_coding::Decoder::parse(&mut bits, JXL_ICC_CONTEXTS)
        .and_then(|mut d| d.begin(&mut bits).map(|()| d))
        .map_err(|e| e.to_string())?;
    // The profile starts with two sizes of at most nine bytes each, all in the first context.
    let mut left = encoded.min(18);
    let mut read_size = || -> Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..63).step_by(7) {
            if left == 0 {
                return Err("truncated color profile".to_string());
            }
            left -= 1;
            let byte = decoder
                .read_varint(&mut bits, 0)
                .map_err(|e| e.to_string())?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
        }
        Ok(value)
    };
    let (unpacked, commands) = (read_size()?, read_size()?);
    let fits = unpacked <= MAX_JXL_ICC_BYTES && commands <= MAX_JXL_ICC_COMMANDS;
    Ok(if fits { None } else { too_large() })
}

/// Recognises a JPEG XL container (12-byte signature) or bare codestream (`FF 0A`).
/// Two bytes say too little about a file of any other name, so a bare codestream counts only
/// when the path ends in `.jxl`.
pub(crate) fn is_jxl_magic(bytes: &[u8], trust_bare: bool) -> bool {
    bytes.starts_with(&JXL_CONTAINER_SIG) || (trust_bare && bytes.starts_with(&[0xff, 0x0a]))
}

/// What to say about an error of `jxl-oxide`: one from its allocation tracker names a byte count
/// that means nothing to a reader, so it becomes the limit it ran into.
fn jxl_failure(message: &str) -> String {
    if message.contains("failed to allocate") {
        format!(
            "decoding this JPEG XL image needs more than {} of memory",
            format_byte_size(MAX_DECODE_ALLOC_BYTES)
        )
    } else {
        format!("could not decode JPEG XL image: {message}")
    }
}

fn init_jxl_header(bytes: &[u8]) -> Result<(JxlImage, usize), String> {
    let alloc_limit = usize::try_from(MAX_DECODE_ALLOC_BYTES).unwrap_or(usize::MAX);
    let tracker = AllocTracker::with_limit(alloc_limit);
    let mut uninit = JxlImage::builder()
        .pool(JxlThreadPool::none())
        .alloc_tracker(tracker)
        .build_uninit();
    let mut pos = 0usize;
    let mut window = JXL_FEED_CHUNK;
    let header = &bytes[..bytes.len().min(MAX_JXL_HEADER_BYTES)];
    let image = loop {
        if pos >= header.len() {
            return Err(if header.len() < bytes.len() {
                format!(
                    "the header is larger than {}",
                    format_byte_size(MAX_JXL_HEADER_BYTES as u64)
                )
            } else {
                "unexpected end of JPEG XL header".to_string()
            });
        }
        let end = pos.saturating_add(window).min(header.len());
        let consumed = uninit
            .feed_bytes(&bytes[pos..end])
            .map_err(|e| e.to_string())?;
        pos += consumed;
        match uninit.try_init().map_err(|e| e.to_string())? {
            InitializeResult::NeedMoreData(next) => {
                uninit = next;
                if consumed == 0 && end >= header.len() {
                    return Err("unexpected end of JPEG XL header".to_string());
                }
                // Each try starts over from the first byte, so ever larger steps keep them few.
                window = window.saturating_mul(2);
            }
            InitializeResult::Initialized(img) => break img,
        }
    };
    Ok((image, pos))
}

/// Probes a JPEG XL image without decoding frame pixels, applying JXL header orientation.
pub(crate) fn probe_jxl(bytes: &[u8]) -> Result<ProbeOutcome, String> {
    let unreadable = |msg: &str| format!("not a readable JPEG XL image: {msg}");
    let codestream = jxl_codestream(bytes).map_err(|e| unreadable(&e))?;
    let (raw_w, raw_h) = parse_jxl_codestream_size(&codestream).map_err(|e| unreadable(&e))?;
    // If raw dimensions already exceed caps, stop here without feeding `jxl-oxide` so oversized
    // headers allocate nothing while still reporting their dimensions.
    if image_cap_reason(0, raw_w, raw_h).is_some() {
        return Ok(ProbeOutcome {
            width: raw_w,
            height: raw_h,
            extra_cap_reason: None,
        });
    }
    let icc = check_jxl_icc(&codestream).map_err(|e| unreadable(&e))?;
    if icc.is_some() {
        return Ok(ProbeOutcome {
            width: raw_w,
            height: raw_h,
            extra_cap_reason: icc,
        });
    }
    let (image, _) = init_jxl_header(&codestream).map_err(|e| unreadable(&e))?;
    Ok(ProbeOutcome {
        width: image.width(),
        height: image.height(),
        extra_cap_reason: None,
    })
}

fn jxl_is_already_srgb(encoding: &ColourEncoding) -> bool {
    matches!(
        encoding,
        ColourEncoding::Enum(e)
            if e.white_point == WhitePoint::D65
                && e.tf == TransferFunction::Srgb
                && (e.colour_space == ColourSpace::Grey
                    || (e.colour_space == ColourSpace::Rgb && e.primaries == Primaries::Srgb))
    )
}

#[inline]
fn f32_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

#[inline]
fn unpremultiply_sample(c: f32, a: f32) -> u8 {
    if !c.is_finite() || !a.is_finite() || a <= 0.0 {
        0
    } else if a >= 1.0 {
        f32_to_u8(c)
    } else {
        f32_to_u8(c / a)
    }
}

fn stream_jxl_to_rgba8(
    mut stream: ImageStream<'_>,
    alpha_associated: bool,
) -> Result<RgbaImage, String> {
    let (w, h) = (stream.width(), stream.height());
    let channels = stream.channels();
    if let Some(reason) = check_buffer_caps(w, h, 4) {
        return Err(reason);
    }
    let rgba_len = usize::try_from(u64::from(w) * u64::from(h) * 4)
        .map_err(|_| "JPEG XL image exceeds allocation limit".to_string())?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(rgba_len)
        .map_err(|_| "JPEG XL image exceeds memory budget".to_string())?;

    if alpha_associated && matches!(channels, 2 | 4) {
        let mut scratch = [0.0f32; JXL_STREAM_SCRATCH];
        loop {
            let n = stream.write_to_buffer(&mut scratch);
            if n == 0 {
                break;
            }
            match channels {
                2 => {
                    for px in scratch[..n].as_chunks::<2>().0 {
                        let g = unpremultiply_sample(px[0], px[1]);
                        let a = f32_to_u8(px[1]);
                        pixels.extend_from_slice(&[g, g, g, a]);
                    }
                }
                4 => {
                    for px in scratch[..n].as_chunks::<4>().0 {
                        let a_f = px[3];
                        pixels.extend_from_slice(&[
                            unpremultiply_sample(px[0], a_f),
                            unpremultiply_sample(px[1], a_f),
                            unpremultiply_sample(px[2], a_f),
                            f32_to_u8(a_f),
                        ]);
                    }
                }
                _ => unreachable!(),
            }
        }
    } else {
        match channels {
            4 => {
                pixels.resize(rgba_len, 0);
                let written = stream.write_to_buffer(&mut pixels);
                if written != rgba_len {
                    return Err("incomplete JPEG XL RGBA pixel stream".to_string());
                }
            }
            3 => {
                let mut scratch = [0u8; JXL_STREAM_SCRATCH];
                loop {
                    let n = stream.write_to_buffer(&mut scratch);
                    if n == 0 {
                        break;
                    }
                    for px in scratch[..n].as_chunks::<3>().0 {
                        pixels.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                }
            }
            2 => {
                let mut scratch = [0u8; JXL_STREAM_SCRATCH];
                loop {
                    let n = stream.write_to_buffer(&mut scratch);
                    if n == 0 {
                        break;
                    }
                    for px in scratch[..n].as_chunks::<2>().0 {
                        pixels.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                    }
                }
            }
            1 => {
                let mut scratch = [0u8; JXL_STREAM_SCRATCH];
                loop {
                    let n = stream.write_to_buffer(&mut scratch);
                    if n == 0 {
                        break;
                    }
                    for &g in &scratch[..n] {
                        pixels.extend_from_slice(&[g, g, g, 255]);
                    }
                }
            }
            _ => return Err("unsupported JPEG XL channel count".to_string()),
        }
    }

    if pixels.len() != rgba_len {
        return Err("incomplete JPEG XL pixel stream".to_string());
    }
    RgbaImage::from_raw(w, h, pixels)
        .ok_or_else(|| "JPEG XL pixel buffer size mismatch".to_string())
}

/// Decodes a JPEG XL image (or keyframe 0 of an animated JPEG XL) to straight-alpha sRGB RGBA8.
pub(crate) fn decode_jxl(bytes: &[u8]) -> Result<RgbaImage, String> {
    let undecodable = jxl_failure;
    let encoded_len = bytes.len();
    let codestream = jxl_codestream(bytes).map_err(|e| undecodable(&e))?;
    let bytes = codestream.as_ref();
    let (raw_w, raw_h) = parse_jxl_codestream_size(bytes).map_err(|e| undecodable(&e))?;
    if let Some(reason) = image_cap_reason(encoded_len, raw_w, raw_h) {
        return Err(reason);
    }
    if let Some(reason) = check_jxl_icc(bytes).map_err(|e| undecodable(&e))? {
        return Err(reason);
    }
    let (mut image, mut pos) = init_jxl_header(bytes).map_err(|e| undecodable(&e))?;
    if let Some(reason) = check_buffer_caps(image.width(), image.height(), 4) {
        return Err(reason);
    }

    // Request sRGB output when the image is wide-gamut, linear, HDR, CMYK, or ICC-tagged.
    let orig_has_black = image.pixel_format().has_black();
    let xyb_encoded = image.image_header().metadata.xyb_encoded;
    let is_icc_source = matches!(
        image.image_header().metadata.colour_encoding,
        ColourEncoding::IccProfile(_)
    );
    let mut fallback_icc: Option<Vec<u8>> = None;

    if is_icc_source {
        if !orig_has_black && !xyb_encoded {
            fallback_icc = image.original_icc().map(|b| b.to_vec());
        }
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    } else if !jxl_is_already_srgb(&image.image_header().metadata.colour_encoding) {
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    }

    // Feed only until keyframe 0 is loaded so animated JPEG XL decodes frame 0 alone.
    let mut window = JXL_FEED_CHUNK;
    while image.num_loaded_keyframes() == 0 && !image.is_loading_done() && pos < bytes.len() {
        let end = pos.saturating_add(window).min(bytes.len());
        let consumed = image
            .feed_bytes(&bytes[pos..end])
            .map_err(|e| undecodable(&e.to_string()))?;
        pos += consumed;
        if consumed == 0 {
            if end >= bytes.len() {
                break;
            }
            window = window.saturating_mul(2);
        }
    }
    if image.num_loaded_keyframes() == 0 {
        return Err(undecodable("no complete frame decoded"));
    }

    let render = match image.render_frame(0) {
        Ok(r) => r,
        Err(first_err) => {
            if let Some(icc) = fallback_icc.as_deref()
                && image.request_icc(icc).is_ok()
            {
                image
                    .render_frame(0)
                    .map_err(|e| undecodable(&e.to_string()))?
            } else {
                return Err(undecodable(&first_err.to_string()));
            }
        }
    };

    let alpha_associated = image
        .image_header()
        .metadata
        .ec_info
        .iter()
        .find(|ec| ec.is_alpha())
        .and_then(|ec| ec.alpha_associated())
        .unwrap_or(false);

    stream_jxl_to_rgba8(render.stream(), alpha_associated).map_err(|e| undecodable(&e))
}

// -------------------------------------------------------------------------------------------------
// OpenEXR (header sniffing, bounded probing, single-threaded decoding + linear-to-sRGB encoding)
// -------------------------------------------------------------------------------------------------

/// OpenEXR 4-byte file identifier (`76 2f 31 01`, little-endian `20000630`).
const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];
const MAX_EXR_PARTS: usize = 64;
const MAX_EXR_ATTRIBUTES: usize = 1024;
const MAX_EXR_CHANNELS: usize = 256;
const MAX_EXR_HEADER_BYTES: usize = 2 * 1024 * 1024;

pub(crate) fn is_exr_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&EXR_MAGIC)
}

fn read_le_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, String> {
    let raw: [u8; 4] = bytes_at(bytes, *pos).ok_or_else(|| "truncated header".to_string())?;
    *pos += 4;
    Ok(u32::from_le_bytes(raw))
}

fn read_le_i32(bytes: &[u8], pos: &mut usize) -> Result<i32, String> {
    let raw: [u8; 4] = bytes_at(bytes, *pos).ok_or_else(|| "truncated header".to_string())?;
    *pos += 4;
    Ok(i32::from_le_bytes(raw))
}

fn read_exr_cstr<'a>(bytes: &'a [u8], pos: &mut usize, max_len: usize) -> Result<&'a [u8], String> {
    let start = *pos;
    let limit = start
        .saturating_add(max_len)
        .saturating_add(1)
        .min(bytes.len());
    let slice = bytes
        .get(start..limit)
        .ok_or_else(|| "truncated header".to_string())?;
    let rel = slice
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| "unterminated or overlong header string".to_string())?;
    if rel == 0 {
        return Err("empty header string".to_string());
    }
    *pos = start + rel + 1;
    Ok(&slice[..rel])
}

/// Copies of the largest block that are in memory at once while it is decoded: the compressed
/// bytes, the unpacked bytes and the working buffers of the compression method.
const EXR_BLOCK_COPIES: u64 = 4;
/// The `compression` value of RLE.
const EXR_RLE: u8 = 1;
/// Bytes one compressed byte of RLE unpacks to at most: two bytes stand for up to 128.
const EXR_RLE_GROWTH: u64 = 64;
/// Most bytes all blocks of the data window may unpack to. Channels that are not drawn are
/// unpacked too, so without a limit a small file could keep the decoder busy for minutes.
const MAX_EXR_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Scan lines stored together in one block, by the value of the `compression` attribute. The
/// methods [`check_exr_compression`] refuses never get this far.
fn exr_lines_per_block(compression: u8) -> u32 {
    match compression {
        0..=2 => 1,      // none, RLE, ZIPS
        3 | 5 => 16,     // ZIP, PXR24
        4 | 6..=8 => 32, // PIZ, B44, B44A, DWAA
        _ => 256,        // DWAB, HTJ2K
    }
}

fn parse_exr_box2i(val: &[u8]) -> Result<(u32, u32), String> {
    if val.len() != 16 {
        return Err("invalid box2i attribute length".to_string());
    }
    let x_min = i32::from_le_bytes(val[0..4].try_into().unwrap());
    let y_min = i32::from_le_bytes(val[4..8].try_into().unwrap());
    let x_max = i32::from_le_bytes(val[8..12].try_into().unwrap());
    let y_max = i32::from_le_bytes(val[12..16].try_into().unwrap());
    if x_max < x_min || y_max < y_min {
        return Err("inverted box2i bounds".to_string());
    }
    let w64 = i64::from(x_max) - i64::from(x_min) + 1;
    let h64 = i64::from(y_max) - i64::from(y_min) + 1;
    let w = u32::try_from(w64).unwrap_or(u32::MAX);
    let h = u32::try_from(h64).unwrap_or(u32::MAX);
    Ok((w, h))
}

#[derive(Clone, Copy)]
struct ExrChannels {
    has_r: bool,
    has_g: bool,
    has_b: bool,
    has_a: bool,
    /// Bytes one pixel takes unpacked, over all channels, also the ones that are not drawn.
    stored_bpp: u64,
}

impl ExrChannels {
    fn has_rgb(self) -> bool {
        self.has_r && self.has_g && self.has_b
    }

    fn decoded_bpp(self) -> u64 {
        if self.has_a { 16 } else { 12 }
    }
}

fn parse_exr_chlist(val: &[u8], max_name_len: usize) -> Result<ExrChannels, String> {
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut out = ExrChannels {
        has_r: false,
        has_g: false,
        has_b: false,
        has_a: false,
        stored_bpp: 0,
    };
    while pos < val.len() {
        if val[pos] == 0 {
            pos += 1;
            if count == 0 || pos != val.len() {
                return Err("malformed channel list".to_string());
            }
            return Ok(out);
        }
        if count >= MAX_EXR_CHANNELS {
            return Err("channel list exceeds limit".to_string());
        }
        let name = read_exr_cstr(val, &mut pos, max_name_len)?;
        let desc_end = pos
            .checked_add(16)
            .filter(|&e| e <= val.len())
            .ok_or_else(|| "truncated channel entry".to_string())?;
        let desc = &val[pos..desc_end];
        let pixel_type = i32::from_le_bytes(desc[0..4].try_into().unwrap());
        if !matches!(pixel_type, 0..=2) {
            return Err("unsupported channel pixel type".to_string());
        }
        out.stored_bpp += if pixel_type == 1 { 2 } else { 4 };
        let x_sampling = i32::from_le_bytes(desc[8..12].try_into().unwrap());
        let y_sampling = i32::from_le_bytes(desc[12..16].try_into().unwrap());
        if x_sampling <= 0 || y_sampling <= 0 {
            return Err("invalid channel sampling".to_string());
        }
        match name {
            b"R" => out.has_r = true,
            b"G" => out.has_g = true,
            b"B" => out.has_b = true,
            b"A" => out.has_a = true,
            _ => {}
        }
        pos = desc_end;
        count += 1;
    }
    Err("unterminated channel list".to_string())
}

struct ExrPart {
    display_window: (u32, u32),
    data_window: (u32, u32),
    channels: ExrChannels,
    compression: u8,
    /// Tile size of the `tiles` attribute.
    tile: Option<(u32, u32)>,
    is_deep: bool,
}

fn parse_exr_part(
    bytes: &[u8],
    pos: &mut usize,
    max_name_len: usize,
    file_deep_flag: bool,
) -> Result<ExrPart, String> {
    let mut display_window = None;
    let mut data_window = None;
    let mut channels = None;
    let mut compression = None;
    let mut tile = None;
    let mut is_deep = file_deep_flag;

    for _ in 0..MAX_EXR_ATTRIBUTES {
        if *pos >= bytes.len() {
            return Err("truncated header".to_string());
        }
        if *pos > MAX_EXR_HEADER_BYTES {
            return Err("header exceeds scan limit".to_string());
        }
        if bytes[*pos] == 0 {
            *pos += 1;
            let display_window =
                display_window.ok_or_else(|| "missing displayWindow attribute".to_string())?;
            let data_window =
                data_window.ok_or_else(|| "missing dataWindow attribute".to_string())?;
            let channels = channels.ok_or_else(|| "missing channels attribute".to_string())?;
            let compression =
                compression.ok_or_else(|| "missing compression attribute".to_string())?;
            return Ok(ExrPart {
                display_window,
                data_window,
                channels,
                compression,
                tile,
                is_deep,
            });
        }
        let name = read_exr_cstr(bytes, pos, max_name_len)?;
        let kind = read_exr_cstr(bytes, pos, max_name_len)?;
        let raw_size = read_le_i32(bytes, pos)?;
        let size = usize::try_from(raw_size).map_err(|_| "negative attribute size".to_string())?;
        let val_end = pos
            .checked_add(size)
            .filter(|&e| e <= bytes.len() && e <= MAX_EXR_HEADER_BYTES)
            .ok_or_else(|| "truncated or oversized attribute value".to_string())?;
        let val = &bytes[*pos..val_end];
        *pos = val_end;
        match (name, kind) {
            (b"displayWindow", b"box2i") => display_window = Some(parse_exr_box2i(val)?),
            (b"dataWindow", b"box2i") => data_window = Some(parse_exr_box2i(val)?),
            (b"channels", b"chlist") => channels = Some(parse_exr_chlist(val, max_name_len)?),
            (b"compression", b"compression") => {
                let &[method] = val else {
                    return Err("invalid compression attribute length".to_string());
                };
                compression = Some(method);
            }
            (b"tiles", b"tiledesc") => {
                let (Some(w), Some(h)) = (bytes_at(val, 0), bytes_at(val, 4)) else {
                    return Err("invalid tiles attribute length".to_string());
                };
                tile = Some((u32::from_le_bytes(w), u32::from_le_bytes(h)));
            }
            (b"type", b"string") => {
                is_deep = val == b"deepscanline" || val == b"deeptile";
            }
            _ => {}
        }
    }
    Err("header exceeds attribute limit".to_string())
}

/// Checks the windows of a part as a float buffer, which the desktop app's decoder makes of the
/// whole picture ([`decode_exr`] does not), so both apps accept the same files.
fn check_exr_part_caps(part: &ExrPart, encoded_len: usize) -> Option<String> {
    let bpp = part.channels.decoded_bpp();
    check_buffer_caps(part.display_window.0, part.display_window.1, bpp)
        .or_else(|| check_buffer_caps(part.data_window.0, part.data_window.1, bpp))
        .or_else(|| check_exr_compression(part))
        .or_else(|| check_exr_block_caps(part, encoded_len))
}

/// Refuses the compression methods whose blocks say themselves how large they unpack. The decoder
/// allocates what such a block declares, so a damaged file of a few kilobytes can ask for more
/// memory than there is and end the process. [`check_exr_block_caps`] bounds what the other
/// methods unpack to.
fn check_exr_compression(part: &ExrPart) -> Option<String> {
    match part.compression {
        0..=7 => None,
        8 | 9 => Some("OpenEXR images with DWAA or DWAB compression are not supported".to_string()),
        _ => Some("the compression of this OpenEXR image is not supported".to_string()),
    }
}

/// Checks what decoding a part takes beyond the picture itself. A block holds every channel of
/// its pixels and is unpacked whole, so a file with many channels or one large tile can need far
/// more memory than its picture.
///
/// The other methods stop at the size the header gives, but RLE can step past it and then unpacks
/// the whole block, so there the compressed bytes count, at the most they can unpack to.
fn check_exr_block_caps(part: &ExrPart, encoded_len: usize) -> Option<String> {
    let area = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    let (w, h) = part.data_window;
    let lines = area((w, h.min(exr_lines_per_block(part.compression))));
    let tile = part.tile.map_or(0, |(tw, th)| area((tw.min(w), th.min(h))));
    let mut block = lines.max(tile).saturating_mul(part.channels.stored_bpp);
    if part.compression == EXR_RLE {
        // The decoder reads as many compressed bytes as a whole tile has, also for a tile that
        // the data window cuts.
        let stored = part.tile.map_or(lines, area).max(lines);
        let compressed = stored
            .saturating_mul(part.channels.stored_bpp)
            .min(encoded_len as u64);
        block = block.max(compressed.saturating_mul(EXR_RLE_GROWTH));
    }
    let needed = block
        .saturating_mul(EXR_BLOCK_COPIES)
        .saturating_add(area(part.display_window).saturating_mul(4));
    if needed > MAX_DECODE_ALLOC_BYTES {
        return Some(format!(
            "decoding this OpenEXR image needs more than {} of memory",
            format_byte_size(MAX_DECODE_ALLOC_BYTES)
        ));
    }
    if area((w, h)).saturating_mul(part.channels.stored_bpp) > MAX_EXR_UNPACKED_BYTES {
        return Some(format!(
            "the channels of this OpenEXR image unpack to more than {}",
            format_byte_size(MAX_EXR_UNPACKED_BYTES)
        ));
    }
    None
}

/// Probes an OpenEXR image header without decoding pixel blocks.
pub(crate) fn probe_exr(bytes: &[u8]) -> Result<ProbeOutcome, String> {
    let unreadable = |msg: &str| format!("not a readable OpenEXR image: {msg}");
    if !is_exr_magic(bytes) {
        return Err(unreadable("missing OpenEXR magic"));
    }
    let mut pos = EXR_MAGIC.len();
    let flags = read_le_u32(bytes, &mut pos).map_err(|e| unreadable(&e))?;
    let version = flags & 0xff;
    if version != 2 {
        return Err(unreadable("unsupported OpenEXR version"));
    }
    if (flags & 0x0100) != 0 || (flags >> 13) != 0 {
        return Err(unreadable("unsupported OpenEXR feature flags"));
    }
    let is_single_tile = (flags & 0x0200) != 0;
    let has_long_names = (flags & 0x0400) != 0;
    let has_deep_data = (flags & 0x0800) != 0;
    let has_multiple_layers = (flags & 0x1000) != 0;
    if is_single_tile && (has_deep_data || has_multiple_layers) {
        return Err(unreadable("conflicting OpenEXR header flags"));
    }
    let max_name_len = if has_long_names { 255 } else { 31 };

    if !has_multiple_layers {
        let part = parse_exr_part(bytes, &mut pos, max_name_len, has_deep_data)
            .map_err(|e| unreadable(&e))?;
        if part.is_deep || !part.channels.has_rgb() {
            return Err(unreadable("image does not contain non-deep RGB channels"));
        }
        let extra_cap_reason = check_exr_part_caps(&part, bytes.len());
        return Ok(ProbeOutcome {
            width: part.display_window.0,
            height: part.display_window.1,
            extra_cap_reason,
        });
    }

    let mut selected: Option<(u32, u32)> = None;
    let mut extra_cap_reason: Option<String> = None;
    for _ in 0..MAX_EXR_PARTS {
        if pos >= bytes.len() {
            return Err(unreadable("truncated multipart header"));
        }
        if bytes[pos] == 0 {
            let (width, height) = selected
                .ok_or_else(|| unreadable("image does not contain non-deep RGB channels"))?;
            return Ok(ProbeOutcome {
                width,
                height,
                extra_cap_reason,
            });
        }
        let part =
            parse_exr_part(bytes, &mut pos, max_name_len, false).map_err(|e| unreadable(&e))?;
        if extra_cap_reason.is_none() {
            extra_cap_reason = check_exr_part_caps(&part, bytes.len());
        }
        if selected.is_none() && !part.is_deep && part.channels.has_rgb() {
            selected = Some(part.display_window);
        }
    }
    Err(unreadable("multipart header exceeds part limit"))
}

/// Encodes a linear-light float sample to an 8-bit sRGB byte (IEC 61966-2-1), clamping finite
/// values to `[0, 1]` and mapping non-finite (`NaN`, `±Inf`) samples safely to `0`.
#[inline]
pub(crate) fn linear_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    let c = v.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Converts a linear alpha float sample to a straight-alpha byte, mapping non-finite values to `0`.
#[inline]
fn alpha_f32_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8
}

/// One drawn pixel of an OpenEXR image. Its colours are stored multiplied with alpha, so they are
/// divided by it before they are encoded; a pixel with no alpha that still has colour (a glow)
/// keeps its colour.
fn exr_pixel_to_rgba8((r, g, b, a): (f32, f32, f32, f32)) -> [u8; 4] {
    let straight = |c: f32| {
        if a > 0.0 && a < 1.0 { c / a } else { c }
    };
    [
        linear_to_srgb_u8(straight(r)),
        linear_to_srgb_u8(straight(g)),
        linear_to_srgb_u8(straight(b)),
        alpha_f32_to_u8(a),
    ]
}

/// Decodes the first RGB layer of an OpenEXR still into sRGB RGBA8 the size of its display window,
/// single-threaded and one block at a time, after all caps were checked on its header. Where the
/// data window does not reach, the picture is transparent, or black in a file without alpha.
pub(crate) fn decode_exr(bytes: &[u8]) -> Result<RgbaImage, String> {
    use exr::prelude::{ReadChannels, ReadLayers};

    let probe = probe_exr(bytes)?;
    if let Some(reason) =
        image_cap_reason(bytes.len(), probe.width, probe.height).or(probe.extra_cap_reason)
    {
        return Err(reason);
    }
    let (width, height) = (probe.width, probe.height);

    let undecodable = |e: exr::error::Error| format!("could not decode OpenEXR image: {e}");
    let chunks = exr::block::read(Cursor::new(bytes), false).map_err(undecodable)?;
    let is_rgb = |header: &&exr::meta::header::Header| {
        let has = |name: &str| header.channels.list.iter().any(|c| c.name.eq(name));
        !header.deep && has("R") && has("G") && has("B")
    };
    let header = chunks
        .headers()
        .iter()
        .find(is_rgb)
        .ok_or_else(|| "OpenEXR image has no RGB channels".to_string())?;
    let display = header.shared_attributes.display_window;
    if (display.size.0, display.size.1) != (width as usize, height as usize) {
        return Err("OpenEXR display window does not match its header".to_string());
    }
    let layer = header.own_attributes.layer_position;
    let offset = (
        i64::from(layer.0) - i64::from(display.position.0),
        i64::from(layer.1) - i64::from(display.position.1),
    );

    let out_len = usize::try_from(u64::from(width) * u64::from(height) * 4)
        .map_err(|_| "OpenEXR image exceeds allocation limit".to_string())?;
    let image = exr::prelude::read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            move |_size, channels| {
                if channels.3.is_some() {
                    vec![0u8; out_len]
                } else {
                    [0, 0, 0, 255].repeat(out_len / 4)
                }
            },
            move |out: &mut Vec<u8>, at, pixel: (f32, f32, f32, f32)| {
                let x = at.0 as i64 + offset.0;
                let y = at.1 as i64 + offset.1;
                if (0..i64::from(width)).contains(&x) && (0..i64::from(height)).contains(&y) {
                    let start = (y as usize * width as usize + x as usize) * 4;
                    out[start..start + 4].copy_from_slice(&exr_pixel_to_rgba8(pixel));
                }
            },
        )
        .first_valid_layer()
        .all_attributes()
        .non_parallel()
        .from_chunks(chunks)
        .map_err(undecodable)?;

    RgbaImage::from_raw(width, height, image.layer_data.channel_data.pixels)
        .ok_or_else(|| "OpenEXR pixel buffer size mismatch".to_string())
}

/// Small deterministic sample images for headless scenes and frontend tests (AVIF, JPEG XL,
/// OpenEXR). All samples are neutral geometric test patterns with no personal or external data.
#[doc(hidden)]
pub mod sample {
    use std::io::Cursor;

    /// 128×96 geometric AVIF still (baseline version).
    pub const AVIF_OLD: &[u8] = &[
        0x00, 0x00, 0x00, 0x20, 0x66, 0x74, 0x79, 0x70, 0x61, 0x76, 0x69, 0x66, 0x00, 0x00, 0x00,
        0x00, 0x4d, 0x69, 0x50, 0x72, 0x61, 0x76, 0x69, 0x66, 0x6d, 0x69, 0x61, 0x66, 0x6d, 0x69,
        0x66, 0x31, 0x00, 0x00, 0x01, 0x21, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x21, 0x68, 0x64, 0x6c, 0x72, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x70, 0x69, 0x63, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0x64, 0x69, 0x6e, 0x66, 0x00, 0x00, 0x00, 0x1c, 0x64,
        0x72, 0x65, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0c,
        0x75, 0x72, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0e, 0x70, 0x69, 0x74,
        0x6d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x23, 0x69, 0x69, 0x6e, 0x66,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x15, 0x69, 0x6e, 0x66, 0x65, 0x02,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x61, 0x76, 0x30, 0x31, 0x00, 0x00, 0x00, 0x00,
        0x81, 0x69, 0x70, 0x72, 0x70, 0x00, 0x00, 0x00, 0x60, 0x69, 0x70, 0x63, 0x6f, 0x00, 0x00,
        0x00, 0x13, 0x63, 0x6f, 0x6c, 0x72, 0x6e, 0x63, 0x6c, 0x78, 0x00, 0x02, 0x00, 0x02, 0x00,
        0x06, 0x80, 0x00, 0x00, 0x00, 0x0c, 0x63, 0x6c, 0x6c, 0x69, 0x00, 0xcb, 0x00, 0x40, 0x00,
        0x00, 0x00, 0x14, 0x69, 0x73, 0x70, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80,
        0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x09, 0x69, 0x72, 0x6f, 0x74, 0x00, 0x00, 0x00,
        0x00, 0x10, 0x70, 0x69, 0x78, 0x69, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08, 0x08, 0x00,
        0x00, 0x00, 0x0c, 0x61, 0x76, 0x31, 0x43, 0x81, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x19,
        0x69, 0x70, 0x6d, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x06,
        0x81, 0x02, 0x03, 0x05, 0x86, 0x84, 0x00, 0x00, 0x00, 0x1e, 0x69, 0x6c, 0x6f, 0x63, 0x00,
        0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x01, 0x51, 0x00, 0x00, 0x01, 0x03, 0x00, 0x00, 0x00, 0x01, 0x6d, 0x64, 0x61, 0x74, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x13, 0x12, 0x00, 0x0a, 0x0d, 0x00, 0x00, 0x00, 0x03,
        0x37, 0xfb, 0xe7, 0xff, 0xc0, 0x81, 0x01, 0x03, 0x42, 0x32, 0xef, 0x01, 0x10, 0x01, 0x84,
        0x80, 0x02, 0x08, 0x20, 0x88, 0xd8, 0x02, 0xa6, 0xd3, 0x17, 0x6b, 0xe4, 0xee, 0x3e, 0xcb,
        0x5b, 0xe3, 0x45, 0x9a, 0x98, 0x21, 0x4d, 0xc9, 0xcd, 0x0d, 0x78, 0xe5, 0x9f, 0xfa, 0x23,
        0x08, 0x7b, 0x39, 0x9d, 0x8f, 0x05, 0x90, 0xea, 0x83, 0x8b, 0x34, 0xdc, 0xce, 0x43, 0x44,
        0x31, 0x38, 0x40, 0x35, 0x58, 0xd6, 0xaf, 0xb3, 0x7f, 0x3a, 0xd4, 0x46, 0xcc, 0x9b, 0x3d,
        0xf7, 0x91, 0x4c, 0x7f, 0xd8, 0x07, 0x0f, 0x58, 0x03, 0x3a, 0x38, 0x73, 0xf2, 0x55, 0x70,
        0xe0, 0x45, 0x0c, 0xd0, 0xc4, 0x8a, 0xd2, 0x63, 0x2f, 0xff, 0x77, 0xe4, 0x83, 0x4b, 0xef,
        0xe7, 0xe3, 0x18, 0x50, 0xfe, 0x5b, 0xb6, 0x5a, 0x7b, 0x8d, 0xc5, 0x5c, 0xad, 0x71, 0xb4,
        0x32, 0x90, 0x83, 0xaf, 0x92, 0x9f, 0x06, 0xa8, 0x02, 0xa6, 0x17, 0xdc, 0x9c, 0xd6, 0xe1,
        0x6a, 0xc6, 0xf8, 0xd1, 0xb7, 0x0c, 0x9f, 0x9b, 0x1c, 0xb6, 0xe0, 0x88, 0xbf, 0xf1, 0x27,
        0x65, 0x57, 0xf3, 0x0e, 0x91, 0x79, 0xfe, 0xe1, 0x96, 0xa5, 0x3e, 0x78, 0xa8, 0x7c, 0xea,
        0x7f, 0x84, 0x5b, 0x9d, 0x49, 0xd8, 0xf4, 0xbe, 0x3e, 0xbd, 0xf0, 0x0f, 0x4f, 0x8a, 0xfc,
        0x0b, 0xe4, 0xa7, 0xbf, 0x4e, 0x5c, 0x1a, 0x04, 0xb3, 0x0b, 0xca, 0x0f, 0x8b, 0xf7, 0x4a,
        0x12, 0xc4, 0x0d, 0xd0, 0xae, 0xc1, 0xed, 0x24, 0xeb, 0x43, 0xad, 0x5f, 0xec, 0x02, 0xac,
        0xb8, 0xf1, 0xa2, 0x29, 0x70, 0xcb, 0x83, 0x37, 0xca, 0xeb, 0x71, 0x3e, 0x3d, 0x00, 0x90,
        0xb5, 0xba, 0x28, 0x57, 0xd7, 0x08, 0x16, 0xb6, 0x66, 0x22, 0x33, 0xf3, 0x13, 0xa0, 0x28,
        0x93, 0x7d, 0xae, 0x7a, 0xea, 0x5f, 0x30, 0x00, 0xbe, 0x03, 0x56,
    ];

    /// 128×96 geometric AVIF still (updated version with amber center highlight).
    pub const AVIF_NEW: &[u8] = &[
        0x00, 0x00, 0x00, 0x20, 0x66, 0x74, 0x79, 0x70, 0x61, 0x76, 0x69, 0x66, 0x00, 0x00, 0x00,
        0x00, 0x4d, 0x69, 0x50, 0x72, 0x61, 0x76, 0x69, 0x66, 0x6d, 0x69, 0x61, 0x66, 0x6d, 0x69,
        0x66, 0x31, 0x00, 0x00, 0x01, 0x21, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x21, 0x68, 0x64, 0x6c, 0x72, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x70, 0x69, 0x63, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0x64, 0x69, 0x6e, 0x66, 0x00, 0x00, 0x00, 0x1c, 0x64,
        0x72, 0x65, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0c,
        0x75, 0x72, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0e, 0x70, 0x69, 0x74,
        0x6d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x23, 0x69, 0x69, 0x6e, 0x66,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x15, 0x69, 0x6e, 0x66, 0x65, 0x02,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x61, 0x76, 0x30, 0x31, 0x00, 0x00, 0x00, 0x00,
        0x81, 0x69, 0x70, 0x72, 0x70, 0x00, 0x00, 0x00, 0x60, 0x69, 0x70, 0x63, 0x6f, 0x00, 0x00,
        0x00, 0x13, 0x63, 0x6f, 0x6c, 0x72, 0x6e, 0x63, 0x6c, 0x78, 0x00, 0x02, 0x00, 0x02, 0x00,
        0x06, 0x80, 0x00, 0x00, 0x00, 0x0c, 0x63, 0x6c, 0x6c, 0x69, 0x00, 0xcb, 0x00, 0x40, 0x00,
        0x00, 0x00, 0x14, 0x69, 0x73, 0x70, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80,
        0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00, 0x09, 0x69, 0x72, 0x6f, 0x74, 0x00, 0x00, 0x00,
        0x00, 0x10, 0x70, 0x69, 0x78, 0x69, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08, 0x08, 0x00,
        0x00, 0x00, 0x0c, 0x61, 0x76, 0x31, 0x43, 0x81, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x19,
        0x69, 0x70, 0x6d, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x06,
        0x81, 0x02, 0x03, 0x05, 0x86, 0x84, 0x00, 0x00, 0x00, 0x1e, 0x69, 0x6c, 0x6f, 0x63, 0x00,
        0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x01, 0x51, 0x00, 0x00, 0x01, 0x7e, 0x00, 0x00, 0x00, 0x01, 0x6d, 0x64, 0x61, 0x74, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x8e, 0x12, 0x00, 0x0a, 0x0d, 0x00, 0x00, 0x00, 0x03,
        0x37, 0xfb, 0xe7, 0xff, 0xc0, 0x81, 0x01, 0x03, 0x42, 0x32, 0xea, 0x02, 0x14, 0x00, 0x61,
        0x20, 0x00, 0x82, 0x08, 0x22, 0x00, 0xd8, 0x02, 0x6e, 0xdc, 0x62, 0xb5, 0x87, 0x27, 0xc4,
        0xe6, 0x66, 0x01, 0xfc, 0x09, 0xd1, 0x58, 0x12, 0xb0, 0xca, 0xf0, 0xb7, 0x27, 0x99, 0x33,
        0xa6, 0x01, 0xf3, 0xb8, 0xc1, 0xb6, 0x04, 0x12, 0x89, 0x51, 0x5a, 0xe8, 0xf8, 0xa7, 0x35,
        0x4c, 0x88, 0x40, 0x6e, 0xc3, 0xf4, 0xf6, 0xd0, 0xec, 0xd7, 0x7f, 0x57, 0x77, 0xe1, 0xa9,
        0x6d, 0x01, 0xc6, 0x16, 0x21, 0x23, 0x0f, 0x75, 0x00, 0x48, 0x34, 0xa3, 0x29, 0x87, 0x5e,
        0x44, 0xc8, 0x0f, 0x22, 0xc7, 0xfb, 0x7d, 0x22, 0x8a, 0x54, 0x09, 0xea, 0xd7, 0xf7, 0x15,
        0x2a, 0x1b, 0xc5, 0xe5, 0x86, 0xff, 0x12, 0x2b, 0xb9, 0x09, 0xf1, 0x79, 0x77, 0xf5, 0x1e,
        0x2d, 0x50, 0xe1, 0x2a, 0x61, 0xb7, 0x84, 0xe8, 0x2d, 0x33, 0xee, 0x51, 0xda, 0x43, 0x69,
        0xcb, 0xeb, 0xc8, 0x2d, 0xbf, 0xc0, 0x7c, 0xcd, 0x59, 0x11, 0x7a, 0x79, 0xb3, 0x6d, 0xfe,
        0x22, 0xfc, 0x9a, 0x65, 0xbf, 0xa5, 0x62, 0x57, 0xf9, 0xaf, 0x0c, 0x58, 0x41, 0xa7, 0x15,
        0x0f, 0x4e, 0x76, 0x9d, 0x65, 0xa2, 0x2c, 0x7f, 0x44, 0x2f, 0x22, 0x99, 0xd1, 0x9d, 0xc5,
        0xaf, 0x55, 0xa2, 0xad, 0x7a, 0x2d, 0xaa, 0xe1, 0x93, 0x09, 0x59, 0x0a, 0x7a, 0x7c, 0x7a,
        0xa5, 0x5c, 0x31, 0x8a, 0xb5, 0x02, 0x51, 0x2c, 0xf4, 0xc1, 0xa8, 0x7c, 0x85, 0x74, 0xa4,
        0x7f, 0x94, 0x16, 0x4c, 0x96, 0x89, 0xd7, 0x9f, 0x89, 0x4f, 0xea, 0x36, 0x9b, 0xc2, 0xb5,
        0x55, 0x8a, 0x50, 0x51, 0x31, 0xa7, 0xfd, 0x70, 0xbc, 0xfa, 0x73, 0xe1, 0xd4, 0xb0, 0x2e,
        0xb6, 0xea, 0xca, 0xc9, 0x00, 0xca, 0x20, 0x5e, 0xcf, 0x97, 0xfa, 0x58, 0xaa, 0x99, 0x05,
        0xe0, 0x18, 0x97, 0x68, 0xf5, 0x58, 0x1a, 0x27, 0x8a, 0xfb, 0x2b, 0x9b, 0x45, 0xc1, 0xf6,
        0xca, 0x6f, 0x0a, 0x72, 0x1e, 0xb1, 0x08, 0xef, 0x61, 0x72, 0xaa, 0x26, 0x22, 0x4a, 0x6d,
        0xb3, 0x48, 0xba, 0x1b, 0x77, 0x4e, 0x0c, 0xb2, 0x0a, 0x9b, 0xb2, 0x30, 0x4a, 0x99, 0x17,
        0x66, 0xd7, 0xe2, 0xa0, 0x92, 0xb7, 0xae, 0xea, 0xb3, 0x69, 0xe3, 0x44, 0xc3, 0x8c, 0xec,
        0x12, 0x59, 0xa9, 0x71, 0xd7, 0x7b, 0xb0, 0xd6, 0xad, 0x21, 0x16, 0xbe, 0xad, 0x61, 0x62,
        0x43, 0x7e, 0xf2, 0x28, 0xce, 0x34, 0xc8, 0x1d, 0xca, 0x80, 0xe7, 0x28, 0x98, 0xaf, 0x3b,
        0x1e, 0x02, 0x26, 0xab, 0x8b, 0xd8, 0xe1, 0x4e, 0x85, 0x2a, 0x25, 0x5b, 0x72, 0x95, 0x0f,
        0xf9, 0xaa, 0xf6, 0x65, 0x7a, 0x91, 0xe3, 0xb3, 0xea, 0x2e, 0xbf, 0x26, 0xef, 0x20,
    ];

    /// 3×2 lossless RGB bare JPEG XL codestream:
    /// Row 0: `[255,0,0]`, `[0,255,0]`, `[0,0,255]`
    /// Row 1: `[255,255,0]`, `[0,255,255]`, `[255,0,255]`
    pub const JXL_RGB_3X2: &[u8] = &[
        0xff, 0x0a, 0x08, 0x40, 0x10, 0x09, 0x08, 0x02, 0x01, 0x00, 0xe4, 0x02, 0x4b, 0x18, 0x9b,
        0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00,
        0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0xf9, 0x97, 0x7b, 0xfa, 0x1e, 0x5a,
        0x67, 0xef, 0x53, 0x55, 0x75, 0x6f, 0x92, 0x24, 0x09, 0x01, 0x75, 0x77, 0x77, 0x77, 0x77,
        0xf7, 0xff, 0xff, 0xff, 0x5b, 0xf5, 0x66, 0x66, 0x66, 0x66, 0xe0, 0xff, 0xfd, 0x7b, 0xfe,
        0x7b, 0x68, 0xcc, 0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55,
        0x55, 0x55, 0x55, 0xf5, 0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0xe1, 0xff,
        0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc, 0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42,
        0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5, 0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb,
        0xbb, 0xe1, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc, 0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b,
        0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5, 0xff, 0xff, 0xff, 0xdc, 0xfb,
        0xba, 0xbb, 0xbb, 0xbb, 0x2f, 0x10, 0x07, 0x00, 0x87, 0xbf, 0xa3, 0xdf, 0xe1, 0xcf, 0xd1,
        0xef, 0xf0, 0xc7, 0xe1, 0x7f, 0xf4, 0x1f, 0xfe, 0x47, 0xff, 0xe1, 0x7f, 0xf4, 0x87, 0x90,
        0x0a, 0x19,
    ];

    /// 8×8 XYB bare JPEG XL codestream (red left half, blue right half).
    pub const JXL_SPLIT_8X8: &[u8] = &[
        0xff, 0x0a, 0x41, 0x06, 0x00, 0x13, 0x08, 0x01, 0x00, 0x4c, 0x01, 0x67, 0x13, 0x28, 0x01,
        0x00, 0x50, 0xa1, 0x32, 0xca, 0xb8, 0xc1, 0xcb, 0xb9, 0x9e, 0x2f, 0x3f, 0x74, 0x58, 0x4c,
        0xdb, 0xb8, 0xce, 0xd0, 0x56, 0xdb, 0x16, 0x96, 0x24, 0x8a, 0x8c, 0x63, 0x93, 0x74, 0x02,
        0x87, 0x24, 0xb1, 0x08, 0x6c, 0x5c, 0x80, 0x0c, 0x00, 0x20, 0xc0, 0xcc, 0x21, 0xe9, 0xc0,
        0x00, 0xb3, 0x92, 0x44, 0x4a, 0xc2, 0x6e, 0x87, 0xbd, 0xe0, 0x45, 0x01, 0x8b, 0x1a, 0xf0,
        0x03, 0xe0, 0x02, 0x00, 0x27, 0x0a, 0xc0, 0x1b, 0x80, 0x05, 0x00, 0x26, 0x5a, 0xc0, 0x02,
        0x30, 0x00, 0x40, 0x00,
    ];

    /// 2×2 lossless straight-alpha RGBA bare JPEG XL codestream.
    pub const JXL_RGBA_2X2: &[u8] = &[
        0xff, 0x0a, 0x08, 0x10, 0xb0, 0x12, 0x08, 0x08, 0x10, 0x00, 0xcc, 0x02, 0x4b, 0x18, 0x9b,
        0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00,
        0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0x79, 0xe4, 0x9e, 0xbe, 0xa0, 0x73,
        0xef, 0xad, 0xaa, 0xaa, 0x7a, 0x49, 0x92, 0x24, 0x04, 0xd4, 0xdd, 0xdd, 0xdd, 0xdd, 0xdd,
        0x33, 0x33, 0xf3, 0xaa, 0xfe, 0xee, 0xee, 0xee, 0x2e, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f,
        0x8d, 0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa,
        0xaa, 0xaa, 0xfe, 0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc, 0xbf, 0x7f,
        0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8,
        0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37,
        0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24,
        0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77,
        0x77, 0x77, 0xf7, 0x05, 0x84, 0x00, 0xe0, 0x09, 0x79, 0x77, 0x79, 0x1c, 0x9f, 0x35, 0x9e,
        0xfe, 0xcf, 0x4c, 0x9e, 0x7d, 0x0f, 0xce, 0x53, 0x2c, 0xb8, 0x01,
    ];

    /// 64×64 AVIF still with an alpha item: the left half is red, the right half transparent.
    pub const AVIF_ALPHA: &[u8] = &[
        0x00, 0x00, 0x00, 0x20, 0x66, 0x74, 0x79, 0x70, 0x61, 0x76, 0x69, 0x66, 0x00, 0x00, 0x00,
        0x00, 0x4d, 0x69, 0x50, 0x72, 0x61, 0x76, 0x69, 0x66, 0x6d, 0x69, 0x61, 0x66, 0x6d, 0x69,
        0x66, 0x31, 0x00, 0x00, 0x01, 0xb8, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x21, 0x68, 0x64, 0x6c, 0x72, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x70, 0x69, 0x63, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0x64, 0x69, 0x6e, 0x66, 0x00, 0x00, 0x00, 0x1c, 0x64,
        0x72, 0x65, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0c,
        0x75, 0x72, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0e, 0x70, 0x69, 0x74,
        0x6d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x38, 0x69, 0x69, 0x6e, 0x66,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x15, 0x69, 0x6e, 0x66, 0x65, 0x02,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x61, 0x76, 0x30, 0x31, 0x00, 0x00, 0x00, 0x00,
        0x15, 0x69, 0x6e, 0x66, 0x65, 0x02, 0x00, 0x00, 0x01, 0x00, 0x02, 0x00, 0x00, 0x61, 0x76,
        0x30, 0x31, 0x00, 0x00, 0x00, 0x00, 0x1a, 0x69, 0x72, 0x65, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x0e, 0x61, 0x75, 0x78, 0x6c, 0x00, 0x02, 0x00, 0x01, 0x00, 0x01, 0x00,
        0x00, 0x00, 0xdb, 0x69, 0x70, 0x72, 0x70, 0x00, 0x00, 0x00, 0xb2, 0x69, 0x70, 0x63, 0x6f,
        0x00, 0x00, 0x00, 0x13, 0x63, 0x6f, 0x6c, 0x72, 0x6e, 0x63, 0x6c, 0x78, 0x00, 0x02, 0x00,
        0x02, 0x00, 0x06, 0x80, 0x00, 0x00, 0x00, 0x0c, 0x63, 0x6c, 0x6c, 0x69, 0x00, 0xcb, 0x00,
        0x40, 0x00, 0x00, 0x00, 0x14, 0x69, 0x73, 0x70, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x40, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x09, 0x69, 0x72, 0x6f, 0x74, 0x00,
        0x00, 0x00, 0x00, 0x10, 0x70, 0x69, 0x78, 0x69, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08,
        0x08, 0x00, 0x00, 0x00, 0x0e, 0x70, 0x69, 0x78, 0x69, 0x00, 0x00, 0x00, 0x00, 0x01, 0x08,
        0x00, 0x00, 0x00, 0x38, 0x61, 0x75, 0x78, 0x43, 0x00, 0x00, 0x00, 0x00, 0x75, 0x72, 0x6e,
        0x3a, 0x6d, 0x70, 0x65, 0x67, 0x3a, 0x6d, 0x70, 0x65, 0x67, 0x42, 0x3a, 0x63, 0x69, 0x63,
        0x70, 0x3a, 0x73, 0x79, 0x73, 0x74, 0x65, 0x6d, 0x73, 0x3a, 0x61, 0x75, 0x78, 0x69, 0x6c,
        0x69, 0x61, 0x72, 0x79, 0x3a, 0x61, 0x6c, 0x70, 0x68, 0x61, 0x00, 0x00, 0x00, 0x00, 0x0c,
        0x61, 0x76, 0x31, 0x43, 0x81, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x61, 0x76, 0x31,
        0x43, 0x81, 0x00, 0x1c, 0x00, 0x00, 0x00, 0x00, 0x21, 0x69, 0x70, 0x6d, 0x61, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x06, 0x81, 0x02, 0x03, 0x05, 0x88, 0x84,
        0x00, 0x02, 0x05, 0x03, 0x06, 0x87, 0x89, 0x84, 0x00, 0x00, 0x00, 0x2c, 0x69, 0x6c, 0x6f,
        0x63, 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x01, 0xe8, 0x00, 0x00, 0x00, 0x29, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x02, 0x11, 0x00, 0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0x01, 0x6d, 0x64, 0x61, 0x74,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5a, 0x12, 0x00, 0x0a, 0x0d, 0x00, 0x00, 0x00,
        0x02, 0xaf, 0xff, 0x9f, 0xff, 0x02, 0x04, 0x04, 0x0d, 0x08, 0x32, 0x16, 0x10, 0x01, 0x92,
        0x00, 0x08, 0x20, 0x82, 0x20, 0xb4, 0x55, 0x56, 0xb0, 0x42, 0x25, 0x59, 0xd3, 0xf4, 0xdc,
        0xde, 0x5a, 0x8b, 0x05, 0x12, 0x00, 0x0a, 0x0a, 0x00, 0x00, 0x00, 0x02, 0xaf, 0xff, 0x9f,
        0xff, 0x05, 0x40, 0x32, 0x11, 0x10, 0x01, 0x8e, 0x00, 0x20, 0x88, 0xb4, 0x72, 0x2d, 0x9a,
        0x11, 0xe2, 0x73, 0xb9, 0x05, 0x50, 0x50,
    ];

    /// Builds a pair of 128×96 linear-float RGBA OpenEXR images: an HDR gradient checkerboard
    /// and a revised version with an amber center panel (56×48 px at 36,24).
    pub fn exr_pair() -> (Vec<u8>, Vec<u8>) {
        (exr(128, 96, false), exr(128, 96, true))
    }

    /// The same two pictures with other sizes, the new one larger than the old one.
    pub fn exr_pair_of_two_sizes() -> (Vec<u8>, Vec<u8>) {
        (exr(320, 240, false), exr(480, 288, true))
    }

    fn exr(w: u32, h: u32, with_badge: bool) -> Vec<u8> {
        let mut img = image::Rgba32FImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let px = if with_badge && (36..92).contains(&x) && (24..72).contains(&y) {
                    // Linear HDR values slightly above 1.0 exercise clamping + sRGB encoding.
                    image::Rgba([1.2, 0.45, 0.08, 1.0])
                } else if ((x / 16) + (y / 16)).is_multiple_of(2) {
                    let t = x as f32 / w as f32;
                    image::Rgba([0.06 + t * 0.25, 0.22 + t * 0.35, 0.65, 1.0])
                } else {
                    image::Rgba([0.04, 0.08, 0.18, 1.0])
                };
                img.put_pixel(x, y, px);
            }
        }
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba32F(img)
            .write_to(&mut out, image::ImageFormat::OpenExr)
            .expect("encode sample OpenEXR");
        out.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::{
        ImageFormat, ImageInfo, PreviewKind, classify, decode_image, decoder_input, inspect_blob,
        probe_image,
    };

    /// 2×2 animated 2-frame JPEG XL codestream (frame 0 red, frame 1 blue).
    const JXL_ANIM_2FRAME_2X2: &[u8] = &[
        0xff, 0x0a, 0x08, 0x10, 0x41, 0x13, 0x00, 0x88, 0x09, 0x08, 0x00, 0x01, 0x00, 0x44, 0x00,
        0x4b, 0x12, 0xa5, 0x42, 0x85, 0x24, 0xd6, 0x68, 0x60, 0xfb, 0xc6, 0x07, 0x20, 0xc7, 0x7d,
        0xac, 0x03, 0x08, 0x00, 0x05, 0x00, 0x44, 0x00, 0x4b, 0x12, 0xa5, 0x42, 0x85, 0x24, 0xd6,
        0x68, 0x60, 0xfb, 0xc6, 0x07, 0x20, 0xc7, 0x7b, 0xac, 0x03,
    ];

    /// 2×2 lossless RGB JPEG XL codestream tagged with Display P3 primaries and sRGB TRC.
    const JXL_DISPLAY_P3_2X2: &[u8] = &[
        0xff, 0x0a, 0x08, 0x10, 0x10, 0x90, 0xc9, 0x8d, 0x08, 0x02, 0x01, 0x00, 0xd4, 0x02, 0x4b,
        0x18, 0x9b, 0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05,
        0x01, 0x00, 0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0xf9, 0x97, 0x7b, 0xfa,
        0x1e, 0x5a, 0x67, 0xef, 0x53, 0x55, 0x75, 0x6f, 0x92, 0x24, 0x09, 0x01, 0x75, 0x77, 0x77,
        0x77, 0x77, 0xf7, 0xff, 0xff, 0xff, 0x5b, 0xf5, 0x66, 0x66, 0x66, 0x66, 0xe0, 0xff, 0xfd,
        0x7b, 0xfe, 0x7b, 0x68, 0xcc, 0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40,
        0x55, 0x55, 0x55, 0x55, 0x55, 0xf5, 0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb,
        0xe1, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc, 0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24,
        0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5, 0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba,
        0xbb, 0xbb, 0xbb, 0xe1, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc, 0x39, 0xe7, 0x5a, 0xfb,
        0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5, 0xff, 0xff, 0xff,
        0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0x2f, 0x10, 0x05, 0x00, 0x87, 0xff, 0xb3, 0x72, 0x9c,
        0x71, 0xf4, 0x3f, 0x69, 0x87, 0xbf, 0xc3, 0xff, 0xe8, 0x7f, 0x8c, 0x47, 0x66, 0x08, 0x02,
    ];

    /// The start of a codestream like [`sample::JXL_RGB_3X2`] up to its frame, with an embedded
    /// profile of 4 KiB that is nearly all zeros, which take no bits.
    const JXL_HEAD_ICC_4_KIB: &[u8] = &[
        0xff, 0x0a, 0x08, 0x00, 0x04, 0x80, 0x10, 0x0e, 0x00, 0x03, 0x98, 0xff, 0xff, 0xff, 0xff,
        0xff, 0x00, 0x07, 0x1a, 0xe2, 0xd0, 0xf6, 0x3f, 0x5c, 0x00, 0xb7, 0xef, 0x01, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    /// The same with a profile of 256 MiB.
    const JXL_HEAD_ICC_256_MIB: &[u8] = &[
        0xff, 0x0a, 0x08, 0x00, 0x04, 0x80, 0x10, 0x0e, 0x00, 0x01, 0x02, 0x0c, 0x60, 0xfe, 0xff,
        0xff, 0xff, 0xff, 0x03, 0x1c, 0x68, 0x88, 0x43, 0xcb, 0xff, 0xff, 0xff, 0xcf, 0x07, 0x70,
        0xf9, 0xfe, 0xff, 0xff, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00,
    ];
    /// The same with a profile of 4 KiB and a preview frame as large as the file, 5 MiB.
    const JXL_HEAD_LONG: &[u8] = &[
        0xff, 0x0a, 0x08, 0x00, 0x04, 0x08, 0x13, 0x20, 0x24, 0x07, 0x80, 0x01, 0xcc, 0xff, 0xff,
        0xff, 0xff, 0x7f, 0x80, 0x03, 0x0d, 0x71, 0x68, 0xfb, 0x1f, 0x2e, 0x80, 0xdb, 0xf7, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x03, 0xf0, 0x3e,
    ];

    /// 2×2 lossless grayscale bare JPEG XL codestream.
    const JXL_GRAY_2X2: &[u8] = &[
        0xff, 0x0a, 0x08, 0x10, 0x10, 0x14, 0x37, 0x02, 0x08, 0x02, 0x01, 0x00, 0x9c, 0x02, 0x4b,
        0x18, 0x9b, 0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05,
        0x01, 0x00, 0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0x79, 0xe4, 0x9e, 0xbe,
        0xa0, 0x73, 0xef, 0xad, 0xaa, 0xaa, 0x7a, 0x49, 0x92, 0x24, 0x04, 0xd4, 0xdd, 0xdd, 0xdd,
        0xdd, 0xdd, 0x33, 0x33, 0xf3, 0xaa, 0xfe, 0xee, 0xee, 0xee, 0x2e, 0xfc, 0xbf, 0x7f, 0xcf,
        0x7f, 0x0f, 0x8d, 0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa,
        0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc,
        0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49,
        0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77,
        0x77, 0x37, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b,
        0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff, 0xff, 0x9f, 0x7b,
        0x5f, 0x77, 0x77, 0x77, 0xf7, 0x05, 0x80, 0x00, 0xf0, 0x50, 0x3d, 0x54, 0x0f, 0x15, 0x16,
        0x0c,
    ];

    fn bmff_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut full = Vec::with_capacity(4 + body.len());
        full.push(version);
        full.push((flags >> 16) as u8);
        full.push((flags >> 8) as u8);
        full.push(flags as u8);
        full.extend_from_slice(body);
        bmff_box(kind, &full)
    }

    fn wrap_jxl_container(codestream: &[u8]) -> Vec<u8> {
        let mut out = JXL_CONTAINER_SIG.to_vec();
        out.extend_from_slice(&bmff_box(b"ftyp", b"jxl \0\0\0\0jxl "));
        out.extend_from_slice(&bmff_box(b"jxlc", codestream));
        out
    }

    fn jxl_header_with_size(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = vec![0xffu8, 0x0a];
        let mut bit_pos = 0usize;
        let mut push = |val: u32, n: usize| {
            for i in 0..n {
                if bit_pos.is_multiple_of(8) {
                    bytes.push(0);
                }
                if (val >> i) & 1 != 0 {
                    let idx = 2 + bit_pos / 8;
                    bytes[idx] |= 1 << (bit_pos % 8);
                }
                bit_pos += 1;
            }
        };
        push(0, 1); // small = false
        push(2, 2); // u2s selector 2 => 18 bits
        push(h - 1, 18);
        push(0, 3); // ratio = 0 (explicit width)
        push(2, 2); // 18 bits
        push(w - 1, 18);
        bytes
    }

    fn jxl_3x2_with_orientation(orientation: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut bit_pos = 0usize;
        let mut push = |val: u32, n: usize| {
            for i in 0..n {
                if bit_pos.is_multiple_of(8) {
                    bytes.push(0);
                }
                if (val >> i) & 1 != 0 {
                    let idx = bit_pos / 8;
                    bytes[idx] |= 1 << (bit_pos % 8);
                }
                bit_pos += 1;
            }
        };
        push(0x0aff, 16); // JXL signature
        push(0, 1); // div8 = 0
        push(0, 2); // 9-bit height selector
        push(1, 9); // height = 2
        push(0, 3); // explicit width
        push(0, 2); // 9-bit width selector
        push(2, 9); // width = 3
        push(0, 1); // all_default = false
        push(1, 1); // extra_fields = true
        push(orientation - 1, 3);
        push(0, 1); // have_intrinsic_size = false
        push(0, 1); // have_preview = false
        push(0, 1); // have_animation = false
        push(0, 1); // float_sample = 0
        push(0, 2); // bits_per_sample = 8
        push(1, 1); // modular_16bit_buffers = true
        push(0, 2); // num_extra = 0
        push(0, 1); // xyb_encoded = false
        push(1, 1); // colour_encoding.all_default = true
        push(1, 1); // tone_mapping.all_default = true
        push(0, 2); // extensions = 0
        push(1, 1); // default_m = true
        bytes.extend_from_slice(&sample::JXL_RGB_3X2[6..]);
        bytes
    }

    fn av1_seq_hdr_reduced(w: u32, h: u32, high_bit_depth: bool, monochrome: bool) -> Vec<u8> {
        let mut bits = Vec::new();
        let mut push = |val: u32, n: u8| {
            for shift in (0..n).rev() {
                bits.push(((val >> shift) & 1) as u8);
            }
        };
        push(0, 3); // seq_profile = 0
        push(1, 1); // still_picture
        push(1, 1); // reduced_still_picture_header
        push(0, 5); // seq_level_idx
        let w_bits = (32 - (w - 1).leading_zeros()).max(1) as u8;
        let h_bits = (32 - (h - 1).leading_zeros()).max(1) as u8;
        push(u32::from(w_bits - 1), 4);
        push(u32::from(h_bits - 1), 4);
        push(w - 1, w_bits);
        push(h - 1, h_bits);
        push(0, 3);
        push(0, 3);
        push(u32::from(high_bit_depth), 1);
        push(u32::from(monochrome), 1);
        push(0, 1);
        push(0, 1);
        if !monochrome {
            push(0, 2);
            push(0, 1);
        }
        push(0, 1);
        push(1, 1);
        let mut payload = vec![0u8; bits.len().div_ceil(8)];
        for (i, &bit) in bits.iter().enumerate() {
            payload[i / 8] |= bit << (7 - (i % 8));
        }
        let mut obu = vec![(1u8 << 3) | 0x02, payload.len() as u8];
        obu.extend_from_slice(&payload);
        obu
    }

    fn build_synthetic_avif(
        ftyp_body: &[u8],
        ispe: (u32, u32),
        av1_payload: &[u8],
        transforms: &[(&[u8; 4], u8)],
    ) -> Vec<u8> {
        let ftyp = bmff_box(b"ftyp", ftyp_body);
        let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
        let mut infe1 = Vec::new();
        infe1.extend_from_slice(&1u16.to_be_bytes());
        infe1.extend_from_slice(&0u16.to_be_bytes());
        infe1.extend_from_slice(b"av01");
        infe1.push(0);
        let mut iinf_body = 1u16.to_be_bytes().to_vec();
        iinf_body.extend_from_slice(&full_box(b"infe", 2, 0, &infe1));
        let iinf = full_box(b"iinf", 0, 0, &iinf_body);

        let mut ispe_d = Vec::new();
        ispe_d.extend_from_slice(&ispe.0.to_be_bytes());
        ispe_d.extend_from_slice(&ispe.1.to_be_bytes());
        let mut ipco_body = full_box(b"ispe", 0, 0, &ispe_d);
        let mut assocs = vec![1u8];
        for (idx, &(kind, val)) in transforms.iter().enumerate() {
            ipco_body.extend_from_slice(&bmff_box(kind, &[val]));
            assocs.push(0x80 | ((idx + 2) as u8));
        }
        let ipco = bmff_box(b"ipco", &ipco_body);
        let mut ipma_body = Vec::new();
        ipma_body.extend_from_slice(&1u32.to_be_bytes());
        ipma_body.extend_from_slice(&1u16.to_be_bytes());
        ipma_body.push(assocs.len() as u8);
        ipma_body.extend_from_slice(&assocs);
        let ipma = full_box(b"ipma", 0, 0, &ipma_body);
        let iprp = bmff_box(b"iprp", &[ipco, ipma].concat());

        let build_iloc = |offset: u32| {
            let mut d = vec![0x44, 0x00];
            d.extend_from_slice(&1u16.to_be_bytes());
            d.extend_from_slice(&1u16.to_be_bytes());
            d.extend_from_slice(&0u16.to_be_bytes());
            d.extend_from_slice(&1u16.to_be_bytes());
            d.extend_from_slice(&offset.to_be_bytes());
            d.extend_from_slice(&(av1_payload.len() as u32).to_be_bytes());
            full_box(b"iloc", 0, 0, &d)
        };
        let placeholder = build_iloc(0);
        let mut meta_body = [pitm, iinf, iprp, placeholder.clone()].concat();
        let mdat_offset = (ftyp.len() + 12 + meta_body.len() + 8) as u32;
        meta_body.truncate(meta_body.len() - placeholder.len());
        meta_body.extend_from_slice(&build_iloc(mdat_offset));
        let meta = full_box(b"meta", 0, 0, &meta_body);
        let mdat = bmff_box(b"mdat", av1_payload);
        [ftyp, meta, mdat].concat()
    }

    fn build_exr_header(
        display: (i32, i32, i32, i32),
        data: (i32, i32, i32, i32),
        channels: &[(&str, i32)],
        flags: u32,
    ) -> Vec<u8> {
        let mut out = EXR_MAGIC.to_vec();
        out.extend_from_slice(&flags.to_le_bytes());
        let push_attr = |buf: &mut Vec<u8>, name: &str, kind: &str, val: &[u8]| {
            buf.extend_from_slice(name.as_bytes());
            buf.push(0);
            buf.extend_from_slice(kind.as_bytes());
            buf.push(0);
            buf.extend_from_slice(&(val.len() as i32).to_le_bytes());
            buf.extend_from_slice(val);
        };
        let mut chlist = Vec::new();
        for &(name, ptype) in channels {
            chlist.extend_from_slice(name.as_bytes());
            chlist.push(0);
            chlist.extend_from_slice(&ptype.to_le_bytes());
            chlist.extend_from_slice(&[0u8; 4]);
            chlist.extend_from_slice(&1i32.to_le_bytes());
            chlist.extend_from_slice(&1i32.to_le_bytes());
        }
        chlist.push(0);
        let box2i = |(x0, y0, x1, y1): (i32, i32, i32, i32)| {
            let mut b = [0u8; 16];
            b[0..4].copy_from_slice(&x0.to_le_bytes());
            b[4..8].copy_from_slice(&y0.to_le_bytes());
            b[8..12].copy_from_slice(&x1.to_le_bytes());
            b[12..16].copy_from_slice(&y1.to_le_bytes());
            b
        };
        push_attr(&mut out, "channels", "chlist", &chlist);
        push_attr(&mut out, "compression", "compression", &[0]);
        push_attr(&mut out, "dataWindow", "box2i", &box2i(data));
        push_attr(&mut out, "displayWindow", "box2i", &box2i(display));
        push_attr(&mut out, "lineOrder", "lineOrder", &[0]);
        push_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
        push_attr(&mut out, "screenWindowCenter", "v2f", &[0u8; 8]);
        push_attr(
            &mut out,
            "screenWindowWidth",
            "float",
            &1.0f32.to_le_bytes(),
        );
        out.push(0);
        out
    }

    #[test]
    fn sniffs_avif_jxl_and_exr_over_wrong_extensions() {
        let (exr, _) = sample::exr_pair();
        let jxl_container = wrap_jxl_container(sample::JXL_RGB_3X2);

        // Content wins over wrong or missing extensions.
        assert_eq!(
            classify("misnamed.png", Some(sample::AVIF_OLD)),
            Some(PreviewKind::Image(ImageFormat::Avif))
        );
        assert_eq!(
            classify("noext", Some(sample::AVIF_OLD)),
            Some(PreviewKind::Image(ImageFormat::Avif))
        );
        assert_eq!(
            classify("palette.jxl", Some(sample::JXL_RGB_3X2)),
            Some(PreviewKind::Image(ImageFormat::Jxl))
        );
        assert_eq!(
            classify("misnamed.jpg", Some(&jxl_container)),
            Some(PreviewKind::Image(ImageFormat::Jxl))
        );
        assert_eq!(
            classify("misnamed.png", Some(&exr)),
            Some(PreviewKind::Image(ImageFormat::Exr))
        );

        // Unloaded blobs fall back to extensions (case-insensitive).
        assert_eq!(
            classify("photo.AVIF", None),
            Some(PreviewKind::Image(ImageFormat::Avif))
        );
        assert_eq!(
            classify("photo.JXL", None),
            Some(PreviewKind::Image(ImageFormat::Jxl))
        );
        assert_eq!(
            classify("render.EXR", None),
            Some(PreviewKind::Image(ImageFormat::Exr))
        );

        // Non-AVIF ISO-BMFF (HEIC) is not AVIF, and the two bytes a bare JPEG XL codestream
        // starts with are not enough to call a file of another name one.
        let heic_ftyp = bmff_box(b"ftyp", b"heic\0\0\0\0mif1heic");
        assert_eq!(classify("photo.bin", Some(&heic_ftyp)), None);
        assert_eq!(classify("raw.bin", Some(&[0xff, 0x0a])), None);
        assert_eq!(classify("raw.bin", Some(sample::JXL_RGB_3X2)), None);
    }

    #[test]
    fn probes_and_decodes_jxl_bare_container_animated_and_wide_gamut() {
        // Bare lossless RGB 3×2.
        let info = probe_image(sample::JXL_RGB_3X2, ImageFormat::Jxl).unwrap();
        assert_eq!(
            info,
            ImageInfo {
                format: ImageFormat::Jxl,
                width: 3,
                height: 2,
            }
        );
        let decoded = decode_image("a.jxl", sample::JXL_RGB_3X2, 64, 64).unwrap();
        assert_eq!((decoded.width, decoded.height), (3, 2));
        assert_eq!(&decoded.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&decoded.rgba[8..12], &[0, 0, 255, 255]);

        // ISO-BMFF container JXL.
        let container = wrap_jxl_container(sample::JXL_RGB_3X2);
        let decoded_box = decode_image("box.jxl", &container, 64, 64).unwrap();
        assert_eq!(decoded_box.rgba, decoded.rgba);

        // Straight-alpha RGBA 2×2.
        let rgba = decode_image("alpha.jxl", sample::JXL_RGBA_2X2, 64, 64).unwrap();
        assert_eq!((rgba.width, rgba.height), (2, 2));
        assert_eq!(&rgba.rgba[0..4], &[200, 100, 50, 128]);
        assert_eq!(&rgba.rgba[4..8], &[0, 0, 0, 0]);

        // Grayscale 2×2.
        let gray = decode_image("gray.jxl", JXL_GRAY_2X2, 64, 64).unwrap();
        assert_eq!((gray.width, gray.height), (2, 2));
        assert_eq!(&gray.rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&gray.rgba[12..16], &[255, 255, 255, 255]);

        // Animated 2-frame JXL decodes frame 0 (red).
        let anim = decode_image("anim.jxl", JXL_ANIM_2FRAME_2X2, 64, 64).unwrap();
        assert_eq!((anim.width, anim.height), (2, 2));
        assert!(anim.rgba[0] > 200 && anim.rgba[2] < 50, "{:?}", anim.rgba);

        // Display P3 converts via moxcms without failing.
        let p3 = decode_image("p3.jxl", JXL_DISPLAY_P3_2X2, 64, 64).unwrap();
        assert_eq!((p3.width, p3.height), (2, 2));

        // JXL orientation (6 = Rotate90 CW) is applied in both `probe_image` and `decode_image`,
        // and carries through into `image_diff::compare_images`.
        let rotated_jxl = jxl_3x2_with_orientation(6);
        let rot_info = probe_image(&rotated_jxl, ImageFormat::Jxl).unwrap();
        assert_eq!((rot_info.width, rot_info.height), (2, 3));
        let rot_decoded = decode_image("rot.jxl", &rotated_jxl, 64, 64).unwrap();
        assert_eq!((rot_decoded.width, rot_decoded.height), (2, 3));
        let diff =
            crate::image_diff::compare_images("a.jxl", sample::JXL_RGB_3X2, "a.jxl", &rotated_jxl)
                .unwrap();
        assert_eq!(diff.stats.old_size, (3, 2));
        assert_eq!(diff.stats.new_size, (2, 3));
        assert!(diff.stats.differing > 0);

        // Oversized JXL fails from the header without decoding pixels.
        let huge = jxl_header_with_size(9000, 1);
        let preview = inspect_blob("huge.jxl", Some(&huge), huge.len() as u64, false).unwrap();
        assert!(!preview.is_available());
        assert!(preview.unavailable.unwrap().contains("8192 px per side"));
        assert!(decode_image("huge.jxl", &huge, 64, 64).is_err());

        // Truncated & malformed JXL fail cleanly.
        assert!(probe_image(&[0xff, 0x0a], ImageFormat::Jxl).is_err());
        assert!(decode_image("bad.jxl", b"\0not a jxl\0", 64, 64).is_err());
    }

    #[test]
    fn probes_and_decodes_exr_with_linear_to_srgb_and_caps() {
        let (exr_old, _) = sample::exr_pair();
        let preview =
            inspect_blob("render.exr", Some(&exr_old), exr_old.len() as u64, false).unwrap();
        assert!(preview.is_available(), "{:?}", preview.unavailable);
        assert_eq!(
            preview.image,
            Some(ImageInfo {
                format: ImageFormat::Exr,
                width: 128,
                height: 96,
            })
        );
        assert!(preview.describe().starts_with("OpenEXR image · 128×96 · "));

        // Verify linear-to-sRGB encoding, [0, 1] clamping, and NaN/Inf safety on exact pixels.
        let mut hdr = image::Rgba32FImage::new(4, 1);
        hdr.put_pixel(0, 0, image::Rgba([0.0, 0.5, 1.0, 0.5]));
        hdr.put_pixel(1, 0, image::Rgba([-0.5, 4.0, 0.25, 2.0]));
        hdr.put_pixel(
            2,
            0,
            image::Rgba([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN]),
        );
        hdr.put_pixel(3, 0, image::Rgba([0.002, 0.0, 1.0, -1.0]));
        let mut raw_exr = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba32F(hdr)
            .write_to(&mut raw_exr, image::ImageFormat::OpenExr)
            .unwrap();
        let decoded = decode_image("hdr.exr", raw_exr.get_ref(), 64, 64).unwrap();
        assert_eq!((decoded.width, decoded.height), (4, 1));
        // The stored colours are multiplied with alpha: 0.5 at alpha 0.5 is full green.
        assert_eq!(&decoded.rgba[0..4], &[0, 255, 255, 128]);
        assert_eq!(&decoded.rgba[4..8], &[0, 255, 137, 255]);
        assert_eq!(&decoded.rgba[8..12], &[0, 0, 0, 0]);
        assert_eq!(&decoded.rgba[12..16], &[7, 0, 255, 0]);

        // Hostile EXR: small displayWindow hiding an oversized dataWindow fails preflight.
        let spoofed = build_exr_header(
            (0, 0, 15, 15),
            (0, 0, 16_383, 16_383),
            &[("A", 1), ("B", 1), ("G", 1), ("R", 1)],
            2,
        );
        let preview =
            inspect_blob("spoofed.exr", Some(&spoofed), spoofed.len() as u64, false).unwrap();
        assert!(!preview.is_available());
        assert!(decode_image("spoofed.exr", &spoofed, 64, 64).is_err());

        // Allocation cap: 4097×4097 RGBA32F (16.8 MP <= 24 MP, but 268.5 MiB > 256 MiB).
        let over_alloc = build_exr_header(
            (0, 0, 4096, 4096),
            (0, 0, 4096, 4096),
            &[("A", 2), ("B", 2), ("G", 2), ("R", 2)],
            2,
        );
        let preview = inspect_blob(
            "overalloc.exr",
            Some(&over_alloc),
            over_alloc.len() as u64,
            false,
        )
        .unwrap();
        assert!(
            preview
                .unavailable
                .as_deref()
                .is_some_and(|r| r.contains("256.0 MiB")),
            "{:?}",
            preview.unavailable
        );

        // Deep EXR and non-RGB EXR fail cleanly.
        let deep = build_exr_header(
            (0, 0, 7, 7),
            (0, 0, 7, 7),
            &[("B", 1), ("G", 1), ("R", 1)],
            2 | 0x0800,
        );
        assert!(probe_image(&deep, ImageFormat::Exr).is_err());
        let luma_only = build_exr_header((0, 0, 7, 7), (0, 0, 7, 7), &[("Y", 1)], 2);
        assert!(probe_image(&luma_only, ImageFormat::Exr).is_err());
        assert!(probe_image(b"\x76\x2f\x31\x01", ImageFormat::Exr).is_err());
    }

    #[test]
    fn probes_avif_stills_with_orientation_and_rejects_animated_and_hostile_inputs() {
        // Real 128×96 AVIF still.
        let preview = inspect_blob(
            "banner.avif",
            Some(sample::AVIF_OLD),
            sample::AVIF_OLD.len() as u64,
            false,
        )
        .unwrap();
        assert!(preview.is_available(), "{:?}", preview.unavailable);
        assert_eq!(
            preview.image,
            Some(ImageInfo {
                format: ImageFormat::Avif,
                width: 128,
                height: 96,
            })
        );
        assert!(preview.describe().starts_with("AVIF image · 128×96 · "));

        let alpha = probe_image(sample::AVIF_ALPHA, ImageFormat::Avif).unwrap();
        assert_eq!((alpha.width, alpha.height), (64, 64));

        // Core `decode_image` declines AVIF cleanly (GUI decodes AVIF via Rune).
        let err = decode_image("banner.avif", sample::AVIF_OLD, 64, 64).unwrap_err();
        assert!(err.contains("AVIF"), "{err}");

        // `irot` 90° CCW swaps width and height.
        let seq = av1_seq_hdr_reduced(12, 6, false, false);
        let rotated = build_synthetic_avif(b"avif\0\0\0\0mif1avif", (12, 6), &seq, &[(b"irot", 1)]);
        let info = probe_image(&rotated, ImageFormat::Avif).unwrap();
        assert_eq!((info.width, info.height), (6, 12));

        let mirrored =
            build_synthetic_avif(b"avif\0\0\0\0mif1avif", (12, 6), &seq, &[(b"imir", 1)]);
        let info = probe_image(&mirrored, ImageFormat::Avif).unwrap();
        assert_eq!((info.width, info.height), (12, 6));

        // A picture stored as a grid of tiles keeps its size and says why it is not drawn.
        let mut tiled = sample::AVIF_OLD.to_vec();
        let infe = tiled.windows(4).position(|w| w == b"infe").unwrap();
        let kind = infe + tiled[infe..].windows(4).position(|w| w == b"av01").unwrap();
        tiled[kind..kind + 4].copy_from_slice(b"grid");
        let p = inspect_blob("photo.avif", Some(&tiled), tiled.len() as u64, false).unwrap();
        assert_eq!(
            p.unavailable.as_deref(),
            Some("tiled AVIF images are not supported")
        );
        assert_eq!(p.image.map(|i| (i.width, i.height)), Some((128, 96)));

        let other_brand = build_synthetic_avif(b"mif1\0\0\0\0mif1avif", (12, 6), &seq, &[]);
        assert_eq!(
            probe_image(&other_brand, ImageFormat::Avif).unwrap_err(),
            "AVIF files that do not name avif as their main brand are not supported"
        );

        // Animated AVIF (`avis` major or compatible brand) is rejected cleanly.
        let avis_major = build_synthetic_avif(b"avis\0\0\0\0mif1avis", (12, 6), &seq, &[]);
        let err = probe_image(&avis_major, ImageFormat::Avif).unwrap_err();
        assert!(err.contains("animated AVIF"), "{err}");
        let avis_compat = build_synthetic_avif(b"avif\0\0\0\0avisavif", (12, 6), &seq, &[]);
        let err = probe_image(&avis_compat, ImageFormat::Avif).unwrap_err();
        assert!(err.contains("animated AVIF"), "{err}");

        // Oversized `ispe` and spoofed tiny `ispe` hiding huge AV1 sequence header fail caps.
        let oversized_ispe = build_synthetic_avif(b"avif\0\0\0\0mif1avif", (9000, 1), &seq, &[]);
        let p = inspect_blob(
            "wide.avif",
            Some(&oversized_ispe),
            oversized_ispe.len() as u64,
            false,
        )
        .unwrap();
        assert!(
            p.unavailable
                .as_deref()
                .is_some_and(|r| r.contains("8192 px per side")),
            "{:?}",
            p.unavailable
        );

        let huge_seq = av1_seq_hdr_reduced(16_384, 16_384, false, false);
        let spoofed = build_synthetic_avif(b"avif\0\0\0\0mif1avif", (16, 16), &huge_seq, &[]);
        let p = inspect_blob("spoofed.avif", Some(&spoofed), spoofed.len() as u64, false).unwrap();
        assert!(!p.is_available());

        // Malformed / truncated AVIF fails cleanly without panicking.
        assert!(probe_image(b"", ImageFormat::Avif).is_err());
        assert!(probe_image(b"\0\0\0\x10ftypavif", ImageFormat::Avif).is_err());
    }

    /// Encodes an OpenEXR file whose channels each hold one value, at `position` in a display
    /// window of `display` pixels.
    fn exr_file(
        size: (usize, usize),
        display: (usize, usize),
        position: (i32, i32),
        channels: &[(String, f32)],
        compression: exr::prelude::Compression,
        blocks: exr::prelude::Blocks,
    ) -> Vec<u8> {
        use exr::prelude::*;
        let channels = channels
            .iter()
            .map(|(name, value)| {
                let samples = FlatSamples::F32(vec![*value; size.0 * size.1]);
                AnyChannel::new(name.as_str(), samples)
            })
            .collect();
        let layer = Layer::new(
            size,
            LayerAttributes::named("main").with_position(Vec2(position.0, position.1)),
            Encoding {
                compression,
                blocks,
                line_order: LineOrder::Increasing,
            },
            AnyChannels::sort(channels),
        );
        let attributes = ImageAttributes::new(IntegerBounds::new((0, 0), display));
        let mut out = Cursor::new(Vec::new());
        Image::new(attributes, layer)
            .write()
            .non_parallel()
            .to_buffered(&mut out)
            .unwrap();
        out.into_inner()
    }

    fn named(channels: &[(&str, f32)]) -> Vec<(String, f32)> {
        channels.iter().map(|&(n, v)| (n.to_string(), v)).collect()
    }

    #[test]
    fn exr_data_window_is_placed_in_the_display_window() {
        use exr::prelude::{Blocks, Compression};
        // 2×2 pixels at 3,1 of a 4×3 picture: one column lies outside it.
        let rgb = named(&[("B", 0.0), ("G", 1.0), ("R", 0.0)]);
        let file = exr_file(
            (2, 2),
            (4, 3),
            (3, 1),
            &rgb,
            Compression::ZIP16,
            Blocks::ScanLines,
        );
        let decoded = decode_exr(&file).unwrap();
        assert_eq!(decoded.dimensions(), (4, 3));
        for (x, y, px) in decoded.enumerate_pixels() {
            let inside = x == 3 && y >= 1;
            let want = if inside {
                [0, 255, 0, 255]
            } else {
                [0, 0, 0, 255]
            };
            assert_eq!(px.0, want, "{x},{y}");
        }

        // With an alpha channel the rest is transparent; a negative offset cuts the other side.
        let rgba = named(&[("A", 0.5), ("B", 0.0), ("G", 0.0), ("R", 0.25)]);
        let tiles = Blocks::Tiles(exr::prelude::Vec2(2, 2));
        let file = exr_file((3, 3), (4, 3), (-1, 0), &rgba, Compression::RLE, tiles);
        let decoded = decode_exr(&file).unwrap();
        assert_eq!(decoded.get_pixel(0, 0).0, [188, 0, 0, 128]);
        assert_eq!(decoded.get_pixel(1, 2).0, [188, 0, 0, 128]);
        assert_eq!(decoded.get_pixel(2, 0).0, [0, 0, 0, 0]);
    }

    #[test]
    fn exr_memory_counts_every_channel_of_a_block() {
        use exr::prelude::{Blocks, Compression, Vec2};
        let mut channels = named(&[("B", 0.0), ("G", 0.5), ("R", 1.0)]);
        channels.extend((0..61).map(|i| (format!("extra{i:02}"), 0.0)));

        // The drawn channels alone are 3 MiB as floats; one tile of all 64 is 64 MiB.
        let one_tile = Blocks::Tiles(Vec2(512, 512));
        let small = exr_file(
            (512, 512),
            (512, 512),
            (0, 0),
            &channels,
            Compression::ZIP16,
            one_tile,
        );
        let refused = "decoding this OpenEXR image needs more than 256.0 MiB of memory";
        let p = inspect_blob("passes.exr", Some(&small), small.len() as u64, false).unwrap();
        assert_eq!(p.unavailable.as_deref(), Some(refused));
        assert_eq!(decode_exr(&small).unwrap_err(), refused);

        // The same channels in small blocks fit.
        let blocks = Blocks::Tiles(Vec2(64, 64));
        let file = exr_file(
            (512, 512),
            (512, 512),
            (0, 0),
            &channels,
            Compression::ZIP16,
            blocks,
        );
        assert_eq!(
            decode_exr(&file).unwrap().get_pixel(9, 9).0,
            [255, 188, 0, 255]
        );

        // Small blocks of very many pixels and channels are a limit of their own.
        let names: Vec<String> = (0..200).map(|i| format!("extra{i:03}")).collect();
        let mut list = vec![("B", 2), ("G", 2), ("R", 2)];
        list.extend(names.iter().map(|n| (n.as_str(), 2)));
        let window = (0, 0, 2047, 2047);
        let header = build_exr_header(window, window, &list, 2);
        let p = inspect_blob("many.exr", Some(&header), header.len() as u64, false).unwrap();
        assert_eq!(
            p.unavailable.as_deref(),
            Some("the channels of this OpenEXR image unpack to more than 2.0 GiB")
        );
    }

    #[test]
    fn exr_blocks_that_declare_their_own_size_are_refused() {
        use exr::prelude::{Blocks, Compression};
        let rgb = named(&[("B", 0.0), ("G", 0.5), ("R", 1.0)]);
        for compression in [Compression::DWAA(None), Compression::DWAB(None)] {
            let file = exr_file((8, 8), (8, 8), (0, 0), &rgb, compression, Blocks::ScanLines);
            let p = inspect_blob("dwa.exr", Some(&file), file.len() as u64, false).unwrap();
            let reason = "OpenEXR images with DWAA or DWAB compression are not supported";
            assert_eq!(p.unavailable.as_deref(), Some(reason));
            assert_eq!(p.image.map(|i| (i.width, i.height)), Some((8, 8)));
            assert_eq!(decode_exr(&file).unwrap_err(), reason);
        }

        let window = (0, 0, 7, 7);
        let mut header = build_exr_header(window, window, &[("B", 1), ("G", 1), ("R", 1)], 2);
        let name = b"compression\0compression\0";
        let at = header.windows(name.len()).position(|w| w == name).unwrap() + name.len() + 4;
        header[at] = 200;
        assert_eq!(
            probe_exr(&header).unwrap().extra_cap_reason.as_deref(),
            Some("the compression of this OpenEXR image is not supported")
        );
    }

    #[test]
    fn avif_channel_count_is_capped() {
        let mut file = sample::AVIF_ALPHA.to_vec();
        let pixi = file.windows(4).position(|w| w == b"pixi").unwrap();
        file[pixi + 8] = 17;
        assert!(
            probe_avif(&file).unwrap_err().contains("channel count"),
            "refused before avif-parse reads it"
        );
    }

    #[test]
    fn jxl_declared_profile_size_is_checked_before_decoding() {
        let file = |head: &[u8]| [head, &sample::JXL_RGB_3X2[6..]].concat();
        let small = file(JXL_HEAD_ICC_4_KIB);
        assert_eq!(check_jxl_icc(&small).unwrap(), None);
        assert_eq!(decode_jxl(&small).unwrap().dimensions(), (3, 2));

        let reason = "the color profile of this JPEG XL image is larger than 4.0 MiB";
        let large = file(JXL_HEAD_ICC_256_MIB);
        for file in [wrap_jxl_container(&large), large] {
            let p = inspect_blob("icc.jxl", Some(&file), file.len() as u64, false).unwrap();
            assert_eq!(p.unavailable.as_deref(), Some(reason));
            assert_eq!(p.image.map(|i| (i.width, i.height)), Some((3, 2)));
            assert_eq!(decode_jxl(&file).unwrap_err(), reason);
        }
    }

    #[test]
    fn jxl_header_length_is_capped() {
        let mut file = JXL_HEAD_LONG.to_vec();
        file.resize(5 * 1024 * 1024, 0);
        let error = probe_jxl(&file).unwrap_err();
        assert!(error.contains("header is larger than 4.0 MiB"), "{error}");
    }

    #[test]
    fn jxl_container_is_reduced_to_its_codestream() {
        // Two parts of the codestream between a compressed metadata box and one that would hold
        // what it takes to write the original JPEG file again, neither of them readable.
        let (first, rest) = sample::JXL_RGB_3X2.split_at(20);
        let mut file = JXL_CONTAINER_SIG.to_vec();
        file.extend_from_slice(&bmff_box(b"ftyp", b"jxl \0\0\0\0jxl "));
        file.extend_from_slice(&bmff_box(b"brob", b"Exif\xff\xff\xff\xff"));
        file.extend_from_slice(&bmff_box(b"jxlp", &[&[0, 0, 0, 0], first].concat()));
        file.extend_from_slice(&bmff_box(b"jbrd", b"\xff\xff\xff\xff"));
        file.extend_from_slice(&bmff_box(b"jxlp", &[&[0x80, 0, 0, 1], rest].concat()));

        let info = inspect_blob("a.jxl", Some(&file), file.len() as u64, false).unwrap();
        assert!(info.is_available(), "{:?}", info.unavailable);
        let bare = sample::JXL_RGB_3X2.to_vec();
        assert_eq!(decode_jxl(&file), decode_jxl(&bare));
        assert_eq!(decoder_input(&info, file), bare);
        assert_eq!(decoder_input(&info, bare.clone()), bare);

        // A container inside a container is not a codestream.
        let nested = wrap_jxl_container(&wrap_jxl_container(&bare));
        assert!(jxl_codestream(&nested).is_err());
    }

    #[test]
    fn exr_rle_memory_counts_what_the_compressed_bytes_can_unpack_to() {
        use exr::prelude::{Blocks, Compression, Vec2};
        let rgb = named(&[("B", 0.0), ("G", 0.0), ("R", 0.0)]);
        let refused = "decoding this OpenEXR image needs more than 256.0 MiB of memory";
        // One whole tile, and one the data window cuts to a few pixels.
        for side in [1024, 8] {
            let size = (side, side);
            let file =
                |compression, blocks| exr_file(size, size, (0, 0), &rgb, compression, blocks);
            let tile = Blocks::Tiles(Vec2(1024, 1024));
            let mut rle = file(Compression::RLE, tile);
            assert_eq!(probe_exr(&rle).unwrap().extra_cap_reason, None);
            assert!(decode_exr(&rle).is_ok());
            rle.resize(4 * 1024 * 1024, 0);
            assert_eq!(
                probe_exr(&rle).unwrap().extra_cap_reason.as_deref(),
                Some(refused)
            );
            // Scan lines are small blocks, and ZIP stops at the size the header gives.
            for mut fits in [
                file(Compression::RLE, Blocks::ScanLines),
                file(Compression::ZIP16, tile),
            ] {
                fits.resize(4 * 1024 * 1024, 0);
                assert_eq!(probe_exr(&fits).unwrap().extra_cap_reason, None);
            }
        }
    }

    #[test]
    fn jxl_memory_limit_is_named_instead_of_a_byte_count() {
        assert_eq!(
            jxl_failure("failed to allocate 100663296 byte(s)"),
            "decoding this JPEG XL image needs more than 256.0 MiB of memory"
        );
        assert_eq!(
            jxl_failure("no complete frame decoded"),
            "could not decode JPEG XL image: no complete frame decoded"
        );
    }

    #[test]
    fn avif_iloc_extents_are_capped() {
        // `entries` items that all name the primary item, with one extent each.
        let iloc = |entries: usize| {
            let mut d = vec![0, 0, 0, 0, 0x44, 0x00];
            d.extend_from_slice(&(entries as u16).to_be_bytes());
            for _ in 0..entries {
                d.extend_from_slice(&[0, 1, 0, 0, 0, 1]);
                d.extend_from_slice(&[0, 0, 0, 8, 0, 0, 0, 1]);
            }
            d
        };
        let (primary, alpha) = parse_avif_iloc(&iloc(MAX_AVIF_EXTENTS), 1, None).unwrap();
        assert_eq!((primary.len(), alpha.len()), (MAX_AVIF_EXTENTS, 0));
        let err = parse_avif_iloc(&iloc(MAX_AVIF_EXTENTS + 1), 1, None)
            .err()
            .unwrap();
        assert!(err.contains("exceeds limit"), "{err}");
    }
}
