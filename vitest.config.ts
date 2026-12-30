import { configDefaults, defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    exclude: [
      ...configDefaults.exclude,
      '**/dist/**',
      '.claude/**',
      '.superpowers/**',
      'apps/desktop/src-tauri/target/**',
      'apps/desktop/src-tauri/resources/**',
      'apps/desktop/src-tauri/gen/**',
      'apps/desktop/sidecars/**',
    ],
  },
});
