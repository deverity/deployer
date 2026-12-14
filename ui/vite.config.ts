import { defineConfig } from 'vite';
import vue from '@vitejs/plugin-vue';
import { fileURLToPath, URL } from 'node:url';

// `npm run dev` serve a interface com recarga instantanea e repassa a API para um deployer rodando
// (padrao http://127.0.0.1:8099; outro endereco com DEPLOYER_URL=http://host:porta npm run dev).
const target = process.env.DEPLOYER_URL || 'http://127.0.0.1:8099';

export default defineConfig({
  plugins: [vue()],
  resolve: { alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) } },
  server: {
    port: 5173,
    proxy: {
      '/api': { target, changeOrigin: false },
      '/hooks': { target, changeOrigin: false },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    // O build.rs embute tudo o que estiver em dist/ no binario.
    assetsInlineLimit: 0,
    chunkSizeWarningLimit: 1000,
  },
});
