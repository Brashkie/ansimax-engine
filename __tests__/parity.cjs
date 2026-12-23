'use strict'

/**
 * Parity against the published ansimax, over random input.
 *
 * The unit tests check the cases someone thought of. This checks the ones
 * nobody did: thousands of random lengths and byte patterns, asserting the
 * native output is byte-identical to the TypeScript it replaces. A single
 * differing byte fails the run and prints the input that found it.
 *
 * Runs against the built addon, so it is a release gate rather than a
 * development convenience.
 */

const assert = require('node:assert')
const zlib = require('node:zlib')
const native = require('../index.js')
const ansimax = require('ansimax')

const ROUNDS = Number(process.env.PARITY_ROUNDS ?? 20_000)

// A cheap deterministic PRNG, so a failure is reproducible from its seed
// alone rather than "it happened once in CI".
const seed = Number(process.env.PARITY_SEED ?? 0x9e3779b9)
let state = seed >>> 0
const next = () => {
  state ^= state << 13
  state >>>= 0
  state ^= state >> 17
  state ^= state << 5
  state >>>= 0
  return state
}

let checked = 0
for (let round = 0; round < ROUNDS; round++) {
  // Lengths concentrated near the interesting boundaries: the 3-byte group,
  // and ansimax's 3 KB chunk.
  const pick = next() % 4
  const len =
    pick === 0 ? next() % 8 :
    pick === 1 ? next() % 256 :
    pick === 2 ? 3060 + (next() % 24) :
    next() % 9000

  const data = new Uint8Array(len)
  for (let i = 0; i < len; i++) data[i] = next() & 0xff

  const fromRust = native.base64Encode(data)
  const fromTs = ansimax.base64Encode(data)
  if (fromRust !== fromTs) {
    console.error(`parity FAILED at round ${round}, seed ${seed}, length ${len}`)
    console.error(`  rust: ${fromRust.slice(0, 80)}`)
    console.error(`  ts  : ${fromTs.slice(0, 80)}`)
    process.exit(1)
  }

  // And the decoder is the inverse, not merely plausible.
  assert.deepStrictEqual(Buffer.from(native.base64Decode(fromRust)), Buffer.from(data))
  checked += len
}

// ─── Checksums ──────────────────────────────────────────────────────────────
//
// Sizes that matter here are the ones the unit tests do not reach. The
// folding path only engages from 128 bytes, and the four-accumulator loop
// from 64 bytes beyond that, so a suite built from short fixtures can pass
// while never running the code that ships.

{
  const sizes = [0, 1, 63, 64, 127, 128, 129, 191, 192, 1024, 48 * 1024, 1 << 20]
  for (const n of sizes) {
    const data = Uint8Array.from({ length: n }, () => next() & 0xff)
    assert.strictEqual(
      native.crc32(data),
      ansimax.crc32(data),
      `crc32 differs at ${n} bytes (backend ${native.crc32Backend()})`,
    )
    assert.strictEqual(
      native.adler32(data),
      ansimax.adler32(data),
      `adler32 differs at ${n} bytes (backend ${native.adler32Backend()})`,
    )
    // Resuming from a seed crosses the boundary between a folded prefix and
    // a table-driven tail, which a single call never does.
    if (n > 200) {
      const head = data.subarray(0, 137)
      const tail = data.subarray(137)
      assert.strictEqual(
        native.crc32(tail, native.crc32(head)),
        ansimax.crc32(data),
        `crc32 does not resume from a seed at ${n} bytes`,
      )
    }
    checked += n
  }
  console.log(
    `checksums ok: ${sizes.length} sizes, crc32 ${native.crc32Backend()}, adler32 ${native.adler32Backend()}`,
  )
}

// ─── Compression ────────────────────────────────────────────────────────────
//
// Two different contracts, checked differently.
//
// Inflating is deterministic, so it is an equality: the engine must return
// exactly what ansimax returns for the same stream.
//
// Deflating is not. Which bytes come out depends on the matches the encoder
// found, so what is checked is the contract the README states:
//
//   1. the stream is valid in two independent decoders — a hard gate;
//   2. at levels 0-6 the engine is smaller than ansimax in aggregate;
//      at level 9 it is within AGGREGATE_TOLERANCE of it;
//   3. no single case is more than TOLERANCE worse.
//
// The tolerance is not the same at every level, and the reason is measured.
// At levels 1-6 the only cases where the engine loses are framing bytes on
// incompressible input, worth 0.07% at worst. At level 9 ansimax's parser
// finds things a lazy matcher does not, and on highly repetitive text it
// wins by up to 2.5% — it beats zlib there too, so it is not that this
// encoder is behind zlib. Closing that gap needs optimal parsing, not a
// bigger chain, and until it exists the number stays written down here
// rather than rounded away.

const corpora = {
  random: (n) => Uint8Array.from({ length: n }, () => next() & 0xff),
  runs: (n) => {
    const o = new Uint8Array(n)
    for (let i = 0; i < n; ) {
      const r = 1 + (next() % 300)
      const v = next() & 0xff
      for (let k = 0; k < r && i < n; k++, i++) o[i] = v
    }
    return o
  },
  textish: (n) => {
    const w = ['alpha', 'beta', 'gamma', 'delta', 'epsilon', 'zeta']
    let s = ''
    while (s.length < n) s += w[next() % 6] + ' '
    return new TextEncoder().encode(s.slice(0, n))
  },
  ramp: (n) => Uint8Array.from({ length: n }, (_, i) => (i * 7) & 0xff),
}

const TOLERANCE = { 0: 0.001, 1: 0.002, 6: 0.002, 9: 0.03 }
/// Level 9 is allowed to come out slightly ahead or behind depending on the
/// corpus; the others are not.
const AGGREGATE_TOLERANCE = { 0: 0, 1: 0, 6: 0, 9: 0.005 }

let worse = 0
const perLevel = {}

for (const [name, make] of Object.entries(corpora)) {
  for (const n of [0, 1, 3, 300, 9000, 70000]) {
    const data = make(n)
    for (const level of [0, 1, 6, 9]) {
      const ours = native.deflateRaw(data, level)

      // Valid in two decoders that did not produce it.
      assert.deepStrictEqual(
        Buffer.from(zlib.inflateRawSync(Buffer.from(ours))),
        Buffer.from(data),
        `zlib could not read ${name} n=${n} level=${level}`,
      )
      assert.deepStrictEqual(
        Buffer.from(ansimax.inflateRaw(ours, { sizeHint: n })),
        Buffer.from(data),
        `ansimax could not read ${name} n=${n} level=${level}`,
      )

      // And the engine reads ansimax's, exactly.
      const theirs = ansimax.deflateRaw(data, { level })
      assert.deepStrictEqual(
        Buffer.from(native.inflateRaw(theirs, n)),
        Buffer.from(data),
        `engine could not read ansimax ${name} n=${n} level=${level}`,
      )

      perLevel[level] ??= { ours: 0, theirs: 0 }
      perLevel[level].ours += ours.length
      perLevel[level].theirs += theirs.length

      const over = theirs.length === 0 ? 0 : ours.length / theirs.length - 1
      if (over > TOLERANCE[level]) {
        worse++
        console.error(
          `  beyond tolerance: ${name} n=${n} level=${level}: ` +
            `${ours.length} vs ${theirs.length} (+${(over * 100).toFixed(2)}%, ` +
            `allowed ${(TOLERANCE[level] * 100).toFixed(1)}%)`,
        )
      }
      checked += n
    }

    // The optimal parser is a different code path with the same contract.
    // Run it on the sizes where it is affordable.
    if (n > 0 && n <= 9000) {
      const opt = native.deflateRaw(data, 9, true)
      assert.deepStrictEqual(
        Buffer.from(zlib.inflateRawSync(Buffer.from(opt))),
        Buffer.from(data),
        `zlib could not read optimal ${name} n=${n}`,
      )
      const lazy = native.deflateRaw(data, 9, false)
      assert.ok(
        opt.length <= lazy.length,
        `optimal is larger than lazy on ${name} n=${n}: ${opt.length} > ${lazy.length}`,
      )
    }
  }
}

let regressed = worse
for (const [level, { ours, theirs }] of Object.entries(perLevel)) {
  const over = ours / theirs - 1
  if (over > AGGREGATE_TOLERANCE[level]) {
    console.error(
      `  level ${level} aggregate is ${(over * 100).toFixed(2)}% larger ` +
        `(allowed ${(AGGREGATE_TOLERANCE[level] * 100).toFixed(1)}%): ${ours} vs ${theirs}`,
    )
    regressed++
  }
}

if (regressed > 0) {
  console.error(`parity FAILED: ${regressed} problems`)
  process.exit(1)
}

console.log(
  `parity ok: ${ROUNDS} rounds, ${checked.toLocaleString('en-US')} bytes, seed ${seed}`,
)
for (const [level, { ours, theirs }] of Object.entries(perLevel)) {
  const delta = ((ours / theirs - 1) * 100).toFixed(2)
  console.log(
    `  level ${level}: ${ours.toLocaleString('en-US')} bytes vs ansimax ` +
      `${theirs.toLocaleString('en-US')} (${delta}%)`,
  )
}
