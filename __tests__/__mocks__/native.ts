/**
 * Mock of the native addon, so `vitest run` exercises the routing layer
 * without a Rust build in the loop.
 *
 * It is deliberately a *different* implementation from both the Rust and the
 * TypeScript fallback — `Buffer` does the work here. A mock that copies the
 * code under test only proves the copy agrees with itself; this one agrees
 * only if all three implement the same spec.
 */

export function base64Encode(data: Uint8Array): string {
  return Buffer.from(data).toString('base64');
}

export function base64Decode(text: string): Uint8Array {
  if (text.length === 0) return new Uint8Array(0);
  if (text.length % 4 !== 0) {
    throw new Error(
      `ANSIMAX_BASE64_INPUT: base64Decode needs a length that is a multiple of 4, got ${text.length}`,
    );
  }
  // Buffer.from is lenient where the real decoder is strict, so the strictness
  // is re-asserted here: anything Buffer silently dropped shows up as a
  // round-trip mismatch.
  const out = Buffer.from(text, 'base64');
  if (out.toString('base64').replace(/=+$/, '') !== text.replace(/=+$/, '')) {
    throw new Error(
      'ANSIMAX_BASE64_INPUT: base64Decode found a character outside the alphabet at 0',
    );
  }
  return new Uint8Array(out);
}

// The compression half of the mock. Node's zlib stands in for the Rust, so
// the routing layer is exercised against a third independent implementation
// rather than against a copy of the code under test.
import zlib from 'node:zlib';

export function deflateRaw(data: Uint8Array, level = 6): Uint8Array {
  return new Uint8Array(zlib.deflateRawSync(Buffer.from(data), { level }));
}

export function deflate(data: Uint8Array, level = 6): Uint8Array {
  return new Uint8Array(zlib.deflateSync(Buffer.from(data), { level }));
}

export function inflateRaw(data: Uint8Array): Uint8Array {
  return new Uint8Array(zlib.inflateRawSync(Buffer.from(data)));
}

export function inflate(data: Uint8Array): Uint8Array {
  return new Uint8Array(zlib.inflateSync(Buffer.from(data)));
}

export function crc32(data: Uint8Array, seed = 0): number {
  return zlib.crc32(Buffer.from(data), seed);
}

export function adler32(data: Uint8Array): number {
  // zlib exposes no adler32, so read it off a stream's trailer.
  const stream = zlib.deflateSync(Buffer.from(data));
  return stream.readUInt32BE(stream.length - 4);
}

// QR has no third-party stand-in available here, so the mock delegates to
// ansimax and flattens the result. That makes it a weaker oracle than the
// zlib-backed ones above — the real check is `__tests__/qr-parity.cjs`,
// which compares the Rust against ansimax module by module.
import * as ansimax from 'ansimax';

export function encodeQr(
  text: string,
  level?: string,
  version?: number,
  mask?: number,
  mode?: string,
  minVersion?: number,
  maxVersion?: number,
): { size: number; version: number; mask: number; mode: string; modules: Uint8Array } {
  const qr = ansimax.encodeQR(text, {
    level: level as ansimax.QRErrorLevel | undefined,
    version,
    mask,
    mode: mode as ansimax.QRMode | undefined,
    minVersion,
    maxVersion,
  });
  const flat = new Uint8Array(qr.size * qr.size);
  for (let y = 0; y < qr.size; y++) {
    for (let x = 0; x < qr.size; x++) flat[y * qr.size + x] = qr.modules[y]![x] ? 1 : 0;
  }
  return { size: qr.size, version: qr.version, mask: qr.mask, mode: qr.mode, modules: flat };
}
