//! Criterion benches for the encoders, measured inside Rust.
//!
//! These answer "is the Rust fast?" and nothing else. What it costs to *reach*
//! the Rust from JavaScript is a different question with a different harness:
//! `bench/boundary.cjs` at the repo root. Keeping them apart is deliberate —
//! a number that mixes the two cannot tell you which half to improve.

use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};

/// The same 48 KB shape `ansimax`'s `base64/48k` case uses, so the two
/// benchmarks are talking about the same work.
fn blob(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + 7) as u8).collect()
}

fn base64(c: &mut Criterion) {
    let mut group = c.benchmark_group("base64");

    for &len in &[1024usize, 48 * 1024, 1024 * 1024] {
        let data = blob(len);
        let text = ae_core::base64_encode(&data);

        group.throughput(Throughput::Bytes(len as u64));
        group.bench_function(format!("encode/avx2/{len}"), |b| {
            b.iter(|| ae_core::base64_encode(black_box(&data)));
        });
        // The baseline the vector path answers to, and the path a machine
        // without AVX2 runs. Keeping it here is what makes the other row a
        // number rather than an assertion.
        group.bench_function(format!("encode/scalar/{len}"), |b| {
            b.iter(|| ae_core::base64::encode_scalar(black_box(&data)));
        });
        group.bench_function(format!("decode/{len}"), |b| {
            b.iter(|| ae_core::base64_decode(black_box(&text)).unwrap());
        });
    }

    group.finish();
}

/// Slicing-by-16 against the byte-at-a-time loop it replaces. The point of
/// the pair is that the optimization has to earn its 16 KiB of tables here,
/// in a number, rather than by reputation.
fn checksums(c: &mut Criterion) {
    let mut group = c.benchmark_group("checksum");

    for &len in &[64usize, 1024, 48 * 1024, 1024 * 1024] {
        let data = blob(len);
        group.throughput(Throughput::Bytes(len as u64));
        group.bench_function(format!("crc32/slice16/{len}"), |b| {
            b.iter(|| ae_core::checksum::crc32(black_box(&data), 0));
        });
        group.bench_function(format!("crc32/simple/{len}"), |b| {
            b.iter(|| ae_core::checksum::crc32_simple(black_box(&data), 0));
        });
        group.bench_function(format!("adler32/avx2/{len}"), |b| {
            b.iter(|| ae_core::adler32(black_box(&data)));
        });
        // The baseline the vector path answers to. Keeping it here is what
        // makes the other row a number rather than an assertion.
        group.bench_function(format!("adler32/scalar/{len}"), |b| {
            b.iter(|| ae_core::checksum::adler32_scalar(black_box(&data)));
        });
    }

    group.finish();
}

/// Inflate, measured inside Rust so the boundary is not in the number.
///
/// The incompressible case matters most: it is all stored blocks, so the
/// work is a memcpy and nothing else. If the Rust side is fast here and the
/// JS-visible number is not, the difference is the crossing, not the code.
fn inflate(c: &mut Criterion) {
    let mut group = c.benchmark_group("inflate");

    // A stored-block stream. LEN is 16 bits, so 256 KB is four blocks and
    // not one: the first fixture here said `len as u16`, which truncated
    // 262144 to 0 and measured an empty stream at "9242 GiB/s". A throughput
    // that good is a bug report.
    let len = 256 * 1024;
    let payload = blob(len);
    let mut stored = Vec::with_capacity(len + 32);
    let mut at = 0usize;
    while at < len {
        let take = (len - at).min(65_535);
        let last = at + take >= len;
        stored.push(u8::from(last));
        #[allow(clippy::cast_possible_truncation, reason = "take <= 65535")]
        let n = take as u16;
        stored.extend_from_slice(&n.to_le_bytes());
        stored.extend_from_slice(&(!n).to_le_bytes());
        stored.extend_from_slice(&payload[at..at + take]);
        at += take;
    }

    group.throughput(Throughput::Bytes(len as u64));
    group.bench_function("stored/256k", |b| {
        b.iter(|| ae_core::inflate_raw(black_box(&stored), Some(len)).unwrap());
    });

    group.finish();
}

/// What code construction costs, in the two cases that behave differently.
///
/// `typical` is a literal/length histogram whose unlimited Huffman code fits
/// inside 15 bits, which is what real DEFLATE data produces — measured at 0
/// of 6 alphabets across this project's corpora. There the plain two-queue
/// construction answers and package-merge never runs.
///
/// `skewed` spans a wide enough frequency range to push the unlimited code
/// past the cap. That is where package-merge earns its place, and where it
/// costs what it costs.
fn huffman(c: &mut Criterion) {
    let mut group = c.benchmark_group("huffman");

    let mut seed = 0x1357_2468u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };

    let mut typical = [0u32; 288];
    for (i, f) in typical.iter_mut().enumerate() {
        *f = if i < 64 {
            400 + next() % 2000
        } else {
            20 + next() % 60
        };
    }

    let mut skewed = [0u32; 288];
    for (i, f) in skewed.iter_mut().enumerate() {
        *f = if i < 8 {
            2_000_000 + next() % 1000
        } else {
            1 + next() % 2
        };
    }

    for (name, freqs) in [("typical", &typical), ("skewed", &skewed)] {
        group.bench_function(format!("length_limited/{name}"), |b| {
            b.iter(|| ae_core::huffman::length_limited(black_box(freqs), 15));
        });
        group.bench_function(format!("greedy/{name}"), |b| {
            b.iter(|| ae_core::huffman::greedy_limited_for_comparison(black_box(freqs), 15));
        });
    }

    group.finish();
}

criterion_group!(benches, base64, checksums, inflate, huffman);
criterion_main!(benches);
