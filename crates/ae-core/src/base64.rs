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

/// Encode `data` as base64 with padding.
///
/// The output is pure ASCII by construction — every byte written comes from
/// `ENCODE` or is `b'='` — so the final UTF-8 check is skipped. The
/// `debug_assert` keeps that claim honest in test builds.
#[must_use]
pub fn encode(data: &[u8]) -> String {
    // Exact: four output bytes per three input bytes, rounded up.
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);

    let mut chunks = data.chunks_exact(3);
    for c in &mut chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        out.push(ENCODE[(n >> 18) as usize & 63]);
        out.push(ENCODE[(n >> 12) as usize & 63]);
        out.push(ENCODE[(n >> 6) as usize & 63]);
        out.push(ENCODE[n as usize & 63]);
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

    debug_assert!(out.is_ascii());
    // SAFETY: every byte pushed above is from `ENCODE` (ASCII letters, digits,
    // `+`, `/`) or `b'='`. The buffer cannot hold a non-ASCII byte.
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
