import tseslint from 'typescript-eslint';

export default tseslint.config(
  {
    ignores: [
      '**/dist/**',
      '**/node_modules/**',
      '.remember/**',
      '.superpowers/**',
      'apps/desktop/src-tauri/target/**',
      'apps/desktop/src-tauri/resources/**',
      'apps/desktop/ui/dist/**',
      'apps/desktop/sidecars/**',
    ],
  },
  ...tseslint.configs.recommended,
);
