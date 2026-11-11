import { defineConfig } from 'vite';

export default defineConfig({
  // rioterm and our wasm-pack output locate their .wasm via import.meta.url;
  // pre-bundling would move the JS away from the binary.
  optimizeDeps: { exclude: ['rioterm'] },
  worker: { format: 'es' },
  build: { target: 'es2022' },
});
