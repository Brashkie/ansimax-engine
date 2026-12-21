'use strict'

/**
 * Keep the Cargo workspace version in step with package.json.
 *
 * `npm version` moves one of them. A release where the npm package says
 * 0.2.0 and the addon inside it says 0.1.0 is a release nobody can debug
 * from a stack trace, so the other one moves here.
 */

const fs = require('node:fs')
const path = require('node:path')

const root = path.join(__dirname, '..')
const { version } = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'))

const manifest = path.join(root, 'Cargo.toml')
const before = fs.readFileSync(manifest, 'utf8')
const after = before.replace(
  /(\[workspace\.package\][\s\S]*?\nversion\s*=\s*")[^"]*(")/,
  `$1${version}$2`,
)

if (before === after) {
  console.log(`Cargo.toml already at ${version}`)
} else {
  fs.writeFileSync(manifest, after)
  console.log(`Cargo.toml -> ${version}`)
}
