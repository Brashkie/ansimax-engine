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

- **`base64Encode`** in Rust. Byte-identical to `ansimax`'s, including the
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

### Added — the compression surface

`deflate`, `deflateRaw`, `inflate`, `inflateRaw`, `crc32` and `adler32`, all
routed to Rust. Picked for one reason: their output is small next to their
input, which the boundary measurement below says is what actually matters.

- **`crc32`** is slicing-by-16 — sixteen tables so sixteen lookups issue
  independently instead of serializing on the loop-carried CRC. 5.34x faster
  than `ansimax` at 1 MB. Worth noting which half earned it: `ansimax`'s
  JavaScript (2,222 µs/MB) is within 1% of a byte-at-a-time loop in Rust
  (2,240 µs/MB). The language bought nothing; the algorithm bought all of it.
- **`adler32`** is 4.27x, unrolled by 16. `ansimax`'s source records that the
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
