//! The pure-Rust half of `ansimax-engine`.
//!
//! What lives here is decided by one measurement, not by taste. An empty
//! typed napi-rs call — the floor every crossing pays before any work —
//! measures ~96 ns on `x86_64` Linux. `bench/boundary.cjs` prints it for the
//! machine in front of you, and it is the first number to re-check on a new
//! platform.
//!
//! `ansimax`'s own benchmark puts `bus/emit` at 38 ns and `pipeline/order`
//! at 31 ns: below the floor, so crossing for them costs more than the work
//! however fast the Rust is. `visibleLen` at 136 ns is barely above it, and
//! the crossing would eat 70% of the call. The encoders in this crate run in
//! hundreds of microseconds, where 96 ns is noise.
//!
//! Every function here is byte-compatible with its `ansimax` counterpart.
//! The engine is a faster implementation of a published contract, not a
//! second opinion about what the output should be.

#![deny(clippy::all)]
#![warn(clippy::pedantic)]
#![forbid(unsafe_op_in_unsafe_fn)]

pub mod base64;
pub mod checksum;
pub mod deflate;
pub mod huffman;
pub mod inflate;
mod optimal;
pub mod qr;

pub use base64::{decode as base64_decode, encode as base64_encode, DecodeError};
pub use checksum::{adler32, crc32};
pub use deflate::{deflate, deflate_raw, deflate_raw_with, deflate_with};
pub use inflate::{inflate, inflate_raw, InflateError};
