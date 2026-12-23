//! Base64, standard alphabet with `=` padding (RFC 4648 §4).
//!
//! Byte-for-byte identical to `ansimax`'s `base64Encode`, which is the whole
//! point: the engine is a faster implementation of a published contract, not a
//! second opinion about what base64 means.

const ENCODE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `256` entries so a byte indexes it without a bounds branch; `INVALID`
/// marks everything outside the alphabet.
const INVALID: u8 = 0xFF;
const DECODE: [u8; 256] = {
    let mut table = [INVALID; 256];
    let mut i = 0;
    // `for` is not allowed in a const fn context on this edition, so: while.
    while i < 64 {
        #[allow(clippy::cast_possible_truncation, reason = "i < 64")]
        {
            table[ENCODE[i] as usize] = i as u8;
        }
        i += 1;
    }
    table
};

/// Encoded length of `n` bytes, padding included.
#[must_use]
pub const fn encoded_len(n: usize) -> usize {
    n.div_ceil(3) * 4
}

/// The scalar encoder, appending to `out`.
///
/// Split out so the vector path can finish its last partial group through
/// this exact function rather than through a second copy of the padding
/// rules. A spec implemented twice is a spec implemented once and
/// transcribed once.
fn encode_into(data: &[u8], out: &mut Vec<u8>) {
    let mut chunks = data.chunks_exact(3);
    for c in &mut chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        // One four-byte append rather than four one-byte pushes. Measured,
        // not assumed: the push form ran at 1.08 GB/s against 1.73 for a
        // tight loop writing into a slice, and that 60% was the capacity
        // check repeating four times per group. It matters because this is
        // the path a machine without AVX2 actually runs.
        out.extend_from_slice(&[
            ENCODE[(n >> 18) as usize & 63],
            ENCODE[(n >> 12) as usize & 63],
            ENCODE[(n >> 6) as usize & 63],
            ENCODE[n as usize & 63],
        ]);
    }

    match chunks.remainder() {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(ENCODE[(n >> 18) as usize & 63]);
            out.push(ENCODE[(n >> 12) as usize & 63]);
            out.push(b'=');
            out.push(b'=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(ENCODE[(n >> 18) as usize & 63]);
            out.push(ENCODE[(n >> 12) as usize & 63]);
            out.push(ENCODE[(n >> 6) as usize & 63]);
            out.push(b'=');
        }
        _ => {}
    }
}

/// base64 of `data`, by the scalar loop. The fallback where the CPU has no
/// AVX2, and the reference the vector path is checked against.
///
/// The output is pure ASCII by construction — every byte written comes from
/// `ENCODE` or is `b'='` — so the final UTF-8 check is skipped. The
/// `debug_assert` in [`finish`] keeps that claim honest in test builds.
#[must_use]
pub fn encode_scalar(data: &[u8]) -> String {
    let mut out = Vec::with_capacity(encoded_len(data.len()));
    encode_into(data, &mut out);
    finish(out)
}

/// # Panics
/// Never: every byte written by either path is from `ENCODE` or `b'='`.
fn finish(out: Vec<u8>) -> String {
    debug_assert!(out.is_ascii());
    // SAFETY: every byte written above is from `ENCODE` (ASCII letters,
    // digits, `+`, `/`) or `b'='`. The buffer cannot hold a non-ASCII byte.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Why a base64 string could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// A character outside the alphabet, at this byte offset.
    BadCharacter(usize),
    /// Length is not a multiple of four, or padding sits in the wrong place.
    BadLength(usize),
}

// ─── Encoding, vectorized ───────────────────────────────────────────────────

#[cfg(target_arch = "x86_64")]
// `_mm256_loadu_si256` and `_mm256_storeu_si256` are the *unaligned* forms —
// the `u` is the whole point of choosing them — so the alignment lint is
// reading the cast and not the instruction.
#[allow(
    clippy::cast_ptr_alignment,
    reason = "loadu and storeu take an unaligned pointer by definition"
)]
mod simd {
    use super::{encode_into, encoded_len, finish};
    #[allow(
        clippy::wildcard_imports,
        reason = "intrinsics are the vocabulary here"
    )]
    use std::arch::x86_64::*;

    /// `vpmulhuw`, spelled so that the optimiser cannot take it away.
    ///
    /// This is here because of a measurement, not a preference. Written as
    /// `_mm256_mulhi_epu16` against a constant multiplier, LLVM recognises
    /// that multiplying high by 0x0400 and 0x0040 is shifting right by 6 and
    /// by 10, and rewrites the multiply as shifts — a fine trade if AVX2
    /// could shift 16-bit lanes by differing amounts. It cannot; `vpsrlvw`
    /// is AVX-512. So the rewrite widens to 32-bit lanes with `vpmovzxwd`,
    /// shifts with `vpsrlvd` and narrows back, undoing the one idea the
    /// algorithm is built on.
    ///
    /// The disassembly said it plainly: the intrinsics version contained no
    /// `vpmulhuw` at all, and two `vpmovzxwd` and two `vpsrlvd` instead.
    /// Forcing the instruction is **1.41x** end to end, measured, and is the
    /// only assembly in this crate.
    ///
    /// # Safety
    /// Requires AVX2.
    #[target_feature(enable = "avx2")]
    unsafe fn mulhi(a: __m256i, b: __m256i) -> __m256i {
        let r: __m256i;
        // SAFETY: one instruction, three register operands, no memory and
        // no flags. `pure` is accurate: the result depends on the inputs
        // alone.
        unsafe {
            std::arch::asm!(
                "vpmulhuw {r}, {a}, {b}",
                r = lateout(ymm_reg) r,
                a = in(ymm_reg) a,
                b = in(ymm_reg) b,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        r
    }

    /// Muła–Lemire: 24 bytes in, 32 out, per iteration.
    ///
    /// The four arithmetic steps between the shuffle and the lookup are the
    /// part worth reading. Splitting a 24-bit group into four 6-bit fields
    /// would want shifts by 18, 12, 6 and 0 — four different shift amounts,
    /// which no SIMD unit will do in one instruction. So the fields are
    /// moved by *multiplication* instead: multiplying high by 0x0400 is a
    /// shift right by 6 and by 0x0040 a shift right by 10, in the same
    /// instruction on alternating 16-bit lanes, and `mullo` does the two
    /// left shifts the same way. Two multiplies replace four shifts and all
    /// the lane-crossing that assembling them would need.
    ///
    /// # Safety
    /// Caller must have checked for AVX2.
    #[target_feature(enable = "avx2")]
    pub unsafe fn encode(data: &[u8]) -> String {
        let mut out: Vec<u8> = Vec::with_capacity(encoded_len(data.len()));

        let shuf = _mm256_setr_epi8(
            1, 0, 2, 1, 4, 3, 5, 4, 7, 6, 8, 7, 10, 9, 11, 10, 1, 0, 2, 1, 4, 3, 5, 4, 7, 6, 8, 7,
            10, 9, 11, 10,
        );
        // Index 13 is `A`: an input below 26 saturates to zero and then has
        // 13 or-ed in, which is how the uppercase range gets its own slot
        // without a second compare.
        let shift_lut = _mm256_setr_epi8(
            b'a'.cast_signed() - 26,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'+'.cast_signed() - 62,
            b'/'.cast_signed() - 63,
            b'A'.cast_signed(),
            0,
            0,
            b'a'.cast_signed() - 26,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'0'.cast_signed() - 52,
            b'+'.cast_signed() - 62,
            b'/'.cast_signed() - 63,
            b'A'.cast_signed(),
            0,
            0,
        );

        let mut i = 0usize;
        let mut o = 0usize;

        // 32 bytes have to be readable even though only 24 are consumed,
        // because the load is what feeds the lane split.
        while i + 32 <= data.len() {
            // SAFETY: the loop condition keeps the 32-byte load inside
            // `data`. The store lands at `o`, which advances 32 per 24 bytes
            // consumed and so stays below `encoded_len(data.len())` — the
            // capacity reserved above — for every `i` that enters the loop.
            unsafe {
                let raw = _mm256_loadu_si256(data.as_ptr().add(i).cast::<__m256i>());
                // `pshufb` cannot cross the 128-bit halves, so the bytes it
                // needs are placed into both halves first: dwords 0-3
                // below, 3-6 above, which is data[0..16] and data[12..28].
                let spread =
                    _mm256_permutevar8x32_epi32(raw, _mm256_setr_epi32(0, 1, 2, 3, 3, 4, 5, 6));
                let grouped = _mm256_shuffle_epi8(spread, shuf);

                let hi =
                    _mm256_and_si256(grouped, _mm256_set1_epi32(0x0fc0_fc00_u32.cast_signed()));
                let hi = mulhi(hi, _mm256_set1_epi32(0x0400_0040));
                let lo = _mm256_and_si256(grouped, _mm256_set1_epi32(0x003f_03f0));
                let lo = _mm256_mullo_epi16(lo, _mm256_set1_epi32(0x0100_0010));
                let indices = _mm256_or_si256(hi, lo);

                let bucket = _mm256_subs_epu8(indices, _mm256_set1_epi8(51));
                let upper = _mm256_cmpgt_epi8(_mm256_set1_epi8(26), indices);
                let bucket = _mm256_or_si256(bucket, _mm256_and_si256(upper, _mm256_set1_epi8(13)));
                let ascii = _mm256_add_epi8(_mm256_shuffle_epi8(shift_lut, bucket), indices);

                _mm256_storeu_si256(out.as_mut_ptr().add(o).cast::<__m256i>(), ascii);
            }
            i += 24;
            o += 32;
        }

        // SAFETY: the loop wrote exactly `o` bytes into the reserved
        // capacity, and `o` is a multiple of 32.
        unsafe { out.set_len(o) };

        // `i` is a multiple of 24 and so a multiple of 3: the tail starts on
        // a group boundary, and the scalar path owns the padding rules.
        encode_into(&data[i..], &mut out);
        finish(out)
    }
}

#[cfg(target_arch = "x86_64")]
fn has_avx2() -> bool {
    std::is_x86_feature_detected!("avx2")
}

/// Which implementation [`encode`] will use on this machine.
#[must_use]
pub fn encode_backend() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        return "avx2";
    }
    "scalar"
}

/// Encode `data` as base64 with padding.
///
/// Vectorized where the CPU has AVX2 and scalar where it does not. The two
/// produce identical output by construction and the tests hold them to it
/// over every length to 4 KB; [`encode_backend`] says which one ran.
#[must_use]
pub fn encode(data: &[u8]) -> String {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        // SAFETY: `has_avx2` just confirmed the feature.
        return unsafe { simd::encode(data) };
    }
    encode_scalar(data)
}

/// Decode a padded base64 string.
///
/// Strict on purpose: no whitespace skipping, no accepting missing padding.
/// A decoder that quietly repairs its input is a decoder that disagrees with
/// the next one about what the bytes were.
///
/// # Errors
///
/// [`DecodeError::BadLength`] if the input's length is not a multiple of
/// four, and [`DecodeError::BadCharacter`] for a byte outside the alphabet or
/// a `=` anywhere but the final group's tail.
pub fn decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    let src = text.as_bytes();
    if src.is_empty() {
        return Ok(Vec::new());
    }
    if !src.len().is_multiple_of(4) {
        return Err(DecodeError::BadLength(src.len()));
    }

    // Padding only ever occupies the last one or two positions.
    let padding = if src[src.len() - 1] == b'=' {
        if src[src.len() - 2] == b'=' {
            2
        } else {
            1
        }
    } else {
        0
    };

    let groups = src.len() / 4;
    let mut out = Vec::with_capacity(groups * 3 - padding);

    for (g, chunk) in src.chunks_exact(4).enumerate() {
        let last = g == groups - 1;
        let mut n = 0u32;
        for (k, &byte) in chunk.iter().enumerate() {
            // `=` is legal only in the final group, and only in the tail.
            if byte == b'=' {
                let allowed = last && k >= 4 - padding;
                if !allowed {
                    return Err(DecodeError::BadCharacter(g * 4 + k));
                }
                n <<= 6;
                continue;
            }
            let v = DECODE[byte as usize];
            if v == INVALID {
                return Err(DecodeError::BadCharacter(g * 4 + k));
            }
            n = (n << 6) | u32::from(v);
        }
        // Truncation is the decoding: three bytes are packed into 24 bits
        // and each cast takes the eight that belong to it.
        #[allow(clippy::cast_possible_truncation, reason = "packing is the algorithm")]
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        let keep = if last { 3 - padding } else { 3 };
        out.extend_from_slice(&bytes[..keep]);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vector path is an optimization, so the only thing that matters
    /// is that it encodes the same string. Every length to 4 KB, which
    /// crosses the 24-byte group boundary in all three remainder cases and
    /// exercises the handover to the scalar tail at every offset.
    #[test]
    fn encode_backends_agree_at_every_length() {
        #[cfg(target_arch = "x86_64")]
        {
            if !has_avx2() {
                eprintln!("no AVX2 here; only one base64 backend to check");
                return;
            }
            let data: Vec<u8> = (0..4100u32)
                .map(|i| i.wrapping_mul(31).wrapping_add(7).to_le_bytes()[0])
                .collect();
            for len in 0..=4096usize {
                let want = encode_scalar(&data[..len]);
                // SAFETY: guarded above.
                let got = unsafe { simd::encode(&data[..len]) };
                assert_eq!(got, want, "length {len}");
            }
        }
    }

    #[test]
    fn the_encode_backend_names_itself() {
        let name = encode_backend();
        assert!(
            matches!(name, "avx2" | "scalar"),
            "unexpected backend {name}"
        );
    }

    #[test]
    fn matches_the_rfc_4648_vectors() {
        // The vectors exist so an implementation cannot be self-consistently
        // wrong, which is the failure mode a round-trip test cannot see.
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(input.as_bytes()), want, "encoding {input:?}");
            assert_eq!(decode(want).unwrap(), input.as_bytes(), "decoding {want:?}");
        }
    }

    #[test]
    fn encodes_the_documented_example() {
        assert_eq!(encode(b"ansimax"), "YW5zaW1heA==");
    }

    #[test]
    fn round_trips_every_length_up_to_four_groups() {
        let data: Vec<u8> = (0u8..=255).collect();
        for len in 0..=12 {
            let slice = &data[..len];
            assert_eq!(decode(&encode(slice)).unwrap(), slice, "length {len}");
        }
    }

    #[test]
    fn round_trips_all_256_byte_values() {
        let data: Vec<u8> = (0u8..=255).collect();
        assert_eq!(decode(&encode(&data)).unwrap(), data);
    }

    #[test]
    fn rejects_rather_than_repairs() {
        assert_eq!(decode("Zm9v!A=="), Err(DecodeError::BadCharacter(4)));
        assert_eq!(decode("Zm9"), Err(DecodeError::BadLength(3)));
        // Padding in the middle is not padding, it is a bad character.
        assert_eq!(decode("Zm=vZm9v"), Err(DecodeError::BadCharacter(2)));
        // Whitespace is not skipped: a decoder that repairs its input is a
        // decoder that disagrees with the next one.
        assert_eq!(decode("Zm9v Zm9v"), Err(DecodeError::BadLength(9)));
    }
}
