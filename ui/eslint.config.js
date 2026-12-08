import js from '@eslint/js';
import ts from 'typescript-eslint';
export default ts.config({ ignores: ['dist/**'] }, js.configs.recommended, ...ts.configs.recommended, {
  files: ['src/**/*.{ts,tsx}'],
  languageOptions: { globals: Object.fromEntries(['window','document','navigator','localStorage','location','matchMedia','innerWidth','innerHeight','addEventListener','setTimeout','setInterval','clearInterval','requestAnimationFrame','cancelAnimationFrame','performance','URL','URLSearchParams','Blob','FileReader','console','HTMLElement'].map(k => [k, 'readonly'])) },
  rules: { '@typescript-eslint/no-explicit-any': 'off', '@typescript-eslint/no-unused-vars': ['error', { args: 'none', varsIgnorePattern: '^_' }], 'no-empty': ['error', { allowEmptyCatch: true }], 'no-constant-binary-expression': 'off' }
});
