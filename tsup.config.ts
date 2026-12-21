import { defineConfig } from 'tsup';

export default defineConfig({
  entry: ['src/index.ts'],
  format: ['cjs', 'esm'],
  outExtension: ({ format }) => ({ js: format === 'cjs' ? '.cjs' : '.mjs' }),
  dts: true,
  sourcemap: true,
  clean: false,
  treeshake: true,
  // The addon and the library it wraps stay external: the first is a .node
  // resolved at runtime, the second is a dependency the consumer installs.
  external: ['../index.js', 'ansimax'],
});
