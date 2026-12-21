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
| `base64Encode` | Rust | byte-identical |
| `base64Decode` | Rust | new — `ansimax` has no decoder |
| `crc32`, `adler32` | Rust | byte-identical |
| `inflate`, `inflateRaw` | Rust | byte-identical (inflating is deterministic) |
| `deflate`, `deflateRaw` | Rust | valid, not byte-identical — see below |
| `encodeQR` | Rust | byte-identical, every module |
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
