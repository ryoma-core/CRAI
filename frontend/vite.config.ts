import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  // Vercel serves the frontend at the domain root; GitHub Pages uses its project path.
  base: process.env.VERCEL === '1' ? '/' : '/CRAI/',
  plugins: [react()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    allowedHosts: ['cr', 'sb-5pmkyf4bui1h.vercel.run'],
    strictPort: true,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8080',
        changeOrigin: true,
      },
    },
  },
})
