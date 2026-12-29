import tailwind from '@tailwindcss/vite';
import { defineConfig } from 'vite';
export default defineConfig({ base: './', clearScreen: false, esbuild: { jsx: 'automatic' }, plugins: [tailwind()], build: { outDir: 'dist', emptyOutDir: true } });
