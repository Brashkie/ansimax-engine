import { defineConfig } from 'vitest/config';
import { resolve } from 'node:path';

export default defineConfig({
  resolve: {
    alias: {
      // The tests run without a native build: the mock stands in for the
      // addon so the routing, the fallback and the error contracts can all
      // be exercised by `vitest` alone.
      '../index.js': resolve(__dirname, '__tests__/__mocks__/native.ts'),
    },
  },
  test: {
    environment: 'node',
    include: ['__tests__/**/*.test.ts'],
    coverage: { provider: 'v8', include: ['src/**/*.ts'] },
  },
});
