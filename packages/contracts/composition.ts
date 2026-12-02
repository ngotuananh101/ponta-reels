import { posix } from 'node:path';
import { parse } from 'parse5';
import type { DefaultTreeAdapterTypes } from 'parse5';
import { safePath } from './task.js';

export function inspectComposition(html: string, path: string, paths: ReadonlySet<string>, limits = { maxPixels: 2_073_600, maxDurationSeconds: 120 }) {
  const queue: DefaultTreeAdapterTypes.Node[] = [parse(html)];
  const ids = new Set<string>();
  const hfIds = new Set<string>();
  let root: { width: number; height: number; seconds: number } | undefined;
  while (queue.length) {
    const node = queue.pop()!;
    if ('childNodes' in node) for (const child of node.childNodes) queue.push(child);
    if (!('attrs' in node)) continue;
    const attrs = new Map(node.attrs.map(attribute => [attribute.name, attribute.value]));
    if (node.tagName === 'base') throw new Error('Composition must use relative bundle paths');
    for (const [attribute, seen] of [['id', ids], ['data-hf-id', hfIds]] as const) {
      const id = attrs.get(attribute);
      if (id && seen.has(id)) throw new Error('Duplicate element identifier');
      if (id) seen.add(id);
    }
    const references = [attrs.get('src'), attrs.get('poster'), attrs.get('data-composition-src')];
    if (node.tagName === 'link') references.push(attrs.get('href'));
    for (const href of references) {
      if (href === undefined || /^data:(image|audio|video)\//i.test(href)) continue;
      if (!href || href.startsWith('/') || /^[a-z][a-z0-9+.-]*:/i.test(href) || /[\\?#%]/.test(href)) throw new Error('Only local bundle dependencies are supported');
      const resolved = safePath(posix.normalize(posix.join(posix.dirname(path), href)));
      if (!paths.has(resolved)) throw new Error('Missing local dependency');
    }
    const timing = ['data-start', 'data-duration', 'data-end'] as const;
    for (const name of timing) {
      const value = attrs.get(name);
      if (value !== undefined && (!value.trim() || !Number.isFinite(Number(value)) || Number(value) < 0)) throw new Error('Composition timing must be finite');
    }
    if (!root && attrs.get('data-composition-id') && attrs.has('data-width') && attrs.has('data-height')) {
      root = { width: Number(attrs.get('data-width')), height: Number(attrs.get('data-height')), seconds: Number(attrs.get('data-duration')) };
    }
  }
  if (!root || !Number.isInteger(root.width) || !Number.isInteger(root.height) || root.width < 2 || root.height < 2 ||
      root.width % 2 || root.height % 2 || root.width > 1920 || root.height > 1920 || root.width * root.height > limits.maxPixels ||
      !Number.isFinite(root.seconds) || root.seconds <= 0 || root.seconds > limits.maxDurationSeconds) throw new Error('Composition exceeds dimensions or duration limits');
  return root;
}