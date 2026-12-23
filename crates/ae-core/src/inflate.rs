//! DEFLATE decompression (RFC 1951) and the zlib wrapper around it (RFC 1950).
//!
//! Inflation is deterministic: for a given stream there is exactly one
//! correct output, so this is byte-identical to `ansimax` and to zlib by
//! definition rather than by effort. What is left to get right is speed and
//! what happens on malformed input.
//!
//! On malformed input: every error is returned, never panicked. An addon
//! that panics takes the Node process with it if the profile ever gains
//! `panic = "abort"`, and a decompressor is exactly the code most likely to
//! be handed bytes from somewhere untrusted.

// As in `deflate`, every cast here is bounded by a field width the format
// defines, and the `debug_assert`s and range checks beside them are what
// verify it. The code-length loops index three parallel arrays by length,
// which `needless_range_loop` would have us zip into unreadable tuples.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::needless_range_loop,
    reason = "DEFLATE's field widths bound every cast; the canonical decode walks signed counters that cannot go negative; the length loops index parallel tables"
)]

use crate::checksum::adler32;

/// Bits resolved by one table lookup. 9 covers the overwhelming majority of
/// codes in real streams — the literal/length alphabet's common symbols are
/// short by construction — and costs 512 entries per table, small enough to
/// rebuild per block and stay in L1.
const FAST_BITS: u32 = 9;
const FAST_SIZE: usize = 1 << FAST_BITS;
/// No code of `FAST_BITS` or fewer bits starts here; fall back to the slow path.
const MISS: u16 = u16::MAX;

/// Why a stream could not be inflated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InflateError {
    /// The input ended in the middle of something.
    Truncated,
    /// A block header named reserved type 3.
    ReservedBlockType,
    /// A stored block's length and its one's complement disagree.
    StoredLengthMismatch,
    /// A code that is not in the tree, or a tree that is over-subscribed.
    BadCode,
    /// A back-reference pointing further back than the output produced.
    DistanceTooFar { distance: usize, available: usize },
    /// The zlib header is not a zlib header.
    BadZlibHeader(&'static str),
    /// The stream inflated, but its Adler-32 trailer disagrees.
    ChecksumMismatch { found: u32, expected: u32 },
}

impl core::fmt::Display for InflateError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Truncated => write!(f, "the stream ends mid-symbol"),
            Self::ReservedBlockType => write!(f, "block type 3 is reserved"),
            Self::StoredLengthMismatch => {
                write!(f, "a stored block's LEN and NLEN are not complements")
            }
            Self::BadCode => write!(f, "a Huffman code is not in the tree"),
            Self::DistanceTooFar {
                distance,
                available,
            } => write!(
                f,
                "a back-reference reaches {distance} bytes back with only {available} produced"
            ),
            Self::BadZlibHeader(why) => write!(f, "{why}"),
            Self::ChecksumMismatch { found, expected } => write!(
                f,
                "Adler-32 is {found:#010x}, the trailer says {expected:#010x}"
            ),
        }
    }
}

// ─── Bit reader ─────────────────────────────────────────────────────────────

/// Reads LSB-first, as DEFLATE requires, through a 64-bit holding buffer.
///
/// The buffer is what makes the decoder fast: one refill covers several
/// symbols, so the common path never touches the input slice at all.
struct Bits<'a> {
    src: &'a [u8],
    pos: usize,
    /// Bits not yet consumed, right-aligned.
    buf: u64,
    /// How many of `buf`'s low bits are valid.
    have: u32,
}

impl<'a> Bits<'a> {
    fn new(src: &'a [u8]) -> Self {
        Self {
            src,
            pos: 0,
            buf: 0,
            have: 0,
        }
    }

    /// Top up to at least 56 bits, a byte at a time.
    ///
    /// Past the end this shifts in zeros rather than failing: a truncated
    /// stream must be caught where the missing bits are *used*, so the error
    /// names what was being read. Zeros can only ever produce a `BadCode` or
    /// a `Truncated` downstream, never a plausible wrong answer.
    ///
    /// # Measured and rejected: the branchless eight-byte refill
    ///
    /// The standard fast refill loads eight bytes at the cursor, shifts them
    /// above whatever is buffered, advances the cursor by the whole bytes
    /// that consumed and sets the count to `have | 56` — one load and three
    /// arithmetic operations against this loop's up-to-eight iterations.
    /// Measured on a bit reader *in isolation*, with nothing but a serial
    /// width dependency, it is **2.2x** (0.23 → 0.50 GB/s).
    ///
    /// Measured inside this decoder it is worth nothing:
    ///
    /// ```text
    ///                   text (us)                noise (us)
    /// eight bytes   784.3  775.3  788.4     44.7  40.2  42.4
    /// byte at a time 785.6  776.4  778.5     41.8  38.7  40.6
    /// ```
    ///
    /// Identical on compressible input and slightly *worse* on
    /// incompressible, because inflate spends its time in the Huffman table
    /// and the LZ77 copy, not here — the refill is a small enough share that
    /// the extra branch costs more than the loop it removes.
    ///
    /// It also came with a real bug, which is the other half of why it is
    /// not here. The eight-byte refill leaves the bits of the byte at `pos`
    /// that did not fit under bit 64 sitting *above* `have`. That is sound
    /// on its own — the next refill reloads the same byte and ORs identical
    /// bits over them — but [`Self::read_bytes`] drains the buffer and then
    /// copies straight from the source, jumping `pos` past those bytes and
    /// leaving the stale bits to collide with the next refill. It produced
    /// `BadCode` on a 1 MB round trip and no unit test caught it.
    #[inline]
    fn refill(&mut self) {
        while self.have <= 56 {
            let byte = if self.pos < self.src.len() {
                let b = self.src[self.pos];
                self.pos += 1;
                b
            } else {
                // Count the phantom bytes so `exhausted` can tell a stream
                // that ended cleanly from one that ran off the end.
                self.pos += 1;
                0
            };
            self.buf |= u64::from(byte) << self.have;
            self.have += 8;
        }
    }

    /// True once the reader has consumed bits that were never in the input.
    fn exhausted(&self) -> bool {
        self.pos > self.src.len() + 8
    }

    #[inline]
    fn peek(&self, n: u32) -> u32 {
        (self.buf & ((1u64 << n) - 1)) as u32
    }

    #[inline]
    fn drop(&mut self, n: u32) {
        self.buf >>= n;
        self.have -= n;
    }

    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.have < n {
            self.refill();
        }
        let v = self.peek(n);
        self.drop(n);
        v
    }

    /// Discard bits up to the next byte boundary, as a stored block requires.
    fn align(&mut self) {
        let extra = self.have % 8;
        self.drop(extra);
    }

    /// Read one whole byte, from the buffer if it holds one.
    fn byte(&mut self) -> u8 {
        self.take(8) as u8
    }

    /// Append `n` whole bytes to `out`, in bulk.
    ///
    /// Only valid straight after [`Self::align`], when `have` is a multiple
    /// of eight. Reading a stored block one byte at a time through the bit
    /// buffer measured **9x slower than the TypeScript it replaces** on
    /// incompressible input, which is the case that is *all* stored blocks.
    /// Draining the buffer and then copying the rest straight out of the
    /// source slice is what makes that case fast.
    fn read_bytes(&mut self, n: usize, out: &mut Vec<u8>) -> bool {
        debug_assert_eq!(self.have % 8, 0, "read_bytes needs a byte boundary");
        let mut left = n;

        // Whatever the bit buffer already holds comes out first.
        while left > 0 && self.have >= 8 {
            out.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.have -= 8;
            left -= 1;
        }
        if left == 0 {
            return true;
        }

        // `have` is zero now, so the next unread byte is at `pos`.
        if self.pos + left > self.src.len() {
            return false;
        }
        out.extend_from_slice(&self.src[self.pos..self.pos + left]);
        self.pos += left;
        true
    }
}

// ─── Huffman decoding ───────────────────────────────────────────────────────

/// A canonical Huffman decoder: a flat table for short codes, and the
/// counts/symbols arrays for the rare long ones.
///
/// The hybrid is deliberate. Full two-level sub-tables are faster in theory
/// and bigger and fiddlier in practice; codes longer than `FAST_BITS` are by
/// construction the *infrequent* symbols, so the slow path runs rarely enough
/// that making it fast buys little.
struct Tree {
    fast: Vec<u16>,
    counts: [u16; 16],
    symbols: Vec<u16>,
    max_len: u32,
}

impl Tree {
    /// Build from code lengths, where `lengths[sym] == 0` means "not present".
    fn new(lengths: &[u8]) -> Result<Self, InflateError> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            counts[len as usize] += 1;
        }
        counts[0] = 0;

        // Kraft's inequality, checked both ways: `left` is how many codes of
        // the current length remain unassigned. Negative means the tree is
        // over-subscribed and the stream is corrupt.
        let mut left: i32 = 1;
        let mut max_len = 0u32;
        for len in 1..16 {
            left <<= 1;
            left -= i32::from(counts[len]);
            if left < 0 {
                return Err(InflateError::BadCode);
            }
            if counts[len] > 0 {
                max_len = len as u32;
            }
        }

        // Where each length's symbols begin in the sorted array.
        let mut offsets = [0u16; 16];
        for len in 1..15 {
            offsets[len + 1] = offsets[len] + counts[len];
        }

        let total: usize = counts.iter().map(|&c| c as usize).sum();
        let mut symbols = vec![0u16; total];
        let mut next = offsets;
        for (sym, &len) in lengths.iter().enumerate() {
            if len != 0 {
                symbols[next[len as usize] as usize] = sym as u16;
                next[len as usize] += 1;
            }
        }

        // The flat table. Each entry packs `(symbol << 4) | length`, so one
        // load answers both questions a decode asks.
        let mut fast = vec![MISS; FAST_SIZE];
        let mut code: u32 = 0;
        let mut index = 0usize;
        for len in 1..=15u32 {
            for _ in 0..counts[len as usize] {
                if len <= FAST_BITS {
                    // Canonical codes are MSB-first; the reader hands us bits
                    // LSB-first, so the index is the code reversed.
                    let reversed = reverse_bits(code, len);
                    let packed = (symbols[index] << 4) | (len as u16);
                    // Every index whose low `len` bits are this code.
                    let mut at = reversed as usize;
                    while at < FAST_SIZE {
                        fast[at] = packed;
                        at += 1 << len;
                    }
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }

        Ok(Self {
            fast,
            counts,
            symbols,
            max_len,
        })
    }

    #[inline]
    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, InflateError> {
        if bits.have < 15 {
            bits.refill();
        }
        let entry = self.fast[bits.peek(FAST_BITS) as usize];
        if entry != MISS {
            bits.drop(u32::from(entry & 0xF));
            return Ok(entry >> 4);
        }
        self.decode_long(bits)
    }

    /// Walk the canonical code lengths one bit at a time. Only reached for
    /// codes longer than `FAST_BITS`.
    #[cold]
    fn decode_long(&self, bits: &mut Bits<'_>) -> Result<u16, InflateError> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=self.max_len {
            code |= bits.peek(len) as i32 >> (len - 1) & 1;
            let count = i32::from(self.counts[len as usize]);
            if code - first < count {
                bits.drop(len);
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(InflateError::BadCode)
    }
}

/// Reverse the low `len` bits of `code`.
fn reverse_bits(code: u32, len: u32) -> u32 {
    let mut out = 0;
    for i in 0..len {
        out |= ((code >> i) & 1) << (len - 1 - i);
    }
    out
}

// ─── The RFC 1951 constant tables ───────────────────────────────────────────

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
/// The order code lengths for the code-length alphabet arrive in.
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// The fixed trees of §3.2.6, which a type-1 block uses instead of sending any.
fn fixed_trees() -> (Tree, Tree) {
    let mut lit = [0u8; 288];
    for (sym, len) in lit.iter_mut().enumerate() {
        *len = match sym {
            144..=255 => 9,
            256..=279 => 7,
            // 0..=143 and 280..=287 share a length.
            _ => 8,
        };
    }
    let dist = [5u8; 30];
    (
        Tree::new(&lit).expect("the fixed literal tree is well-formed"),
        Tree::new(&dist).expect("the fixed distance tree is well-formed"),
    )
}

// ─── Inflate ────────────────────────────────────────────────────────────────

/// Inflate a raw DEFLATE stream.
///
/// `size_hint` presizes the output. It is a hint: a wrong one costs a
/// reallocation, never correctness.
///
/// # Errors
///
/// [`InflateError`] describing what in the stream did not hold up. Malformed
/// input is always an error, never a panic.
pub fn inflate_raw(data: &[u8], size_hint: Option<usize>) -> Result<Vec<u8>, InflateError> {
    let mut bits = Bits::new(data);
    let mut out: Vec<u8> = Vec::with_capacity(size_hint.unwrap_or(data.len() * 4));

    loop {
        let final_block = bits.take(1) == 1;
        let block_type = bits.take(2);

        match block_type {
            0 => {
                bits.align();
                let len = usize::from(bits.byte()) | (usize::from(bits.byte()) << 8);
                let nlen = usize::from(bits.byte()) | (usize::from(bits.byte()) << 8);
                if len != (!nlen & 0xFFFF) {
                    return Err(InflateError::StoredLengthMismatch);
                }
                out.reserve(len);
                if !bits.read_bytes(len, &mut out) {
                    return Err(InflateError::Truncated);
                }
            }
            1 => {
                let (lit, dist) = fixed_trees();
                inflate_block(&mut bits, &mut out, &lit, &dist)?;
            }
            2 => {
                let (lit, dist) = dynamic_trees(&mut bits)?;
                inflate_block(&mut bits, &mut out, &lit, &dist)?;
            }
            _ => return Err(InflateError::ReservedBlockType),
        }

        if bits.exhausted() {
            return Err(InflateError::Truncated);
        }
        if final_block {
            break;
        }
    }

    Ok(out)
}

/// Read the two trees a dynamic block carries in its header.
fn dynamic_trees(bits: &mut Bits<'_>) -> Result<(Tree, Tree), InflateError> {
    let hlit = bits.take(5) as usize + 257;
    let hdist = bits.take(5) as usize + 1;
    let hclen = bits.take(4) as usize + 4;

    let mut clen_lengths = [0u8; 19];
    for &slot in CLEN_ORDER.iter().take(hclen) {
        clen_lengths[slot] = bits.take(3) as u8;
    }
    let clen_tree = Tree::new(&clen_lengths)?;

    // The two alphabets are sent as one run-length-coded sequence, because a
    // repeat often straddles the boundary between them.
    let total = hlit + hdist;
    let mut lengths = vec![0u8; total];
    let mut i = 0;
    while i < total {
        if bits.exhausted() {
            return Err(InflateError::Truncated);
        }
        let sym = clen_tree.decode(bits)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                i += 1;
            }
            16 => {
                // Repeat the previous length 3-6 times. There must be one.
                if i == 0 {
                    return Err(InflateError::BadCode);
                }
                let prev = lengths[i - 1];
                let times = 3 + bits.take(2) as usize;
                if i + times > total {
                    return Err(InflateError::BadCode);
                }
                for _ in 0..times {
                    lengths[i] = prev;
                    i += 1;
                }
            }
            17 => {
                let times = 3 + bits.take(3) as usize;
                if i + times > total {
                    return Err(InflateError::BadCode);
                }
                i += times;
            }
            18 => {
                let times = 11 + bits.take(7) as usize;
                if i + times > total {
                    return Err(InflateError::BadCode);
                }
                i += times;
            }
            _ => return Err(InflateError::BadCode),
        }
    }

    let lit = Tree::new(&lengths[..hlit])?;
    let dist = Tree::new(&lengths[hlit..])?;
    Ok((lit, dist))
}

/// Decode symbols until the end-of-block marker.
fn inflate_block(
    bits: &mut Bits<'_>,
    out: &mut Vec<u8>,
    lit: &Tree,
    dist: &Tree,
) -> Result<(), InflateError> {
    loop {
        if bits.exhausted() {
            return Err(InflateError::Truncated);
        }
        let sym = lit.decode(bits)?;

        if sym < 256 {
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Ok(());
        }

        let index = usize::from(sym) - 257;
        if index >= LENGTH_BASE.len() {
            return Err(InflateError::BadCode);
        }
        let length =
            usize::from(LENGTH_BASE[index]) + bits.take(u32::from(LENGTH_EXTRA[index])) as usize;

        let dsym = usize::from(dist.decode(bits)?);
        if dsym >= DIST_BASE.len() {
            return Err(InflateError::BadCode);
        }
        let distance =
            usize::from(DIST_BASE[dsym]) + bits.take(u32::from(DIST_EXTRA[dsym])) as usize;

        if distance > out.len() {
            return Err(InflateError::DistanceTooFar {
                distance,
                available: out.len(),
            });
        }

        // Overlap is legal and load-bearing: distance 1 over length 258 is
        // how DEFLATE spells a run of one byte, so this copies forward one
        // byte at a time rather than block-copying.
        let start = out.len() - distance;
        out.reserve(length);
        if distance >= length {
            out.extend_from_within(start..start + length);
        } else {
            for k in 0..length {
                let byte = out[start + k];
                out.push(byte);
            }
        }
    }
}

/// Inflate a zlib stream (RFC 1950): a two-byte header, the DEFLATE body, and
/// an Adler-32 trailer, which is verified.
///
/// # Errors
///
/// [`InflateError::BadZlibHeader`] if the wrapper is not a zlib wrapper,
/// [`InflateError::ChecksumMismatch`] if the body inflates but its trailer
/// disagrees, and anything [`inflate_raw`] can return for the body itself.
pub fn inflate(data: &[u8], size_hint: Option<usize>) -> Result<Vec<u8>, InflateError> {
    if data.len() < 6 {
        return Err(InflateError::BadZlibHeader(
            "a zlib stream is at least 6 bytes",
        ));
    }
    let cmf = u32::from(data[0]);
    let flg = u32::from(data[1]);
    if cmf & 0x0F != 8 {
        return Err(InflateError::BadZlibHeader(
            "the compression method is not DEFLATE",
        ));
    }
    // FCHECK: the header as a big-endian u16 must be a multiple of 31. It is
    // the only integrity check the header carries.
    if ((cmf << 8) | flg) % 31 != 0 {
        return Err(InflateError::BadZlibHeader(
            "the header fails its FCHECK multiple-of-31 test",
        ));
    }
    if flg & 0x20 != 0 {
        return Err(InflateError::BadZlibHeader(
            "a preset dictionary is not supported",
        ));
    }

    let body = &data[2..data.len() - 4];
    let out = inflate_raw(body, size_hint)?;

    let trailer = &data[data.len() - 4..];
    let expected = u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let found = adler32(&out);
    if found != expected {
        return Err(InflateError::ChecksumMismatch { found, expected });
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bit reader against an independently written one.
    ///
    /// Not a round-trip test: a round trip would pass if both the writer and
    /// the reader were wrong in the same direction. This reads the same
    /// buffer through `Bits` and through a reader written straight from the
    /// definition — bit `i` is bit `i % 8` of byte `i / 8`, least
    /// significant first — with the widths varying so the fast refill is
    /// entered at every possible value of `have`.
    #[test]
    fn the_bit_reader_agrees_with_the_definition() {
        fn reference(src: &[u8], at: usize, n: u32) -> u32 {
            let mut v = 0u32;
            for b in 0..n as usize {
                let i = at + b;
                let bit = if i / 8 < src.len() {
                    u32::from(src[i / 8] >> (i % 8) & 1)
                } else {
                    0
                };
                v |= bit << b;
            }
            v
        }

        let mut src = vec![0u8; 4096];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for b in &mut src {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x >> 24).to_le_bytes()[0];
        }

        // Every starting width from 1 to 16, so the refill is reached with
        // `have` at every residue, and run past the end of the buffer so the
        // phantom-zero tail is covered too.
        for first in 1..=16u32 {
            let mut bits = Bits::new(&src);
            let mut at = 0usize;
            let mut n = first;
            while at + 32 <= src.len() * 8 + 64 {
                assert_eq!(
                    bits.take(n),
                    reference(&src, at, n),
                    "at bit {at}, width {n}"
                );
                at += n as usize;
                n = 1 + (n % 16);
            }
        }
    }

    #[test]
    fn reverses_bits_within_a_width() {
        assert_eq!(reverse_bits(0b1, 1), 0b1);
        assert_eq!(reverse_bits(0b10, 2), 0b01);
        assert_eq!(reverse_bits(0b1100, 4), 0b0011);
        assert_eq!(reverse_bits(0b1010_1010, 8), 0b0101_0101);
    }

    #[test]
    fn rejects_an_over_subscribed_tree() {
        // Three one-bit codes do not fit in a binary tree of depth one;
        // Kraft's inequality is what notices.
        assert!(Tree::new(&[1, 1, 1]).is_err());
        // Two is exactly right, and one is under-subscribed but legal.
        assert!(Tree::new(&[1, 1]).is_ok());
    }

    #[test]
    fn rejects_reserved_block_type() {
        // 1 final bit + type 3 = 0b111 in the first byte.
        assert_eq!(
            inflate_raw(&[0b0000_0111], None),
            Err(InflateError::ReservedBlockType)
        );
    }

    #[test]
    fn rejects_a_stored_block_whose_lengths_disagree() {
        // final=1, type=0, then LEN=1 with a wrong NLEN.
        let stream = [0b0000_0001, 0x01, 0x00, 0x00, 0x00, 0x41];
        assert_eq!(
            inflate_raw(&stream, None),
            Err(InflateError::StoredLengthMismatch)
        );
    }

    #[test]
    fn rejects_a_short_zlib_stream() {
        assert!(matches!(
            inflate(&[0x78, 0x9c], None),
            Err(InflateError::BadZlibHeader(_))
        ));
    }

    #[test]
    fn rejects_a_header_that_fails_fcheck() {
        let bad = [0x78, 0x9d, 0, 0, 0, 0];
        assert!(matches!(
            inflate(&bad, None),
            Err(InflateError::BadZlibHeader(_))
        ));
    }
}
