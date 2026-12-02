import { openComposition } from '@hyperframes/sdk';
import { expect, test } from 'vitest';
import { editTitle } from './edit-title.js';

const html = `<!doctype html><html><body>
<div data-composition-id="ponta-demo" data-width="1280" data-height="720" data-duration="5" data-m0-marker="keep">
  <h1 id="title" data-hf-id="hf-title" class="clip" data-start="0" data-duration="5" data-track-index="1">Original title</h1>
</div>
<script src="./animation.js"></script>
</body></html>`;

test('edits the title without rewriting unrelated source', async () => {
  const updated = await editTitle(html, 'Rendered locally');
  const composition = await openComposition(updated);

  expect(composition.find({ text: 'Rendered locally' })).toContain('hf-title');
  expect(composition.find({ text: 'Original title' })).not.toContain('hf-title');
  expect(updated).toContain('data-m0-marker="keep"');
  expect(updated).toContain('<script src="./animation.js"></script>');
});

test('rejects a source without the expected title', async () => {
  await expect(editTitle('<main>Other source</main>', 'New title')).rejects.toThrow('hf-title');
});
