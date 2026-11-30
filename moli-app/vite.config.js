import { defineConfig } from 'vite';

export default defineConfig({
  clearScreen: false,
  build: {
    target: 'esnext',
  },
  worker: {
    format: 'es',
  },
  server: {
    port: 3301,
    strictPort: true,
  },
});
