//! CRC-32 (IEEE, as PNG and gzip use it) and Adler-32 (as zlib uses it).
//!
//! Both are byte-exact against `ansimax`. There is no latitude here: a
//! checksum that disagrees is not a different trade-off, it is wrong.

// The slicing-by-16 unrolling needs sixteen one-letter table indices in one
// expression; naming them `byte_a`..`byte_p` would make it longer and no
// clearer. The casts are all `& 0xFF` or a shift of a `u32`.
#![allow(
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a 16-way unrolled XOR tree reads better with short names; the test fixtures cast small positive indices"
)]

/// The reflected IEEE 802.3 polynomial, `0xEDB88320`.
const POLY: u32 = 0xEDB8_8320;

/// Sixteen tables of 256 entries: `TABLES[k][b]` is the CRC contribution of
/// byte `b` sitting `k` positions from the end of the current window.
///
/// This is slicing-by-16. The byte-at-a-time loop has a loop-carried
/// dependency — every iteration needs the previous CRC — so the CPU cannot
/// overlap iterations however wide it is. Sixteen tables break that: sixteen
/// independent lookups are issued, then `XOR`ed together at the end.
///
/// Built at compile time, so the 16 KiB lives in `.rodata` rather than being
/// computed on first use behind a `OnceLock` check on every call.
const TABLES: [[u32; 256]; 16] = {
    let mut t = [[0u32; 256]; 16];

    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { POLY ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[0][n] = c;
        n += 1;
    }

    // Each further table is the previous one pushed one byte further back.
    let mut level = 1;
    while level < 16 {
        let mut n = 0;
        while n < 256 {
            let prev = t[level - 1][n];
            t[level][n] = t[0][(prev & 0xFF) as usize] ^ (prev >> 8);
            n += 1;
        }
        level += 1;
    }

    t
};

/// CRC-32 of `data`, continuing from `seed`.
///
/// `seed` is a previously returned CRC, so a stream can be checksummed in
/// pieces: `crc32(b, crc32(a, 0)) == crc32(&[a, b].concat(), 0)`.
#[must_use]
pub fn crc32(data: &[u8], seed: u32) -> u32 {
    let mut c = !seed;

    let mut chunks = data.chunks_exact(16);
    for chunk in &mut chunks {
        // The first four bytes mix into the running CRC; the other twelve are
        // independent of it, which is the whole point.
        let a = c ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let b = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let d = u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        let e = u32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);

        c = TABLES[15][(a & 0xFF) as usize]
            ^ TABLES[14][((a >> 8) & 0xFF) as usize]
            ^ TABLES[13][((a >> 16) & 0xFF) as usize]
            ^ TABLES[12][(a >> 24) as usize]
            ^ TABLES[11][(b & 0xFF) as usize]
            ^ TABLES[10][((b >> 8) & 0xFF) as usize]
            ^ TABLES[9][((b >> 16) & 0xFF) as usize]
            ^ TABLES[8][(b >> 24) as usize]
            ^ TABLES[7][(d & 0xFF) as usize]
            ^ TABLES[6][((d >> 8) & 0xFF) as usize]
            ^ TABLES[5][((d >> 16) & 0xFF) as usize]
            ^ TABLES[4][(d >> 24) as usize]
            ^ TABLES[3][(e & 0xFF) as usize]
            ^ TABLES[2][((e >> 8) & 0xFF) as usize]
            ^ TABLES[1][((e >> 16) & 0xFF) as usize]
            ^ TABLES[0][(e >> 24) as usize];
    }

    for &byte in chunks.remainder() {
        c = TABLES[0][((c ^ u32::from(byte)) & 0xFF) as usize] ^ (c >> 8);
    }

    !c
}

/// The byte-at-a-time CRC, kept so the benchmark has something honest to
/// compare slicing-by-16 against. An optimization with no baseline beside it
/// is a claim, not a measurement.
#[must_use]
pub fn crc32_simple(data: &[u8], seed: u32) -> u32 {
    let mut c = !seed;
    for &byte in data {
        c = TABLES[0][((c ^ u32::from(byte)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// The largest number of bytes that can be summed into `b` before it could
/// overflow 32 bits, so the two modulos run once per block rather than once
/// per byte.
const NMAX: usize = 5552;

/// Adler-32: two running sums modulo 65521.
///
/// 65521 is the largest prime below 2^16, and the primality is what earns it
/// its place: a prime modulus spreads a single-byte change across both sums
/// instead of letting the two changes cancel.
#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;

    for block in data.chunks(NMAX) {
        // Unrolled by 16, zlib's DO16. `ansimax` measured this as *slower*
        // in JavaScript — V8 optimizes the tight bounded loop better than the
        // hand-unrolled form — and the note in its source says so. Rust is
        // the other case: there is no JIT to get in the way of, and the
        // unrolled form lets the adds for `a` issue ahead of the dependent
        // adds for `b`. Measured, not inherited: see `benches/encoders.rs`.
        let mut rest = block;
        while rest.len() >= 16 {
            let c = &rest[..16];
            for &byte in c {
                a += u32::from(byte);
                b += a;
            }
            rest = &rest[16..];
        }
        for &byte in rest {
            a += u32::from(byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }

    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The check value every CRC-32 implementation is expected to produce for
    /// the nine ASCII digits. If this is wrong, nothing downstream matters.
    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789", 0), 0xCBF4_3926);
    }

    #[test]
    fn crc32_agrees_with_the_byte_at_a_time_loop() {
        // Slicing-by-16 is an optimization, so the only thing that matters is
        // that it computes the same function. Every length around the
        // 16-byte block boundary, where a bad remainder would hide.
        let data: Vec<u8> = (0..300).map(|i| (i * 37 + 11) as u8).collect();
        for len in 0..data.len() {
            assert_eq!(
                crc32(&data[..len], 0),
                crc32_simple(&data[..len], 0),
                "length {len}"
            );
        }
    }

    #[test]
    fn crc32_resumes_from_a_seed() {
        let data: Vec<u8> = (0u8..=255).collect();
        for split in [0usize, 1, 15, 16, 17, 128, 255, 256] {
            let (head, tail) = data.split_at(split);
            assert_eq!(
                crc32(tail, crc32(head, 0)),
                crc32(&data, 0),
                "split at {split}"
            );
        }
    }

    /// Values taken from zlib itself, read off the trailer of a
    /// `zlib.deflateSync` stream. The first expectation written here by hand
    /// was wrong (`abc`), and only an outside oracle could say so — which is
    /// the argument for using one rather than a value that looks plausible.
    #[test]
    fn adler32_matches_zlib() {
        assert_eq!(adler32(b""), 1);
        assert_eq!(adler32(b"a"), 0x0062_0062);
        assert_eq!(adler32(b"abc"), 0x024D_0127);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn adler32_handles_more_than_one_nmax_block() {
        // Past NMAX the sums must be reduced, and an off-by-one in the
        // chunking shows up only here.
        let data = vec![0xFFu8; NMAX * 2 + 7];
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &byte in &data {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(adler32(&data), (b << 16) | a);
    }
}
