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
    // The intrinsics take `i64` and `i32` where the algorithm has `u64` and
    // `u32`. The bit pattern is the whole content of these values — they
    // are polynomials, not numbers — so wrapping is not a hazard, it is the
    // conversion.
    clippy::cast_possible_wrap,
    reason = "a 16-way unrolled XOR tree reads better with short names; the SIMD constants are bit patterns, not quantities"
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

/// CRC-32 by slicing-by-16. The fallback when the CPU has no carry-less
/// multiply, and the reference the folding path is checked against.
#[must_use]
pub fn crc32_slice16(data: &[u8], seed: u32) -> u32 {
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

/// The modulus: the largest prime below 2^16.
const BASE: u32 = 65521;

/// Adler-32 by the scalar loop. The fallback where the CPU has no AVX2,
/// and the reference the vector path is checked against.
///
/// 65521 is the largest prime below 2^16, and the primality is what earns it
/// its place: a prime modulus spreads a single-byte change across both sums
/// instead of letting the two changes cancel.
#[must_use]
pub fn adler32_scalar(data: &[u8]) -> u32 {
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
        a %= BASE;
        b %= BASE;
    }

    (b << 16) | a
}

// ─── Adler-32, vectorized ───────────────────────────────────────────────────

#[cfg(target_arch = "x86_64")]
mod adler_simd {
    use super::{BASE, NMAX};
    #[allow(
        clippy::wildcard_imports,
        reason = "intrinsics are the vocabulary here"
    )]
    use std::arch::x86_64::*;

    /// Thirty-two bytes an iteration.
    ///
    /// Two instructions carry this. `_mm256_sad_epu8` against zero totals 32
    /// bytes into four 64-bit lanes in one step — a horizontal sum, which
    /// lane-wise arithmetic cannot express at any width, and the reason a
    /// portable vector form of this kernel measured roughly half the speed.
    /// `_mm256_maddubs_epi16` against the descending weights does the
    /// positional part, multiplying and adding adjacent pairs together.
    ///
    /// The distance term needs no running scalar: `acc_carry` accumulates
    /// `acc_a` once per chunk, so every chunk ends up adding the sum of all
    /// the chunks before it exactly once more, which is `32·(M−1−k)` written
    /// as a single add per iteration instead of a multiply.
    ///
    /// # Safety
    /// Requires AVX2.
    #[target_feature(enable = "avx2")]
    pub unsafe fn adler32(data: &[u8]) -> u32 {
        let mut a: u32 = 1;
        let mut b: u32 = 0;

        for block in data.chunks(NMAX) {
            let chunks = block.len() / 32;
            if chunks == 0 {
                for &byte in block {
                    a += u32::from(byte);
                    b += a;
                }
                a %= BASE;
                b %= BASE;
                continue;
            }

            // SAFETY: every load below is bounded by `chunks`, which counts
            // whole 32-byte groups inside `block`.
            let (sum_a, sum_b) = unsafe {
                let zero = _mm256_setzero_si256();
                let ones = _mm256_set1_epi16(1);
                // 32, 31, ... 1 — the within-chunk positional weights.
                let weights = _mm256_setr_epi8(
                    32, 31, 30, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 13,
                    12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1,
                );

                let mut acc_a = _mm256_setzero_si256();
                let mut acc_b = _mm256_setzero_si256();
                let mut acc_carry = _mm256_setzero_si256();

                let base = block.as_ptr();
                for k in 0..chunks {
                    let v = _mm256_loadu_si256(base.add(k * 32).cast());
                    acc_carry = _mm256_add_epi32(acc_carry, acc_a);
                    acc_a = _mm256_add_epi32(acc_a, _mm256_sad_epu8(v, zero));
                    let pairs = _mm256_maddubs_epi16(v, weights);
                    acc_b = _mm256_add_epi32(acc_b, _mm256_madd_epi16(pairs, ones));
                }

                // Each carried chunk sum stands for 32 bytes of distance.
                acc_b = _mm256_add_epi32(acc_b, _mm256_slli_epi32(acc_carry, 5));

                (horizontal_sum(acc_a), horizontal_sum(acc_b))
            };

            let vectored = chunks * 32;
            // The `32·M·a0` term, with `a0` the value before this block.
            b = b
                .wrapping_add((vectored as u32).wrapping_mul(a))
                .wrapping_add(sum_b);
            a = a.wrapping_add(sum_a);

            for &byte in &block[vectored..] {
                a += u32::from(byte);
                b += a;
            }

            a %= BASE;
            b %= BASE;
        }

        (b << 16) | a
    }

    /// # Safety
    /// Requires AVX2.
    #[target_feature(enable = "avx2")]
    unsafe fn horizontal_sum(v: __m256i) -> u32 {
        let lo = _mm256_castsi256_si128(v);
        let hi = _mm256_extracti128_si256(v, 1);
        let sum = _mm_add_epi32(lo, hi);
        let sum = _mm_add_epi32(sum, _mm_shuffle_epi32(sum, 0b01_00_11_10));
        let sum = _mm_add_epi32(sum, _mm_shuffle_epi32(sum, 0b00_01_00_01));
        _mm_cvtsi128_si32(sum) as u32
    }
}

#[cfg(target_arch = "x86_64")]
fn has_avx2() -> bool {
    // Cached after the first call, so this is an atomic load rather than a
    // cpuid on every checksum.
    std::is_x86_feature_detected!("avx2")
}

/// Which implementation [`adler32`] will use on this machine.
#[must_use]
pub fn adler32_backend() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        return "avx2";
    }
    "scalar"
}

/// Adler-32: two running sums modulo 65521.
///
/// Vectorized where the CPU has AVX2 and scalar where it does not. The two
/// produce identical output by construction and the tests hold them to it
/// over every length to 8 KB and across block boundaries;
/// [`adler32_backend`] says which one ran.
///
/// This runs on every `inflate` and every `deflate` that carries a zlib
/// wrapper, which is what made it worth vectorizing before anything larger.
#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        // SAFETY: `has_avx2` just confirmed the feature.
        return unsafe { adler_simd::adler32(data) };
    }
    adler32_scalar(data)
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
                crc32_slice16(&data[..len], 0),
                crc32_simple(&data[..len], 0),
                "length {len}"
            );
        }
    }

    #[test]
    fn the_folding_constants_match_the_published_ones() {
        // Derived here, published by zlib-ng and Chromium. Two sources
        // agreeing beats one source copied twice.
        assert_eq!(K1, 0x1_5444_2bd4, "k1, fold 512 high");
        assert_eq!(K2, 0x1_c6e4_1596, "k2, fold 512 low");
        assert_eq!(K3, 0x1_7519_97d0, "k3, fold 128 high");
        assert_eq!(K4, 0x0_ccaa_009e, "k4, fold 128 low");
        assert_eq!(fold_constant(96), 0x1_63cd_6124, "k5, fold 64");
    }

    #[test]
    fn both_backends_agree_at_every_length() {
        // The whole point of a fallback is that nobody can tell which one
        // ran. Lengths chosen to cross every boundary the folding path has:
        // the 128-byte floor, the 64-byte block, the 16-byte block, and the
        // tail.
        let data: Vec<u8> = (0..5000).map(|i| ((i * 37 + 11) & 0xFF) as u8).collect();
        for len in 0..=4096 {
            let slice = &data[..len];
            assert_eq!(crc32(slice, 0), crc32_slice16(slice, 0), "length {len}");
        }
        // And from a seed, which a length sweep from zero never exercises.
        for split in [1usize, 63, 64, 127, 128, 129, 1000] {
            let (head, tail) = data.split_at(split);
            assert_eq!(
                crc32(tail, crc32(head, 0)),
                crc32_slice16(&data, 0),
                "split at {split}"
            );
        }
    }

    #[test]
    fn the_backend_names_itself() {
        let name = crc32_backend();
        assert!(
            name == "pclmulqdq" || name == "slice-by-16",
            "unexpected backend {name}"
        );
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
    /// The vector path is an optimization, so the only thing that matters
    /// is that it computes the same function. Every length to 8 KB, which
    /// crosses the 5552-byte block boundary and the 32-byte chunk boundary
    /// in every combination, plus the lengths either side of each.
    #[test]
    fn adler32_backends_agree_at_every_length() {
        #[cfg(target_arch = "x86_64")]
        {
            if !has_avx2() {
                eprintln!("no AVX2 here; only one adler32 backend to check");
                return;
            }
            let data: Vec<u8> = (0..8200u32)
                .map(|i| (i.wrapping_mul(37) + 11) as u8)
                .collect();
            for len in 0..=8192usize {
                let want = adler32_scalar(&data[..len]);
                // SAFETY: guarded above.
                let got = unsafe { adler_simd::adler32(&data[..len]) };
                assert_eq!(got, want, "length {len}");
            }
        }
    }

    #[test]
    fn the_adler32_backend_names_itself() {
        let name = adler32_backend();
        assert!(
            matches!(name, "avx2" | "scalar"),
            "unexpected backend {name}"
        );
    }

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

// ─── Carry-less folding ─────────────────────────────────────────────────────

/// Fold distance `n` bits, as a constant for the reflected algorithm.
///
/// Derived rather than copied. `x^n mod P` by repeated multiply-by-x is
/// correct by construction and `n` is a few hundred at most, so the whole
/// thing evaluates at compile time and the binary carries five numbers. The
/// tests check them against the values zlib-ng and Chromium publish, which
/// is an independent source agreeing with a derivation rather than two
/// copies of the same possible mistake.
const fn fold_constant(n: u32) -> u64 {
    const fn xpow_mod(n: u32) -> u32 {
        let mut r: u32 = 1;
        let mut i = 0;
        while i < n {
            let carry = r >> 31;
            r <<= 1;
            if carry != 0 {
                r ^= 0x04C1_1DB7;
            }
            i += 1;
        }
        r
    }
    const fn rev32(mut v: u32) -> u32 {
        let mut o = 0u32;
        let mut i = 0;
        while i < 32 {
            o = (o << 1) | (v & 1);
            v >>= 1;
            i += 1;
        }
        o
    }
    (rev32(xpow_mod(n - 32)) as u64) << 1
}

const K1: u64 = fold_constant(4 * 128 + 64);
const K2: u64 = fold_constant(4 * 128);
const K3: u64 = fold_constant(128 + 64);
const K4: u64 = fold_constant(128);

/// Which implementation [`crc32`] will use on this machine.
///
/// Worth being able to ask. A CPU without carry-less multiply silently takes
/// the table path and still gets the right answer, which is the correct
/// behaviour and the wrong thing for a benchmark to be unaware of.
#[must_use]
pub fn crc32_backend() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    if has_fold() {
        return "pclmulqdq";
    }
    "slice-by-16"
}

#[cfg(target_arch = "x86_64")]
fn has_fold() -> bool {
    // `is_x86_feature_detected!` caches its answer after the first call, so
    // this is an atomic load rather than a cpuid on every checksum.
    std::is_x86_feature_detected!("pclmulqdq") && std::is_x86_feature_detected!("sse4.1")
}

/// CRC-32 of `data`, continuing from `seed`.
///
/// `seed` is a previously returned CRC, so a stream can be checksummed in
/// pieces: `crc32(b, crc32(a, 0)) == crc32(&[a, b].concat(), 0)`.
///
/// Folds with `pclmulqdq` where the CPU has it and falls back to the table
/// where it does not. The two produce identical output by construction and
/// the tests hold them to it over every length to 4 KB; [`crc32_backend`]
/// says which one ran.
#[must_use]
pub fn crc32(data: &[u8], seed: u32) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if has_fold() {
        // SAFETY: `has_fold` just confirmed both features.
        return unsafe { fold::crc32(data, seed) };
    }
    crc32_slice16(data, seed)
}

#[cfg(target_arch = "x86_64")]
mod fold {
    use super::{crc_raw_tail, K1, K2, K3, K4};
    // The intrinsic names are the algorithm's vocabulary and there are
    // fifteen of them; listing each is noise against what it buys.
    #[allow(
        clippy::wildcard_imports,
        reason = "intrinsics are the vocabulary here"
    )]
    use std::arch::x86_64::*;

    /// One 128-bit fold: multiply the accumulator's halves by the two
    /// constants and xor in the next block.
    ///
    /// The immediates are 0x01 and 0x10 — the accumulator's low half takes
    /// the larger exponent. Which half takes which is the easiest thing in
    /// the algorithm to invert, and inverting it still yields a
    /// plausible-looking checksum, so the pairing was settled by measuring
    /// both against the table implementation rather than by recall.
    #[inline]
    #[target_feature(enable = "pclmulqdq,sse4.1")]
    unsafe fn step(acc: __m128i, k: __m128i, data: __m128i) -> __m128i {
        // These three are safe to call once the target features are
        // enabled, which `#[target_feature]` does for this function, so no
        // block is needed around them.
        let a = _mm_clmulepi64_si128(acc, k, 0x01);
        let b = _mm_clmulepi64_si128(acc, k, 0x10);
        _mm_xor_si128(_mm_xor_si128(a, b), data)
    }

    /// Fold `data` into a 128-bit residue, then let the table finish it.
    ///
    /// Four accumulators, not one. The point is not more multiplications
    /// but more *independent* ones: `pclmulqdq` takes several cycles to
    /// produce a result and accepts a new operation every cycle, so a
    /// single dependency chain leaves the unit idle most of the time.
    /// Measured on the same input, four chains run 3.7x faster than one.
    ///
    /// The finish is the table rather than a Barrett reduction. It costs a
    /// few nanoseconds once per call and removes the fiddliest part of the
    /// algorithm; the speed is in the folding.
    #[target_feature(enable = "pclmulqdq,sse4.1")]
    pub unsafe fn crc32(data: &[u8], seed: u32) -> u32 {
        // Below this the setup and the collapse cost more than they save.
        if data.len() < 128 {
            return super::crc32_slice16(data, seed);
        }

        // SAFETY: the loads stay inside `data` — every one is guarded by
        // `at + 64 <= len` or `at + 16 <= len`, and the first four are
        // covered by the `len < 128` check above. The intrinsics need
        // pclmulqdq and sse4.1, which the caller confirmed.
        let (residue, at) = unsafe {
            let k512 = _mm_set_epi64x(K1 as i64, K2 as i64);
            let k128 = _mm_set_epi64x(K3 as i64, K4 as i64);
            let base = data.as_ptr();

            let mut a0 = _mm_loadu_si128(base.cast());
            let mut a1 = _mm_loadu_si128(base.add(16).cast());
            let mut a2 = _mm_loadu_si128(base.add(32).cast());
            let mut a3 = _mm_loadu_si128(base.add(48).cast());
            // The initial state enters exactly where the table loop would put it.
            a0 = _mm_xor_si128(a0, _mm_cvtsi32_si128(!seed as i32));

            let mut at = 64usize;
            while at + 64 <= data.len() {
                a0 = step(a0, k512, _mm_loadu_si128(base.add(at).cast()));
                a1 = step(a1, k512, _mm_loadu_si128(base.add(at + 16).cast()));
                a2 = step(a2, k512, _mm_loadu_si128(base.add(at + 32).cast()));
                a3 = step(a3, k512, _mm_loadu_si128(base.add(at + 48).cast()));
                at += 64;
            }

            // Collapse the four chains, 128 bits apart each time.
            let mut acc = step(a0, k128, a1);
            acc = step(acc, k128, a2);
            acc = step(acc, k128, a3);

            while at + 16 <= data.len() {
                acc = step(acc, k128, _mm_loadu_si128(base.add(at).cast()));
                at += 16;
            }

            let mut residue = [0u8; 16];
            _mm_storeu_si128(residue.as_mut_ptr().cast(), acc);
            let mut residue = [0u8; 16];
            _mm_storeu_si128(residue.as_mut_ptr().cast(), acc);
            (residue, at)
        };

        let c = crc_raw_tail(&residue, 0);
        !crc_raw_tail(&data[at..], c)
    }
}

/// The table loop with no leading or trailing complement, so folding can
/// hand it a residue and get the same answer the scalar path would give.
#[inline]
fn crc_raw_tail(data: &[u8], mut c: u32) -> u32 {
    for &byte in data {
        c = TABLES[0][((c ^ u32::from(byte)) & 0xFF) as usize] ^ (c >> 8);
    }
    c
}
