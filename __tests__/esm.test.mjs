// The ESM half of the dual-package check. Same assertions, other entry point.

import assert from 'node:assert'
import engine, { base64Encode, engineStatus, layoutTree, visibleLen } from '../dist/index.mjs'

assert.strictEqual(typeof base64Encode, 'function')
assert.strictEqual(base64Encode(new TextEncoder().encode('ansimax')), 'YW5zaW1heA==')
assert.strictEqual(typeof visibleLen, 'function')
assert.strictEqual(typeof layoutTree, 'function')
assert.strictEqual(typeof engine.protocols.base64Encode, 'function')

const status = engineStatus()
assert.ok(typeof status.native === 'boolean')
console.log(`esm ok (native: ${status.native})`)
