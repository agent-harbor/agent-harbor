// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `AHCF` v1 binary frame chunk codec and `O(log K)` keyframe/delta seeker.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §4.4.
//!
//! # Wire Layout (little-endian, uncompressed inner payload)
//!
//! ```text
//! Header (32 bytes):
//!   magic: [u8; 4] = b"AHCF"
//!   version: u16 = 1
//!   flags: u16 (bit 0 = has_med_lod_raster, bit 1 = utf8_grapheme_pool)
//!   base_ts_ms: u64
//!   keyframe_count: u32
//!   delta_count: u32
//!   index_table_offset: u32       (= 32)
//!   grapheme_pool_offset: u32     (byte offset right after the frame stream)
//!
//! Keyframe Offset Table (keyframe_count × 12 bytes, at index_table_offset):
//!   [ { rel_ts_ms: u32, payload_offset: u32, first_delta_idx: u32 } ... ]
//!
//! Frame Stream (starting at 32 + keyframe_count * 12):
//!   Keyframe Frame:
//!     kind: u8 = 0x01
//!     rel_ts_ms: u32
//!     cols: u16, rows: u16
//!     cursor_col: u16, cursor_row: u16
//!     cursor_flags: u8   (bit 0 = visible, bits 1..3 = style)
//!     mode_flags: u8     (bit 0 = alternate_screen)
//!     rle_cell_stream: 4 planar PackBits-RLE streams for cols*rows cells:
//!       codepoints (u32), fg_rgba (u32), bg_rgba (u32), attrs (u8)
//!     med_lod_raster (present iff header.flags & FLAG_HAS_MED_LOD_RASTER != 0):
//!       block_count = cols.div_ceil(2) * rows
//!       coverage_nibbles: [u8; block_count.div_ceil(2)] (low nibble = even block, high = odd)
//!       rgb565: [u16; block_count]
//!
//!   Sparse Delta Frame:
//!     kind: u8 = 0x02
//!     rel_ts_ms: u32
//!     cursor_col: u16, cursor_row: u16, cursor_flags: u8
//!     scroll_up_lines: u16
//!     dirty_row_count: u16
//!     For each dirty row:
//!       row_idx: u16, span_count: u16
//!       For each span:
//!         start_col: u16, len: u16
//!         4 planar PackBits-RLE streams for `len` cells
//!
//! UTF-8 Grapheme Pool (at grapheme_pool_offset):
//!   count: u32
//!   [ { byte_len: u16, utf8_bytes: [u8; byte_len] } ... ]
//! ```
//!
//! # Planar PackBits-RLE Encoding
//!
//! Each plane encoding `N` elements of type `T` (`u32` or `u8`) consists of
//! packets until exactly `N` elements have been decoded:
//! - Control byte `ctrl: u8`:
//!   - If `ctrl & 0x80 != 0`: repeat run of `count = (ctrl & 0x7F) + 1` (1..=128)
//!     copies of the single value `T` immediately following.
//!   - If `ctrl & 0x80 == 0`: literal run of `count = ctrl + 1` (1..=128)
//!     distinct values `[T; count]` immediately following.

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Write};

use byteorder::{ByteOrder, LittleEndian, ReadBytesExt, WriteBytesExt};
use flate2::Compression as GzCompression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::manifest::CompressionKind;

/// Magic bytes for an `AHCF` frame chunk payload.
pub const AHCF_MAGIC: [u8; 4] = *b"AHCF";

/// Current `AHCF` format version.
pub const AHCF_VERSION: u16 = 1;

/// Fixed `AHCF` header size in bytes.
pub const AHCF_HEADER_SIZE: usize = 32;

/// Header flag: keyframes include pre-computed Medium-LOD rasters.
pub const FLAG_HAS_MED_LOD_RASTER: u16 = 1 << 0;

/// Header flag: chunk includes a UTF-8 grapheme pool (always present at
/// `grapheme_pool_offset`; this bit indicates non-empty pool entries).
pub const FLAG_HAS_GRAPHEME_POOL: u16 = 1 << 1;

/// Frame kind tag: full screen keyframe.
pub const FRAME_KIND_KEYFRAME: u8 = 0x01;

/// Frame kind tag: sparse row delta.
pub const FRAME_KIND_DELTA: u8 = 0x02;

/// Bit 31 set in `codepoint_or_pool_id` marks an index into the UTF-8 grapheme pool.
pub const GRAPHEME_POOL_BIT: u32 = 0x8000_0000;

/// Cell attribute bitflags stored in `PackedCell::attrs`.
pub mod cell_attrs {
    pub const BOLD: u8 = 1 << 0;
    pub const DIM: u8 = 1 << 1;
    pub const ITALIC: u8 = 1 << 2;
    pub const UNDERLINE: u8 = 1 << 3;
    pub const INVERSE: u8 = 1 << 4;
    pub const WIDE: u8 = 1 << 5;
    pub const WIDE_CONTINUATION: u8 = 1 << 6;
}

/// Cursor flag bits stored in `cursor_flags`.
pub mod cursor_flags {
    pub const VISIBLE: u8 = 1 << 0;
    pub const STYLE_BLOCK: u8 = 0 << 1;
    pub const STYLE_UNDERLINE: u8 = 1 << 1;
    pub const STYLE_BAR: u8 = 2 << 1;
}

/// Terminal mode bits stored in `mode_flags`.
pub mod mode_flags {
    pub const ALTERNATE_SCREEN: u8 = 1 << 0;
}

/// A single terminal cell in the packed `AHCF` representation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct PackedCell {
    /// Unicode scalar value (`0` = empty/unwritten cell, `0x20` = space), OR
    /// `GRAPHEME_POOL_BIT | pool_idx` when the cell holds a multi-codepoint cluster.
    pub codepoint_or_pool_id: u32,
    /// `0xAABBGGRR`; `alpha == 0` means theme default foreground.
    pub fg_rgba: u32,
    /// `0xAABBGGRR`; `alpha == 0` means theme default background.
    pub bg_rgba: u32,
    /// SGR & width bitflags (see [`cell_attrs`]).
    pub attrs: u8,
}

impl PackedCell {
    /// Empty default terminal cell (no contents, theme fg/bg, no attributes).
    pub const EMPTY: Self = Self {
        codepoint_or_pool_id: 0,
        fg_rgba: 0,
        bg_rgba: 0,
        attrs: 0,
    };

    /// Whether this cell carries visible glyph ink (not empty, not blank space, not wide continuation).
    #[inline]
    pub fn has_ink(self) -> bool {
        if self.attrs & cell_attrs::WIDE_CONTINUATION != 0 {
            return false;
        }
        self.codepoint_or_pool_id != 0 && self.codepoint_or_pool_id != (' ' as u32)
    }
}

/// Compact pre-computed Medium-LOD syntax raster (`cols.div_ceil(2) × rows`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MedLodRaster {
    pub raster_cols: u16,
    pub raster_rows: u16,
    /// 4-bit ink coverage (`0..=15`) per 2-cell block, packed two nibbles per byte
    /// (low nibble = even block index, high nibble = odd block index).
    pub coverage_nibbles: Vec<u8>,
    /// Dominant RGB565 color per 2-cell block.
    pub rgb565: Vec<u16>,
}

impl MedLodRaster {
    /// Compute the Medium-LOD raster directly from a [`ScreenGrid`].
    pub fn from_grid(grid: &ScreenGrid) -> Self {
        let raster_cols = grid.cols.div_ceil(2);
        let raster_rows = grid.rows;
        let block_count = usize::from(raster_cols) * usize::from(raster_rows);
        let mut coverage_nibbles = vec![0u8; block_count.div_ceil(2)];
        let mut rgb565 = vec![0u16; block_count];

        for row in 0..usize::from(grid.rows) {
            let row_off = row * usize::from(grid.cols);
            let r_row_off = row * usize::from(raster_cols);
            for bx in 0..usize::from(raster_cols) {
                let c0 = bx * 2;
                let c1 = (c0 + 1).min(usize::from(grid.cols) - 1);
                let cell0 = grid.cells[row_off + c0];
                let cell1 = if c1 != c0 {
                    grid.cells[row_off + c1]
                } else {
                    PackedCell::EMPTY
                };

                let (cov, color) = rasterize_block(cell0, cell1);
                let idx = r_row_off + bx;
                if idx & 1 == 0 {
                    coverage_nibbles[idx >> 1] |= cov & 0x0F;
                } else {
                    coverage_nibbles[idx >> 1] |= (cov & 0x0F) << 4;
                }
                rgb565[idx] = color;
            }
        }

        Self {
            raster_cols,
            raster_rows,
            coverage_nibbles,
            rgb565,
        }
    }

    /// Read 4-bit coverage (`0..=15`) for block `(row, bx)`.
    #[inline]
    pub fn coverage_at(&self, row: u16, bx: u16) -> u8 {
        let idx = usize::from(row) * usize::from(self.raster_cols) + usize::from(bx);
        let byte = self.coverage_nibbles[idx >> 1];
        if idx & 1 == 0 { byte & 0x0F } else { byte >> 4 }
    }

    fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        w.write_all(&self.coverage_nibbles)?;
        for &c in &self.rgb565 {
            w.write_u16::<LittleEndian>(c)?;
        }
        Ok(())
    }

    fn read_from<R: Read>(mut r: R, cols: u16, rows: u16) -> io::Result<Self> {
        let raster_cols = cols.div_ceil(2);
        let raster_rows = rows;
        let block_count = usize::from(raster_cols) * usize::from(raster_rows);
        let mut coverage_nibbles = vec![0u8; block_count.div_ceil(2)];
        r.read_exact(&mut coverage_nibbles)?;
        let mut rgb565 = vec![0u16; block_count];
        for slot in &mut rgb565 {
            *slot = r.read_u16::<LittleEndian>()?;
        }
        Ok(Self {
            raster_cols,
            raster_rows,
            coverage_nibbles,
            rgb565,
        })
    }

    fn read_from_slice(slice: &[u8], cols: u16, rows: u16) -> io::Result<Self> {
        let raster_cols = cols.div_ceil(2);
        let raster_rows = rows;
        let block_count = usize::from(raster_cols) * usize::from(raster_rows);
        let cov_len = block_count.div_ceil(2);
        let rgb_len = block_count * 2;
        if slice.len() < cov_len + rgb_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated med_lod_raster slice",
            ));
        }
        let coverage_nibbles = slice[..cov_len].to_vec();
        let rgb_bytes = &slice[cov_len..cov_len + rgb_len];
        let mut rgb565 = vec![0u16; block_count];
        LittleEndian::read_u16_into(rgb_bytes, &mut rgb565);
        Ok(Self {
            raster_cols,
            raster_rows,
            coverage_nibbles,
            rgb565,
        })
    }
}

/// Default theme light foreground RGB used for Medium-LOD syntax bars when a
/// visible glyph uses `Color::Default`.
const DEFAULT_FG_RGB565: u16 = pack_rgb565(184, 196, 216);

#[inline]
const fn pack_rgb565(r: u8, g: u8, b: u8) -> u16 {
    (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3)
}

#[inline]
fn rgba_to_rgb565(rgba: u32) -> u16 {
    let r = (rgba & 0xFF) as u8;
    let g = ((rgba >> 8) & 0xFF) as u8;
    let b = ((rgba >> 16) & 0xFF) as u8;
    pack_rgb565(r, g, b)
}

fn rasterize_block(c0: PackedCell, c1: PackedCell) -> (u8, u16) {
    let ink0 = c0.has_ink();
    let ink1 = c1.has_ink() || (c1.attrs & cell_attrs::WIDE_CONTINUATION != 0 && ink0);
    let bg0 = (c0.bg_rgba >> 24) != 0;
    let bg1 = (c1.bg_rgba >> 24) != 0;

    let mut cov: u8 = match (ink0, ink1) {
        (true, true) => 14,
        (true, false) | (false, true) => 8,
        (false, false) => {
            if bg0 && bg1 {
                5
            } else if bg0 || bg1 {
                3
            } else {
                0
            }
        }
    };
    if cov > 0 && ((c0.attrs | c1.attrs) & cell_attrs::BOLD != 0) {
        cov = cov.saturating_add(1).min(15);
    }

    let color = if ink0 {
        if (c0.fg_rgba >> 24) != 0 {
            rgba_to_rgb565(c0.fg_rgba)
        } else {
            DEFAULT_FG_RGB565
        }
    } else if ink1 {
        if (c1.fg_rgba >> 24) != 0 {
            rgba_to_rgb565(c1.fg_rgba)
        } else {
            DEFAULT_FG_RGB565
        }
    } else if bg0 {
        rgba_to_rgb565(c0.bg_rgba)
    } else if bg1 {
        rgba_to_rgb565(c1.bg_rgba)
    } else {
        0
    };

    (cov, color)
}

/// Complete terminal screen state at a point in time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenGrid {
    pub cols: u16,
    pub rows: u16,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_flags: u8,
    pub mode_flags: u8,
    /// Row-major cells of length `cols * rows`.
    pub cells: Vec<PackedCell>,
    /// Referenced multi-codepoint UTF-8 graphemes indexed by `codepoint_or_pool_id & !GRAPHEME_POOL_BIT`.
    pub grapheme_pool: Vec<String>,
}

impl ScreenGrid {
    /// Create a blank screen grid of `cols × rows`.
    pub fn blank(cols: u16, rows: u16) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            cursor_col: 0,
            cursor_row: 0,
            cursor_flags: cursor_flags::VISIBLE,
            mode_flags: 0,
            cells: vec![PackedCell::EMPTY; usize::from(cols) * usize::from(rows)],
            grapheme_pool: Vec::new(),
        }
    }

    /// Snapshot a live `vt100::Screen` into a [`ScreenGrid`], interning any
    /// multi-codepoint grapheme clusters into `pool` (using `pool_map` for
    /// O(1) deduplication within a chunk).
    pub fn from_vt100_screen_with_pool(
        screen: &vt100::Screen,
        pool: &mut Vec<String>,
        pool_map: &mut HashMap<String, u32>,
    ) -> Self {
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let cursor_flags = if screen.hide_cursor() {
            0
        } else {
            cursor_flags::VISIBLE
        };
        let mode_flags = if screen.alternate_screen() {
            mode_flags::ALTERNATE_SCREEN
        } else {
            0
        };

        let mut cells = Vec::with_capacity(usize::from(cols) * usize::from(rows));
        for r in 0..rows {
            for c in 0..cols {
                let packed = match screen.cell(r, c) {
                    Some(cell) => pack_vt100_cell(cell, pool, pool_map),
                    None => PackedCell::EMPTY,
                };
                cells.push(packed);
            }
        }

        Self {
            cols,
            rows,
            cursor_col,
            cursor_row,
            cursor_flags,
            mode_flags,
            cells,
            grapheme_pool: Vec::new(),
        }
    }

    /// Snapshot a standalone `vt100::Screen` with its own self-contained grapheme pool.
    pub fn from_vt100_screen(screen: &vt100::Screen) -> Self {
        let mut pool = Vec::new();
        let mut pool_map = HashMap::new();
        let mut grid = Self::from_vt100_screen_with_pool(screen, &mut pool, &mut pool_map);
        grid.grapheme_pool = pool;
        grid
    }

    /// Return the slice of cells for `row`.
    #[inline]
    pub fn row_slice(&self, row: u16) -> &[PackedCell] {
        let start = usize::from(row) * usize::from(self.cols);
        &self.cells[start..start + usize::from(self.cols)]
    }

    /// Return the mutable slice of cells for `row`.
    #[inline]
    pub fn row_slice_mut(&mut self, row: u16) -> &mut [PackedCell] {
        let start = usize::from(row) * usize::from(self.cols);
        &mut self.cells[start..start + usize::from(self.cols)]
    }

    /// Resolve a cell's text content using `self.grapheme_pool` (or an external `pool`).
    pub fn cell_text<'a>(
        &'a self,
        cell: PackedCell,
        external_pool: Option<&'a [String]>,
    ) -> CellText<'a> {
        if cell.attrs & cell_attrs::WIDE_CONTINUATION != 0 || cell.codepoint_or_pool_id == 0 {
            return CellText::Empty;
        }
        if cell.codepoint_or_pool_id & GRAPHEME_POOL_BIT != 0 {
            let idx = (cell.codepoint_or_pool_id & !GRAPHEME_POOL_BIT) as usize;
            let pool = external_pool.unwrap_or(&self.grapheme_pool);
            match pool.get(idx) {
                Some(s) => CellText::Str(s.as_str()),
                None => CellText::Empty,
            }
        } else {
            match char::from_u32(cell.codepoint_or_pool_id) {
                Some(ch) => CellText::Char(ch),
                None => CellText::Empty,
            }
        }
    }

    /// Extract visible plain-text rows (used by Provenance Inspector copy and tests).
    pub fn to_plain_text(&self) -> String {
        self.to_plain_text_with_pool(None)
    }

    /// Extract visible plain-text rows resolving pool IDs against `external_pool` if supplied.
    pub fn to_plain_text_with_pool(&self, external_pool: Option<&[String]>) -> String {
        let mut lines = Vec::with_capacity(usize::from(self.rows));
        for r in 0..self.rows {
            let mut line = String::new();
            let mut last_non_empty = 0usize;
            for &cell in self.row_slice(r) {
                if cell.attrs & cell_attrs::WIDE_CONTINUATION != 0 {
                    continue;
                }
                match self.cell_text(cell, external_pool) {
                    CellText::Empty => line.push(' '),
                    CellText::Char(ch) => {
                        line.push(ch);
                        if ch != ' ' {
                            last_non_empty = line.len();
                        }
                    }
                    CellText::Str(s) => {
                        line.push_str(s);
                        if !s.trim().is_empty() {
                            last_non_empty = line.len();
                        }
                    }
                }
            }
            line.truncate(last_non_empty);
            lines.push(line);
        }
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Compare two grids for semantic visual equality (resolving grapheme pool
    /// IDs to their UTF-8 strings so two grids with different pool insertion
    /// orders compare equal iff every cell, color, attribute, cursor, and mode matches).
    pub fn semantic_eq(&self, other: &Self) -> bool {
        if self.cols != other.cols
            || self.rows != other.rows
            || self.cursor_col != other.cursor_col
            || self.cursor_row != other.cursor_row
            || self.cursor_flags != other.cursor_flags
            || self.mode_flags != other.mode_flags
            || self.cells.len() != other.cells.len()
        {
            return false;
        }
        for (&a, &b) in self.cells.iter().zip(other.cells.iter()) {
            if a.fg_rgba != b.fg_rgba || a.bg_rgba != b.bg_rgba || a.attrs != b.attrs {
                return false;
            }
            if a.codepoint_or_pool_id == b.codepoint_or_pool_id
                && (a.codepoint_or_pool_id & GRAPHEME_POOL_BIT == 0)
            {
                continue;
            }
            if self.cell_text(a, None) != other.cell_text(b, None) {
                return false;
            }
        }
        true
    }
}

/// Decoded text of a single cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellText<'a> {
    Empty,
    Char(char),
    Str(&'a str),
}

/// Pack a `vt100::Cell` into a [`PackedCell`].
pub fn pack_vt100_cell(
    cell: &vt100::Cell,
    pool: &mut Vec<String>,
    pool_map: &mut HashMap<String, u32>,
) -> PackedCell {
    let mut attrs = 0u8;
    if cell.bold() {
        attrs |= cell_attrs::BOLD;
    }
    if cell.dim() {
        attrs |= cell_attrs::DIM;
    }
    if cell.italic() {
        attrs |= cell_attrs::ITALIC;
    }
    if cell.underline() {
        attrs |= cell_attrs::UNDERLINE;
    }
    if cell.inverse() {
        attrs |= cell_attrs::INVERSE;
    }
    if cell.is_wide() {
        attrs |= cell_attrs::WIDE;
    }
    if cell.is_wide_continuation() {
        attrs |= cell_attrs::WIDE_CONTINUATION;
    }

    let codepoint_or_pool_id = if cell.is_wide_continuation() || !cell.has_contents() {
        0
    } else {
        let s = cell.contents();
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (None, _) => 0,
            (Some(ch), None) => ch as u32,
            (Some(_), Some(_)) => intern_grapheme(s, pool, pool_map),
        }
    };

    PackedCell {
        codepoint_or_pool_id,
        fg_rgba: pack_vt100_color(cell.fgcolor()),
        bg_rgba: pack_vt100_color(cell.bgcolor()),
        attrs,
    }
}

/// Intern a multi-codepoint grapheme cluster in a chunk's pool and return its tagged ID.
pub fn intern_grapheme(
    grapheme: &str,
    pool: &mut Vec<String>,
    pool_map: &mut HashMap<String, u32>,
) -> u32 {
    if let Some(&idx) = pool_map.get(grapheme) {
        return GRAPHEME_POOL_BIT | idx;
    }
    let idx = pool.len() as u32;
    pool.push(grapheme.to_owned());
    pool_map.insert(grapheme.to_owned(), idx);
    GRAPHEME_POOL_BIT | idx
}

/// Pack a `vt100::Color` into `0xAABBGGRR` (`alpha == 0` => theme default).
#[inline]
pub fn pack_vt100_color(color: vt100::Color) -> u32 {
    match color {
        vt100::Color::Default => 0,
        vt100::Color::Idx(idx) => xterm256_to_rgba(idx),
        vt100::Color::Rgb(r, g, b) => pack_rgba(r, g, b, 0xFF),
    }
}

/// Pack `(r, g, b, a)` into `0xAABBGGRR`.
#[inline]
pub const fn pack_rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
}

/// Standard xterm 256-color palette mapped to `0xFFBBGGRR`.
#[inline]
pub const fn xterm256_to_rgba(idx: u8) -> u32 {
    const ANSI16: [(u8, u8, u8); 16] = [
        (0, 0, 0),       // 0 black
        (205, 49, 49),   // 1 red
        (13, 188, 121),  // 2 green
        (229, 229, 16),  // 3 yellow
        (36, 114, 200),  // 4 blue
        (188, 63, 188),  // 5 magenta
        (17, 168, 205),  // 6 cyan
        (229, 229, 229), // 7 white
        (102, 102, 102), // 8 bright black
        (241, 76, 76),   // 9 bright red
        (35, 209, 139),  // 10 bright green
        (245, 245, 67),  // 11 bright yellow
        (59, 142, 234),  // 12 bright blue
        (214, 112, 214), // 13 bright magenta
        (41, 184, 219),  // 14 bright cyan
        (255, 255, 255), // 15 bright white
    ];
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

    if idx < 16 {
        let (r, g, b) = ANSI16[idx as usize];
        pack_rgba(r, g, b, 0xFF)
    } else if idx < 232 {
        let n = idx - 16;
        let r = CUBE[(n / 36) as usize];
        let g = CUBE[((n / 6) % 6) as usize];
        let b = CUBE[(n % 6) as usize];
        pack_rgba(r, g, b, 0xFF)
    } else {
        let gray = 8 + (idx - 232) * 10;
        pack_rgba(gray, gray, gray, 0xFF)
    }
}

/// Parsed `AHCF` v1 chunk header (32 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AhcfHeader {
    pub version: u16,
    pub flags: u16,
    pub base_ts_ms: u64,
    pub keyframe_count: u32,
    pub delta_count: u32,
    pub index_table_offset: u32,
    pub grapheme_pool_offset: u32,
}

/// One entry in the `AHCF` keyframe offset table (12 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyframeIndexEntry {
    pub rel_ts_ms: u32,
    pub payload_offset: u32,
    pub first_delta_idx: u32,
}

/// A full keyframe stored in an `AHCF` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyframeRecord {
    pub rel_ts_ms: u32,
    pub cols: u16,
    pub rows: u16,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_flags: u8,
    pub mode_flags: u8,
    pub cells: Vec<PackedCell>,
    pub med_lod_raster: Option<MedLodRaster>,
}

/// A contiguous changed cell span within one dirty row of a sparse delta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyCellSpan {
    pub start_col: u16,
    pub cells: Vec<PackedCell>,
}

/// One dirty row inside a sparse delta frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyRow {
    pub row_idx: u16,
    pub spans: Vec<DirtyCellSpan>,
}

/// A sparse row-level delta frame stored in an `AHCF` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaRecord {
    pub rel_ts_ms: u32,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_flags: u8,
    pub scroll_up_lines: u16,
    pub dirty_rows: Vec<DirtyRow>,
}

/// Compute a sparse [`DeltaRecord`] transitioning `prev` -> `curr`.
///
/// Precondition: `prev.cols == curr.cols`, `prev.rows == curr.rows`, and
/// `prev.mode_flags == curr.mode_flags` (dimension or alternate-screen changes
/// must emit a new keyframe instead).
pub fn compute_sparse_delta(prev: &ScreenGrid, curr: &ScreenGrid, rel_ts_ms: u32) -> DeltaRecord {
    debug_assert_eq!(prev.cols, curr.cols);
    debug_assert_eq!(prev.rows, curr.rows);

    let cols = usize::from(curr.cols);
    let rows = usize::from(curr.rows);

    // Detect vertical scroll-up (`k` lines) when it materially reduces dirty cells.
    let scroll_up_lines = detect_scroll_up(prev, curr);

    let mut dirty_rows = Vec::new();
    for r in 0..rows {
        let curr_row = &curr.cells[r * cols..(r + 1) * cols];
        let src_row_idx = r + usize::from(scroll_up_lines);
        let spans = if src_row_idx < rows {
            let prev_row = &prev.cells[src_row_idx * cols..(src_row_idx + 1) * cols];
            diff_row_spans(prev_row, curr_row)
        } else {
            diff_row_against_empty(curr_row)
        };
        if !spans.is_empty() {
            dirty_rows.push(DirtyRow {
                row_idx: r as u16,
                spans,
            });
        }
    }

    DeltaRecord {
        rel_ts_ms,
        cursor_col: curr.cursor_col,
        cursor_row: curr.cursor_row,
        cursor_flags: curr.cursor_flags,
        scroll_up_lines,
        dirty_rows,
    }
}

fn detect_scroll_up(prev: &ScreenGrid, curr: &ScreenGrid) -> u16 {
    let cols = usize::from(curr.cols);
    let rows = usize::from(curr.rows);
    if rows < 3 {
        return 0;
    }

    // Fast 64-bit FNV-1a row hashes to avoid O(rows^2 * cols) comparisons.
    let mut prev_hashes = Vec::with_capacity(rows);
    let mut curr_hashes = Vec::with_capacity(rows);
    for r in 0..rows {
        prev_hashes.push(hash_row(&prev.cells[r * cols..(r + 1) * cols]));
        curr_hashes.push(hash_row(&curr.cells[r * cols..(r + 1) * cols]));
    }

    let mut unshifted_matches = 0usize;
    for r in 0..rows {
        if prev_hashes[r] == curr_hashes[r] {
            unshifted_matches += 1;
        }
    }

    let max_shift = (rows / 2).min(16);
    let mut best_shift = 0u16;
    let mut best_matches = unshifted_matches;

    for k in 1..=max_shift {
        let overlap = rows - k;
        let mut matches = 0usize;
        for r in 0..overlap {
            if prev_hashes[r + k] == curr_hashes[r] {
                matches += 1;
            }
        }
        // Only choose a scroll if it matches at least half of overlapping rows
        // and strictly beats k=0 by at least 2 rows.
        if matches * 2 >= overlap && matches > best_matches + 1 {
            // Confirm exact equality on a sampled matching row to ignore hash collisions.
            let verified = (0..overlap)
                .filter(|&r| {
                    prev_hashes[r + k] == curr_hashes[r]
                        && prev.cells[(r + k) * cols..(r + k + 1) * cols]
                            == curr.cells[r * cols..(r + 1) * cols]
                })
                .count();
            if verified * 2 >= overlap && verified > best_matches + 1 {
                best_matches = verified;
                best_shift = k as u16;
            }
        }
    }

    best_shift
}

#[inline]
fn hash_row(row: &[PackedCell]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for c in row {
        h ^= u64::from(c.codepoint_or_pool_id);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        h ^= u64::from(c.fg_rgba);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        h ^= u64::from(c.bg_rgba);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        h ^= u64::from(c.attrs);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn diff_row_spans(prev_row: &[PackedCell], curr_row: &[PackedCell]) -> Vec<DirtyCellSpan> {
    let cols = curr_row.len();
    let mut spans = Vec::new();
    let mut c = 0usize;
    while c < cols {
        if prev_row[c] == curr_row[c] {
            c += 1;
            continue;
        }
        let start = c;
        c += 1;
        while c < cols {
            if prev_row[c] != curr_row[c] {
                c += 1;
            } else {
                // Coalesce tiny 1-2 cell unchanged gaps so we don't pay span headers.
                let gap_start = c;
                while c < cols && prev_row[c] == curr_row[c] && c - gap_start < 3 {
                    c += 1;
                }
                if c < cols && prev_row[c] != curr_row[c] {
                    c += 1;
                } else {
                    c = gap_start;
                    break;
                }
            }
        }
        spans.push(DirtyCellSpan {
            start_col: start as u16,
            cells: curr_row[start..c].to_vec(),
        });
    }
    spans
}

fn diff_row_against_empty(curr_row: &[PackedCell]) -> Vec<DirtyCellSpan> {
    let cols = curr_row.len();
    let mut spans = Vec::new();
    let mut c = 0usize;
    while c < cols {
        if curr_row[c] == PackedCell::EMPTY {
            c += 1;
            continue;
        }
        let start = c;
        c += 1;
        while c < cols {
            if curr_row[c] != PackedCell::EMPTY {
                c += 1;
            } else {
                let gap_start = c;
                while c < cols && curr_row[c] == PackedCell::EMPTY && c - gap_start < 3 {
                    c += 1;
                }
                if c < cols && curr_row[c] != PackedCell::EMPTY {
                    c += 1;
                } else {
                    c = gap_start;
                    break;
                }
            }
        }
        spans.push(DirtyCellSpan {
            start_col: start as u16,
            cells: curr_row[start..c].to_vec(),
        });
    }
    spans
}

/// Builder that serializes keyframes, sparse row deltas, and the UTF-8 grapheme
/// pool into an uncompressed `AHCF` v1 byte buffer.
pub struct AhcfChunkBuilder {
    base_ts_ms: u64,
    include_med_lod_raster: bool,
    keyframes: Vec<KeyframeIndexEntry>,
    frame_stream: Vec<u8>,
    delta_count: u32,
    grapheme_pool: Vec<String>,
    grapheme_map: HashMap<String, u32>,
}

impl AhcfChunkBuilder {
    /// Start a new `AHCF` v1 chunk with timestamp origin `base_ts_ms`.
    pub fn new(base_ts_ms: u64, include_med_lod_raster: bool) -> Self {
        Self {
            base_ts_ms,
            include_med_lod_raster,
            keyframes: Vec::new(),
            frame_stream: Vec::with_capacity(16 * 1024),
            delta_count: 0,
            grapheme_pool: Vec::new(),
            grapheme_map: HashMap::new(),
        }
    }

    /// Borrow the chunk's mutable grapheme pool and dedup map for building grids.
    pub fn grapheme_pool_mut(&mut self) -> (&mut Vec<String>, &mut HashMap<String, u32>) {
        (&mut self.grapheme_pool, &mut self.grapheme_map)
    }

    /// Number of keyframes pushed so far.
    pub fn keyframe_count(&self) -> u32 {
        self.keyframes.len() as u32
    }

    /// Number of sparse delta frames pushed so far.
    pub fn delta_count(&self) -> u32 {
        self.delta_count
    }

    /// Append a full screen keyframe at `abs_ts_ms`.
    pub fn push_keyframe(&mut self, abs_ts_ms: u64, grid: &ScreenGrid) -> io::Result<()> {
        let rel_ts_ms = abs_ts_ms.saturating_sub(self.base_ts_ms).min(u64::from(u32::MAX)) as u32;
        // Record relative offset inside frame_stream; finish() adds the header + table prefix.
        let stream_offset = self.frame_stream.len() as u32;
        self.keyframes.push(KeyframeIndexEntry {
            rel_ts_ms,
            payload_offset: stream_offset,
            first_delta_idx: self.delta_count,
        });

        self.frame_stream.write_u8(FRAME_KIND_KEYFRAME)?;
        self.frame_stream.write_u32::<LittleEndian>(rel_ts_ms)?;
        self.frame_stream.write_u16::<LittleEndian>(grid.cols)?;
        self.frame_stream.write_u16::<LittleEndian>(grid.rows)?;
        self.frame_stream.write_u16::<LittleEndian>(grid.cursor_col)?;
        self.frame_stream.write_u16::<LittleEndian>(grid.cursor_row)?;
        self.frame_stream.write_u8(grid.cursor_flags)?;
        self.frame_stream.write_u8(grid.mode_flags)?;
        encode_planar_cells(&grid.cells, &mut self.frame_stream)?;

        if self.include_med_lod_raster {
            let raster = MedLodRaster::from_grid(grid);
            raster.write_to(&mut self.frame_stream)?;
        }

        Ok(())
    }

    /// Append a sparse delta frame at `abs_ts_ms`.
    pub fn push_delta(&mut self, delta: &DeltaRecord) -> io::Result<()> {
        debug_assert!(
            !self.keyframes.is_empty(),
            "a chunk must begin with a keyframe before any delta"
        );
        self.frame_stream.write_u8(FRAME_KIND_DELTA)?;
        self.frame_stream.write_u32::<LittleEndian>(delta.rel_ts_ms)?;
        self.frame_stream.write_u16::<LittleEndian>(delta.cursor_col)?;
        self.frame_stream.write_u16::<LittleEndian>(delta.cursor_row)?;
        self.frame_stream.write_u8(delta.cursor_flags)?;
        self.frame_stream.write_u16::<LittleEndian>(delta.scroll_up_lines)?;
        self.frame_stream.write_u16::<LittleEndian>(delta.dirty_rows.len() as u16)?;

        for row in &delta.dirty_rows {
            self.frame_stream.write_u16::<LittleEndian>(row.row_idx)?;
            self.frame_stream.write_u16::<LittleEndian>(row.spans.len() as u16)?;
            for span in &row.spans {
                self.frame_stream.write_u16::<LittleEndian>(span.start_col)?;
                self.frame_stream.write_u16::<LittleEndian>(span.cells.len() as u16)?;
                encode_planar_cells(&span.cells, &mut self.frame_stream)?;
            }
        }

        self.delta_count += 1;
        Ok(())
    }

    /// Finalize into the complete uncompressed `AHCF` v1 payload bytes.
    pub fn finish(self) -> io::Result<Vec<u8>> {
        let index_table_offset = AHCF_HEADER_SIZE as u32;
        let table_bytes = (self.keyframes.len() * 12) as u32;
        let stream_start = index_table_offset + table_bytes;
        let grapheme_pool_offset = stream_start + self.frame_stream.len() as u32;

        let mut flags = 0u16;
        if self.include_med_lod_raster {
            flags |= FLAG_HAS_MED_LOD_RASTER;
        }
        if !self.grapheme_pool.is_empty() {
            flags |= FLAG_HAS_GRAPHEME_POOL;
        }

        let mut out =
            Vec::with_capacity(grapheme_pool_offset as usize + 4 + self.grapheme_pool.len() * 8);
        // Header (32 bytes)
        out.extend_from_slice(&AHCF_MAGIC);
        out.write_u16::<LittleEndian>(AHCF_VERSION)?;
        out.write_u16::<LittleEndian>(flags)?;
        out.write_u64::<LittleEndian>(self.base_ts_ms)?;
        out.write_u32::<LittleEndian>(self.keyframes.len() as u32)?;
        out.write_u32::<LittleEndian>(self.delta_count)?;
        out.write_u32::<LittleEndian>(index_table_offset)?;
        out.write_u32::<LittleEndian>(grapheme_pool_offset)?;
        debug_assert_eq!(out.len(), AHCF_HEADER_SIZE);

        // Keyframe Offset Table
        for entry in &self.keyframes {
            out.write_u32::<LittleEndian>(entry.rel_ts_ms)?;
            out.write_u32::<LittleEndian>(stream_start + entry.payload_offset)?;
            out.write_u32::<LittleEndian>(entry.first_delta_idx)?;
        }

        // Frame Stream
        out.extend_from_slice(&self.frame_stream);
        debug_assert_eq!(out.len(), grapheme_pool_offset as usize);

        // UTF-8 Grapheme Pool
        out.write_u32::<LittleEndian>(self.grapheme_pool.len() as u32)?;
        for s in &self.grapheme_pool {
            let bytes = s.as_bytes();
            let len = u16::try_from(bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "grapheme exceeds u16 length")
            })?;
            out.write_u16::<LittleEndian>(len)?;
            out.write_all(bytes)?;
        }

        Ok(out)
    }
}

/// Zero-copy `AHCF` v1 chunk reader providing `O(log K)` keyframe binary search
/// and fast sparse delta application.
#[derive(Debug, Clone)]
pub struct AhcfChunk {
    raw: Vec<u8>,
    header: AhcfHeader,
    keyframes: Vec<KeyframeIndexEntry>,
    grapheme_pool: Vec<String>,
}

impl AhcfChunk {
    /// Parse an uncompressed `AHCF` v1 payload buffer.
    pub fn from_uncompressed(raw: Vec<u8>) -> io::Result<Self> {
        if raw.len() < AHCF_HEADER_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated AHCF header",
            ));
        }
        let mut cur = Cursor::new(&raw[..AHCF_HEADER_SIZE]);
        let mut magic = [0u8; 4];
        cur.read_exact(&mut magic)?;
        if magic != AHCF_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid AHCF magic: {magic:02x?}"),
            ));
        }
        let version = cur.read_u16::<LittleEndian>()?;
        if version != AHCF_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported AHCF version: {version}"),
            ));
        }
        let flags = cur.read_u16::<LittleEndian>()?;
        let base_ts_ms = cur.read_u64::<LittleEndian>()?;
        let keyframe_count = cur.read_u32::<LittleEndian>()?;
        let delta_count = cur.read_u32::<LittleEndian>()?;
        let index_table_offset = cur.read_u32::<LittleEndian>()?;
        let grapheme_pool_offset = cur.read_u32::<LittleEndian>()?;

        let header = AhcfHeader {
            version,
            flags,
            base_ts_ms,
            keyframe_count,
            delta_count,
            index_table_offset,
            grapheme_pool_offset,
        };

        let table_start = index_table_offset as usize;
        let table_end = table_start
            .checked_add((keyframe_count as usize).saturating_mul(12))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "keyframe table overflow"))?;
        if table_end > raw.len() || (grapheme_pool_offset as usize) > raw.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "AHCF table or grapheme pool out of bounds",
            ));
        }

        let mut keyframes = Vec::with_capacity(keyframe_count as usize);
        let mut tcur = Cursor::new(&raw[table_start..table_end]);
        for _ in 0..keyframe_count {
            keyframes.push(KeyframeIndexEntry {
                rel_ts_ms: tcur.read_u32::<LittleEndian>()?,
                payload_offset: tcur.read_u32::<LittleEndian>()?,
                first_delta_idx: tcur.read_u32::<LittleEndian>()?,
            });
        }

        // Decode UTF-8 grapheme pool.
        let mut pcur = Cursor::new(&raw[grapheme_pool_offset as usize..]);
        let pool_count = pcur.read_u32::<LittleEndian>()? as usize;
        let mut grapheme_pool = Vec::with_capacity(pool_count);
        for _ in 0..pool_count {
            let byte_len = pcur.read_u16::<LittleEndian>()? as usize;
            let mut buf = vec![0u8; byte_len];
            pcur.read_exact(&mut buf)?;
            let s = String::from_utf8(buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            grapheme_pool.push(s);
        }

        Ok(Self {
            raw,
            header,
            keyframes,
            grapheme_pool,
        })
    }

    /// Decompress (`zstd` / `gzip` / `none`) and parse an `AHCF` v1 chunk.
    pub fn from_compressed(data: &[u8], compression: CompressionKind) -> io::Result<Self> {
        let raw = decompress_bytes(data, compression)?;
        Self::from_uncompressed(raw)
    }

    /// Header metadata.
    pub fn header(&self) -> AhcfHeader {
        self.header
    }

    /// Keyframe offset table.
    pub fn keyframes(&self) -> &[KeyframeIndexEntry] {
        &self.keyframes
    }

    /// UTF-8 grapheme pool entries.
    pub fn grapheme_pool(&self) -> &[String] {
        &self.grapheme_pool
    }

    /// Decode only the Medium-LOD raster of the nearest keyframe at or before
    /// `target_ts_ms`, skipping full glyph unpacking (per §4.6 Medium-LOD fast path).
    pub fn seek_med_lod_raster(&self, target_ts_ms: u64) -> io::Result<Option<MedLodRaster>> {
        if self.header.flags & FLAG_HAS_MED_LOD_RASTER == 0 || self.keyframes.is_empty() {
            return Ok(None);
        }
        let kf_idx = self.find_keyframe_index(target_ts_ms);
        let start = self.keyframes[kf_idx].payload_offset as usize;
        let end = self
            .keyframes
            .get(kf_idx + 1)
            .map(|n| n.payload_offset as usize)
            .unwrap_or(self.header.grapheme_pool_offset as usize);
        let mut cur = Cursor::new(&self.raw[start..end]);

        let kind = cur.read_u8()?;
        if kind != FRAME_KIND_KEYFRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected keyframe kind 0x01, got 0x{kind:02x}"),
            ));
        }
        let _rel_ts_ms = cur.read_u32::<LittleEndian>()?;
        let cols = cur.read_u16::<LittleEndian>()?;
        let rows = cur.read_u16::<LittleEndian>()?;
        // Skip cursor_col (2), cursor_row (2), cursor_flags (1), mode_flags (1).
        cur.set_position(cur.position() + 6);

        let cell_count = usize::from(cols) * usize::from(rows);
        skip_planar_cells(&mut cur, cell_count)?;

        let raster = MedLodRaster::read_from_slice(
            &self.raw[start + cur.position() as usize..end],
            cols,
            rows,
        )?;
        Ok(Some(raster))
    }

    /// Seek to `target_ts_ms` via `O(log K)` binary search on the keyframe table
    /// followed by applying at most one keyframe interval of sparse row deltas.
    pub fn seek_at(&self, target_ts_ms: u64) -> io::Result<ScreenGrid> {
        if self.keyframes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AHCF chunk has zero keyframes",
            ));
        }
        let kf_idx = self.find_keyframe_index(target_ts_ms);
        let rel_target =
            target_ts_ms.saturating_sub(self.header.base_ts_ms).min(u64::from(u32::MAX)) as u32;

        let start_off = self.keyframes[kf_idx].payload_offset as usize;
        let end_off = self
            .keyframes
            .get(kf_idx + 1)
            .map(|next| next.payload_offset as usize)
            .unwrap_or(self.header.grapheme_pool_offset as usize);

        if end_off > self.raw.len() || start_off > end_off {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AHCF keyframe payload bounds out of range",
            ));
        }

        let mut cur = Cursor::new(&self.raw[start_off..end_off]);
        let kf = decode_keyframe(&mut cur, self.header.flags & FLAG_HAS_MED_LOD_RASTER != 0)?;

        let mut grid = ScreenGrid {
            cols: kf.cols,
            rows: kf.rows,
            cursor_col: kf.cursor_col,
            cursor_row: kf.cursor_row,
            cursor_flags: kf.cursor_flags,
            mode_flags: kf.mode_flags,
            cells: kf.cells,
            grapheme_pool: self.grapheme_pool.clone(),
        };

        // Apply subsequent sparse row deltas whose rel_ts_ms <= rel_target.
        let slice_len = (end_off - start_off) as u64;
        while cur.position() < slice_len {
            let pos = cur.position() as usize;
            let remaining = &self.raw[start_off + pos..end_off];
            if remaining.len() < 5 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated delta header",
                ));
            }
            let kind = remaining[0];
            if kind != FRAME_KIND_DELTA {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected delta frame kind 0x02, got 0x{kind:02x}"),
                ));
            }
            let delta_rel_ts = LittleEndian::read_u32(&remaining[1..5]);
            if delta_rel_ts > rel_target {
                break;
            }
            apply_delta_from_cursor(&mut cur, &mut grid)?;
        }

        Ok(grid)
    }

    /// Seek into a caller-owned reusable [`ScreenGrid`] (zero buffer
    /// reallocation when dimensions match), avoiding cloning the grapheme pool.
    pub fn seek_into(&self, target_ts_ms: u64, out: &mut ScreenGrid) -> io::Result<()> {
        if self.keyframes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AHCF chunk has zero keyframes",
            ));
        }
        let kf_idx = self.find_keyframe_index(target_ts_ms);
        let rel_target =
            target_ts_ms.saturating_sub(self.header.base_ts_ms).min(u64::from(u32::MAX)) as u32;

        let start_off = self.keyframes[kf_idx].payload_offset as usize;
        let end_off = self
            .keyframes
            .get(kf_idx + 1)
            .map(|next| next.payload_offset as usize)
            .unwrap_or(self.header.grapheme_pool_offset as usize);

        let mut cur = Cursor::new(&self.raw[start_off..end_off]);
        decode_keyframe_into(
            &mut cur,
            self.header.flags & FLAG_HAS_MED_LOD_RASTER != 0,
            out,
        )?;

        let slice_len = (end_off - start_off) as u64;
        while cur.position() < slice_len {
            let pos = cur.position() as usize;
            let remaining = &self.raw[start_off + pos..end_off];
            if remaining.len() < 5 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated delta header",
                ));
            }
            let delta_rel_ts = LittleEndian::read_u32(&remaining[1..5]);
            if delta_rel_ts > rel_target {
                break;
            }
            apply_delta_from_cursor(&mut cur, out)?;
        }
        Ok(())
    }

    /// Validate structural integrity of every keyframe and delta in this chunk.
    pub fn verify_all_frames(&self) -> io::Result<(u32, u32)> {
        let mut kf_seen = 0u32;
        let mut delta_seen = 0u32;
        let has_raster = self.header.flags & FLAG_HAS_MED_LOD_RASTER != 0;
        let mut scratch = ScreenGrid::blank(1, 1);

        for (i, entry) in self.keyframes.iter().enumerate() {
            let start = entry.payload_offset as usize;
            let end = self
                .keyframes
                .get(i + 1)
                .map(|n| n.payload_offset as usize)
                .unwrap_or(self.header.grapheme_pool_offset as usize);
            if start >= end || end > self.raw.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("keyframe {i} payload bounds invalid"),
                ));
            }
            let mut cur = Cursor::new(&self.raw[start..end]);
            decode_keyframe_into(&mut cur, has_raster, &mut scratch)?;
            kf_seen += 1;
            let slice_len = (end - start) as u64;
            while cur.position() < slice_len {
                apply_delta_from_cursor(&mut cur, &mut scratch)?;
                delta_seen += 1;
            }
        }

        if kf_seen != self.header.keyframe_count || delta_seen != self.header.delta_count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "AHCF frame count mismatch: header=({}, {}), actual=({kf_seen}, {delta_seen})",
                    self.header.keyframe_count, self.header.delta_count
                ),
            ));
        }

        Ok((kf_seen, delta_seen))
    }

    #[inline]
    fn find_keyframe_index(&self, target_ts_ms: u64) -> usize {
        let rel_target =
            target_ts_ms.saturating_sub(self.header.base_ts_ms).min(u64::from(u32::MAX)) as u32;
        let pos = self.keyframes.partition_point(|entry| entry.rel_ts_ms <= rel_target);
        pos.saturating_sub(1)
    }
}

fn decode_keyframe(cur: &mut Cursor<&[u8]>, has_raster: bool) -> io::Result<KeyframeRecord> {
    let kind = cur.read_u8()?;
    if kind != FRAME_KIND_KEYFRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected keyframe kind 0x01, got 0x{kind:02x}"),
        ));
    }
    let rel_ts_ms = cur.read_u32::<LittleEndian>()?;
    let cols = cur.read_u16::<LittleEndian>()?;
    let rows = cur.read_u16::<LittleEndian>()?;
    let cursor_col = cur.read_u16::<LittleEndian>()?;
    let cursor_row = cur.read_u16::<LittleEndian>()?;
    let cursor_flags = cur.read_u8()?;
    let mode_flags = cur.read_u8()?;

    let cell_count = usize::from(cols) * usize::from(rows);
    let mut cells = vec![PackedCell::EMPTY; cell_count];
    decode_planar_cells(cur, &mut cells)?;

    let med_lod_raster = if has_raster {
        Some(MedLodRaster::read_from(&mut *cur, cols, rows)?)
    } else {
        None
    };

    Ok(KeyframeRecord {
        rel_ts_ms,
        cols,
        rows,
        cursor_col,
        cursor_row,
        cursor_flags,
        mode_flags,
        cells,
        med_lod_raster,
    })
}

fn decode_keyframe_into(
    cur: &mut Cursor<&[u8]>,
    has_raster: bool,
    out: &mut ScreenGrid,
) -> io::Result<()> {
    let kind = cur.read_u8()?;
    if kind != FRAME_KIND_KEYFRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected keyframe kind 0x01, got 0x{kind:02x}"),
        ));
    }
    let _rel_ts_ms = cur.read_u32::<LittleEndian>()?;
    let cols = cur.read_u16::<LittleEndian>()?;
    let rows = cur.read_u16::<LittleEndian>()?;
    out.cols = cols;
    out.rows = rows;
    out.cursor_col = cur.read_u16::<LittleEndian>()?;
    out.cursor_row = cur.read_u16::<LittleEndian>()?;
    out.cursor_flags = cur.read_u8()?;
    out.mode_flags = cur.read_u8()?;

    let cell_count = usize::from(cols) * usize::from(rows);
    if out.cells.len() != cell_count {
        out.cells.resize(cell_count, PackedCell::EMPTY);
    }
    decode_planar_cells(cur, &mut out.cells)?;

    if has_raster {
        let raster_cols = cols.div_ceil(2);
        let block_count = usize::from(raster_cols) * usize::from(rows);
        let skip_bytes = block_count.div_ceil(2) + block_count * 2;
        let new_pos = cur.position() + skip_bytes as u64;
        if new_pos > cur.get_ref().len() as u64 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated med_lod_raster",
            ));
        }
        cur.set_position(new_pos);
    }

    Ok(())
}

fn apply_delta_from_cursor(cur: &mut Cursor<&[u8]>, grid: &mut ScreenGrid) -> io::Result<()> {
    let kind = cur.read_u8()?;
    if kind != FRAME_KIND_DELTA {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected delta kind 0x02, got 0x{kind:02x}"),
        ));
    }
    let _rel_ts_ms = cur.read_u32::<LittleEndian>()?;
    grid.cursor_col = cur.read_u16::<LittleEndian>()?;
    grid.cursor_row = cur.read_u16::<LittleEndian>()?;
    grid.cursor_flags = cur.read_u8()?;
    let scroll_up_lines = cur.read_u16::<LittleEndian>()?;
    let dirty_row_count = cur.read_u16::<LittleEndian>()?;

    let cols = usize::from(grid.cols);
    let rows = usize::from(grid.rows);
    if scroll_up_lines > 0 {
        let shift = usize::from(scroll_up_lines).min(rows);
        let shift_cells = shift * cols;
        let total = rows * cols;
        if shift_cells < total {
            grid.cells.copy_within(shift_cells..total, 0);
            grid.cells[total - shift_cells..total].fill(PackedCell::EMPTY);
        } else {
            grid.cells.fill(PackedCell::EMPTY);
        }
    }

    for _ in 0..dirty_row_count {
        let row_idx = cur.read_u16::<LittleEndian>()?;
        let span_count = cur.read_u16::<LittleEndian>()?;
        if row_idx >= grid.rows {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "delta dirty row {row_idx} out of bounds (rows={})",
                    grid.rows
                ),
            ));
        }
        let row_base = usize::from(row_idx) * cols;
        for _ in 0..span_count {
            let start_col = usize::from(cur.read_u16::<LittleEndian>()?);
            let len = usize::from(cur.read_u16::<LittleEndian>()?);
            if start_col + len > cols {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "delta span {start_col}..{} exceeds cols={cols}",
                        start_col + len
                    ),
                ));
            }
            let target = &mut grid.cells[row_base + start_col..row_base + start_col + len];
            decode_planar_cells(cur, target)?;
        }
    }

    Ok(())
}

/// Encode `cells` as 4 planar PackBits-RLE streams (codepoints, fg_rgba, bg_rgba, attrs).
fn encode_planar_cells<W: Write>(cells: &[PackedCell], w: &mut W) -> io::Result<()> {
    encode_rle_u32(cells.len(), |i| cells[i].codepoint_or_pool_id, w)?;
    encode_rle_u32(cells.len(), |i| cells[i].fg_rgba, w)?;
    encode_rle_u32(cells.len(), |i| cells[i].bg_rgba, w)?;
    encode_rle_u8(cells.len(), |i| cells[i].attrs, w)?;
    Ok(())
}

/// Decode 4 planar PackBits-RLE streams into `out`.
fn decode_planar_cells(cur: &mut Cursor<&[u8]>, out: &mut [PackedCell]) -> io::Result<()> {
    decode_rle_u32_field(cur, out, 0)?;
    decode_rle_u32_field(cur, out, 1)?;
    decode_rle_u32_field(cur, out, 2)?;
    decode_rle_attrs(cur, out)?;
    Ok(())
}

/// Skip 4 planar PackBits-RLE streams covering `expected_cells` in O(packets)
/// without allocating or unpacking cell data.
fn skip_planar_cells(cur: &mut Cursor<&[u8]>, expected_cells: usize) -> io::Result<()> {
    skip_rle_plane(cur, expected_cells, 4)?;
    skip_rle_plane(cur, expected_cells, 4)?;
    skip_rle_plane(cur, expected_cells, 4)?;
    skip_rle_plane(cur, expected_cells, 1)?;
    Ok(())
}

fn skip_rle_plane(cur: &mut Cursor<&[u8]>, expected: usize, elem_size: usize) -> io::Result<()> {
    let slice = *cur.get_ref();
    let mut pos = cur.position() as usize;
    let mut decoded = 0usize;

    while decoded < expected {
        if pos >= slice.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated RLE control byte",
            ));
        }
        let ctrl = slice[pos];
        pos += 1;
        let count = usize::from(ctrl & 0x7F) + 1;
        if decoded + count > expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RLE run overflows expected cell count",
            ));
        }
        let advance = if ctrl & 0x80 != 0 {
            elem_size
        } else {
            count * elem_size
        };
        if pos + advance > slice.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated RLE payload",
            ));
        }
        pos += advance;
        decoded += count;
    }

    cur.set_position(pos as u64);
    Ok(())
}

fn encode_rle_u32<W: Write>(len: usize, get: impl Fn(usize) -> u32, w: &mut W) -> io::Result<()> {
    let mut i = 0usize;
    while i < len {
        // Check for repeat run of >= 2 identical values.
        let v = get(i);
        let mut run = 1usize;
        while i + run < len && run < 128 && get(i + run) == v {
            run += 1;
        }
        if run >= 2 {
            w.write_u8(0x80 | ((run - 1) as u8))?;
            w.write_u32::<LittleEndian>(v)?;
            i += run;
        } else {
            let lit_start = i;
            let mut lit_len = 1usize;
            while lit_start + lit_len < len && lit_len < 128 {
                let idx = lit_start + lit_len;
                // Stop literal run before a repeat run of >= 3 (worth switching).
                if idx + 2 < len && get(idx) == get(idx + 1) && get(idx) == get(idx + 2) {
                    break;
                }
                lit_len += 1;
            }
            w.write_u8((lit_len - 1) as u8)?;
            for k in lit_start..lit_start + lit_len {
                w.write_u32::<LittleEndian>(get(k))?;
            }
            i += lit_len;
        }
    }
    Ok(())
}

fn encode_rle_u8<W: Write>(len: usize, get: impl Fn(usize) -> u8, w: &mut W) -> io::Result<()> {
    let mut i = 0usize;
    while i < len {
        let v = get(i);
        let mut run = 1usize;
        while i + run < len && run < 128 && get(i + run) == v {
            run += 1;
        }
        if run >= 3 {
            w.write_u8(0x80 | ((run - 1) as u8))?;
            w.write_u8(v)?;
            i += run;
        } else {
            let lit_start = i;
            let mut lit_len = 1usize;
            while lit_start + lit_len < len && lit_len < 128 {
                let idx = lit_start + lit_len;
                if idx + 2 < len && get(idx) == get(idx + 1) && get(idx) == get(idx + 2) {
                    break;
                }
                lit_len += 1;
            }
            w.write_u8((lit_len - 1) as u8)?;
            for k in lit_start..lit_start + lit_len {
                w.write_u8(get(k))?;
            }
            i += lit_len;
        }
    }
    Ok(())
}

#[inline]
fn decode_rle_u32_field(
    cur: &mut Cursor<&[u8]>,
    out: &mut [PackedCell],
    field: u8,
) -> io::Result<()> {
    let slice = *cur.get_ref();
    let expected = out.len();
    let mut pos = cur.position() as usize;
    let mut decoded = 0usize;

    while decoded < expected {
        if pos >= slice.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated RLE u32 control byte",
            ));
        }
        let ctrl = slice[pos];
        pos += 1;
        let count = usize::from(ctrl & 0x7F) + 1;
        if decoded + count > expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RLE u32 run overflows expected cell count",
            ));
        }
        let dst = &mut out[decoded..decoded + count];
        if ctrl & 0x80 != 0 {
            if pos + 4 > slice.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated RLE u32 repeat value",
                ));
            }
            let v = LittleEndian::read_u32(&slice[pos..pos + 4]);
            pos += 4;
            match field {
                0 => {
                    for cell in dst {
                        cell.codepoint_or_pool_id = v;
                    }
                }
                1 => {
                    for cell in dst {
                        cell.fg_rgba = v;
                    }
                }
                _ => {
                    for cell in dst {
                        cell.bg_rgba = v;
                    }
                }
            }
        } else {
            let bytes_needed = count * 4;
            if pos + bytes_needed > slice.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated RLE u32 literal run",
                ));
            }
            let chunks = slice[pos..pos + bytes_needed].chunks_exact(4);
            match field {
                0 => {
                    for (cell, ch) in dst.iter_mut().zip(chunks) {
                        cell.codepoint_or_pool_id = LittleEndian::read_u32(ch);
                    }
                }
                1 => {
                    for (cell, ch) in dst.iter_mut().zip(chunks) {
                        cell.fg_rgba = LittleEndian::read_u32(ch);
                    }
                }
                _ => {
                    for (cell, ch) in dst.iter_mut().zip(chunks) {
                        cell.bg_rgba = LittleEndian::read_u32(ch);
                    }
                }
            }
            pos += bytes_needed;
        }
        decoded += count;
    }

    cur.set_position(pos as u64);
    Ok(())
}

#[inline]
fn decode_rle_attrs(cur: &mut Cursor<&[u8]>, out: &mut [PackedCell]) -> io::Result<()> {
    let slice = *cur.get_ref();
    let expected = out.len();
    let mut pos = cur.position() as usize;
    let mut decoded = 0usize;

    while decoded < expected {
        if pos >= slice.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated RLE u8 control byte",
            ));
        }
        let ctrl = slice[pos];
        pos += 1;
        let count = usize::from(ctrl & 0x7F) + 1;
        if decoded + count > expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RLE u8 run overflows expected cell count",
            ));
        }
        let dst = &mut out[decoded..decoded + count];
        if ctrl & 0x80 != 0 {
            if pos >= slice.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated RLE u8 repeat value",
                ));
            }
            let v = slice[pos];
            pos += 1;
            for cell in dst {
                cell.attrs = v;
            }
        } else {
            if pos + count > slice.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated RLE u8 literal run",
                ));
            }
            for (cell, &b) in dst.iter_mut().zip(&slice[pos..pos + count]) {
                cell.attrs = b;
            }
            pos += count;
        }
        decoded += count;
    }

    cur.set_position(pos as u64);
    Ok(())
}

/// Compress bytes deterministically using the requested [`CompressionKind`].
pub fn compress_bytes(raw: &[u8], compression: CompressionKind) -> io::Result<Vec<u8>> {
    match compression {
        CompressionKind::Zstd => zstd::bulk::compress(raw, 3),
        CompressionKind::Gzip => {
            let mut enc = GzEncoder::new(Vec::new(), GzCompression::default());
            enc.write_all(raw)?;
            enc.finish()
        }
        CompressionKind::None => Ok(raw.to_vec()),
    }
}

/// Decompress bytes using the requested [`CompressionKind`].
pub fn decompress_bytes(data: &[u8], compression: CompressionKind) -> io::Result<Vec<u8>> {
    match compression {
        CompressionKind::Zstd => zstd::stream::decode_all(Cursor::new(data)),
        CompressionKind::Gzip => {
            let mut dec = GzDecoder::new(Cursor::new(data));
            let mut out = Vec::new();
            dec.read_to_end(&mut out)?;
            Ok(out)
        }
        CompressionKind::None => Ok(data.to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ahcf_keyframe_delta_and_scroll_roundtrip() {
        let mut parser = vt100::Parser::new(6, 20, 0);
        let mut builder = AhcfChunkBuilder::new(10_000, true);

        let initial = b"\x1b[38;2;255;120;40mLine 1\r\nLine 2\r\nLine 3\r\nLine 4\r\nLine 5\r\n";
        parser.process(initial);
        let g0 = {
            let (pool, map) = builder.grapheme_pool_mut();
            ScreenGrid::from_vt100_screen_with_pool(parser.screen(), pool, map)
        };
        builder.push_keyframe(10_000, &g0).unwrap();

        // Scroll up by 2 lines with wide emoji/VS16 grapheme cluster.
        parser.process("Line 6 \u{26a0}\u{fe0f}\r\nLine 7\r\n".as_bytes());
        let g1 = {
            let (pool, map) = builder.grapheme_pool_mut();
            ScreenGrid::from_vt100_screen_with_pool(parser.screen(), pool, map)
        };
        let d1 = compute_sparse_delta(&g0, &g1, 250);
        assert_eq!(d1.scroll_up_lines, 2, "expected scroll_up optimization");
        builder.push_delta(&d1).unwrap();

        let raw = builder.finish().unwrap();
        let compressed = compress_bytes(&raw, CompressionKind::Zstd).unwrap();
        let chunk = AhcfChunk::from_compressed(&compressed, CompressionKind::Zstd).unwrap();
        assert_eq!(chunk.verify_all_frames().unwrap(), (1, 1));

        let seek0 = chunk.seek_at(10_000).unwrap();
        let seek1 = chunk.seek_at(10_250).unwrap();
        let mut p0 = vt100::Parser::new(6, 20, 0);
        p0.process(initial);
        let expected0 = ScreenGrid::from_vt100_screen(p0.screen());
        assert!(seek0.semantic_eq(&expected0));
        let expected1 = ScreenGrid::from_vt100_screen(parser.screen());
        assert!(seek1.semantic_eq(&expected1));
        assert!(chunk.seek_med_lod_raster(10_000).unwrap().is_some());
    }
}
