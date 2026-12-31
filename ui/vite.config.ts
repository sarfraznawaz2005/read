import { resolve } from 'path'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

export default defineConfig({
  resolve: { alias: { '@shared': resolve(__dirname, 'shared') } },
  plugins: [react(), tailwindcss()],
  build: {
    outDir: 'dist',
    target: 'chrome120',
    // Fixed names: the Rust program holds a list of these files.
    rollupOptions: {
      input: { index: resolve(__dirname, 'index.html'), browserChrome: resolve(__dirname, 'browser-chrome.html') },
      output: { entryFileNames: 'assets/[name].js', chunkFileNames: 'assets/[name].js', assetFileNames: 'assets/[name][extname]' }
    }
  }
})
