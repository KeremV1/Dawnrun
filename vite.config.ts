import { defineConfig } from 'vite';

// Tauri expects a fixed port and no screen clearing (it prints its own output).
export default defineConfig({
  clearScreen: false,
  server: { port: 1420, strictPort: true, watch: { ignored: ['**/src-tauri/**', '**/target/**'] } },
  build: { target: 'es2022', outDir: 'dist', emptyOutDir: true },
});
