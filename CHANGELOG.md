# Changelog

All notable changes to this project are documented here.

## [0.1.0] — The boundary, measured first

The first release does one encoder. That is deliberate: the question worth
answering before writing a second one is *which* work is worth moving, and
that question has a number rather than an opinion behind it.

### The measurement that shaped the project

An empty typed napi-rs call — the floor every crossing pays before any work
happens — measures **95.8 ns** on x86_64 Linux, Node 22. `ansimax`'s own
benchmark puts several of its functions below that:

```
pipeline/order-10-stages   31 ns      formatTime     57 ns
bus/emit-4-handlers        38 ns      spring/sample  71 ns
visibleLen/box-row        136 ns
```

Moving any of those into Rust makes them slower, however fast the Rust is,
because the crossing is the cost and the far side cannot refund it.
`visibleLen` is the sharpest case: the most-called function in the library,
the first one anybody would reach for, and the wrong one to move.

So `ansimax-engine` is not a rewrite. It is `ansimax` — the actual module,
re-exported, not a copy — with native implementations swapped in only above
the line, where the work runs in hundreds of microseconds and 95.8 ns is
noise.

A note on where the figure came from. The first plan used **400 ns**, taken
from `@kryxjs/core`'s README. That number is real but it is for a different
shape: a `MediaBuffer` crossing, which allocates native memory and builds a
class wrapper. A plain typed function call is four times cheaper. Measuring
it here moved the line down and changed which functions are even arguable.

### Added

- **`base64Encode`** vectorizes with AVX2 where the CPU has it: **7.65x**
  over this package's own scalar encoder, **117x** over `ansimax` at 48 KB
  (444.3 µs → 3.8 µs, 12.81 GB/s). `encodeBackend()` says which one ran.

  It carries the only assembly in the crate, and it is one instruction.
  Muła–Lemire moves four 6-bit fields with two *multiplies* because no SIMD
  unit will shift 16-bit lanes by four different amounts — and LLVM
  recognises that multiplying high by 0x0400 is a shift right by 6, rewrites
  the multiply as a variable shift, finds AVX2 cannot do that either, and
  widens to 32-bit lanes to get there. The disassembly had no `vpmulhuw` in
  it at all. Written as `asm!("vpmulhuw …")` the instruction stays and the
  encoder is 1.41x faster. The comment beside it says all of that, because
  the line looks like an affectation and is not.

  **The scalar fallback got 55% faster on the way**, from four one-byte
  pushes per group to one four-byte append: 1.08 → 1.67 GB/s. Worth
  recording as its own line, because the first measurement of the vector
  path read 13.2x and that was partly a slow baseline flattering it. The
  honest figure is the one above.

- **`base64Encode`'s scalar encoder** is byte-identical to `ansimax`'s, including the
  `ANSIMAX_BASE64_INPUT` `TypeError` on bad input.
- **`base64Decode`**, new — `ansimax` has no decoder. Strict: no whitespace
  skipping, no accepting missing padding. A decoder that quietly repairs its
  input is a decoder that disagrees with the next one about what the bytes
  were.
- **`engineStatus()`**, which reports whether the native addon loaded and
  which exports it is serving. A missing platform package is silent by
  design so programs keep working; that is the right default at runtime and
  the wrong one in a benchmark, so the engine can be asked.
- **`bench/boundary.cjs`** — dependency-free, prints the floor and the
  crossover for the machine in front of you. The first thing to re-run on a
  new platform.
- **Criterion benches** in `ae-core`, deliberately separate from the boundary
  bench. One says whether the Rust is fast, the other whether reaching it is
  worth it; a single number mixing them cannot tell you which half to improve.

### Measured

```
empty native call: 95.8 ns

input          rust    typescript       verdict
16 B       125.6 ns      182.9 ns   1.46x faster
1 KB        1.11 us       8.34 us   7.53x faster
48 KB      47.68 us     569.31 us  11.94x faster
1 MB       1.697 ms    83.522 ms   49.22x faster
```

### How the halves are kept in agreement

- `npm run test:parity` — 20,000 seeded rounds of random lengths and byte
  patterns asserting byte-identity against the published `ansimax`. The
  release run covered **38,411,606 bytes, zero differences**. Runs on every
  platform that ships a binary.
- RFC 4648 vectors in the Rust tests, so an implementation cannot be
  self-consistently wrong — the failure a round-trip test cannot see.
- Three deliberately different implementations of the same spec: the Rust,
  the TypeScript fallback, and the test mock (which uses `Buffer`). They
  agree only if all three are right.

### Added — QR's mask search over packed rows

A QR encode is **5.5x faster**. 96% of one was the mask search: eight
masks, each applied to the whole grid and scored against four penalty rules.
Five changes, each measured before the next was written.

```text
five payload sizes summed      level L     level H
before                        3473.27 us  7787.14 us
packed rule 2                 2835.94     6182.24
branchless rules 1 and 3      2100.51     4780.08
ring instead of a shift       1618.60     3478.77
bit-matrix transpose          1339.72     2794.02
no masking of the grid at all  622.85     1411.66
```

- **Rule 2** asks whether each 2x2 block is one colour — four loads and
  three comparisons. Packed into 64-bit words it is three XORs, two ANDs and
  a popcount per *64* blocks: 1080 µs to 48 over the eight masks, **22.5x**.
  Packing itself is `vpcmpgtb` plus `vpmovmskb` where the CPU has AVX2, 32
  modules per pair of instructions, because `bool` is already a byte holding
  0 or 1.

- **Rules 1 and 3** walked every module asking "same colour as the last?" —
  a branch a QR grid makes unpredictable, at about 6.3 ns per module for a
  loop that does almost nothing. `w ^ (w >> 1)` answers it for 64 modules at
  once and `trailing_zeros` then walks the *runs*, about half as many
  iterations with no data-dependent branch. **How runs are scored was not
  touched**: the same state machine was lifted out intact, so a disagreement
  could only come from the extraction.

- **The run history** kept its seven lengths newest-first by shifting the
  array on every run — a 24-byte move per run, and runs arrive about once
  per two modules. A rotating index instead was worth **23-27%** of the
  whole encode on its own.

- **The transpose**, which rules 1 and 3 need to read columns as rows, was a
  module-at-a-time loop. Once the rules themselves were cheap it became the
  single most expensive piece of the search — 648 µs against 34 for packing
  the rows — so it became a 64x64 bit-matrix transpose: six rounds of shift,
  mask and xor per block, nine blocks for the largest common symbol, 648 µs
  to 51. **12.6x.** The shifts are mirrored from the form *Hacker's Delight*
  gives, because the book numbers columns from the most significant bit and
  this packing numbers them from the least; written the book's way it
  produced a rotation, which is a plausible wrong answer rather than
  anything that looks broken.

Packing is not for locality, which was the first guess and was wrong: the
largest symbol's grid is 31 KB of `bool` and already sits in cache, and
measured, the column walk striding 149 bytes was *faster* than the row walk.
Packing buys arithmetic.

Both per-module implementations stay in the tree under `cfg(test)` so the
new ones are checked against something other than themselves, over 160 real
grids — four error-correction levels at five payload sizes under all eight
masks, which puts the 64-bit word boundary at a different offset against
every QR width.

- **No candidate is ever written into the grid.** A mask is a function of
  position, not of the data, so what it changes is the same XOR mask every
  time, and the format bits — which the mask never touches — are the only
  other difference between one candidate and the next. The grid is packed
  once with mask 0's format written, and each candidate is one XOR away;
  transposing is linear over XOR, so the column view comes the same way.
  That removed two full passes over every module per candidate *and* the
  repacking, and was worth another **2.1x** on top of everything above.

  The pattern is generated as words rather than module by module. Every one
  of the eight mask functions depends on `x` only through `x % 2`, `x % 3`
  and `(x / 3) % 2`, so for a fixed row it repeats with period six: six
  evaluations give the row's pattern and one multiply replicates it across a
  64-bit word. Rotating the finished word is the obvious way to phase it and
  is wrong, because 64 is not a multiple of six — the bits that wrap round
  the top land a phase out of step. The six-bit pattern is rotated before it
  is replicated instead. The test caught that on the tenth row of a
  129-module symbol, which is the first row the format bits stop covering
  for.

### Measured — where a QR encode spends its time

- **Reed-Solomon's inner loop** takes the logarithm of each generator
  coefficient once per encode instead of once per data byte, and tests
  `factor == 0` once per byte instead of once per coefficient. On the
  function alone that is 10-27% depending on degree. It is kept for being
  strictly faster, not for mattering: the function is **under 1% of a QR
  encode**.

  The useful result came from getting that wrong first. An ablation put the
  inner loop at 55% of a level-H encode, which was an artifact — deleting
  the loop deletes the only thing that writes `result`, so the compiler
  folds away the feedback term, the shift and most of the function. Asking
  the question properly, by forcing a mask through the public option rather
  than deleting code, says **96% of a QR encode is the mask search**:
  2009 µs against 78 µs at level L with a 2048-byte payload, and 4654
  against 147 at level H. Eight masks, each scored over the whole grid.
  Everything else in `encodeQR` — bit packing, Reed-Solomon, grid
  construction — is the remaining 4% between them.

### Measured and rejected

- **The branchless eight-byte bit-reader refill.** 2.2x on a bit reader
  measured in isolation, worth nothing inside `inflate` — identical on
  compressible input and slightly worse on incompressible, because the
  decoder's time is in the Huffman table and the LZ77 copy. Two of the four
  kernels from the shootout that drove this release did not transfer; the
  GF(256) `pshufb` split was the other, because Reed-Solomon multiplies a
  short array by a coefficient that changes every byte rather than a long
  buffer by a fixed one. Measuring the kernel is not measuring the program.
  Both the numbers and the reasoning are kept beside the code.

### Added — the compression surface

`deflate`, `deflateRaw`, `inflate`, `inflateRaw`, `crc32` and `adler32`, all
routed to Rust. Picked for one reason: their output is small next to their
input, which the boundary measurement below says is what actually matters.

- **`crc32`** is slicing-by-16 — sixteen tables so sixteen lookups issue
  independently instead of serializing on the loop-carried CRC. 5.34x faster
  than `ansimax` at 1 MB. Worth noting which half earned it: `ansimax`'s
  JavaScript (2,222 µs/MB) is within 1% of a byte-at-a-time loop in Rust
  (2,240 µs/MB). The language bought nothing; the algorithm bought all of it.
- **`adler32`** vectorizes with AVX2 where the CPU has it and keeps the
  unrolled scalar loop as the fallback: **13.4x** over that fallback,
  **35.5x** over `ansimax` at 48 KB (34.9 µs → 0.98 µs, 49.92 GB/s).
  `adler32Backend()` says which one ran, because the fallback is silent and
  correct and that is exactly what a benchmark should not be unaware of.

  Two instructions carry it. `_mm256_sad_epu8` totals 32 bytes into four
  lanes in one step — a *horizontal* sum, which no lane-wise operation can
  express at any width — and `_mm256_maddubs_epi16` does the positional
  weighting by multiplying and adding adjacent pairs together. A portable
  vector form of the same kernel, written in Zig with `@Vector` alone,
  measured 18.25 GB/s against 39.00 for these intrinsics: **portable SIMD
  reaches about half**, and those two instructions are the half it cannot
  reach. Worth knowing for a future ARM port and not worth taking on x86.

  The scalar loop stays in the tree and in the bench, which is what makes
  the row above a number rather than an assertion.

- **`adler32`'s scalar loop** was 4.27x, unrolled by 16. `ansimax`'s source records that the
  same unrolling measured *slower* in JavaScript, because V8 optimizes the
  tight bounded loop better than the hand-unrolled form. Rust is the other
  case, and the comment beside it says so rather than inheriting the
  conclusion.
- **`inflate`** is byte-identical by definition and 2-3.1x faster on
  compressible input.
- **`deflate`** is 2-8.6x faster, smaller than `ansimax` at levels 0-6, and
  18.9% smaller than zlib on PNG-like scanline data.

### The boundary, measured properly

The 96 ns call floor turned out to be the smaller half. Passing a buffer in
is free; handing one back is not:

```
size        in only    in+out   implied cost of the return
1 KB        0.11 us    1.44 us                     1.33 us
48 KB       0.11 us   25.71 us                    25.59 us
256 KB      0.34 us  146.84 us                   146.50 us
1 MB        0.13 us  456.08 us                   455.95 us
```

Input is a borrowed view, flat at any size. Output is linear, ~0.45 µs/KB.
So the rule is not "move the expensive functions", it is **move the ones
whose output is small next to their input** — which reorders the roadmap and
takes `png`/`jpeg` *decode* off it, since both turn a small input into a
large bitmap.

Inflating 256 KB of stored blocks: **6.3 µs inside Rust, 115 µs from
JavaScript**. Node's own zlib loses the same way on that input. When the work
*is* a memcpy, doing it natively adds a second one.

### Measured and rejected — package-merge

Package-merge (Larmore & Hirschberg) is optimal for length-limited Huffman,
where zlib's build-then-patch is a heuristic. It was worth **0 bytes**: the
15-bit cap binds on **0 of 6 alphabets** across these corpora, deepest
unlimited code 14 bits, and where the cap does not bind both methods solve
the same unconstrained problem and return the same code.

It stayed, behind a plain two-queue Huffman fast path, because a compressor
must not emit an invalid code on the Fibonacci-shaped input that does bind.
Reordering it took code construction from **46 µs to 5.8 µs** per
288-symbol alphabet with no output change.

### The deflate contract

`deflate` is the one function here that is not byte-identical to `ansimax`,
and it cannot be without copying its match heuristics — which would cap this
encoder at that encoder's ratio. So the contract is stated and gated:

- valid in any decoder (checked against zlib and `ansimax`, neither of which
  produced the stream);
- levels 0-6: smaller than `ansimax` in aggregate, no case more than 0.2%
  larger;
- level 9: within half a percent either way, up to 2.5% larger on highly
  repetitive text.

That last line is not a rounding. `ansimax` beats zlib at level 9 on that
input too, so it is not a gap against zlib; closing it needs optimal parsing,
which this encoder does not yet do. `__tests__/parity.cjs` fails the build if
any of those bounds move.

### Found by measuring, not by reading

- Inflating stored blocks a byte at a time through the bit reader: **9x
  slower than the TypeScript it replaces**, on the input that is all stored
  blocks.
- `good_length` applied inside the match loop against the current best
  instead of once before it against the previous match: **18% of the ratio at
  level 4**.
- Lazy matching with no `max_lazy` bound: **level 4 compressing 12% worse
  than level 3**, dials reading as if wired backwards.
- A self-loop in the hash chain from a duplicated insert, truncating the
  chain silently.
- A bench fixture using `len as u16`, truncating 262144 to 0 and reporting
  **"9242 GiB/s"**. A throughput that good is a bug report.
- An Adler-32 expectation written by hand that was wrong; only zlib, as an
  outside oracle, could say so.

### Notes

- No `panic = "abort"` in the release profile. In an addon it turns a
  recoverable Rust panic into a dead Node process: N-API catches an unwinding
  panic and raises it as a JavaScript exception, and it cannot catch an abort.
- `ae-core` has no third-party crates, the same rule `ansimax` holds itself
  to, and no Node in it, so `cargo test` runs the algorithms on their own.
- `ae-node` holds no logic. Anything it decided would be untestable without a
  Node process in the loop.
