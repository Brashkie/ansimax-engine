'use strict'

// A dual package that only ever gets imported one way is a dual package with
// an untested half. This runs against the built `dist/`, not the sources.

const assert = require('node:assert')
const engine = require('../dist/index.cjs')

assert.strictEqual(typeof engine.base64Encode, 'function')
assert.strictEqual(typeof engine.engineStatus, 'function')
assert.strictEqual(engine.base64Encode(new TextEncoder().encode('ansimax')), 'YW5zaW1heA==')

// The inherited surface has to survive the bundler, not just the type system.
assert.strictEqual(typeof engine.visibleLen, 'function')
assert.strictEqual(typeof engine.layoutTree, 'function')
assert.strictEqual(typeof engine.default.protocols.base64Encode, 'function')

const status = engine.engineStatus()
assert.ok(typeof status.native === 'boolean')
console.log(`cjs ok (native: ${status.native})`)
