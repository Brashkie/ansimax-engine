//! The N-API surface of `ansimax-engine`.
//!
//! Thin on purpose: every function here converts arguments, calls `ae-core`,
//! and converts the result back. Logic lives in `ae-core`, where it can be
//! tested by `cargo test` without a Node process in the loop.
//!
//! Error messages carry the same `ANSIMAX_*` codes `ansimax` throws, because
//! code that catches those must keep working when the import changes.

#![deny(clippy::all)]

use napi::bindgen_prelude::*;
use napi_derive::napi;

/// Base64-encode a byte buffer. Matches `ansimax`'s `base64Encode`.
#[napi]
#[must_use]
pub fn base64_encode(data: Uint8Array) -> String {
    ae_core::base64_encode(&data)
}

/// Decode a padded base64 string. Strict: no whitespace, no missing padding.
#[napi]
pub fn base64_decode(text: String) -> Result<Uint8Array> {
    match ae_core::base64_decode(&text) {
        Ok(bytes) => Ok(Uint8Array::new(bytes)),
        Err(ae_core::DecodeError::BadCharacter(at)) => Err(Error::new(
            Status::InvalidArg,
            format!("ANSIMAX_BASE64_INPUT: base64Decode found a character outside the alphabet at {at}"),
        )),
        Err(ae_core::DecodeError::BadLength(len)) => Err(Error::new(
            Status::InvalidArg,
            format!("ANSIMAX_BASE64_INPUT: base64Decode needs a length that is a multiple of 4, got {len}"),
        )),
    }
}

/// Inflate a raw DEFLATE stream. Matches `ansimax`'s `inflateRaw`.
#[napi]
pub fn inflate_raw(data: Uint8Array, size_hint: Option<u32>) -> Result<Uint8Array> {
    ae_core::inflate_raw(&data, size_hint.map(|n| n as usize))
        .map(Uint8Array::new)
        .map_err(|e| Error::new(Status::GenericFailure, format!("ANSIMAX_DEFLATE: {e}")))
}

/// Inflate a zlib stream, verifying its Adler-32 trailer.
#[napi]
pub fn inflate(data: Uint8Array, size_hint: Option<u32>) -> Result<Uint8Array> {
    ae_core::inflate(&data, size_hint.map(|n| n as usize))
        .map(Uint8Array::new)
        .map_err(|e| Error::new(Status::GenericFailure, format!("ANSIMAX_DEFLATE: {e}")))
}

/// CRC-32 (IEEE), continuing from `seed`.
#[napi]
#[must_use]
pub fn crc32(data: Uint8Array, seed: Option<u32>) -> u32 {
    ae_core::crc32(&data, seed.unwrap_or(0))
}

/// Which CRC-32 implementation this machine will use: `pclmulqdq` where the
/// CPU has carry-less multiply, `slice-by-16` otherwise.
///
/// Exposed because the fallback is silent by design. A machine without the
/// instruction still gets the right answer, which is correct at runtime and
/// exactly what a benchmark should not be unaware of.
#[napi]
#[must_use]
pub fn crc32_backend() -> String {
    ae_core::checksum::crc32_backend().to_owned()
}

/// Which base64 encoder this machine will use: `avx2` where the CPU has
/// it, `scalar` otherwise.
#[napi]
#[must_use]
pub fn base64_backend() -> String {
    ae_core::base64::encode_backend().to_owned()
}

/// Which Adler-32 implementation this machine will use: `avx2` where the
/// CPU has it, `scalar` otherwise.
///
/// Exposed for the same reason as [`crc32_backend`]: the fallback is
/// silent, correct, and about fourteen times slower.
#[napi]
#[must_use]
pub fn adler32_backend() -> String {
    ae_core::checksum::adler32_backend().to_owned()
}

/// Adler-32, the checksum a zlib stream ends with.
#[napi]
#[must_use]
pub fn adler32(data: Uint8Array) -> u32 {
    ae_core::adler32(&data)
}

// ─── Boundary probes ────────────────────────────────────────────────────────
//
// Not part of the public API: `src/index.ts` does not re-export these, and
// nothing but `bench/boundary.cjs` reaches them. They exist because the cost
// of a native call is not one number. Crossing with a 256 KB buffer in each
// direction is a different price from crossing with two integers, and a
// project that routes work by cost has to know which it is paying.

/// Argument in, nothing out. Isolates what it costs to hand Rust a buffer.
#[napi(js_name = "__probeBytesIn")]
#[must_use]
pub fn probe_bytes_in(data: Uint8Array) -> u32 {
    data.len() as u32
}

/// Argument in, the same bytes out. The difference from `__probeBytesIn` is
/// what it costs to hand a buffer back.
#[napi(js_name = "__probeBytesOut")]
#[must_use]
pub fn probe_bytes_out(data: Uint8Array) -> Uint8Array {
    Uint8Array::new(data.to_vec())
}

/// Compress to a raw DEFLATE stream. Valid for any decoder; not byte-identical
/// to `ansimax`'s output, which is documented in the README.
#[napi]
#[must_use]
pub fn deflate_raw(data: Uint8Array, level: Option<u32>, optimal: Option<bool>) -> Uint8Array {
    Uint8Array::new(ae_core::deflate_raw_with(
        &data,
        level.unwrap_or(6) as u8,
        optimal.unwrap_or(false),
    ))
}

/// Compress to a zlib stream, with the Adler-32 trailer.
#[napi]
#[must_use]
pub fn deflate(data: Uint8Array, level: Option<u32>, optimal: Option<bool>) -> Uint8Array {
    Uint8Array::new(ae_core::deflate_with(
        &data,
        level.unwrap_or(6) as u8,
        optimal.unwrap_or(false),
    ))
}

/// Encode a QR symbol. Byte-exact with `ansimax`: the whole pipeline is
/// integer arithmetic over GF(256), so there is nothing to round differently.
///
/// Returns `size`, `version`, `mask` and the modules as one row-major byte
/// per module, which crosses the boundary as a view rather than a
/// `Vec<Vec<bool>>` of 177 separate arrays.
#[napi(object)]
pub struct QrResult {
    pub size: u32,
    pub version: u32,
    pub mask: u32,
    pub mode: String,
    pub modules: Uint8Array,
}

#[napi]
pub fn encode_qr(
    text: String,
    level: Option<String>,
    version: Option<u32>,
    mask: Option<u32>,
    mode: Option<String>,
    min_version: Option<u32>,
    max_version: Option<u32>,
) -> Result<QrResult> {
    use ae_core::qr::{Level, Mode, Options};

    let level = match level.as_deref().unwrap_or("M") {
        "L" => Level::L,
        "M" => Level::M,
        "Q" => Level::Q,
        "H" => Level::H,
        other => {
            return Err(Error::new(
                Status::InvalidArg,
                format!("ANSIMAX_QR_LEVEL: unknown level {other:?}, use L, M, Q or H"),
            ))
        }
    };
    let mode = match mode.as_deref() {
        None => None,
        Some("numeric") => Some(Mode::Numeric),
        Some("alphanumeric") => Some(Mode::Alphanumeric),
        Some("byte") => Some(Mode::Byte),
        Some(other) => {
            return Err(Error::new(
                Status::InvalidArg,
                format!("ANSIMAX_QR_MODE: unknown mode {other:?}"),
            ))
        }
    };

    let opts = Options {
        level,
        version,
        mask,
        mode,
        min_version: min_version.unwrap_or(1),
        max_version: max_version.unwrap_or(40),
    };

    let qr = ae_core::qr::encode(text.as_bytes(), &opts)
        .map_err(|e| Error::new(Status::InvalidArg, format!("ANSIMAX_QR: {e}")))?;

    Ok(QrResult {
        size: qr.size as u32,
        version: qr.version,
        mask: qr.mask,
        mode: match qr.mode {
            Mode::Numeric => "numeric",
            Mode::Alphanumeric => "alphanumeric",
            Mode::Byte => "byte",
        }
        .to_owned(),
        modules: Uint8Array::new(qr.modules.into_iter().map(u8::from).collect()),
    })
}
