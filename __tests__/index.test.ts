import { describe, expect, it } from 'vitest';
import * as ansimax from 'ansimax';

import engine, {
  adler32,
  base64Decode,
  base64Encode,
  crc32,
  deflate,
  deflateRaw,
  engineStatus,
  inflate,
  encodeQR,
  inflateRaw,
  renderQR,
} from '../src/index.js';
import * as engineNs from '../src/index.js';

describe('the engine reports what it is running', () => {
  it('names the accelerated exports when the addon is there', () => {
    // The exact list is asserted once, beside the compression tests; here
    // the point is only that the addon loaded and claims something.
    const status = engineStatus();
    expect(status.native).toBe(true);
    expect(status.accelerated.length).toBeGreaterThan(0);
    // Two ways to silently land on a slower path, so two things to report.
    expect(['pclmulqdq', 'slice-by-16', 'javascript']).toContain(status.crc32Backend);
  });

  it('is the same object on the default export, for code that reaches through it', () => {
    expect(engine.engineStatus).toBe(engineStatus);
  });
});

describe('the ansimax API comes through untouched', () => {
  // The point of wrapping rather than copying: there is nothing here to keep
  // in step. These assertions fail only if the wrapping itself breaks.
  it('re-exports the functions it does not accelerate, by identity', () => {
    expect(engineNs.visibleLen).toBe(ansimax.visibleLen);
    expect(engineNs.layoutTree).toBe(ansimax.layoutTree);
    expect(engineNs.createForm).toBe(ansimax.createForm);
  });

  it('keeps every namespace on the default export', () => {
    for (const key of Object.keys(ansimax.default)) {
      expect(engine, `namespace ${key}`).toHaveProperty(key);
    }
  });

  it('replaces only base64Encode inside the protocols namespace', () => {
    expect(engine.protocols.base64Encode).toBe(base64Encode);
    expect(engine.protocols.base64Encode).not.toBe(ansimax.default.protocols.base64Encode);
    expect(engine.protocols.encodeKittyImage).toBe(
      ansimax.default.protocols.encodeKittyImage,
    );
  });
});

describe('base64Encode agrees with ansimax, byte for byte', () => {
  const cases: ReadonlyArray<readonly [string, Uint8Array]> = [
    ['empty', new Uint8Array(0)],
    ['one byte', new Uint8Array([0])],
    ['two bytes', new Uint8Array([255, 254])],
    ['the documented example', new TextEncoder().encode('ansimax')],
    ['every byte value', new Uint8Array(Array.from({ length: 256 }, (_, i) => i))],
  ];

  for (const [label, data] of cases) {
    it(label, () => {
      expect(base64Encode(data)).toBe(ansimax.base64Encode(data));
    });
  }

  it('agrees at every length across a chunk boundary', () => {
    // ansimax encodes in 3 KB chunks, so the interesting lengths are the ones
    // that straddle one. A tail handled in the wrong branch shows up here and
    // nowhere else.
    const data = new Uint8Array(7000).map((_, i) => (i * 31 + 7) & 0xff);
    for (const len of [3071, 3072, 3073, 6143, 6144, 6145, 7000]) {
      const slice = data.subarray(0, len);
      expect(base64Encode(slice), `length ${len}`).toBe(ansimax.base64Encode(slice));
    }
  });

  it('throws the same error as ansimax on a non-Uint8Array', () => {
    const bad = [1, 2, 3] as unknown as Uint8Array;
    expect(() => base64Encode(bad)).toThrow(TypeError);
    expect(() => base64Encode(bad)).toThrow(/ANSIMAX_BASE64_INPUT/);
    expect(() => ansimax.base64Encode(bad)).toThrow(/ANSIMAX_BASE64_INPUT/);
  });
});

describe('base64Decode', () => {
  it('matches the RFC 4648 vectors', () => {
    for (const [plain, encoded] of [
      ['', ''],
      ['f', 'Zg=='],
      ['fo', 'Zm8='],
      ['foo', 'Zm9v'],
      ['foob', 'Zm9vYg=='],
      ['fooba', 'Zm9vYmE='],
      ['foobar', 'Zm9vYmFy'],
    ] as const) {
      expect(new TextDecoder().decode(base64Decode(encoded)), encoded).toBe(plain);
    }
  });

  it('inverts base64Encode for every byte value', () => {
    const data = new Uint8Array(Array.from({ length: 256 }, (_, i) => i));
    expect(base64Decode(base64Encode(data))).toEqual(data);
  });

  it('rejects a length that is not a multiple of four', () => {
    expect(() => base64Decode('Zm9')).toThrow(/multiple of 4/);
  });

  it('rejects a character outside the alphabet', () => {
    expect(() => base64Decode('Zm9v!A==')).toThrow(/outside the alphabet/);
  });

  it('rejects a non-string', () => {
    expect(() => base64Decode(42 as unknown as string)).toThrow(TypeError);
  });
});

describe('the compression surface', () => {
  const corpora: ReadonlyArray<readonly [string, Uint8Array]> = [
    ['empty', new Uint8Array(0)],
    ['one byte', new Uint8Array([42])],
    ['a long run', new Uint8Array(5000).fill(0x5a)],
    ['text', new TextEncoder().encode('the quick brown fox '.repeat(300))],
    ['every byte value', new Uint8Array(Array.from({ length: 256 }, (_, i) => i))],
  ];

  it('round-trips through deflateRaw and inflateRaw', () => {
    for (const [label, data] of corpora) {
      const back = inflateRaw(deflateRaw(data), { sizeHint: data.length });
      expect(back, label).toEqual(data);
    }
  });

  it('round-trips through the zlib wrapper', () => {
    for (const [label, data] of corpora) {
      expect(inflate(deflate(data), { sizeHint: data.length }), label).toEqual(data);
    }
  });

  it('inflates what ansimax deflated, byte for byte', () => {
    // Inflating is deterministic, so this one really is an equality.
    for (const [label, data] of corpora) {
      const packed = ansimax.deflateRaw(data);
      expect(inflateRaw(packed, { sizeHint: data.length }), label).toEqual(data);
    }
  });

  it('agrees with ansimax on both checksums', () => {
    for (const [label, data] of corpora) {
      expect(crc32(data), `crc32 ${label}`).toBe(ansimax.crc32(data));
      expect(adler32(data), `adler32 ${label}`).toBe(ansimax.adler32(data));
    }
  });

  it('agrees at the sizes where crc32 switches implementation', () => {
    // The folding path starts at 128 bytes and the four-accumulator loop
    // 64 beyond that. A suite of short fixtures can pass without ever
    // running the code that ships.
    const data = new Uint8Array(4096).map((_, i) => (i * 37 + 11) & 0xff);
    for (const n of [63, 64, 127, 128, 129, 191, 192, 255, 256, 4096]) {
      const slice = data.subarray(0, n);
      expect(crc32(slice), `crc32 at ${n} bytes`).toBe(ansimax.crc32(slice));
    }
  });

  it('replaces only the compression entries of the compress namespace', () => {
    expect(engine.compress.deflate).toBe(deflate);
    expect(engine.compress.inflateRaw).toBe(inflateRaw);
    expect(engine.compress.deflate).not.toBe(ansimax.default.compress.deflate);
  });

  it('round-trips with optimal parsing on', () => {
    const text = new TextEncoder().encode('alpha beta gamma delta '.repeat(400));
    const packed = deflateRaw(text, { level: 9, optimal: true });
    expect(inflateRaw(packed, { sizeHint: text.length })).toEqual(text);
    // And it is not larger than the lazy parse of the same input.
    expect(packed.length).toBeLessThanOrEqual(
      deflateRaw(text, { level: 9 }).length,
    );
  });

  it('lists everything it accelerates', () => {
    expect(engineStatus().accelerated).toEqual([
      'base64Encode',
      'base64Decode',
      'deflate',
      'deflateRaw',
      'inflate',
      'inflateRaw',
      'crc32',
      'adler32',
      'encodeQR',
    ]);
  });
});

describe('QR', () => {
  it('matches ansimax module for module', () => {
    for (const text of ['', 'A', 'HELLO WORLD', '12345678901234567890', 'https://example.com/x']) {
      for (const level of ['L', 'M', 'Q', 'H'] as const) {
        const ours = encodeQR(text, { level });
        const theirs = ansimax.encodeQR(text, { level });
        expect(ours.size, `${text} ${level}`).toBe(theirs.size);
        expect(ours.version).toBe(theirs.version);
        expect(ours.mask).toBe(theirs.mask);
        expect(ours.mode).toBe(theirs.mode);
        expect(ours.modules).toEqual(theirs.modules);
      }
    }
  });

  it('keeps ansimax error contracts', () => {
    expect(() => encodeQR(42 as unknown as string)).toThrow(/ANSIMAX_QR_INPUT/);
    expect(() => encodeQR('x', { level: 'Z' as never })).toThrow(/ANSIMAX_QR/);
    expect(() => encodeQR('x', { version: 41 })).toThrow(/ANSIMAX_QR/);
  });

  it('renders through ansimax, which owns the drawing', () => {
    expect(renderQR('HELLO')).toBe(ansimax.renderQR('HELLO'));
  });

  it('is reachable through the qr namespace on the default export', () => {
    expect(engine.qr.encode).toBe(encodeQR);
    expect(engine.qr.render).toBe(renderQR);
  });
});
