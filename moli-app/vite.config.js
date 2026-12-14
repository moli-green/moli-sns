import { defineConfig } from 'vite';

function e2eMockPlugin() {
  return {
    name: 'dewil-e2e-mock',
    apply: 'serve',
    transformIndexHtml(html, ctx) {
      if (ctx.originalUrl && ctx.originalUrl.includes('e2e=1')) {
        return html.replace(
          '<script type="module" src="/src/main.js"></script>',
          '<script src="/e2e/mock-tauri.js"></script>\n  <script type="module" src="/src/main.js"></script>'
        );
      }
      return html;
    },
  };
}

export default defineConfig({
  plugins: [e2eMockPlugin()],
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
