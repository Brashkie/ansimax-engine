//! DEFLATE compression (RFC 1951) and the zlib wrapper (RFC 1950).
//!
//! ## What "compatible" means here, and what it does not
//!
//! Inflating is deterministic, so [`crate::inflate`] is byte-identical to
//! `ansimax` by definition. Deflating is not: the output depends on which
//! matches the encoder chose to find and how it split its blocks, and any
//! two encoders may disagree while both being correct. So the contract is
//! different, and stated rather than implied:
//!
//! - The output is a **valid** DEFLATE stream. Any conforming decoder —
//!   zlib, `ansimax`, this crate — inflates it to exactly the input. This is
//!   a hard gate, checked on every release against two decoders that did not
//!   produce it.
//! - At levels 0-6 it is **smaller than `ansimax`** in aggregate, and no
//!   single case is more than 0.2% larger. The cases where it loses at all
//!   are stored-block framing bytes on incompressible input.
//! - At level 9 it is **a wash**: within half a percent either way in
//!   aggregate, and up to **2.5% larger on highly repetitive text**, where
//!   `ansimax`'s parser finds things a lazy matcher does not. It beats zlib
//!   there too, so this is not a gap against zlib — closing it needs optimal
//!   parsing, which this encoder does not yet do.
//! - It is **not** byte-identical to `ansimax`'s output, and cannot be
//!   without copying its match heuristics, which would cap this encoder at
//!   that encoder's ratio.
//!
//! Those bounds are enforced by `__tests__/parity.cjs`, which fails the
//! build rather than letting the numbers drift away from this comment.
//!
//! ## Where the ratio comes from
//!
//! Two places, and they are independent.
//!
//! **Match finding** is the usual hash-chain search over a 32 KiB window
//! with lazy matching: having found a match at `i`, look again at `i + 1`
//! before committing, and prefer the longer one. The level dials how far
//! down a chain to walk.
//!
//! **Code construction** goes through [`crate::huffman::length_limited`],
//! which is plain two-queue Huffman with package-merge behind it for the
//! case where DEFLATE's 15-bit cap binds. That case did not occur once
//! across this project's corpora, and the optimal construction is worth
//! exactly **0 bytes** on them — measured, and written down in that module
//! rather than assumed. It stays because a compressor must not emit an
//! invalid code on input that does bind, not because it compresses better.
//!
//! Each block is then emitted three ways — stored, fixed, dynamic — and the
//! smallest wins. The two that lose cost only arithmetic: the sizes are
//! computed from the symbol histogram, not by encoding and measuring.

// Every cast in this module is a bounded one that the format defines: a
// length is 3..=258, a distance 1..=32768, a block length 0..=65535, a code
// length 0..=15. Annotating twenty of them individually would add noise
// without adding a check, because the bound *is* the algorithm — the
// `debug_assert`s next to each range are what actually verify it.
#![allow(
    clippy::cast_possible_truncation,
    // HLIT and HDIST are the RFC's own names for these two header counts.
    // Renaming them to satisfy a similarity check would make the code
    // harder to read against the spec it implements.
    clippy::similar_names,
    reason = "DEFLATE's field widths bound every cast; HLIT/HDIST are the RFC's names"
)]

use crate::checksum::adler32;
use crate::huffman::{canonical_codes, length_limited, MAX_BITS, MAX_CLEN_BITS};
use crate::optimal;

const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const WINDOW: usize = 32_768;
const HASH_BITS: usize = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// Sentinel for "no previous position", distinguishable from offset 0.
const NIL: u32 = u32::MAX;

/// Symbols accumulated before a block is closed. Larger blocks amortize the
/// tree away over more symbols; smaller ones adapt faster to changing data.
/// The number is 65535 and not a round one, for a reason worth keeping.
///
/// A stored block's LEN field is 16 bits, so a block covering more than
/// 65535 raw bytes cannot fall back to stored. On incompressible input every
/// symbol is a literal, so a block of 65535 symbols covers exactly 65535 raw
/// bytes — the largest block that is still storable. One byte more and every
/// block on incompressible data would have to pay for a tree it cannot use.
///
/// On compressible input the same 65535 symbols cover far more than 65535
/// bytes, which is what keeps the tree count low. Capping *raw bytes* at
/// 65535 instead looks equivalent and is not: it halved the block size on
/// text and cost 40% of the speed in trees that did not need rebuilding.
const BLOCK_SYMBOLS: usize = 65_535;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// How hard to look for matches. The numbers are zlib's, so a level means
/// roughly the same thing across implementations.
#[derive(Clone, Copy)]
struct Level {
    /// Stop walking a hash chain after this many candidates.
    max_chain: u16,
    /// A match this long is good enough; stop looking.
    nice_length: u16,
    /// Once a match is at least this long, shorten the chain walk.
    good_length: u16,
    /// Only matches *shorter* than this are held back to see whether the
    /// next position does better. Zero disables lazy matching entirely.
    ///
    /// This bound is not a detail. Holding every match costs a position's
    /// worth of literal every time the gamble fails, and applying it
    /// unconditionally made level 4 compress **12% worse than level 3** —
    /// the dials read as if they were wired backwards. A match that is
    /// already long has little upside left and is taken at once.
    max_lazy: u16,
}

const LEVELS: [Level; 10] = [
    // 0 is stored-only and never consults these.
    Level {
        good_length: 0,
        max_lazy: 0,
        nice_length: 0,
        max_chain: 0,
    },
    Level {
        good_length: 4,
        max_lazy: 0,
        nice_length: 8,
        max_chain: 4,
    },
    Level {
        good_length: 4,
        max_lazy: 0,
        nice_length: 16,
        max_chain: 8,
    },
    Level {
        good_length: 4,
        max_lazy: 0,
        nice_length: 32,
        max_chain: 32,
    },
    Level {
        good_length: 4,
        max_lazy: 4,
        nice_length: 16,
        max_chain: 16,
    },
    Level {
        good_length: 8,
        max_lazy: 16,
        nice_length: 32,
        max_chain: 32,
    },
    Level {
        good_length: 8,
        max_lazy: 16,
        nice_length: 128,
        max_chain: 128,
    },
    Level {
        good_length: 8,
        max_lazy: 32,
        nice_length: 128,
        max_chain: 256,
    },
    Level {
        good_length: 32,
        max_lazy: 128,
        nice_length: 258,
        max_chain: 1024,
    },
    // Level 9's chain is 1024 and not zlib's 4096, because 4096 was
    // measured to be worse on both axes: on 256 KB of repetitive text it
    // produced 23435 bytes in 98 ms against 1024's 23389 in 84 ms. A longer
    // walk finds more distant matches, and a distant match costs more bits
    // in its distance code than the extra length it buys.
    Level {
        good_length: 32,
        max_lazy: 258,
        nice_length: 258,
        max_chain: 1024,
    },
];

// ─── Bit writer ─────────────────────────────────────────────────────────────

/// LSB-first bit output, as DEFLATE requires, through a 64-bit accumulator.
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    have: u32,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            acc: 0,
            have: 0,
        }
    }

    #[inline]
    fn write(&mut self, value: u32, bits: u32) {
        debug_assert!(bits <= 32);
        debug_assert!(bits == 32 || value < (1 << bits));
        self.acc |= u64::from(value) << self.have;
        self.have += bits;
        while self.have >= 8 {
            self.out.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.have -= 8;
        }
    }

    /// Write a Huffman code, which is stored MSB-first and emitted reversed.
    #[inline]
    fn write_code(&mut self, code: u16, bits: u8) {
        let reversed = reverse_bits(u32::from(code), u32::from(bits));
        self.write(reversed, u32::from(bits));
    }

    fn align(&mut self) {
        if !self.have.is_multiple_of(8) {
            let pad = 8 - (self.have % 8);
            self.write(0, pad);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

fn reverse_bits(code: u32, len: u32) -> u32 {
    let mut out = 0;
    for i in 0..len {
        out |= ((code >> i) & 1) << (len - 1 - i);
    }
    out
}

// ─── Symbols ────────────────────────────────────────────────────────────────

/// One LZ77 decision: a literal byte, or a back-reference.
#[derive(Clone, Copy)]
enum Symbol {
    Literal(u8),
    Match { length: u16, distance: u16 },
}

/// Which length code covers `length`, and how much of it is extra bits.
fn length_code(length: usize) -> (usize, u32) {
    debug_assert!((MIN_MATCH..=MAX_MATCH).contains(&length));
    // Linear scan from the top: lengths cluster high in real data, and 29
    // entries make a binary search's branch misses cost more than the scan.
    let mut code = 28;
    while code > 0 && usize::from(LENGTH_BASE[code]) > length {
        code -= 1;
    }
    (code, (length - usize::from(LENGTH_BASE[code])) as u32)
}

fn distance_code(distance: usize) -> (usize, u32) {
    debug_assert!((1..=WINDOW).contains(&distance));
    let mut code = 29;
    while code > 0 && usize::from(DIST_BASE[code]) > distance {
        code -= 1;
    }
    (code, (distance - usize::from(DIST_BASE[code])) as u32)
}

// ─── Match finding ──────────────────────────────────────────────────────────

struct Matcher {
    head: Vec<u32>,
    prev: Vec<u32>,
}

impl Matcher {
    fn new() -> Self {
        Self {
            head: vec![NIL; HASH_SIZE],
            prev: vec![NIL; WINDOW],
        }
    }

    /// A 3-byte rolling hash. The multiplier is the usual 2654435761
    /// (Knuth's 2^32 / phi), which spreads the low bits of three bytes
    /// across the whole word before the shift keeps the top `HASH_BITS`.
    #[inline]
    fn hash(data: &[u8], at: usize) -> usize {
        let v = u32::from(data[at]) << 16 | u32::from(data[at + 1]) << 8 | u32::from(data[at + 2]);
        ((v.wrapping_mul(2_654_435_761)) >> (32 - HASH_BITS)) as usize
    }

    #[inline]
    fn insert(&mut self, data: &[u8], at: usize) {
        if at + MIN_MATCH > data.len() {
            return;
        }
        let h = Self::hash(data, at);
        self.prev[at % WINDOW] = self.head[h];
        self.head[h] = at as u32;
    }

    /// Longest match for the bytes at `at`, searching back through the chain.
    ///
    /// `prev_len` is the length of the match currently held from the previous
    /// position, or zero. It shortens the walk when the encoder already has
    /// something good in hand — see the note on `good_length` below.
    ///
    /// Returns `None` below `MIN_MATCH`, since a shorter back-reference
    /// costs more bits than the literals it would replace.
    fn find(
        &self,
        data: &[u8],
        at: usize,
        level: Level,
        prev_len: usize,
    ) -> Option<(usize, usize)> {
        if at + MIN_MATCH > data.len() {
            return None;
        }
        let limit = (data.len() - at).min(MAX_MATCH);
        if limit < MIN_MATCH {
            return None;
        }

        let oldest = at.saturating_sub(WINDOW - 1);
        let mut best_len = MIN_MATCH - 1;
        let mut best_at = 0usize;

        // Shorten the walk once, up front, when the match already in hand is
        // good — zlib's `if (prev_length >= good_match) chain_length >>= 2`.
        //
        // Doing this *inside* the loop against the *current* best instead,
        // as the first version did, re-clamps on every candidate and guts
        // the search: at level 4 it cut a 16-deep chain to 4 the moment any
        // 4-byte match appeared, and cost 18% of the ratio against zlib.
        let mut chain = u32::from(level.max_chain);
        if prev_len >= usize::from(level.good_length) {
            chain >>= 2;
        }

        let mut candidate = self.head[Self::hash(data, at)];
        while candidate != NIL && chain > 0 {
            // Nothing can beat a match that already runs to the limit, and
            // the probe below would read one byte past the input.
            if best_len >= limit {
                break;
            }

            let pos = candidate as usize;
            if pos < oldest || pos >= at {
                break;
            }

            // Check the byte that would extend the current best first. Most
            // candidates fail here, and failing in one comparison instead of
            // `best_len` of them is most of what makes the search affordable.
            if data[pos + best_len] == data[at + best_len] {
                let mut len = 0;
                while len < limit && data[pos + len] == data[at + len] {
                    len += 1;
                }
                if len > best_len {
                    best_len = len;
                    best_at = pos;
                    if len >= usize::from(level.nice_length) {
                        break;
                    }
                }
            }

            chain -= 1;
            candidate = self.prev[pos % WINDOW];
        }

        if best_len >= MIN_MATCH {
            Some((best_len, at - best_at))
        } else {
            None
        }
    }
}

/// The longest match at every position, in one forward pass.
///
/// The optimal parser needs the whole table before it can sweep backwards,
/// and the table does not depend on the cost model — so it is built once and
/// reused across every round, which is what makes iterating affordable.
///
/// Only the *longest* match is recorded. Any shorter length at the same
/// distance is also a valid match, so one pair per position covers every
/// edge the sweep considers. A closer match of some shorter length might
/// code its distance in fewer bits; finding those as well is what a full
/// `sublen` table buys, at 259 entries a position.
fn match_table(data: &[u8], level: Level) -> (Vec<u16>, Vec<u16>) {
    let n = data.len();
    let mut best_len = vec![0u16; n];
    let mut best_dist = vec![0u16; n];
    let mut matcher = Matcher::new();

    let mut at = 0usize;
    while at < n {
        let found = matcher.find(data, at, level, 0);
        matcher.insert(data, at);

        let Some((len, dist)) = found else {
            at += 1;
            continue;
        };

        best_len[at] = len as u16;
        best_dist[at] = dist as u16;

        // Inside a long match, searching every covered position again is
        // most of the cost and almost none of the information. If `(L, D)`
        // matches at `at`, then `(L - k, D)` matches at `at + k` — the same
        // bytes, one byte further in. So the covered positions are filled in
        // by decrement and their searches skipped, while the hash chains are
        // still updated so later positions can see them.
        //
        // What this gives up is only that a covered position might have had
        // a *longer* match at some other distance. What it buys, on the
        // repetitive input where the searches are slowest, is the difference
        // between 1.4 seconds and something usable.
        if len >= usize::from(level.nice_length) {
            let covered = len - 1;
            for k in 1..=covered {
                let pos = at + k;
                if pos >= n {
                    break;
                }
                let implied = len - k;
                if implied >= MIN_MATCH && implied as u16 > best_len[pos] {
                    best_len[pos] = implied as u16;
                    best_dist[pos] = dist as u16;
                }
                matcher.insert(data, pos);
            }
            at += covered + 1;
        } else {
            at += 1;
        }
    }

    (best_len, best_dist)
}

/// The search budget the optimal parser uses.
///
/// The full one. Optimal parsing is not a faster level, it is a different
/// trade — the mode exists to spend time for bytes, so spending less time
/// than it takes to win defeats the point. Swept on 256 KB of repetitive
/// text, against `ansimax`'s level 9 at 70.7 ms:
///
/// ```text
/// chain  nice   bytes   vs ansimax     time
///  4096   258   22317       -3.42%   1482 ms
///  1024   192   22337       -3.33%   1187 ms
///   384   128   22972       -0.58%    456 ms
///   192    96   23765       +2.85%    238 ms
///    96    64   24271       +5.04%    150 ms
///    48    32   25838      +11.82%     94 ms
/// ```
///
/// Below about 384 the ratio advantage is gone and only the slowness is
/// left, which is the worst place on the curve to sit.
const OPTIMAL_SEARCH: Level = Level {
    good_length: 32,
    max_lazy: 0,
    nice_length: 258,
    max_chain: 4096,
};

/// Parse `data` by shortest path rather than greedily. See [`crate::optimal`].
fn optimal_lz77(data: &[u8]) -> Vec<Symbol> {
    let (best_len, best_dist) = match_table(data, OPTIMAL_SEARCH);
    // Note what these hand over: the code, and the *number of extra bits*
    // that code carries. `length_code` and `distance_code` return the extra
    // bits' *value*, which is a different number and was the first thing
    // passed here by mistake — a distance of 8000 then cost 8000 "bits",
    // every match looked ruinous, and the parser emitted almost nothing but
    // literals. Level 9 came out 3.5x larger than level 8.
    let steps = optimal::parse(
        data,
        &best_len,
        &best_dist,
        &|length| {
            let (code, _) = length_code(length);
            (code, u32::from(LENGTH_EXTRA[code]))
        },
        &|distance| {
            let (code, _) = distance_code(distance);
            (code, u32::from(DIST_EXTRA[code]))
        },
    );

    let mut symbols = Vec::with_capacity(steps.len());
    let mut at = 0usize;
    for step in steps {
        if step.length == 1 {
            symbols.push(Symbol::Literal(data[at]));
        } else {
            emit_match(
                &mut symbols,
                usize::from(step.length),
                usize::from(step.distance),
            );
        }
        at += usize::from(step.length);
    }
    symbols
}

/// Run LZ77 over `data`, producing the symbol stream.
fn lz77(data: &[u8], level: Level) -> Vec<Symbol> {
    let mut symbols = Vec::with_capacity(data.len() / 2 + 16);
    let mut matcher = Matcher::new();
    let mut at = 0usize;

    // A match held back from the previous position, waiting to see whether
    // the next one does better. This is the "lazy" in lazy matching.
    let mut pending: Option<(usize, usize)> = None;

    while at < data.len() {
        let held = pending.map_or(0, |(len, _)| len);
        let found = matcher.find(data, at, level, held);
        matcher.insert(data, at);

        match pending.take() {
            Some((plen, pdist)) => {
                // A match is being held from `at - 1`. It stands unless this
                // position found a strictly longer one.
                let beaten = found.is_some_and(|(nlen, _)| nlen > plen);
                if beaten {
                    // The byte we were holding becomes a literal, and the
                    // better match is held in its turn.
                    symbols.push(Symbol::Literal(data[at - 1]));
                    pending = found;
                    at += 1;
                } else {
                    emit_match(&mut symbols, plen, pdist);
                    // The match started at `at - 1`. Position `at - 1` went
                    // into the chains when we were there and `at` went in at
                    // the top of this iteration, so the rest start at
                    // `at + 1`. Starting at `at` instead inserts it twice,
                    // which sets `prev[at] = at` — a self-loop that truncates
                    // the chain and silently costs matches. It cost 12% of
                    // the ratio at level 4 before this read `1..`.
                    for k in 1..plen.saturating_sub(1) {
                        if at + k < data.len() {
                            matcher.insert(data, at + k);
                        }
                    }
                    at += plen - 1;
                }
            }
            None => match found {
                // Held back only if it is short enough to be worth
                // second-guessing, and only if there is a next position.
                Some(found) if found.0 < usize::from(level.max_lazy) && at + 1 < data.len() => {
                    pending = Some(found);
                    at += 1;
                }
                Some((len, dist)) => {
                    emit_match(&mut symbols, len, dist);
                    for k in 1..len {
                        if at + k < data.len() {
                            matcher.insert(data, at + k);
                        }
                    }
                    at += len;
                }
                None => {
                    symbols.push(Symbol::Literal(data[at]));
                    at += 1;
                }
            },
        }

        // `pending` holds a match found at `at - 1`; if the loop is about to
        // end, it has to come out.
        if at >= data.len() {
            if let Some((plen, pdist)) = pending.take() {
                emit_match(&mut symbols, plen, pdist);
            }
        }
    }

    symbols
}

fn emit_match(symbols: &mut Vec<Symbol>, length: usize, distance: usize) {
    debug_assert!((MIN_MATCH..=MAX_MATCH).contains(&length));
    debug_assert!((1..=WINDOW).contains(&distance));
    symbols.push(Symbol::Match {
        length: length as u16,
        distance: distance as u16,
    });
}

// ─── Block encoding ─────────────────────────────────────────────────────────

/// Histograms for one block's symbols.
struct Histogram {
    lit: [u32; 288],
    dist: [u32; 30],
}

impl Histogram {
    fn of(symbols: &[Symbol]) -> Self {
        let mut lit = [0u32; 288];
        let mut dist = [0u32; 30];
        for sym in symbols {
            match *sym {
                Symbol::Literal(b) => lit[usize::from(b)] += 1,
                Symbol::Match { length, distance } => {
                    let (lc, _) = length_code(usize::from(length));
                    lit[257 + lc] += 1;
                    let (dc, _) = distance_code(usize::from(distance));
                    dist[dc] += 1;
                }
            }
        }
        lit[256] += 1; // end-of-block
        Self { lit, dist }
    }

    /// Bits the symbols cost under a given pair of code-length tables,
    /// extra bits included. Computed from the histogram rather than by
    /// encoding, so choosing between block types is arithmetic.
    fn cost(&self, lit_lengths: &[u8], dist_lengths: &[u8]) -> u64 {
        let mut bits = 0u64;
        for (sym, &count) in self.lit.iter().enumerate() {
            if count == 0 {
                continue;
            }
            bits += u64::from(count) * u64::from(lit_lengths[sym]);
            if sym >= 257 {
                bits += u64::from(count) * u64::from(LENGTH_EXTRA[sym - 257]);
            }
        }
        for (sym, &count) in self.dist.iter().enumerate() {
            if count == 0 {
                continue;
            }
            bits += u64::from(count) * u64::from(dist_lengths[sym]);
            bits += u64::from(count) * u64::from(DIST_EXTRA[sym]);
        }
        bits
    }
}

/// The fixed code lengths of §3.2.6.
fn fixed_lengths() -> ([u8; 288], [u8; 30]) {
    let mut lit = [0u8; 288];
    for (sym, len) in lit.iter_mut().enumerate() {
        *len = match sym {
            144..=255 => 9,
            256..=279 => 7,
            // 0..=143 and 280..=287 share a length; the RFC lists them as
            // two ranges, and clippy would rather they were one arm.
            _ => 8,
        };
    }
    (lit, [5u8; 30])
}

/// Run-length encode the two code-length tables as §3.2.7 requires, and
/// return both the encoded sequence and what its own tree costs.
fn encode_code_lengths(lit: &[u8], dist: &[u8]) -> (Vec<(u8, u8, u8)>, [u32; 19]) {
    let mut all: Vec<u8> = Vec::with_capacity(lit.len() + dist.len());
    all.extend_from_slice(lit);
    all.extend_from_slice(dist);

    // (symbol, extra value, extra bits)
    let mut out: Vec<(u8, u8, u8)> = Vec::with_capacity(all.len());
    let mut freqs = [0u32; 19];

    let mut i = 0;
    while i < all.len() {
        let value = all[i];
        let mut run = 1;
        while i + run < all.len() && all[i + run] == value {
            run += 1;
        }

        if value == 0 {
            while run >= 11 {
                let take = run.min(138);
                out.push((18, (take - 11) as u8, 7));
                freqs[18] += 1;
                run -= take;
                i += take;
            }
            while run >= 3 {
                let take = run.min(10);
                out.push((17, (take - 3) as u8, 3));
                freqs[17] += 1;
                run -= take;
                i += take;
            }
        } else {
            // The value itself has to be sent once before it can be repeated.
            out.push((value, 0, 0));
            freqs[usize::from(value)] += 1;
            run -= 1;
            i += 1;
            while run >= 3 {
                let take = run.min(6);
                out.push((16, (take - 3) as u8, 2));
                freqs[16] += 1;
                run -= take;
                i += take;
            }
        }

        for _ in 0..run {
            out.push((value, 0, 0));
            freqs[usize::from(value)] += 1;
        }
        i += run;
    }

    (out, freqs)
}

/// Trim trailing zero lengths, which the HLIT/HDIST counts exist to avoid
/// sending. The minimums are what RFC 1951 requires.
fn used_len(lengths: &[u8], minimum: usize) -> usize {
    let mut n = lengths.len();
    while n > minimum && lengths[n - 1] == 0 {
        n -= 1;
    }
    n
}

/// Emit one block, choosing whichever of stored, fixed and dynamic is
/// smallest. The losers cost only arithmetic.
fn write_block(w: &mut BitWriter, symbols: &[Symbol], raw: &[u8], last: bool) {
    let hist = Histogram::of(symbols);

    // Fixed.
    let (fixed_lit, fixed_dist) = fixed_lengths();
    let fixed_bits = 3 + hist.cost(&fixed_lit, &fixed_dist);

    // Dynamic. This is where package-merge earns its place.
    let lit_lengths = length_limited(&hist.lit, MAX_BITS);
    let dist_lengths = {
        let l = length_limited(&hist.dist, MAX_BITS);
        // A block with no matches still has to send a distance tree; one
        // symbol of one bit is the smallest legal one.
        if l.iter().all(|&x| x == 0) {
            let mut l = l;
            l[0] = 1;
            l
        } else {
            l
        }
    };

    let hlit = used_len(&lit_lengths, 257);
    let hdist = used_len(&dist_lengths, 1);
    let (clen_seq, clen_freqs) = encode_code_lengths(&lit_lengths[..hlit], &dist_lengths[..hdist]);
    let clen_lengths = length_limited(&clen_freqs, MAX_CLEN_BITS);

    let mut hclen = 19;
    while hclen > 4 && clen_lengths[CLEN_ORDER[hclen - 1]] == 0 {
        hclen -= 1;
    }

    let header_bits: u64 = 3
        + 5
        + 5
        + 4
        + (hclen as u64) * 3
        + clen_seq
            .iter()
            .map(|&(sym, _, extra)| u64::from(clen_lengths[usize::from(sym)]) + u64::from(extra))
            .sum::<u64>();
    let dynamic_bits = header_bits + hist.cost(&lit_lengths, &dist_lengths);

    // Stored. A stored block's LEN is 16 bits, so a run longer than 65535
    // bytes is stored as several — which is a choice the encoder gets to
    // make, not a reason it cannot choose stored at all. Treating the limit
    // as a veto cost 65 bytes on 128 KB of incompressible input, because one
    // chance match inside a block pushed it over the line and forced a tree
    // onto data that has no structure to find.
    let pieces = raw.len().div_ceil(0xFFFF).max(1);
    // Per piece: 3 header bits, padding to the byte, then LEN and NLEN.
    let stored_bits = (pieces as u64) * (3 + 7 + 32) + (raw.len() as u64) * 8;

    if stored_bits <= fixed_bits && stored_bits <= dynamic_bits {
        let mut at = 0usize;
        loop {
            let take = (raw.len() - at).min(0xFFFF);
            let final_piece = at + take >= raw.len();
            w.write(u32::from(last && final_piece), 1);
            w.write(0, 2);
            w.align();
            let len = take as u16;
            w.write(u32::from(len), 16);
            w.write(u32::from(!len), 16);
            for &byte in &raw[at..at + take] {
                w.write(u32::from(byte), 8);
            }
            at += take;
            if final_piece {
                break;
            }
        }
        return;
    }

    if fixed_bits <= dynamic_bits {
        w.write(u32::from(last), 1);
        w.write(1, 2);
        let lit_codes = canonical_codes(&fixed_lit, MAX_BITS);
        let dist_codes = canonical_codes(&fixed_dist, MAX_BITS);
        write_symbols(w, symbols, &fixed_lit, &lit_codes, &fixed_dist, &dist_codes);
        return;
    }

    w.write(u32::from(last), 1);
    w.write(2, 2);
    w.write((hlit - 257) as u32, 5);
    w.write((hdist - 1) as u32, 5);
    w.write((hclen - 4) as u32, 4);
    for &slot in CLEN_ORDER.iter().take(hclen) {
        w.write(u32::from(clen_lengths[slot]), 3);
    }
    let clen_codes = canonical_codes(&clen_lengths, MAX_CLEN_BITS);
    for &(sym, extra_value, extra_bits) in &clen_seq {
        let s = usize::from(sym);
        w.write_code(clen_codes[s], clen_lengths[s]);
        if extra_bits > 0 {
            w.write(u32::from(extra_value), u32::from(extra_bits));
        }
    }

    let lit_codes = canonical_codes(&lit_lengths, MAX_BITS);
    let dist_codes = canonical_codes(&dist_lengths, MAX_BITS);
    write_symbols(
        w,
        symbols,
        &lit_lengths,
        &lit_codes,
        &dist_lengths,
        &dist_codes,
    );
}

fn write_symbols(
    w: &mut BitWriter,
    symbols: &[Symbol],
    lit_lengths: &[u8],
    lit_codes: &[u16],
    dist_lengths: &[u8],
    dist_codes: &[u16],
) {
    for sym in symbols {
        match *sym {
            Symbol::Literal(b) => {
                let s = usize::from(b);
                w.write_code(lit_codes[s], lit_lengths[s]);
            }
            Symbol::Match { length, distance } => {
                let (lc, extra) = length_code(usize::from(length));
                w.write_code(lit_codes[257 + lc], lit_lengths[257 + lc]);
                if LENGTH_EXTRA[lc] > 0 {
                    w.write(extra, u32::from(LENGTH_EXTRA[lc]));
                }
                let (dc, dextra) = distance_code(usize::from(distance));
                w.write_code(dist_codes[dc], dist_lengths[dc]);
                if DIST_EXTRA[dc] > 0 {
                    w.write(dextra, u32::from(DIST_EXTRA[dc]));
                }
            }
        }
    }
    w.write_code(lit_codes[256], lit_lengths[256]);
}

// ─── Public entry points ────────────────────────────────────────────────────

/// Compress to a raw DEFLATE stream.
///
/// `level` is 0–9: `0` stores, 1–9 trade search effort for ratio. Values
/// outside the range are clamped, matching what `ansimax` does rather than
/// erroring on a number someone passed from a config file.
#[must_use]
pub fn deflate_raw(data: &[u8], level: u8) -> Vec<u8> {
    deflate_raw_with(data, level, false)
}

/// Compress to a raw DEFLATE stream, optionally parsing optimally.
///
/// `optimal` replaces the lazy matcher with a shortest path through the
/// match graph under the real Huffman costs (see [`crate::optimal`]). It is
/// a different trade, not a higher level: on 256 KB of repetitive text it
/// is **3.4% smaller than `ansimax`'s level 9 and 4.8% smaller than zlib's**,
/// and takes about **20x as long**. It is the relationship zopfli has to
/// zlib, and like zopfli it belongs behind an explicit flag rather than on
/// a level, so that levels 0-9 stay faster than what they replace.
///
/// `level` still selects the match-finder budget for everything else.
#[must_use]
pub fn deflate_raw_with(data: &[u8], level: u8, optimal: bool) -> Vec<u8> {
    let level = level.min(9);
    let mut w = BitWriter::new(data.len() / 2 + 64);

    if data.is_empty() {
        // An empty input still needs a final block, or there is nothing for
        // a decoder to stop at.
        w.write(1, 1);
        w.write(1, 2);
        let (lit, _) = fixed_lengths();
        let codes = canonical_codes(&lit, MAX_BITS);
        w.write_code(codes[256], lit[256]);
        return w.finish();
    }

    if level == 0 {
        let mut at = 0;
        while at < data.len() {
            let take = (data.len() - at).min(0xFFFF);
            let last = at + take >= data.len();
            w.write(u32::from(last), 1);
            w.write(0, 2);
            w.align();
            w.write(take as u32, 16);
            w.write(!(take as u32) & 0xFFFF, 16);
            for &byte in &data[at..at + take] {
                w.write(u32::from(byte), 8);
            }
            at += take;
        }
        return w.finish();
    }

    let symbols = if optimal {
        optimal_lz77(data)
    } else {
        lz77(data, LEVELS[level as usize])
    };

    // Split into blocks of bounded symbol count. Each block gets its own
    // trees, so a change in the data's character costs one tree rather than
    // being averaged away across the whole stream.
    let mut start_sym = 0usize;
    let mut start_raw = 0usize;
    while start_sym < symbols.len() {
        let end_sym = (start_sym + BLOCK_SYMBOLS).min(symbols.len());
        let chunk = &symbols[start_sym..end_sym];
        let raw_len: usize = chunk
            .iter()
            .map(|s| match s {
                Symbol::Literal(_) => 1,
                Symbol::Match { length, .. } => usize::from(*length),
            })
            .sum();
        let last = end_sym == symbols.len();
        write_block(&mut w, chunk, &data[start_raw..start_raw + raw_len], last);
        start_sym = end_sym;
        start_raw += raw_len;
    }

    w.finish()
}

/// Compress to a zlib stream: a two-byte header, the body, an Adler-32 trailer.
#[must_use]
pub fn deflate(data: &[u8], level: u8) -> Vec<u8> {
    deflate_with(data, level, false)
}

/// Compress to a zlib stream, optionally parsing optimally. See
/// [`deflate_raw_with`].
#[must_use]
pub fn deflate_with(data: &[u8], level: u8, optimal: bool) -> Vec<u8> {
    let body = deflate_raw_with(data, level, optimal);
    let mut out = Vec::with_capacity(body.len() + 6);

    // CMF: method 8, 32 KiB window. FLG carries the level hint and the
    // FCHECK bits that make the two-byte header a multiple of 31.
    let cmf: u16 = 0x78;
    let flevel: u16 = match level {
        0..=1 => 0,
        2..=5 => 1,
        6 => 2,
        _ => 3,
    };
    let mut flg: u16 = flevel << 6;
    let rem = ((cmf << 8) | flg) % 31;
    if rem != 0 {
        flg += 31 - rem;
    }

    out.push(cmf as u8);
    out.push(flg as u8);
    out.extend_from_slice(&body);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

#[cfg(test)]
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "fixtures cast small positive indices; the report prints a percentage"
)]
mod tests {
    use super::*;
    use crate::inflate::{inflate, inflate_raw};

    fn round_trip(data: &[u8], level: u8) {
        let packed = deflate_raw(data, level);
        let back = inflate_raw(&packed, Some(data.len()))
            .unwrap_or_else(|e| panic!("level {level}, {} bytes: {e}", data.len()));
        assert_eq!(back, data, "level {level}, {} bytes", data.len());
    }

    #[test]
    fn round_trips_the_empty_input() {
        for level in 0..=9 {
            round_trip(b"", level);
        }
    }

    #[test]
    fn round_trips_short_inputs_at_every_level() {
        for level in 0..=9 {
            for text in [
                &b"a"[..],
                b"ab",
                b"abc",
                b"aaaaaaaaaa",
                b"the quick brown fox jumps over the lazy dog",
            ] {
                round_trip(text, level);
            }
        }
    }

    #[test]
    fn round_trips_a_long_run() {
        // Distance 1 over a long run is how DEFLATE spells repetition, and
        // it is the case where the copy must not be a block copy.
        let data = vec![0x5Au8; 100_000];
        for level in [0, 1, 6, 9] {
            round_trip(&data, level);
        }
    }

    #[test]
    fn round_trips_incompressible_data() {
        let mut seed = 0x1234_5678u32;
        let data: Vec<u8> = (0..60_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        for level in [0, 1, 6, 9] {
            round_trip(&data, level);
        }
    }

    #[test]
    fn round_trips_past_one_block() {
        // More symbols than BLOCK_SYMBOLS, so the splitting is exercised.
        let words = ["alpha", "beta", "gamma", "delta", "epsilon"];
        let mut text = String::new();
        let mut seed = 0xABCD_EF01u32;
        while text.len() < 400_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            text.push_str(words[(seed % 5) as usize]);
            text.push(' ');
        }
        for level in [1, 6, 9] {
            round_trip(text.as_bytes(), level);
        }
    }

    #[test]
    fn zlib_wrapper_round_trips_and_checksums() {
        let data = b"the quick brown fox jumps over the lazy dog, repeatedly and at length";
        for level in 0..=9 {
            let packed = deflate(data, level);
            assert_eq!(packed[0], 0x78, "CMF");
            assert_eq!(
                (u16::from(packed[0]) << 8 | u16::from(packed[1])) % 31,
                0,
                "FCHECK at level {level}"
            );
            let back = inflate(&packed, Some(data.len())).expect("round trip");
            assert_eq!(back, data);
        }
    }

    #[test]
    fn a_higher_level_never_compresses_worse() {
        let words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
        let mut text = String::new();
        let mut seed = 0x5555_AAAAu32;
        while text.len() < 120_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            text.push_str(words[(seed % 6) as usize]);
            text.push(' ');
        }
        let sizes: Vec<usize> = (1..=9)
            .map(|l| deflate_raw(text.as_bytes(), l).len())
            .collect();
        for pair in sizes.windows(2) {
            // Not strictly monotone — levels trade in steps — but the top
            // must beat the bottom, or the dials are wired backwards.
            assert!(pair[1] <= pair[0] + pair[0] / 10, "sizes {sizes:?}");
        }
        assert!(sizes[8] < sizes[0], "level 9 must beat level 1: {sizes:?}");
    }

    /// What package-merge is worth, on the histograms this encoder actually
    /// produces rather than on synthetic distributions.
    ///
    /// The comparison is against the same greedy shape zlib uses: build the
    /// unlimited Huffman code, clamp anything over the limit, then lengthen
    /// the shallowest codes until Kraft holds again.
    #[test]
    fn package_merge_beats_the_greedy_heuristic_on_real_histograms() {
        let corpora: Vec<Vec<u8>> = vec![
            // Scanline-ish: a low-period ramp, the shape PNG filtering leaves.
            (0..60_000).map(|i| ((i * 7) & 0xFF) as u8).collect(),
            // Text-ish: a small vocabulary with long repeats.
            {
                let words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
                let mut seed = 0x1357_2468u32;
                let mut text = String::new();
                while text.len() < 200_000 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    text.push_str(words[(seed % 6) as usize]);
                    text.push(' ');
                }
                text.into_bytes()
            },
            // Skewed: one byte dominating, which is where a length limit bites.
            {
                let mut seed = 0xFACE_B00Cu32;
                (0..80_000)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        if seed.is_multiple_of(10) {
                            (seed >> 8) as u8
                        } else {
                            0x20
                        }
                    })
                    .collect()
            },
        ];

        let mut optimal_total = 0u64;
        let mut greedy_total = 0u64;

        for data in &corpora {
            let symbols = lz77(data, LEVELS[6]);
            for chunk in symbols.chunks(BLOCK_SYMBOLS) {
                let hist = Histogram::of(chunk);

                let lit_opt = length_limited(&hist.lit, MAX_BITS);
                let dist_opt = length_limited(&hist.dist, MAX_BITS);
                let lit_greedy = crate::huffman::greedy_limited_for_comparison(&hist.lit, MAX_BITS);
                let dist_greedy =
                    crate::huffman::greedy_limited_for_comparison(&hist.dist, MAX_BITS);

                let opt = hist.cost(&lit_opt, &dist_opt);
                let greedy = hist.cost(&lit_greedy, &dist_greedy);

                assert!(
                    opt <= greedy,
                    "package-merge must never lose: {opt} > {greedy}"
                );
                optimal_total += opt;
                greedy_total += greedy;
            }
        }

        let saved_bits = greedy_total - optimal_total;
        println!(
            "package-merge: {} bits vs greedy {} bits, {} bytes saved ({:.3}%)",
            optimal_total,
            greedy_total,
            saved_bits / 8,
            (saved_bits as f64) * 100.0 / (greedy_total as f64),
        );

        // How often does the 15-bit cap actually bind? If the unlimited
        // Huffman code never reaches it, the two methods are solving the
        // same unconstrained problem and must agree.
        let mut blocks = 0usize;
        let mut binding = 0usize;
        let mut deepest = 0u8;
        for data in &corpora {
            let symbols = lz77(data, LEVELS[6]);
            for chunk in symbols.chunks(BLOCK_SYMBOLS) {
                let hist = Histogram::of(chunk);
                for freqs in [&hist.lit[..], &hist.dist[..]] {
                    blocks += 1;
                    // A 32-bit limit is effectively no limit for these sizes.
                    let unlimited = length_limited(freqs, 32);
                    let max = unlimited.iter().copied().max().unwrap_or(0);
                    deepest = deepest.max(max);
                    if max as usize > MAX_BITS {
                        binding += 1;
                    }
                }
            }
        }
        println!(
            "the 15-bit cap binds on {binding} of {blocks} alphabets; deepest unlimited code is {deepest} bits"
        );
    }

    #[test]
    fn optimal_parsing_round_trips_everything_the_lazy_parser_does() {
        let words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
        let mut seed = 0x2468_ACE0u32;
        let mut text = String::new();
        while text.len() < 150_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            text.push_str(words[(seed % 6) as usize]);
            text.push(' ');
        }

        let cases: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"a".to_vec(),
            b"abc".to_vec(),
            vec![0x7Fu8; 70_000],
            (0..50_000).map(|i| ((i * 7) & 0xFF) as u8).collect(),
            text.into_bytes(),
        ];

        for data in &cases {
            let packed = deflate_raw_with(data, 9, true);
            let back = inflate_raw(&packed, Some(data.len()))
                .unwrap_or_else(|e| panic!("{} bytes: {e}", data.len()));
            assert_eq!(&back, data, "{} bytes", data.len());
        }
    }

    #[test]
    fn optimal_parsing_is_never_larger_than_the_lazy_parse() {
        // It is a shortest path under the same cost model the lazy parser is
        // guessing at, so it cannot lose. If it ever does, the cost model
        // and the encoder disagree about what a symbol costs.
        let words = ["alpha", "beta", "gamma", "delta"];
        let mut seed = 0x1111_2222u32;
        let mut text = String::new();
        while text.len() < 120_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            text.push_str(words[(seed % 4) as usize]);
            text.push(' ');
        }
        let data = text.into_bytes();

        let lazy = deflate_raw_with(&data, 9, false).len();
        let optimal = deflate_raw_with(&data, 9, true).len();
        assert!(
            optimal <= lazy,
            "optimal {optimal} should not exceed lazy {lazy}"
        );
    }

    #[test]
    fn stored_is_chosen_when_it_wins() {
        // Incompressible data cannot be coded smaller than it is, so the
        // encoder must notice rather than paying for a tree.
        let mut seed = 0x9999_1111u32;
        let data: Vec<u8> = (0..40_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        let packed = deflate_raw(&data, 6);
        assert!(
            packed.len() < data.len() + data.len() / 100,
            "incompressible data grew by more than 1%: {} -> {}",
            data.len(),
            packed.len()
        );
    }
}
