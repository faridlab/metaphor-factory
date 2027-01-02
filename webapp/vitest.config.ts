import path from "node:path";
import { defineConfig } from "vitest/config";

/**
 * Konfigurasi Vitest terpisah dari vite.config.ts. Vitest (v2) membundel Vite 5,
 * sedangkan app memakai Vite 6 — memisahkannya menghindari bentrok tipe plugin
 * dan menjaga `test` ter-type dengan benar. Vitest memprioritaskan file ini.
 */
export default defineConfig({
  // Never read a developer's .env, .env.local or .env.test: a test must give the same result on every machine. A
  // VITE_LOCALE there changes the words of every screen the tests read; without it they see the app's own defaults.
  // Variables a test needs are set in `test.env` below.
  envDir: false,
  resolve: {
    alias: { "@": path.resolve(import.meta.dirname, "./src") },
    // One React for the app and a linked sibling package, as in vite.config.ts.
    dedupe: ["react", "react-dom"],
  },
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./src/__tests__/setup.ts"],
    // One API base for every test, whatever a developer's gitignored .env says.
    // Unset, the generated clients build relative URLs, which the browser
    // resolves against the page but Node's fetch refuses — so screen tests
    // passed only on machines that had a .env, and failed in a clean checkout
    // as if the screen itself were broken. Taken from the .env, a test that
    // stubs no fetch read the live dev service instead. A closed local port
    // refuses at once: a stubbed fetch never sees it, an unstubbed one fails
    // fast and the same way on every machine.
    env: { VITE_API_BASE_URL: "http://127.0.0.1:9" },
  },
});
