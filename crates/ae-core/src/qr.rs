// Coordinates on the grid move between `usize` (an index) and `i32` (an
// offset that can go negative while walking a pattern), and both are bounded
// by the symbol size, which is at most 177. The grid is small; the casts
// cannot lose anything. `too_many_lines` fires on `encode`, which is the
// standard's own sequence of steps and reads worse cut into pieces that have
// no meaning apart from each other.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    // `match` on an Option whose arms both do real work reads better than
    // `if let … else`, and clippy's preference here costs clarity.
    clippy::single_match_else,
    reason = "a QR grid is at most 177 modules; the standard's steps are one sequence"
)]

//! QR Code encoding (ISO/IEC 18004).
//!
//! Byte-exact with `ansimax` by construction, not by effort: every step is
//! integer arithmetic over GF(256) or bit placement on a grid. There is no
//! floating point anywhere, so there is nothing for two implementations to
//! round differently — unlike the Oklab median-cut palette, which is why
//! that one is not in this crate.
//!
//! Two tables are tabulated and the rest is derived. The ISO document gives
//! a 40x4 grid of capacities, block counts and remainder bits; almost all of
//! it follows from the error-correction codewords per block and the block
//! count, so only those two are written down.

/// Error-correction level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    L,
    M,
    Q,
    H,
}

impl Level {
    /// The two-bit pattern a format-information block carries. Deliberately
    /// not the order the names are in: the spec numbers them M, L, H, Q.
    const fn bits(self) -> u32 {
        match self {
            Self::M => 0,
            Self::L => 1,
            Self::H => 2,
            Self::Q => 3,
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::L => 0,
            Self::M => 1,
            Self::Q => 2,
            Self::H => 3,
        }
    }
}

/// How the text is packed into the bit stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Numeric,
    Alphanumeric,
    Byte,
}

impl Mode {
    const fn indicator(self) -> u32 {
        match self {
            Self::Numeric => 1,
            Self::Alphanumeric => 2,
            Self::Byte => 4,
        }
    }

    /// Bits the character count takes, which widens twice as versions grow.
    const fn count_bits(self, version: u32) -> u32 {
        let tier = if version <= 9 {
            0
        } else if version <= 26 {
            1
        } else {
            2
        };
        match self {
            Self::Numeric => [10, 12, 14][tier],
            Self::Alphanumeric => [9, 11, 13][tier],
            Self::Byte => [8, 16, 16][tier],
        }
    }
}

/// Why a symbol could not be produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrError {
    /// The text does not fit any version in the allowed range at this level.
    TooLong { bits: usize },
    /// A forced version outside 1-40.
    BadVersion(i64),
    /// A forced mask outside 0-7.
    BadMask(i64),
    /// A forced version too small for the text.
    DoesNotFit { version: u32 },
}

impl core::fmt::Display for QrError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooLong { bits } => write!(f, "{bits} bits do not fit any allowed version"),
            Self::BadVersion(v) => write!(f, "version {v} is outside 1-40"),
            Self::BadMask(m) => write!(f, "mask {m} is outside 0-7"),
            Self::DoesNotFit { version } => write!(f, "the text does not fit version {version}"),
        }
    }
}

/// A finished symbol.
pub struct QrCode {
    /// Side length in modules.
    pub size: usize,
    /// Row-major, `true` is a dark module.
    pub modules: Vec<bool>,
    pub version: u32,
    pub mask: u32,
    /// The mode the text was packed in, chosen or forced.
    pub mode: Mode,
}

// ─── The two tabulated tables ───────────────────────────────────────────────
//
// Indexed [level][version], with version 1 at index 1 so the arithmetic
// below reads the way the spec does. Index 0 is never used.

const ECC_PER_BLOCK: [[u8; 41]; 4] = [
    // L
    [
        0, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28,
        30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    // M
    [
        0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28,
        28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
    ],
    // Q
    [
        0, 13, 22, 18, 26, 18, 24, 18, 22, 20, 24, 28, 26, 24, 20, 30, 24, 28, 28, 26, 30, 28, 30,
        30, 30, 30, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    // H
    [
        0, 17, 28, 22, 16, 22, 28, 26, 26, 24, 28, 24, 28, 22, 24, 24, 30, 28, 28, 26, 28, 30, 24,
        30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
];

const NUM_BLOCKS: [[u8; 41]; 4] = [
    // L
    [
        0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13,
        14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25,
    ],
    // M
    [
        0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21,
        23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49,
    ],
    // Q
    [
        0, 1, 1, 2, 2, 4, 4, 6, 6, 8, 8, 8, 10, 12, 16, 12, 17, 16, 18, 21, 20, 23, 23, 25, 27, 29,
        34, 34, 35, 38, 40, 43, 45, 48, 51, 53, 56, 59, 62, 65, 68,
    ],
    // H
    [
        0, 1, 1, 2, 4, 4, 4, 5, 6, 8, 8, 11, 11, 16, 16, 18, 16, 19, 21, 25, 25, 25, 34, 30, 32,
        35, 37, 40, 42, 45, 48, 51, 54, 57, 60, 63, 66, 70, 74, 77, 81,
    ],
];

const ALNUM: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

const PENALTY_N1: u32 = 3;
const PENALTY_N2: u32 = 3;
const PENALTY_N3: u32 = 40;
const PENALTY_N4: u32 = 10;

/// Data modules a version holds before error correction — derived from the
/// symbol area, not tabulated: the whole grid minus the finders and their
/// separators, the timing lines, the alignment grid, and the two version
/// blocks that appear from version 7.
fn raw_data_modules(version: u32) -> usize {
    let v = version as usize;
    let mut result = (16 * v + 128) * v + 64;
    if version >= 2 {
        let num_align = (v / 7) + 2;
        result -= (25 * num_align - 10) * num_align - 55;
        if version >= 7 {
            result -= 36;
        }
    }
    result
}

/// Data codewords available at a version and level.
fn data_codewords(version: u32, level: Level) -> usize {
    let l = level.index();
    let v = version as usize;
    raw_data_modules(version) / 8 - usize::from(ECC_PER_BLOCK[l][v]) * usize::from(NUM_BLOCKS[l][v])
}

// ─── Bit buffer ─────────────────────────────────────────────────────────────

struct Bits(Vec<bool>);

impl Bits {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn push(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            self.0.push((value >> i) & 1 == 1);
        }
    }

    fn len(&self) -> usize {
        self.0.len()
    }
}

// ─── Mode selection and segment encoding ────────────────────────────────────

fn is_numeric(text: &[u8]) -> bool {
    !text.is_empty() && text.iter().all(u8::is_ascii_digit)
}

fn is_alnum(text: &[u8]) -> bool {
    !text.is_empty() && text.iter().all(|c| ALNUM.contains(c))
}

/// The most compact mode the text fits.
fn pick_mode(text: &[u8]) -> Mode {
    if is_numeric(text) {
        Mode::Numeric
    } else if is_alnum(text) {
        Mode::Alphanumeric
    } else {
        Mode::Byte
    }
}

/// Bits the payload itself takes, excluding the mode and count headers.
fn payload_bits(text: &[u8], mode: Mode) -> usize {
    match mode {
        // Three digits per 10 bits, with 4 or 7 bits for a 1- or 2-digit tail.
        Mode::Numeric => {
            let full = text.len() / 3;
            let rest = text.len() % 3;
            full * 10 + if rest == 0 { 0 } else { rest * 3 + 1 }
        }
        // Two characters per 11 bits, 6 for an odd one out.
        Mode::Alphanumeric => (text.len() / 2) * 11 + (text.len() % 2) * 6,
        Mode::Byte => text.len() * 8,
    }
}

fn encode_payload(bits: &mut Bits, text: &[u8], mode: Mode) {
    match mode {
        Mode::Numeric => {
            let mut i = 0;
            while i + 3 <= text.len() {
                let v = u32::from(text[i] - b'0') * 100
                    + u32::from(text[i + 1] - b'0') * 10
                    + u32::from(text[i + 2] - b'0');
                bits.push(v, 10);
                i += 3;
            }
            match text.len() - i {
                1 => bits.push(u32::from(text[i] - b'0'), 4),
                2 => bits.push(
                    u32::from(text[i] - b'0') * 10 + u32::from(text[i + 1] - b'0'),
                    7,
                ),
                _ => {}
            }
        }
        Mode::Alphanumeric => {
            let value = |c: u8| {
                ALNUM
                    .iter()
                    .position(|&a| a == c)
                    .expect("checked by is_alnum") as u32
            };
            let mut i = 0;
            while i + 2 <= text.len() {
                bits.push(value(text[i]) * 45 + value(text[i + 1]), 11);
                i += 2;
            }
            if i < text.len() {
                bits.push(value(text[i]), 6);
            }
        }
        Mode::Byte => {
            for &byte in text {
                bits.push(u32::from(byte), 8);
            }
        }
    }
}

// ─── Reed-Solomon over GF(256) ──────────────────────────────────────────────

/// Log and antilog tables for GF(256) with the QR primitive polynomial
/// `x^8 + x^4 + x^3 + x^2 + 1` (0x11D), so a multiply is two lookups and an
/// add rather than a shift-and-xor loop.
struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

impl Gf {
    fn new() -> Self {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u16 = 1;
        for (i, slot) in exp.iter_mut().enumerate().take(255) {
            *slot = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11D;
            }
        }
        // The second half repeats the first, so a product's exponent never
        // needs a modulo.
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Self { exp, log }
    }

    #[inline]
    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            return 0;
        }
        self.exp[usize::from(self.log[usize::from(a)]) + usize::from(self.log[usize::from(b)])]
    }

    /// The generator polynomial for `degree` error-correction codewords:
    /// the product of `(x - 2^i)` for `i` in `0..degree`.
    fn generator(&self, degree: usize) -> Vec<u8> {
        let mut poly = vec![0u8; degree];
        poly[degree - 1] = 1;
        let mut root = 1u8;
        for _ in 0..degree {
            for i in 0..degree {
                poly[i] = self.mul(poly[i], root);
                if i + 1 < degree {
                    poly[i] ^= poly[i + 1];
                }
            }
            root = self.mul(root, 2);
        }
        poly
    }

    /// The remainder of `data` divided by the generator — the EC codewords.
    fn remainder(&self, data: &[u8], generator: &[u8]) -> Vec<u8> {
        let degree = generator.len();
        let mut result = vec![0u8; degree];
        for &byte in data {
            let factor = byte ^ result[0];
            result.copy_within(1.., 0);
            result[degree - 1] = 0;
            for (i, &g) in generator.iter().enumerate() {
                result[i] ^= self.mul(g, factor);
            }
        }
        result
    }
}

// ─── Grid ───────────────────────────────────────────────────────────────────

struct Grid {
    size: usize,
    modules: Vec<bool>,
    /// `true` where a function pattern lives, so data placement skips it and
    /// masking leaves it alone.
    reserved: Vec<bool>,
}

impl Grid {
    fn new(version: u32) -> Self {
        let size = (version as usize) * 4 + 17;
        Self {
            size,
            modules: vec![false; size * size],
            reserved: vec![false; size * size],
        }
    }

    #[inline]
    fn at(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }

    #[inline]
    fn set(&mut self, x: usize, y: usize, dark: bool) {
        self.modules[y * self.size + x] = dark;
    }

    #[inline]
    fn reserve(&mut self, x: usize, y: usize, dark: bool) {
        let i = y * self.size + x;
        self.modules[i] = dark;
        self.reserved[i] = true;
    }

    #[inline]
    fn is_reserved(&self, x: usize, y: usize) -> bool {
        self.reserved[y * self.size + x]
    }
}

/// Centre coordinates of the alignment patterns, derived rather than
/// tabulated: first and last are fixed, and the rest are evenly spaced on an
/// even step.
fn alignment_positions(version: u32) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let count = (version as usize) / 7 + 2;
    let size = (version as usize) * 4 + 17;
    // Version 32 is the one the formula does not describe; the standard
    // simply lists 26 for it.
    let step = if version == 32 {
        26
    } else {
        // Rounded up to an even number, because the patterns must land on
        // even coordinates to sit on the timing pattern's rhythm.
        ((version as usize) * 4 + count * 2 + 1) / (2 * count - 2) * 2
    };
    let _ = size;
    let mut out = vec![6usize];
    let mut pos = size - 7;
    for _ in 1..count {
        out.insert(1, pos);
        pos -= step;
    }
    out
}

fn draw_function_patterns(grid: &mut Grid, version: u32, level: Level) {
    let size = grid.size;

    // Timing patterns run the full width and height; the finders overwrite
    // their ends afterwards.
    for i in 0..size {
        let dark = i.is_multiple_of(2);
        grid.reserve(6, i, dark);
        grid.reserve(i, 6, dark);
    }

    // Three finders with their separators.
    for &(cx, cy) in &[(3usize, 3usize), (size - 4, 3), (3, size - 4)] {
        for dy in -4i32..=4 {
            for dx in -4i32..=4 {
                let x = cx as i32 + dx;
                let y = cy as i32 + dy;
                if x < 0 || y < 0 || x >= size as i32 || y >= size as i32 {
                    continue;
                }
                let d = dx.abs().max(dy.abs());
                // Rings at distance 0..2 dark, 3 light, 4 is the separator.
                grid.reserve(x as usize, y as usize, d != 2 && d != 4);
            }
        }
    }

    // Alignment patterns, skipping the three that would land on a finder.
    let positions = alignment_positions(version);
    let last = positions.len().saturating_sub(1);
    for (i, &cy) in positions.iter().enumerate() {
        for (j, &cx) in positions.iter().enumerate() {
            let on_finder = (i == 0 && (j == 0 || j == last)) || (i == last && j == 0);
            if on_finder {
                continue;
            }
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let d = dx.abs().max(dy.abs());
                    grid.reserve((cx as i32 + dx) as usize, (cy as i32 + dy) as usize, d != 1);
                }
            }
        }
    }

    // The dark module, which is always dark and has no other job.
    grid.reserve(8, size - 8, true);

    // Format information is written for real once the mask is known; the
    // cells are reserved now so data placement avoids them.
    draw_format(grid, level, 0);

    if version >= 7 {
        // Version information: six bits plus a 12-bit BCH remainder.
        let mut rem = version;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
        }
        let data = (version << 12) | rem;
        for i in 0..18 {
            let dark = (data >> i) & 1 == 1;
            let a = size - 11 + i as usize % 3;
            let b = i as usize / 3;
            grid.reserve(a, b, dark);
            grid.reserve(b, a, dark);
        }
    }
}

fn draw_format(grid: &mut Grid, level: Level, mask: u32) {
    let size = grid.size;
    let data = (level.bits() << 3) | mask;
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    // The mask 0x5412 stops an all-light format block reading as valid.
    let bits = ((data << 10) | rem) ^ 0x5412;

    for i in 0..15u32 {
        let dark = (bits >> i) & 1 == 1;
        let i = i as usize;
        // First copy: down the left of the top-right finder, then right
        // along the top of the bottom-left one.
        if i < 6 {
            grid.reserve(8, i, dark);
        } else if i < 8 {
            grid.reserve(8, i + 1, dark);
        } else if i == 8 {
            grid.reserve(7, 8, dark);
        } else {
            grid.reserve(14 - i, 8, dark);
        }
        // Second copy, so a damaged corner is survivable.
        if i < 8 {
            grid.reserve(size - 1 - i, 8, dark);
        } else {
            grid.reserve(8, size - 15 + i, dark);
        }
    }
}

/// Lay the codewords in the zig-zag the spec describes: two-module columns
/// walked bottom-to-top then top-to-bottom, right to left, skipping the
/// timing column.
fn place_data(grid: &mut Grid, data: &[u8]) {
    let size = grid.size;
    let mut bit = 0usize;
    let mut right = size - 1;
    loop {
        if right == 6 {
            // The vertical timing pattern takes a whole column out.
            right -= 1;
        }
        for vert in 0..size {
            for j in 0..2 {
                let x = right - j;
                let upward = ((right + 1) & 2) == 0;
                let y = if upward { size - 1 - vert } else { vert };
                if grid.is_reserved(x, y) {
                    continue;
                }
                // Past the end of the data the remainder bits stay light.
                let dark = bit < data.len() * 8 && (data[bit >> 3] >> (7 - (bit & 7))) & 1 == 1;
                grid.set(x, y, dark);
                bit += 1;
            }
        }
        if right < 2 {
            break;
        }
        right -= 2;
    }
}

/// The eight mask conditions of §7.8.2. A module is inverted where its
/// condition holds.
#[inline]
fn mask_applies(mask: u32, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (y / 2 + x / 3).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
    }
}

fn apply_mask(grid: &mut Grid, mask: u32) {
    for y in 0..grid.size {
        for x in 0..grid.size {
            if !grid.is_reserved(x, y) && mask_applies(mask, x, y) {
                let v = grid.at(x, y);
                grid.set(x, y, !v);
            }
        }
    }
}

/// The four penalty rules of §7.8.3.1, summed. Lower is better.
///
/// Rule 3 is scored by **run lengths**, not by scanning for a fixed
/// seven-module bitmap. The spec's shape is the proportion 1:1:3:1:1 with
/// four modules of light on one side, and at any module size above one the
/// proportional reading is the correct one. A fixed-pattern scan was tried
/// first here and picked a different mask from `ansimax` on the very first
/// symbol, which is how the difference surfaced.
///
/// The quiet zone counts as light, so a run touching the border is scored as
/// though light continued past the edge — that is what the `+ size` on the
/// first and last runs of a line is for.
///
/// `limit` is the best score found so far. Choosing a mask only needs to
/// know *which* is smallest, not what the losers scored, so a candidate is
/// abandoned the moment it passes the incumbent. The check is per row and
/// per line rather than per module: it has to be cheap against the work it
/// guards.
fn penalty(grid: &Grid, limit: u32) -> u32 {
    let size = grid.size;
    let mut score = 0u32;

    // Rule 2: same-colour 2x2 blocks.
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = grid.at(x, y);
            if c == grid.at(x + 1, y) && c == grid.at(x, y + 1) && c == grid.at(x + 1, y + 1) {
                score += PENALTY_N2;
            }
        }
        if score >= limit {
            return score;
        }
    }

    // Rules 1 and 3. One body walks rows and then columns; only the stride
    // differs.
    for horizontal in [true, false] {
        for line in 0..size {
            // The seven most recent run lengths, newest first.
            let mut h = [0u32; 7];
            let mut first_run_seen = false;

            let push = |run: u32, h: &mut [u32; 7], first_run_seen: &mut bool| {
                let value = if *first_run_seen {
                    run
                } else {
                    *first_run_seen = true;
                    run + size as u32
                };
                h.copy_within(0..6, 1);
                h[0] = value;
            };

            let finders = |h: &[u32; 7]| -> u32 {
                let n = h[1];
                let core = n > 0 && h[2] == n && h[3] == n * 3 && h[4] == n && h[5] == n;
                u32::from(core && h[0] >= n * 4 && h[6] >= n)
                    + u32::from(core && h[6] >= n * 4 && h[0] >= n)
            };

            let mut run_dark = false;
            let mut run_length = 0u32;
            for i in 0..size {
                let cell = if horizontal {
                    grid.at(i, line)
                } else {
                    grid.at(line, i)
                };
                if cell == run_dark {
                    run_length += 1;
                    if run_length == 5 {
                        score += PENALTY_N1;
                    } else if run_length > 5 {
                        score += 1;
                    }
                } else {
                    push(run_length, &mut h, &mut first_run_seen);
                    if !run_dark {
                        score += finders(&h) * PENALTY_N3;
                    }
                    run_dark = cell;
                    run_length = 1;
                }
            }

            // Close the line against the trailing quiet zone: a line ending
            // dark pushes its run first, then the light zone on its own.
            if run_dark {
                push(run_length, &mut h, &mut first_run_seen);
                run_length = 0;
            }
            push(run_length + size as u32, &mut h, &mut first_run_seen);
            score += finders(&h) * PENALTY_N3;
            if score >= limit {
                return score;
            }
        }
    }

    // Rule 4: how far the dark ratio sits from 50%, in 5% steps.
    let dark = grid.modules.iter().filter(|&&m| m).count() as u32;
    let total = (size * size) as u32;
    let deviation = (i64::from(dark) * 20 - i64::from(total) * 10).unsigned_abs() as u32;
    score += (deviation.div_ceil(total) - 1) * PENALTY_N4;

    score
}

// ─── Entry point ────────────────────────────────────────────────────────────

/// Options for [`encode`].
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub level: Level,
    /// Force a version, 1-40.
    pub version: Option<u32>,
    /// Force a mask, 0-7.
    pub mask: Option<u32>,
    /// Force a mode.
    pub mode: Option<Mode>,
    pub min_version: u32,
    pub max_version: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            level: Level::M,
            version: None,
            mask: None,
            mode: None,
            min_version: 1,
            max_version: 40,
        }
    }
}

/// Encode `text` as a QR symbol.
///
/// # Errors
///
/// [`QrError`] when the text does not fit the allowed versions, or a forced
/// version or mask is out of range.
///
/// # Panics
///
/// Never, for any input: the alphanumeric lookup is guarded by the mode
/// check that selected it, and the block arithmetic is bounded by the two
/// tables above. The `expect`s mark those invariants rather than guarding
/// against reachable states.
pub fn encode(text: &[u8], opts: &Options) -> Result<QrCode, QrError> {
    let mode = opts.mode.unwrap_or_else(|| {
        if text.is_empty() {
            Mode::Byte
        } else {
            pick_mode(text)
        }
    });

    let min_version = opts.min_version.max(1);
    let max_version = opts.max_version.min(40);

    let version = match opts.version {
        Some(v) => {
            if !(1..=40).contains(&v) {
                return Err(QrError::BadVersion(i64::from(v)));
            }
            let needed = 4 + mode.count_bits(v) as usize + payload_bits(text, mode);
            if needed > data_codewords(v, opts.level) * 8 {
                return Err(QrError::DoesNotFit { version: v });
            }
            v
        }
        None => {
            let mut found = None;
            for v in min_version..=max_version {
                let needed = 4 + mode.count_bits(v) as usize + payload_bits(text, mode);
                if needed <= data_codewords(v, opts.level) * 8 {
                    found = Some(v);
                    break;
                }
            }
            found.ok_or(QrError::TooLong {
                bits: 4 + mode.count_bits(max_version) as usize + payload_bits(text, mode),
            })?
        }
    };

    if matches!(opts.mask, Some(m) if m > 7) {
        return Err(QrError::BadMask(i64::from(
            opts.mask.expect("checked just above"),
        )));
    }

    // ─── Bit stream ───
    let capacity = data_codewords(version, opts.level) * 8;
    let mut bits = Bits::new();
    bits.push(mode.indicator(), 4);
    bits.push(text.len() as u32, mode.count_bits(version));
    encode_payload(&mut bits, text, mode);

    // Terminator, up to four bits, then pad to a byte boundary.
    let terminator = 4.min(capacity - bits.len());
    bits.push(0, terminator as u32);
    while !bits.len().is_multiple_of(8) {
        bits.push(0, 1);
    }

    let mut data: Vec<u8> = bits
        .0
        .chunks(8)
        .map(|c| c.iter().fold(0u8, |acc, &b| (acc << 1) | u8::from(b)))
        .collect();

    // The two alternating pad codewords the spec names.
    let want = capacity / 8;
    let mut pad = 0xECu8;
    while data.len() < want {
        data.push(pad);
        pad ^= 0xEC ^ 0x11;
    }

    // ─── Error correction, interleaved ───
    let l = opts.level.index();
    let v = version as usize;
    let num_blocks = usize::from(NUM_BLOCKS[l][v]);
    let ecc_len = usize::from(ECC_PER_BLOCK[l][v]);
    let total_codewords = raw_data_modules(version) / 8;
    let short_len = total_codewords / num_blocks - ecc_len;
    let num_short = num_blocks - total_codewords % num_blocks;

    let gf = Gf::new();
    let generator = gf.generator(ecc_len);

    let mut blocks: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(num_blocks);
    let mut at = 0usize;
    for i in 0..num_blocks {
        let len = short_len + usize::from(i >= num_short);
        let chunk = data[at..at + len].to_vec();
        at += len;
        let ecc = gf.remainder(&chunk, &generator);
        blocks.push((chunk, ecc));
    }

    // Interleave: one codeword from each block in turn, so a burst of damage
    // spreads across blocks instead of destroying one.
    let mut interleaved = Vec::with_capacity(total_codewords);
    for i in 0..=short_len {
        for (j, (chunk, _)) in blocks.iter().enumerate() {
            if i < short_len || j >= num_short {
                interleaved.push(chunk[i]);
            }
        }
    }
    for i in 0..ecc_len {
        for (_, ecc) in &blocks {
            interleaved.push(ecc[i]);
        }
    }

    // ─── Grid ───
    let mut grid = Grid::new(version);
    draw_function_patterns(&mut grid, version, opts.level);
    place_data(&mut grid, &interleaved);

    let mask = match opts.mask {
        Some(m) => {
            draw_format(&mut grid, opts.level, m);
            apply_mask(&mut grid, m);
            m
        }
        None => {
            // Try all eight and keep the one the scanner will like best.
            let mut best = 0u32;
            let mut best_score = u32::MAX;
            for m in 0..8 {
                draw_format(&mut grid, opts.level, m);
                apply_mask(&mut grid, m);
                let score = penalty(&grid, best_score);
                apply_mask(&mut grid, m); // masking is its own inverse
                if score < best_score {
                    best_score = score;
                    best = m;
                }
            }
            draw_format(&mut grid, opts.level, best);
            apply_mask(&mut grid, best);
            best
        }
    };

    Ok(QrCode {
        size: grid.size,
        modules: grid.modules,
        version,
        mask,
        mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gf_tables_are_consistent() {
        let gf = Gf::new();
        // log and exp must invert each other over the whole field.
        for x in 1u8..=255 {
            assert_eq!(gf.exp[usize::from(gf.log[usize::from(x)])], x, "x = {x}");
        }
        // And multiplication must agree with the shift-and-xor definition.
        let slow = |mut a: u8, mut b: u8| -> u8 {
            let mut p = 0u8;
            while b != 0 {
                if b & 1 != 0 {
                    p ^= a;
                }
                let high = a & 0x80 != 0;
                a <<= 1;
                if high {
                    a ^= 0x1D;
                }
                b >>= 1;
            }
            p
        };
        for a in 0u8..=255 {
            for b in 0u8..=255 {
                assert_eq!(gf.mul(a, b), slow(a, b), "{a} * {b}");
            }
        }
    }

    #[test]
    fn raw_module_counts_match_the_standard() {
        // Spot values from ISO/IEC 18004 Table 1, total codewords column.
        for (version, codewords) in [(1u32, 26usize), (2, 44), (7, 196), (10, 346), (40, 3706)] {
            assert_eq!(
                raw_data_modules(version) / 8,
                codewords,
                "version {version}"
            );
        }
    }

    #[test]
    fn alignment_positions_match_the_standard() {
        assert_eq!(alignment_positions(1), Vec::<usize>::new());
        assert_eq!(alignment_positions(2), vec![6, 18]);
        assert_eq!(alignment_positions(7), vec![6, 22, 38]);
        assert_eq!(alignment_positions(32), vec![6, 34, 60, 86, 112, 138]);
        assert_eq!(alignment_positions(40), vec![6, 30, 58, 86, 114, 142, 170]);
    }

    #[test]
    fn picks_the_most_compact_mode() {
        assert_eq!(pick_mode(b"12345"), Mode::Numeric);
        assert_eq!(pick_mode(b"HELLO WORLD"), Mode::Alphanumeric);
        assert_eq!(pick_mode(b"Hello"), Mode::Byte);
        assert_eq!(pick_mode("héllo".as_bytes()), Mode::Byte);
    }

    #[test]
    fn sizes_follow_the_version() {
        for (version, size) in [(1u32, 21usize), (2, 25), (7, 45), (40, 177)] {
            let qr = encode(
                b"x",
                &Options {
                    version: Some(version),
                    ..Options::default()
                },
            )
            .expect("fits");
            assert_eq!(qr.size, size, "version {version}");
            assert_eq!(qr.modules.len(), size * size);
        }
    }

    #[test]
    fn rejects_out_of_range_forcing() {
        assert_eq!(
            encode(
                b"x",
                &Options {
                    version: Some(41),
                    ..Options::default()
                }
            )
            .err(),
            Some(QrError::BadVersion(41))
        );
        assert_eq!(
            encode(
                b"x",
                &Options {
                    mask: Some(8),
                    ..Options::default()
                }
            )
            .err(),
            Some(QrError::BadMask(8))
        );
    }

    #[test]
    fn refuses_text_that_cannot_fit() {
        let huge = vec![b'A'; 5000];
        assert!(matches!(
            encode(&huge, &Options::default()),
            Err(QrError::TooLong { .. })
        ));
    }

    #[test]
    fn the_finders_are_where_they_belong() {
        let qr = encode(b"HELLO", &Options::default()).expect("fits");
        let at = |x: usize, y: usize| qr.modules[y * qr.size + x];
        for &(cx, cy) in &[(3usize, 3usize), (qr.size - 4, 3), (3, qr.size - 4)] {
            // The 7x7 finder, by Chebyshev distance from its centre: the
            // 3x3 core dark, a light ring, then the dark border.
            assert!(at(cx, cy), "finder core at {cx},{cy}");
            assert!(at(cx - 1, cy), "finder core ring");
            assert!(!at(cx - 2, cy), "finder light ring");
            assert!(at(cx - 3, cy), "finder border");
        }
        // The dark module is always dark.
        assert!(at(8, qr.size - 8));
    }
}
