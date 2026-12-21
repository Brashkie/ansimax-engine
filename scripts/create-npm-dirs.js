'use strict'

/**
 * Create the per-platform package directories `napi artifacts` fills in.
 *
 * Driven by `napi.triples` in package.json rather than a second list here:
 * two lists of platforms drift, and the one that drifts is always the one
 * nobody publishes from.
 */

const { execFileSync } = require('node:child_process')

execFileSync(process.execPath, [require.resolve('@napi-rs/cli/scripts/index.js'), 'create-npm-dir', '-t', '.'], {
  stdio: 'inherit',
})
