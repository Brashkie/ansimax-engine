'use strict'

/**
 * JS <-> native boundary benchmark for ansimax-engine.
 *
 * Dependency-free on purpose: `process.hrtime.bigint()` and nothing else, so
 * the harness never shows up in the numbers and the file runs from a clean
 * checkout.
 *
 * What it measures is the question the whole project turns on: at what input
 * size does crossing into Rust start paying for itself. A typed napi-rs call
 * costs a few hundred nanoseconds whatever it carries, so for small inputs
 * the pure-TypeScript `ansimax` wins and the right answer is not to cross.
 * The crossover printed at the end is the number that decides what belongs in
 * `ae-core` and what stays in TypeScript.
 *
 * The `noop` row is the floor: a native call that does nothing. Nothing below
 * that cost can ever be worth moving.
 *
 * Usage:
 *   node bench/boundary.cjs            full run
 *   node bench/boundary.cjs --smoke    one tiny pass, for CI
 */

const native = require('../index.js')
const ansimax = require('ansimax')

const SMOKE = process.argv.includes('--smoke')

// Sizes chosen to bracket the crossover, not to flatter either side: a short
// label, a terminal row, a small image's worth of bytes, and a large frame.
const SIZES = SMOKE
  ? [[64, '64 B']]
  : [
      [16, '16 B'],
      [64, '64 B'],
      [256, '256 B'],
      [1024, '1 KB'],
      [8 * 1024, '8 KB'],
      [48 * 1024, '48 KB'],
      [1024 * 1024, '1 MB'],
    ]

/** Median of `runs` batches, each of `iters` calls. Returns ns per call. */
function measure(fn, iters, runs) {
  const times = []
  for (let r = 0; r < runs; r++) {
    if (global.gc) global.gc()
    const t0 = process.hrtime.bigint()
    for (let i = 0; i < iters; i++) fn()
    const t1 = process.hrtime.bigint()
    times.push(Number(t1 - t0) / iters)
  }
  times.sort((a, b) => a - b)
  return times[times.length >> 1]
}

function fmt(ns) {
  if (ns < 1000) return `${ns.toFixed(1)} ns`
  if (ns < 1e6) return `${(ns / 1000).toFixed(2)} us`
  return `${(ns / 1e6).toFixed(3)} ms`
}

function blob(len) {
  const out = Buffer.allocUnsafe(len)
  for (let i = 0; i < len; i++) out[i] = (i * 31 + 7) & 0xff
  return new Uint8Array(out)
}

// ─── The floor ──────────────────────────────────────────────────────────────

const floorIters = SMOKE ? 1000 : 500_000
const floorRuns = SMOKE ? 3 : 7
const empty = new Uint8Array(0)
const floor = measure(() => native.base64Encode(empty), floorIters, floorRuns)

// ─── Per size ───────────────────────────────────────────────────────────────

const results = []

for (const [size, label] of SIZES) {
  const data = blob(size)

  // Same byte budget per batch rather than the same call count, so a 1 MB
  // row does not run a thousand times longer than a 16 B one.
  const BUDGET = 8 * 1024 * 1024
  const iters = SMOKE ? 50 : Math.min(200_000, Math.max(20, Math.floor(BUDGET / Math.max(size, 16))))
  const runs = SMOKE ? 3 : 7

  for (let i = 0; i < Math.min(iters, 500); i++) {
    native.base64Encode(data)
    ansimax.base64Encode(data)
  }

  const rust = measure(() => native.base64Encode(data), iters, runs)
  const js = measure(() => ansimax.base64Encode(data), iters, runs)

  results.push({ label, size, rust, js })
}

// ─── Report ─────────────────────────────────────────────────────────────────

console.log('')
console.log('ansimax-engine - JS <-> native boundary, base64Encode')
console.log(`node ${process.version}  ${process.platform}-${process.arch}`)
console.log('')
console.log(`empty native call (the floor every crossing pays): ${fmt(floor)}`)
console.log('')

const head = [
  'input'.padEnd(8),
  'rust'.padStart(12),
  'typescript'.padStart(13),
  'verdict'.padStart(16),
].join('')
console.log(head)
console.log('-'.repeat(head.length))

for (const r of results) {
  const ratio = r.js / r.rust
  const verdict = ratio >= 1 ? `${ratio.toFixed(2)}x faster` : `${(1 / ratio).toFixed(2)}x SLOWER`
  console.log(
    [r.label.padEnd(8), fmt(r.rust).padStart(12), fmt(r.js).padStart(13), verdict.padStart(16)].join(''),
  )
}

console.log('')

const firstWin = results.find((r) => r.js / r.rust >= 1)
const lastLoss = [...results].reverse().find((r) => r.js / r.rust < 1)

if (!firstWin) {
  console.log('crossover: never, at these sizes. Crossing costs more than the work.')
} else if (!lastLoss) {
  console.log(`crossover: below ${firstWin.label}. Rust wins at every size measured.`)
} else {
  console.log(`crossover: between ${lastLoss.label} and ${firstWin.label}.`)
  console.log(`  below it, the ${fmt(floor)} crossing is most of the call and TypeScript wins.`)
}
console.log('')
