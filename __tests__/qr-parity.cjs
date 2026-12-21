'use strict'

/**
 * QR parity against ansimax, module by module.
 *
 * Unlike deflate, a QR symbol has exactly one right answer for a given
 * input: every step is integer arithmetic over GF(256) or bit placement on
 * a grid, so byte-exactness is structural and any difference is a bug. This
 * compares the whole grid rather than a hash of it, so a failure names the
 * module that differs.
 */

const assert = require('node:assert');
const native = require('../index.js');
const ansimax = require('ansimax');

let st = 0xC0FFEE >>> 0;
const nx = () => { st ^= st << 13; st >>>= 0; st ^= st >> 17; st ^= st << 5; st >>>= 0; return st; };

const texts = [
  '', 'A', '1', 'HELLO WORLD', 'https://github.com/Brashkie/ansimax',
  '0123456789'.repeat(12), 'ABCDEFGHIJ $%*+-./:'.repeat(5),
  'Hello, World! Mixed Case 123', 'ñandú café αβγ 日本語',
  'x'.repeat(300), '9'.repeat(900), 'A'.repeat(600),
];
for (let i = 0; i < 60; i++) {
  let s = '';
  const kind = nx() % 3;
  const len = 1 + nx() % 200;
  for (let k = 0; k < len; k++) {
    if (kind === 0) s += String.fromCharCode(48 + nx() % 10);
    else if (kind === 1) s += 'ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 $%*+-./:'[nx() % 45];
    else s += String.fromCharCode(32 + nx() % 95);
  }
  texts.push(s);
}

let checks = 0, modules = 0;
for (const text of texts) {
  for (const level of ['L', 'M', 'Q', 'H']) {
    for (const mask of [undefined, 0, 3, 7]) {
      let theirs;
      try { theirs = ansimax.encodeQR(text, { level, mask }); }
      catch { continue; }

      const ours = native.encodeQr(text, level, undefined, mask, undefined, undefined, undefined);

      assert.strictEqual(ours.size, theirs.size, `size: ${JSON.stringify(text.slice(0,20))} ${level} mask=${mask}`);
      assert.strictEqual(ours.version, theirs.version, `version: ${level} mask=${mask} len=${text.length}`);
      assert.strictEqual(ours.mask, theirs.mask, `mask: ${level} len=${text.length}`);

      for (let y = 0; y < theirs.size; y++) {
        for (let x = 0; x < theirs.size; x++) {
          const a = ours.modules[y * ours.size + x] === 1;
          const b = theirs.modules[y][x];
          if (a !== b) {
            throw new Error(`module (${x},${y}) differs: ${level} mask=${mask} v${theirs.version} len=${text.length}`);
          }
          modules++;
        }
      }
      checks++;
    }
  }
}
console.log(`qr parity ok: ${checks} symbols, ${modules.toLocaleString('en-US')} modules, 0 differing`);
