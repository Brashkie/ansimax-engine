# ansimax-engine

The [`ansimax`](https://github.com/Brashkie/ansimax) API, with a Rust engine
under the paths that are worth crossing a boundary for.

```bash
npm install ansimax-engine
```

```diff
- import { base64Encode, visibleLen, layoutTree } from 'ansimax';
+ import { base64Encode, visibleLen, layoutTree } from 'ansimax-engine';
```

Same names, same contracts, same output. Change the import and nothing else.

---

## Why this is not "ansimax, rewritten in Rust"

A native call is not free. Before any work happens, crossing from JavaScript
into Rust through N-API costs something, and on x86_64 Linux that floor
measures **95.8 ns** — an empty typed napi-rs call, doing nothing at all.

`ansimax`'s own benchmark says several of its functions cost less than that
to simply *run*:

| function | cost | against a 95.8 ns floor |
| --- | --- | --- |
| `pipeline/order-10-stages` | 31 ns | crossing costs 3.1x the work |
| `bus/emit-4-handlers` | 38 ns | crossing costs 2.5x the work |
| `formatTime` | 57 ns | crossing costs 1.7x the work |
| `spring/sample` | 71 ns | crossing costs 1.3x the work |
| `visibleLen/box-row` | 136 ns | crossing eats 70% of the call |

Moving those into Rust makes them **slower**, however fast the Rust is. The
crossing is the cost, and no implementation on the far side can refund it.
`visibleLen` is the most-called function in the whole library and it is the
clearest example: it is the first thing you would reach for, and it is the
wrong thing to move.

So this package does not move them. It moves the work that runs in hundreds
of microseconds, where 95.8 ns is noise:

| function | cost | crossing is |
| --- | --- | --- |
| `base64/48k` | 428 µs | 0.02% |
| `qr/encode-v10` | 717 µs | 0.01% |
| `png/encode-128x96` | 1,599 µs | 0.006% |
| `sixel/encode-128x96` | 7,640 µs | 0.001% |

**Nothing gets slower.** Functions below the line are not reimplemented, not
copied, and not wrapped — they are `ansimax` itself, re-exported. There is no
second implementation that can drift.

---

## The boundary, measured properly

The 96 ns call floor is only half the story, and the smaller half. Passing a
buffer *in* is free; handing one *back* is not:

```
size        in only    in+out   implied cost of the return
1 KB        0.11 us    1.44 us                     1.33 us
48 KB       0.11 us   25.71 us                    25.59 us
256 KB      0.34 us  146.84 us                   146.50 us
1 MB        0.13 us  456.08 us                   455.95 us
```

Input is a borrowed view — flat, whatever the size. Output is linear, about
0.45 µs per KB. **The crossing is not the call, it is the return buffer.**

That reorders what is worth moving. It is not "the expensive functions", it
is **the functions whose output is small next to their input**:

| | |
| --- | --- |
| wins big | `deflate`, `crc32`, `adler32`, `qr`, `medianCut`, `base64Encode` |
| wins | `png`/`sixel` encode — large output, but CPU-bound enough to carry it |
| **loses** | `inflate` of incompressible data, `png`/`jpeg` **decode** |

Inflating 256 KB of stored blocks takes **6.3 µs inside Rust and 115 µs seen
from JavaScript**. 108 of those 115 are handing the result back. Node's own
zlib loses the same way on that input, for the same reason: when the work
*is* a memcpy, doing it natively adds a second one.

---

## Accelerated so far

| export | status | against `ansimax` |
| --- | --- | --- |
| `base64Encode` | Rust, AVX2 where the CPU has it | byte-identical |
| `base64Decode` | Rust | new — `ansimax` has no decoder |
| `crc32` | Rust, folding with `pclmulqdq` | byte-identical |
| `adler32` | Rust, AVX2 where the CPU has it | byte-identical |
| `adler32` | Rust | byte-identical |
| `inflate`, `inflateRaw` | Rust | byte-identical (inflating is deterministic) |
| `deflate`, `deflateRaw` | Rust | valid, not byte-identical — see below |
| `encodeQR` | Rust, packed mask search | byte-identical, every module |
| `medianCutPalette` | TypeScript | not ported — `cbrt` differs between Rust and V8 |

Everything else is `ansimax`, re-exported unchanged.

### Speed

```
                 ansimax TS    ae-core      gain    node zlib
crc32    1 MB      2,222 us     416 us     5.34x            -
adler32  1 MB      1,351 us     316 us     4.27x            -

inflateRaw
  scanlines-48k     102 us       50 us     2.02x       41 us
  textish-256k      974 us      312 us     3.12x      258 us
  random-256k        78 us      115 us     0.68x      131 us   (all memcpy; see above)

deflateRaw level 6
  scanlines-48k     844 us       99 us     8.54x      101 us
  png-rows-192k   3,222 us      373 us     8.63x      359 us
  textish-256k   13,447 us    6,587 us     2.04x    5,087 us
  source-like     8,810 us    3,409 us     2.58x    1,742 us
  random-128k    10,252 us    2,488 us     4.12x    2,294 us
```

### Ratio

`deflate` is the one function here that is **not** byte-identical, and the
reason is structural: which bytes a DEFLATE encoder emits depends on the
matches it chose to find. Two encoders can disagree and both be right.
Copying `ansimax`'s heuristics to match its bytes would cap this encoder at
that encoder's ratio. So the contract is stated instead of implied:

- **valid** in any decoder — a hard release gate, checked against zlib and
  `ansimax`, neither of which produced the stream;
- at **levels 0–6**, smaller than `ansimax` in aggregate, no single case more
  than 0.2% larger;
- at **level 9**, within half a percent either way, and up to **2.5% larger
  on highly repetitive text**.

```
level 6           raw    ansimax    ae-core      zlib   vs ansimax   vs zlib
scanlines-48k   49,152        525        512       516       -2.5%     -0.8%
png-rows-192k  196,608      1,763      1,734     2,138       -1.6%    -18.9%
textish-256k   262,144     25,635     25,525    25,523       -0.4%      0.0%
source-like    200,000      9,551      9,486     9,487       -0.7%     -0.0%
random-128k    131,072    131,087    131,087   131,114        0.0%     -0.0%
```

The level-9 gap is honest and worth naming: `ansimax` beats **zlib** there
too, so it is not that this encoder trails zlib. Closing it needs optimal
parsing — a shortest path through the match graph under the Huffman costs —
not a longer hash chain.

---

---

## Optimal parsing

A lazy matcher decides each position against the next one. That is local, and
local decisions compound: taking a 6-byte match here can forbid a 40-byte
match two bytes along, and looking one position ahead never sees it.

Phrased properly it is a shortest path. Each byte offset is a node, a literal
is an edge of length 1, a match of length `L` is an edge of length `L`, and
an edge weighs what its symbol **actually costs in bits** under the Huffman
code the block will use. The graph is a DAG whose edges only go forward, so
one backward sweep solves it exactly — no priority queue.

The weights depend on the code, the code depends on the histogram, and the
histogram depends on the parse. So it iterates: parse under an estimated
model, build the code that parse implies, re-parse, repeat. Three rounds; the
fourth changed nothing measurable.

**It does not consider 258 edges a node.** DEFLATE codes a length as one of
29 buckets plus extra bits, and every length inside a bucket costs the same
number of bits — so within a bucket the longest length dominates: same
weight, lands further along, and `cost[j]` is non-increasing in `j`. Only 29
candidates can ever win. That is exact, not a heuristic, and it is a 9x cut
for no loss.

```ts
deflateRaw(data, { level: 9, optimal: true });
```

```
                 ansimax 9     lazy 9    optimal      opt vs ansimax   vs zlib
textish-256k        23,107     23,389     22,317              -3.42%    -4.84%
source-like          8,885      8,789      8,596              -3.25%    -2.14%
scanlines-48k          512        512        512               0.00%    -0.78%
png-rows-192k        1,705      1,734      1,734              +1.70%   -18.90%
random-128k        131,087    131,087    131,087               0.00%    -0.02%
```

And what it costs:

```
                 ansimax 9    optimal
textish-256k         75 ms   1,363 ms    18.1x
source-like          12 ms     360 ms    28.8x
```

**That is why it is a flag and not level 9.** It is the relationship zopfli
has to zlib: several percent smaller for an order of magnitude more time.
Putting it on a level would mean level 9 got slower than the thing it
replaces, so levels 0–9 keep the lazy parser and this sits behind
`optimal: true`.

It is also not uniformly better — on `png-rows` it loses 1.7%, because the
parser considers one distance per position and that data's gains come from
picking *near* matches rather than long ones. Measure before enabling it for
a particular kind of input.

The search budget was swept rather than guessed, on 256 KB of repetitive text
against `ansimax`'s level 9 at 70.7 ms:

```
chain  nice   bytes   vs ansimax     time
 4096   258   22,317      -3.42%   1482 ms
 1024   192   22,337      -3.33%   1187 ms
  384   128   22,972      -0.58%    456 ms
  192    96   23,765      +2.85%    238 ms
   96    64   24,271      +5.04%    150 ms
   48    32   25,838     +11.82%     94 ms
```

Below about 384 the ratio advantage is gone and only the slowness is left,
which is the worst place on the curve to sit. So the mode uses the full
budget: it exists to spend time for bytes.

---

## Speed by level

```
                   level 1          level 6          level 9
                ansimax / ae     ansimax / ae     ansimax / ae
scanlines-48k    7,148 /   122    1,350 /   216    2,609 /   104
png-rows-192k    5,318 / 1,558    4,305 /   379    3,355 /   404
textish-256k     6,747 / 2,831   14,390 / 7,106   63,364 / 79,970
source-like      5,348 / 1,117    7,379 / 2,551   10,936 /  9,799
random-128k     10,179 / 2,665   10,788 / 3,697   10,749 /  2,910
```

Faster everywhere except **level 9 on repetitive text**, where `ansimax` is
1.3x quicker. Three-byte hash chains on text with a small vocabulary get
enormous — one 3-gram can repeat forty thousand times — and the walk is the
cost. Level 9's chain is 1024 rather than zlib's 4096 because 4096 measured
*worse on both axes*: 23,435 bytes in 98 ms against 1024's 23,389 in 84 ms.
A longer walk finds more distant matches, and a distant match spends more
bits on its distance code than the extra length buys back.

---

---

## base64, and the one line of assembly

Muła–Lemire, 24 bytes in and 32 out per iteration, with AVX2 where the CPU
has it.

```
base64Encode     ansimax TS    ae-core      gain     GB/s
1 KB                 8.9 us     0.11 us     81x      9.24
48 KB              444.3 us     3.84 us    117x     12.81
1 MB            80,124.3 us    85.19 us    940x     12.31
```

The 1 MB row flatters it: `ansimax`'s encoder degrades badly at that size,
so most of the 940x is its degradation rather than this package's speed.
Against **this package's own scalar encoder** — still the fallback, still in
the tests — the vector path is **7.65x**, and that is the number the work
actually bought.

### Why there is assembly in here

The interesting part of the algorithm is how it splits a 24-bit group into
four 6-bit fields. That wants shifts by 18, 12, 6 and 0 — four different
amounts, which no SIMD unit will do in one instruction. So the fields are
moved by *multiplication*: multiplying high by 0x0400 is a shift right by 6
and by 0x0040 a shift right by 10, in the same instruction on alternating
16-bit lanes.

LLVM undoes it. It recognises that multiplying high by a power of two is a
shift, rewrites the multiply as a variable shift, discovers AVX2 has no
variable 16-bit shift either — `vpsrlvw` is AVX-512 — and so widens to
32-bit lanes with `vpmovzxwd`, shifts with `vpsrlvd` and narrows back. The
disassembly of the intrinsics version contains **no `vpmulhuw` at all**.

```
rust avx2 intrinsics     7.31    8.86    8.70    6.00
rust avx2 + asm mulhi    9.66   12.50   11.91    6.42
c    avx2 intrinsics     9.84   11.94   11.55    6.33
```

One `asm!("vpmulhuw …")` takes all of it back and lands on what C gets from
the plain intrinsic. It is the only assembly in this crate, and it is not
there to beat the compiler at scheduling — it is there to stop it from
undoing the algorithm.

### The fallback got faster too

The scalar encoder was appending four single bytes per group. One four-byte
append instead is **55% faster**: 1.08 → 1.67 GB/s. That is not polish — it
is the path a machine without AVX2 runs, and it was also quietly flattering
the first measurement of the vector path, which read 13.2x against the slow
baseline and 7.65x against the fixed one.

---

## adler32, and the half that portable SIMD cannot reach

`adler32` runs on every zlib-wrapped `deflate` and `inflate`, which made it
the first thing worth vectorizing: it does work on every stream whether or
not anybody called it by name.

```
adler32          ansimax TS    ae-core      gain     GB/s
1 KB                 0.9 us     0.02 us     43.0x    49.04
48 KB               34.9 us     0.98 us     35.5x    49.92
1 MB               761.5 us    23.87 us     31.9x    43.93
```

Against this package's own scalar loop — still the fallback, still in the
bench — the vector path is **13.4x**.

Two instructions carry it, and both are the kind no portable vector type
can name. `_mm256_sad_epu8` against zero totals 32 bytes into four 64-bit
lanes in a single step; that is a *horizontal* sum, and lane-wise
arithmetic cannot express it at any register width.
`_mm256_maddubs_epi16` against descending weights does the positional part,
multiplying and adding adjacent pairs together.

The distance term needs no running scalar either. A second accumulator adds
the first one once per chunk, so every chunk ends up adding the sum of all
the chunks before it exactly once more — which is the `32·(M−1−k)` term
written as one add per iteration instead of a multiply.

### What portable SIMD would have cost

The same kernel written in Zig with `@Vector` alone — no intrinsics, no
assembly, and compiling for ARM unchanged — measured against the same data:

```
                      1 KB     48 KB      1 MB     16 MB
scalar                2.76      2.76      2.73      2.61
@Vector portable     15.56     18.25     17.71     12.80
avx2 intrinsics      40.60     39.00     32.80     17.04
```

**Portable reaches about half.** It is 6.6x over scalar on its own, so the
trade is real where a second implementation is not affordable — an ARM port
would take it rather than write NEON by hand. On x86, where the intrinsics
are already written, half is not a trade worth making.

That number is also a correction. An earlier run of the same comparison put
portable at a *sixth* of the intrinsics, and that was a build flag, not a
fact: the Zig half was compiling at the target baseline, which is SSE2 —
128 bits against 256, with no `pshufb` at all. Counting VEX-encoded
instructions in the emitted assembly found it, and the fix was to compile
the vector half separately with AVX2 enabled, because Zig picks its CPU per
compilation where Rust and C pick it per function.

---

## crc32 folds instead of looking up

The table was never the fast way, it was the portable way. `crc32` now
multiplies carrylessly with `pclmulqdq` where the CPU has it, folding the
message as polynomials over GF(2)[x] instead of walking a 16 KiB table.

```
crc32            ansimax TS    ae-core      gain     GB/s
1 KB                 2.2 us     0.3 us      7.8x     3.57
48 KB              108.7 us     3.2 us     33.9x    15.33
1 MB             2,712.3 us    38.6 us     70.4x    27.20
```

Against this package's own previous implementation — slicing-by-16, which
is still the fallback — folding is **7.7x**. The shootout that decided it:

```
                      1 KB     48 KB      1 MB     16 MB
byte-at-a-time        0.50      0.49      0.49      0.49
slice-by-16           3.13      3.09      3.09      2.91
fold, one chain       6.07      6.46      6.46      6.01
fold, four chains    15.20     24.08     24.33     14.98
```

**Four accumulators, not one, and that is most of the number.** Same
algorithm and the same count of multiplications; the only difference is that
four chains are independent. `pclmulqdq` takes several cycles to produce a
result and accepts a new operation every cycle, so one chain leaves the unit
idle. It is the same reason slicing-by-16 beats the byte-at-a-time loop,
applied a level further down.

At 16 MB everything fast converges around 15 GB/s because the buffer no
longer fits in cache and the bottleneck is the memory bus, not the code.
Note that slicing-by-16 barely moves there — it was never close to the
ceiling. Folding is.

### Derived, not copied

The five folding constants are computed at compile time from the polynomial
by repeated multiply-by-x, and the tests check them against the values
zlib-ng and Chromium publish. A derivation agreeing with an independent
source beats one source copied twice.

Which half of the accumulator takes which constant was settled the same way.
Inverting it still produces a plausible-looking checksum, so rather than
recall it, both orders were run against the table implementation and the one
that agreed was kept.

### Two ways to be slower, so two things reported

A CPU without carry-less multiply takes the table path and gets the right
answer. That is correct at runtime and precisely what a benchmark should not
be unaware of, so `engineStatus()` reports it:

```ts
engineStatus();
// → { native: true, accelerated: [...], crc32Backend: 'pclmulqdq' }
```

The two paths are held to byte-identical output over **every length from 0
to 4096** plus seeded resumption, in `cargo test`, and against `ansimax` at
the sizes where the implementation switches, in the parity gate. A suite
built from short fixtures would pass without ever running the folding code.

### What it is worth, honestly

Inside `png/encode` the crc32 of 48 KB of scanlines drops from about 15 µs
to 2 µs against a 1,599 µs total — **under 1%, noise**. The 70x is for code
that calls `crc32` directly on large buffers, which is a real use and is in
the public API, but it does not move PNG encoding.

### The language question, measured

The same two kernels, written in C with the same algorithm and the same
constants, compiled by the same LLVM:

```
                        1 KB    48 KB     1 MB
C faster at folding    +0.6%    +6.6%    +4.8%
Rust faster at tables +11.4%   +12.7%   +12.0%
folding over tables     4.8x     7.9x     7.8x
```

Each language wins one kernel, and the algorithm wins by two orders of
magnitude more than either. 3-6% does not pay for a second build chain, a
second compiler across seven CI targets, and a second place where the
byte-exactness verification can slip. So: one toolchain.

Two explanations for Rust's 12% on the table kernel were tested and both
were wrong — `restrict` on the C pointers changed nothing, and neither did
matching the optimization level at `-O3`. It is consistent across every size,
which rules out anything that happens once per call and leaves the loop body.
Unexplained, and recorded as unexplained.

---

## Measured and rejected: package-merge

DEFLATE caps Huffman code lengths at 15 bits. zlib builds the unlimited tree
and patches the overflows, which is a heuristic. This crate implements
**package-merge** (Larmore & Hirschberg), which is *optimal* under the cap —
a solution to the coin collector's problem, boundary variant, O(nL) time and
O(n) space.

It was worth **0 bytes**.

Across the corpora above, the 15-bit cap binds on **0 of 6 alphabets** and the
deepest unlimited code is **14 bits**. When the cap does not bind, the
constrained and unconstrained problems are the same problem — plain Huffman
already solves it optimally, and package-merge returns the identical code.
Making the cap bind takes Fibonacci-shaped frequencies, where each weight is
the sum of the two below it.

So the construction stayed and the order changed: plain two-queue Huffman
first, package-merge only when the cap actually binds. That took code
construction from **46 µs to 5.8 µs** per 288-symbol alphabet with no change
to a single output byte, and kept the guarantee for input that needs it.

The test that measures this prints both numbers on every run, so the claim
stays checked rather than remembered.


---

## QR's mask search, over packed rows

A QR encode is **5.5x faster**. 96% of one was the mask search — eight
masks, each applied to the whole grid and scored against four penalty rules
— and it came apart in five steps, each measured before the next was
written.

```
five payload sizes summed      level L     level H
before                        3473.27 us  7787.14 us
packed rule 2                 2835.94     6182.24
branchless rules 1 and 3      2100.51     4780.08
ring instead of a shift       1618.60     3478.77
bit-matrix transpose          1339.72     2794.02
no masking of the grid at all  622.85     1411.66
```

### Rule 2: 64 blocks at a time

Rule 2 asks whether each 2x2 block is one colour — four loads and three
comparisons per block. Packed into 64-bit words it is three XORs, two ANDs
and a popcount per **64** blocks:

```text
~(a ^ a>>1)   column x agrees with x+1 in row y
~(a ^ b)      row y agrees with row y+1 at column x
~(b ^ b>>1)   column x agrees with x+1 in row y+1
```

1080 µs to 48 over the eight masks, **22.5x**. Packing is `vpcmpgtb` plus
`vpmovmskb` where the CPU has AVX2 — 32 modules per pair of instructions,
because `bool` is already a byte holding 0 or 1.

### Rules 1 and 3: walk runs, not modules

They walked every module asking "same colour as the last?", which on a QR
grid is not a predictable branch: about 6.3 ns per module for a loop that
does almost nothing, which is roughly one mispredict. `w ^ (w >> 1)` answers
it for 64 modules at once, and `trailing_zeros` then walks the *runs* —
about half as many iterations, none branching on the data.

How runs are *scored* was not touched. The same state machine was lifted out
intact, so a disagreement with the old loop could only come from the
extraction, and the test could say which half was wrong.

### The run history was the real cost

It kept its seven lengths newest-first by shifting the array on every run: a
24-byte move per run, and runs arrive about once per two modules. A rotating
index instead was worth **23-27% of the whole encode** on its own — more
than rule 2 and the branchless rewrite had been.

### Then the transpose became the bottleneck

Rules 1 and 3 read columns as rows, which needs the grid transposed. That
was a module-at-a-time loop, and once the rules were cheap it became the
single most expensive piece of the search: 648 µs against 34 for packing the
rows. As a 64x64 bit-matrix transpose — six rounds of shift, mask and xor
per block, nine blocks for the largest common symbol — it is 51 µs.
**12.6x.**

The shifts are mirrored from the form *Hacker's Delight* gives. The book
numbers columns from the most significant bit; this packing numbers them
from the least, which is the natural direction when column `x` is bit
`x % 64`. Written the book's way it produced a rotation — a plausible wrong
answer rather than anything that looked broken.

### Not for locality

That was the first guess and it was wrong. The largest symbol's grid is
31 KB of `bool` and already sits in cache; measured, the column walk of
rules 1 and 3 — striding 149 bytes between reads — was *faster* than the row
walk. There was nothing to bring closer. Packing buys arithmetic.

### How it is held to the old answer

Both per-module implementations stay in the tree under `cfg(test)`, so the
new ones are checked against something other than themselves: 160 real
grids, four error-correction levels at five payload sizes under all eight
masks, which puts the 64-bit word boundary at a different offset against
every QR width. The transpose has its own test against reading the grid by
column, because a transpose is the easiest thing here to get subtly wrong
and would still produce a plausible score.

`qr-parity.cjs` then holds the whole encoder to `ansimax` across 1,152
symbols and 2,160,288 modules.

### No candidate is ever written into the grid

That was the last and largest step. A mask is a function of position, not of
the data, so what it changes is the same XOR mask every time — and the format
bits, which the mask never touches, are the only other difference between one
candidate and the next. So the grid is packed once with mask 0's format
written, and each candidate is one XOR away from it. Transposing is linear
over XOR, so the column view comes the same way.

That removed two full passes over every module per candidate *and* the
repacking, and was worth another **2.1x** on top of everything above.

The pattern is generated as words rather than module by module. Every one of
the eight mask functions depends on `x` only through `x % 2`, `x % 3` and
`(x / 3) % 2`, so for a fixed row it repeats with period six: six evaluations
give the row's pattern and one multiply replicates it across a 64-bit word.

Rotating the finished word to phase it is the obvious thing and is wrong,
because 64 is not a multiple of six — the bits that wrap round the top land a
phase out of step. The six-bit pattern is rotated *before* it is replicated
instead. The test caught that on the tenth row of a 129-module symbol, which
is the first row the format bits stop covering for.

### What is left

Nothing obvious. The search is now the two run-length walks and little else.

## Where a QR encode actually spends its time

96% of it is the mask search.

```
                   searching   mask forced   the search is
level L, 2048 B    2009.1 us       77.8 us          96.1%
level H, 2048 B    4654.4 us      146.8 us          96.8%
```

Eight masks, each applied to the whole grid and scored against four penalty
rules. Bit packing, Reed-Solomon and grid construction share the other 4%.

That number is measured by forcing a mask through the public option, which
is a supported path rather than a deletion. The distinction matters, because
the first attempt here was a deletion and it lied: ablating Reed-Solomon's
inner loop put it at 55% of a level-H encode. The loop is the only thing
that writes the remainder register, so removing it lets the compiler fold
away the feedback term and the per-byte shift as well — the measurement
covered the function, not the loop. Measured honestly the function is under
1% of an encode.

Reed-Solomon's inner loop did get 10-27% faster on its own terms, by taking
each generator coefficient's logarithm once per encode instead of once per
data byte. It is kept for being strictly faster and is worth about 0.2% of
an encode today. If the mask search is ever fixed it becomes a fifth of the
work.

---

## Measured and rejected: the branchless bit-reader refill

inflate's bit reader tops up a byte at a time. The standard fast version
loads eight bytes at once and is branchless — one load and three arithmetic
operations against a loop that runs up to eight times. On a bit reader
measured *in isolation*, with nothing running but a serial width
dependency, it is **2.2x**.

Inside this decoder it is worth nothing:

```
                  text (us)                noise (us)
eight bytes   784.3  775.3  788.4     44.7  40.2  42.4
byte at a time 785.6  776.4  778.5     41.8  38.7  40.6
```

Identical on compressible input and slightly worse on incompressible.
inflate spends its time in the Huffman table and the LZ77 copy; the refill
is a small enough share of it that the extra branch costs more than the
loop it removes.

The isolated kernel was not wrong, it was answering a different question —
the same way the GF(256) result did. A buffer multiplied by a fixed
coefficient is 21x faster with `pshufb`, and Reed-Solomon multiplies a
*short* array by a coefficient that changes every byte, so the table setup
costs more than the work. Two of four kernels from that shootout did not
transfer. Measuring the kernel is not measuring the program.

It also carried a bug worth recording. The eight-byte refill leaves the
bits of the byte at the cursor that did not fit under bit 64 sitting above
the valid-bit count — sound on its own, because the next refill reloads the
same byte and ORs identical bits back over them. But `read_bytes` drains
the buffer and then copies straight from the source, jumping the cursor
past those bytes and leaving the stale bits to collide with the next
refill. It produced `BadCode` on a 1 MB round trip, and no unit test caught
it: the suite had been run filtered to `inflate` after a change that
affects the whole decoder.

The reasoning is kept beside `refill` so it is not planned again.

---

---

## QR, and the palette that could not follow it

`encodeQR` is byte-exact with `ansimax`: **1,152 symbols, 2,160,288 modules,
zero differing**, across four levels, every mask, and versions 1 through 40.

That exactness is structural, not careful. Mode selection, Reed-Solomon over
GF(256), block interleaving, module placement, masking and penalty scoring
are all integer arithmetic on a grid. There is no floating point anywhere, so
there is nothing for two implementations to round differently.

```
encodeQR           ansimax    ae-core     gain
encode-url          172 us      90 us    1.90x
encode-v10        1,459 us     785 us    1.86x
encode-numeric    1,089 us     619 us    1.76x
encode-H-long     1,587 us     889 us    1.79x
```

Modest next to the compression numbers, and for a reason worth naming: QR is
table lookups and bit twiddling, which JavaScript does perfectly well.
`ansimax`'s encoder is already tight — most of the remaining gain came from
copying one of its own ideas, the **bounded penalty score**: choosing a mask
only needs to know which of the eight is smallest, so a candidate is
abandoned the moment its partial score passes the incumbent. Adding that took
1.56x to 1.86x.

The first penalty implementation here scanned for a fixed seven-module
bitmap and picked a different mask from `ansimax` on the very first symbol.
The spec's rule 3 is a **proportion**, 1:1:3:1:1 with four light modules on a
side, so it has to be scored from run lengths. The parity gate caught it
immediately, which is the argument for comparing the grid rather than a hash
of it.

### medianCut: measured, and not attempted

`medianCutPalette` is the biggest single number in the benchmark —
**3,171 µs** — and it is not in this crate. It splits colour boxes in
**Oklab**, and Oklab goes through a cube root.

`f64::cbrt` in Rust and `Math.cbrt` in V8 **differ in the last ULP on 330 of
4,097 samples** across the range Oklab feeds them. Tested before writing a
line of the port, which is the only reason it is not half-written now. A
one-ULP difference moves a box boundary, a moved boundary changes a split,
and a changed split changes the palette — so a faithful port could not be
byte-exact without reimplementing V8's cube root exactly, which is fragile in
the way that stops being funny when V8 changes it.

The honest options are a palette that differs from `ansimax`'s, or a
bit-exact `cbrt` of someone else's libm. Neither is worth 3 ms today, so the
measurement is written down and the function stays in TypeScript.

---

## Bugs this found, and how

Every one of these was found by a measurement, not by reading the code.

- **Inflating stored blocks one byte at a time** through the bit reader:
  9x slower than the TypeScript it replaces, on exactly the input that is
  *all* stored blocks. Bulk-copying the run fixed it.
- **`good_length` applied inside the match loop** instead of once before it,
  against the current best instead of the previous match. It re-clamped on
  every candidate and gutted the search — 18% of the ratio at level 4.
- **Lazy matching with no `max_lazy` bound**, holding every match back
  instead of only short ones: 12% worse at level 4 than level 3, with the
  dials reading as if they were wired backwards.
- **A self-loop in the hash chain** from inserting a position twice, which
  set `prev[at] = at` and truncated the chain silently.
- **A stored-block fixture using `len as u16`**, truncating 262144 to 0 and
  measuring an empty stream at "9242 GiB/s". A throughput that good is a bug
  report.
- **An Adler-32 test expectation written by hand** that was simply wrong;
  only zlib, as an outside oracle, could say so.

---

## Checking which implementation you got

A missing platform package is silent by design: the pure-TypeScript fallback
runs and your program still works. That is the right default at runtime and
the wrong one in a benchmark, so the engine says which one is live.

```ts
import { engineStatus } from 'ansimax-engine';

engineStatus();
// → { native: true, accelerated: ['base64Encode', 'base64Decode'] }

// Worth asserting in CI: a benchmark that quietly measured the fallback is a
// benchmark that lies in your favour.
if (!engineStatus().native) throw new Error('native addon did not load');
```

---

## How the two halves agree

The Rust is not trusted because it was written carefully. It is trusted
because it is checked against the TypeScript it replaces:

- **`npm run test:parity`** — 20,000 rounds of random lengths and byte
  patterns, asserting the Rust output is byte-identical to `ansimax`'s. The
  last run covered 38,411,606 bytes with zero differences. Seeded, so a
  failure is reproducible from its seed rather than "it happened once in CI".
- **RFC 4648 vectors** in the Rust tests, so an implementation cannot be
  self-consistently wrong — the failure a round-trip test cannot see.
- **Three implementations, one spec.** The native addon, the TypeScript
  fallback, and the test mock are deliberately different code. They agree
  only if all three implement the same thing.

Parity runs on every platform that ships a binary, as a release gate.

---

## Layout

```
crates/ae-core/     pure Rust, no third-party dependencies — same rule ansimax holds
crates/ae-node/     the N-API surface: converts, calls ae-core, converts back
src/index.ts        the routing layer and the TypeScript fallback
bench/boundary.cjs  what crossing costs, and where it starts paying
__tests__/parity.cjs  byte-identity against the published ansimax
```

`ae-core` has no Node in it and no third-party crates, so `cargo test` runs
the algorithms on their own. `ae-node` holds no logic: anything it decided
would be untestable without a Node process in the loop.

---

## Development

```bash
npm install
npm run build          # napi build + tsup
npm test               # cargo test + vitest + the dual-package check
npm run bench:boundary # the floor and the crossover, on your machine
npm run bench:rust     # criterion, inside Rust, boundary excluded
```

TypeScript is linted with Biome and Rust with `cargo fmt` plus `clippy -D
warnings`; CI runs all three.

`cargo bench` and `bench/boundary.cjs` answer different questions on purpose.
The first says whether the Rust is fast; the second says whether reaching it
is worth it. A single number that mixed them could not tell you which half to
improve.

---

## Relationship to ansimax

`ansimax` is the library. This is the same library with a faster engine under
the parts that benefit, and it depends on `ansimax` rather than forking it —
so the API cannot drift, and a fix there arrives here on the next install.

Use `ansimax` when you want zero native dependencies. Use `ansimax-engine`
when you are encoding images, compressing, or generating codes in a loop and
the microseconds show up in a profile.

---

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
