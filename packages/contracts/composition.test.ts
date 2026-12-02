import { expect, it } from 'vitest';
import { inspectComposition } from './composition.js';

const root = '<div data-composition-id="sample" data-width="1280" data-height="720" data-duration="5" data-start="0"></div>';
it('reads a native composition root instead of attributes on unrelated elements', () => {
  expect(inspectComposition(`<i data-width="1"></i>${root}`, 'index.html', new Set(['index.html']))).toEqual({ width: 1280, height: 720, seconds: 5 });
});
it('rejects missing static dependencies and duplicate IDs', () => {
  expect(() => inspectComposition(`${root}<img src="./missing.png">`, 'index.html', new Set(['index.html']))).toThrow('Missing local dependency');
  expect(() => inspectComposition(`${root}<b id="a"></b><i id="a"></i>`, 'index.html', new Set(['index.html']))).toThrow('Duplicate element identifier');
});
it('accepts finite timing and nested relative sources and rejects over-limit dimensions', () => {
  expect(() => inspectComposition(`${root}<script src="../animation.js"></script>`, 'parts/intro.html', new Set(['animation.js']))).not.toThrow();
  expect(() => inspectComposition(root.replace('1280', '9999'), 'index.html', new Set())).toThrow('Composition exceeds');
});
