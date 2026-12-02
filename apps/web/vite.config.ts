import tailwind from '@tailwindcss/vite';
import { defineConfig } from 'vite';
export default defineConfig({ esbuild: { jsx: 'automatic' }, plugins: [tailwind()], build: { outDir: 'dist', emptyOutDir: true } });
