/**
 * ansimax-engine
 *
 * The `ansimax` API, with a Rust engine under the paths that are worth
 * crossing a boundary for.
 *
 * ## Why this is not "ansimax, rewritten in Rust"
 *
 * An empty typed napi-rs call measures ~96 ns on x86_64 Linux. That is the
 * floor every native function pays before it does any work, and `ansimax`'s
 * own benchmark says several of its functions cost less than that to simply
 * run:
 *
 * ```
 * bus/emit-4-handlers    38 ns       pipeline/order-10-stages   31 ns
 * formatTime             57 ns       spring/sample              71 ns
 * ```
 *
 * Those can never be worth moving: the crossing alone costs more than the
 * work, however fast the Rust is. `visibleLen` at 136 ns is only just above
 * the floor, which would eat 70% of the call. So this package does not move
 * them. It moves the work that runs in hundreds of microseconds, where 96 ns
 * is noise:
 *
 * ```
 * base64/48k            428 us       png/encode-128x96     1,599 us
 * qr/encode-v10         717 us       sixel/encode-128x96   7,640 us
 * ```
 *
 * Run `npm run bench:boundary` to print the floor and the crossover on the
 * machine in front of you. It is the first number to re-check on a new
 * platform.
 *
 * ## What you get
 *
 * Every export of `ansimax`, at the same name with the same contract. Change
 * the import and nothing else. Functions above the boundary run in Rust;
 * everything else is `ansimax` itself, re-exported untouched — not a copy,
 * the actual module, so the two cannot drift apart.
 *
 * If the native addon is missing for your platform, every function still
 * works: the pure-TypeScript implementation is the fallback, and
 * {@link engineStatus} tells you which one you got.
 *
 * @packageDocumentation
 */

import * as ansimax from 'ansimax';

// Static import — tsup keeps `../index.js` external, so this becomes a plain
// `require()` in the CJS output and a literal `import` in the ESM one.
import * as nativeModule from '../index.js';

// ─── Native addon contract ──────────────────────────────────────────────────
//
// Declared here rather than imported from napi-rs's generated `index.d.ts`,
// which is absent until the first native build and may change shape between
// CLI versions. This file must typecheck on a clean checkout.

interface NativeAddon {
  base64Encode(data: Uint8Array): string;
  base64Decode(text: string): Uint8Array;
  deflate(data: Uint8Array, level?: number, optimal?: boolean): Uint8Array;
  deflateRaw(data: Uint8Array, level?: number, optimal?: boolean): Uint8Array;
  inflate(data: Uint8Array, sizeHint?: number): Uint8Array;
  inflateRaw(data: Uint8Array, sizeHint?: number): Uint8Array;
  crc32(data: Uint8Array, seed?: number): number;
  crc32Backend(): string;
  adler32Backend(): string;
  base64Backend(): string;
  adler32(data: Uint8Array): number;
  encodeQr(
    text: string,
    level?: string,
    version?: number,
    mask?: number,
    mode?: string,
    minVersion?: number,
    maxVersion?: number,
  ): {
    size: number;
    version: number;
    mask: number;
    mode: string;
    modules: Uint8Array;
  };
}

type MaybeNative = NativeAddon | null;

const native: MaybeNative = loadNative();

function loadNative(): MaybeNative {
  const mod = nativeModule as unknown as Partial<NativeAddon> | undefined;
  // A half-loaded addon is worse than none: it would route some calls to Rust
  // and throw on the rest. Accept it only if every function is there.
  const needed: ReadonlyArray<keyof NativeAddon> = [
    'base64Encode',
    'base64Decode',
    'deflate',
    'deflateRaw',
    'inflate',
    'inflateRaw',
    'crc32',
    'crc32Backend',
    'adler32Backend',
    'base64Backend',
    'adler32',
    'encodeQr',
  ];
  if (mod && needed.every((name) => typeof mod[name] === 'function')) {
    return mod as NativeAddon;
  }
  return null;
}

/** Whether the Rust addon loaded, and what is running because of it. */
export interface EngineStatus {
  /** `true` when the native addon is in use for the accelerated paths. */
  readonly native: boolean;
  /** Names of the exports this build routes to Rust. Empty when `native` is false. */
  readonly accelerated: readonly string[];
  /**
   * Which CRC-32 implementation this CPU gets: `'pclmulqdq'` where it has
   * carry-less multiply, `'slice-by-16'` otherwise, `'javascript'` when the
   * addon did not load at all.
   *
   * There are two ways to silently end up on a slower path — no addon, and
   * no instruction — and both produce the right answer. This reports the
   * second one for the same reason {@link EngineStatus.native} reports the
   * first.
   */
  readonly crc32Backend: string;

  /**
   * Which Adler-32 kernel the native addon chose: `avx2`, `scalar`, or
   * `javascript` when the addon did not load.
   *
   * Adler-32 runs on every zlib-wrapped `inflate` and `deflate`, so this is
   * the backend most likely to be doing work you did not ask for by name.
   */
  readonly adler32Backend: string;

  /**
   * Which base64 encoder the native addon chose: `avx2`, `scalar`, or
   * `javascript` when the addon did not load.
   */
  readonly base64Backend: string;
}

const ACCELERATED = [
  'base64Encode',
  'base64Decode',
  'deflate',
  'deflateRaw',
  'inflate',
  'inflateRaw',
  'crc32',
  'adler32',
  'encodeQR',
] as const;

/**
 * Which implementation is running.
 *
 * Worth checking in CI rather than assuming: a missing platform package is
 * silent by design, and a benchmark that quietly measured the JavaScript
 * fallback is a benchmark that lies in your favour.
 *
 * @example
 * ```ts
 * import { engineStatus } from 'ansimax-engine';
 *
 * if (!engineStatus().native) throw new Error('native addon did not load');
 * ```
 */
export const engineStatus = (): EngineStatus => ({
  native: native !== null,
  accelerated: native === null ? [] : ACCELERATED,
  crc32Backend: native === null ? 'javascript' : native.crc32Backend(),
  adler32Backend: native === null ? 'javascript' : native.adler32Backend(),
  base64Backend: native === null ? 'javascript' : native.base64Backend(),
});

// ─── Everything ansimax exports ─────────────────────────────────────────────
//
// Explicitly exported names below take precedence over these, which is how
// the accelerated functions replace their counterparts without a list of
// every name that is *not* accelerated needing to exist anywhere.

export * from 'ansimax';

// ─── Accelerated: above the 400 ns boundary ────────────────────────────────

/**
 * Base64-encode a byte buffer. Same output as `ansimax`'s `base64Encode`,
 * byte for byte, including the `ANSIMAX_BASE64_INPUT` error on bad input.
 *
 * @since 0.1.0
 */
export const base64Encode = (data: Uint8Array): string => {
  if (!(data instanceof Uint8Array)) {
    throw new TypeError('ANSIMAX_BASE64_INPUT: base64Encode needs a Uint8Array');
  }
  return native === null ? ansimax.base64Encode(data) : native.base64Encode(data);
};

/**
 * Decode a padded base64 string.
 *
 * Strict: no whitespace is skipped and padding may not be omitted. A decoder
 * that quietly repairs its input is a decoder that disagrees with the next
 * one about what the bytes were.
 *
 * `ansimax` has no `base64Decode`, so this one is new here rather than
 * accelerated. It is the inverse of {@link base64Encode} and nothing else.
 *
 * @since 0.1.0
 */
export const base64Decode = (text: string): Uint8Array => {
  if (typeof text !== 'string') {
    throw new TypeError('ANSIMAX_BASE64_INPUT: base64Decode needs a string');
  }
  if (native === null) return base64DecodeFallback(text);
  return native.base64Decode(text);
};

/**
 * The pure-TypeScript decoder, used when the addon is absent. Kept beside the
 * native path on purpose: a fallback in another file is a fallback nobody
 * reads when the two disagree.
 */
const B64_DECODE = /* @__PURE__ */ (() => {
  const table = new Int16Array(256).fill(-1);
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  for (let i = 0; i < alphabet.length; i++) table[alphabet.charCodeAt(i)] = i;
  return table;
})();

const base64DecodeFallback = (text: string): Uint8Array => {
  if (text.length === 0) return new Uint8Array(0);
  if (text.length % 4 !== 0) {
    throw new TypeError(
      `ANSIMAX_BASE64_INPUT: base64Decode needs a length that is a multiple of 4, got ${text.length}`,
    );
  }
  const padding = text.endsWith('==') ? 2 : text.endsWith('=') ? 1 : 0;
  const groups = text.length / 4;
  const out = new Uint8Array(groups * 3 - padding);

  let o = 0;
  for (let g = 0; g < groups; g++) {
    const last = g === groups - 1;
    let n = 0;
    for (let k = 0; k < 4; k++) {
      const at = g * 4 + k;
      const code = text.charCodeAt(at);
      if (code === 61 /* = */) {
        if (!last || k < 4 - padding) {
          throw new TypeError(
            `ANSIMAX_BASE64_INPUT: base64Decode found a character outside the alphabet at ${at}`,
          );
        }
        n <<= 6;
        continue;
      }
      const v = B64_DECODE[code] ?? -1;
      if (v < 0) {
        throw new TypeError(
          `ANSIMAX_BASE64_INPUT: base64Decode found a character outside the alphabet at ${at}`,
        );
      }
      n = (n << 6) | v;
    }
    const keep = last ? 3 - padding : 3;
    if (keep > 0) out[o++] = (n >>> 16) & 0xff;
    if (keep > 1) out[o++] = (n >>> 8) & 0xff;
    if (keep > 2) out[o++] = n & 0xff;
  }
  return out;
};

/**
 * CRC-32 (IEEE), continuing from `seed`. Byte-exact against `ansimax`.
 *
 * @since 0.1.0
 */
export const crc32 = (data: Uint8Array, seed = 0): number =>
  native === null ? ansimax.crc32(data, seed) : native.crc32(data, seed);

/**
 * Adler-32, the checksum a zlib stream ends with. Byte-exact against
 * `ansimax`.
 *
 * @since 0.1.0
 */
export const adler32 = (data: Uint8Array): number =>
  native === null ? ansimax.adler32(data) : native.adler32(data);

/**
 * Inflate a raw DEFLATE stream.
 *
 * Inflating is deterministic, so this returns exactly what `ansimax`
 * returns, byte for byte, for every valid stream.
 *
 * @since 0.1.0
 */
export const inflateRaw = (
  data: Uint8Array,
  opts: ansimax.InflateOptions = {},
): Uint8Array =>
  native === null
    ? ansimax.inflateRaw(data, opts)
    : native.inflateRaw(data, opts.sizeHint);

/**
 * Inflate a zlib stream, verifying its Adler-32 trailer.
 *
 * @since 0.1.0
 */
export const inflate = (
  data: Uint8Array,
  opts: ansimax.InflateOptions = {},
): Uint8Array =>
  native === null ? ansimax.inflate(data, opts) : native.inflate(data, opts.sizeHint);

/** `ansimax`'s options, plus the one thing `ansimax` has no equivalent for. */
export interface EngineDeflateOptions extends ansimax.DeflateOptions {
  /**
   * Parse by shortest path through the match graph instead of greedily,
   * under the Huffman costs the block will actually use.
   *
   * This is a different trade, not a higher level. On 256 KB of repetitive
   * text it is **3.4% smaller than `ansimax`'s level 9 and 4.8% smaller
   * than zlib's**, and takes roughly **20 times as long**. It is the
   * relationship zopfli has to zlib.
   *
   * It is not uniformly better: on data whose gains come from picking
   * *near* matches rather than long ones, it can lose slightly, because the
   * parser considers one distance per position. Measure before enabling it
   * on a particular kind of input.
   *
   * Off by default, so levels 0-9 stay faster than what they replace.
   *
   * @defaultValue false
   */
  readonly optimal?: boolean;
}

/**
 * Compress to a raw DEFLATE stream.
 *
 * **Not byte-identical to `ansimax`'s output, and not meant to be.** Which
 * bytes a DEFLATE encoder emits depends on the matches it chose to find and
 * where it split its blocks; two encoders can disagree while both are
 * correct. What is guaranteed:
 *
 * - the output is a valid DEFLATE stream that any decoder inflates to the
 *   input, verified against zlib and `ansimax` on every release;
 * - at levels 0-6 it is smaller than `ansimax` in aggregate, with no single
 *   case more than 0.2% larger;
 * - at level 9 it is within half a percent either way, and can be up to 2.5%
 *   larger on highly repetitive text.
 *
 * Pass the same `level` and the stream will decompress the same; compare
 * the bytes and it will not.
 *
 * @since 0.1.0
 */
export const deflateRaw = (
  data: Uint8Array,
  opts: EngineDeflateOptions = {},
): Uint8Array =>
  native === null
    ? ansimax.deflateRaw(data, opts)
    : native.deflateRaw(data, opts.level ?? 6, opts.optimal ?? false);

/**
 * Compress to a zlib stream. Same contract as {@link deflateRaw}.
 *
 * @since 0.1.0
 */
export const deflate = (data: Uint8Array, opts: EngineDeflateOptions = {}): Uint8Array =>
  native === null
    ? ansimax.deflate(data, opts)
    : native.deflate(data, opts.level ?? 6, opts.optimal ?? false);

/**
 * Encode a QR symbol. Byte-exact with `ansimax`: every module, at every
 * version, level and mask.
 *
 * That exactness is structural rather than careful. The whole pipeline —
 * mode selection, Reed-Solomon over GF(256), interleaving, placement,
 * masking, penalty scoring — is integer arithmetic on a grid, so there is
 * no rounding for two implementations to disagree about. The one place the
 * engine does *not* go is the Oklab median-cut palette, for exactly the
 * opposite reason: see the README.
 *
 * @since 0.1.0
 */
export const encodeQR = (text: string, opts: ansimax.QROptions = {}): ansimax.QRCode => {
  if (native === null) return ansimax.encodeQR(text, opts);
  if (typeof text !== 'string') {
    throw new RangeError('ANSIMAX_QR_INPUT: text must be a string');
  }

  const raw = native.encodeQr(
    text,
    opts.level,
    opts.version,
    opts.mask,
    opts.mode,
    opts.minVersion,
    opts.maxVersion,
  );

  // The addon hands back one byte per module in one buffer rather than 177
  // separate arrays, because the boundary charges by the crossing and not
  // by the byte. The public shape is `ansimax`'s, so it is rebuilt here.
  const modules: boolean[][] = new Array(raw.size);
  for (let y = 0; y < raw.size; y++) {
    const row = new Array<boolean>(raw.size);
    const base = y * raw.size;
    for (let x = 0; x < raw.size; x++) row[x] = raw.modules[base + x] === 1;
    modules[y] = row;
  }

  return {
    modules,
    size: raw.size,
    version: raw.version,
    mask: raw.mask,
    level: opts.level ?? 'M',
    mode: raw.mode as ansimax.QRMode,
  };
};

/**
 * Render a QR symbol as terminal blocks.
 *
 * `ansimax`'s renderer, handed a symbol this engine encoded — the drawing is
 * string building, which is below the boundary and belongs in TypeScript.
 *
 * @since 0.1.0
 */
export const renderQR = (
  input: string | ansimax.QRCode,
  opts: ansimax.QRRenderOptions = {},
): string =>
  ansimax.renderQR(typeof input === 'string' ? encodeQR(input, opts) : input, opts);

// ─── Default export ─────────────────────────────────────────────────────────
//
// `ansimax`'s default is a namespace object, and code reaches into it
// (`ansimax.protocols.base64Encode`). Spreading it and replacing the one
// namespace that changed keeps that shape working, without this file having
// to know what the other twenty namespaces contain.

// Annotated rather than inferred. Left to infer, the declaration emit has to
// name every option type reachable through those namespaces, and TS4023s on
// the ones it cannot import at this position. Phrasing the type with `typeof`
// over the imported module keeps all of them as references into `ansimax`,
// which is nameable here because `ansimax` is imported above.
type AnsimaxDefault = typeof ansimax.default;

export type Engine = Omit<AnsimaxDefault, 'protocols' | 'compress' | 'qr'> & {
  readonly qr: AnsimaxDefault['qr'] & {
    readonly encode: typeof encodeQR;
    readonly render: typeof renderQR;
  };
  readonly protocols: AnsimaxDefault['protocols'] & {
    readonly base64Encode: typeof base64Encode;
  };
  readonly compress: AnsimaxDefault['compress'] & {
    readonly deflate: typeof deflate;
    readonly deflateRaw: typeof deflateRaw;
    readonly inflate: typeof inflate;
    readonly inflateRaw: typeof inflateRaw;
  };
  readonly engineStatus: typeof engineStatus;
};

const engine: Engine = {
  ...ansimax.default,
  protocols: { ...ansimax.default.protocols, base64Encode },
  compress: { ...ansimax.default.compress, deflate, deflateRaw, inflate, inflateRaw },
  qr: { ...ansimax.default.qr, encode: encodeQR, render: renderQR },
  engineStatus,
};

export default engine;
