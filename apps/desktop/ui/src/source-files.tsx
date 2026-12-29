import { Button } from '@heroui/react/button';
import { useId, useRef } from 'react';
import type { KeyboardEvent } from 'react';
import { useText } from './ui';

type FileEntry = { kind: 'source' | 'read-only'; path: string; name: string };
type Folder = { name: string; folders: Map<string, Folder>; files: FileEntry[] };
const folder = (name: string): Folder => ({ name, folders: new Map(), files: [] });
const fileName = (path: string) => path.slice(path.lastIndexOf('/') + 1);

function fileTree(files: string[], readOnlyFiles: string[]) {
  const root = folder('');
  for (const [kind, paths] of [['source', files], ['read-only', readOnlyFiles]] as const) {
    for (const path of paths) {
      const segments = path.split('/');
      const name = segments.pop()!;
      let parent = root;
      for (const part of segments) {
        let child = parent.folders.get(part);
        if (!child) { child = folder(part); parent.folders.set(part, child); }
        parent = child;
      }
      parent.files.push({ kind, path, name });
    }
  }
  return root;
}

function FileMark({ path, asset = false }: { path: string; asset?: boolean }) {
  return <span aria-hidden="true" className={`shrink-0 text-[10px] ${asset ? 'text-muted' : 'text-accent'}`}>{asset ? '▧' : path.endsWith('.html') ? '◇' : path.endsWith('.css') ? '#' : 'JS'}</span>;
}

const folderLabel = 'flex min-h-8 cursor-pointer list-none items-center gap-2 rounded-md px-2 text-xs text-muted hover:bg-default hover:text-foreground [&::-webkit-details-marker]:hidden';
function TreeBranch({ node, active, open }: { node: Folder; active?: string | undefined; open: (path: string) => void }) {
  return <ul className="grid gap-0.5">
    {[...node.files].sort((a, b) => a.name === 'index.html' ? -1 : b.name === 'index.html' ? 1 : a.name.localeCompare(b.name)).map(entry => <li key={`${entry.kind}:${entry.path}`} className="min-w-0">
      {entry.kind === 'source' ? <Button className={`w-full min-w-0 justify-start gap-2 rounded-md px-2 text-xs ${entry.path === active ? 'bg-accent-soft text-accent-soft-foreground' : 'text-muted'}`} size="sm" variant="ghost" aria-label={entry.path} aria-current={entry.path === active} onPress={() => open(entry.path)}>
        <FileMark path={entry.path} /><span className="truncate" title={entry.path}>{entry.name}</span>
      </Button> : <span className="flex min-h-8 min-w-0 items-center gap-2 px-2 text-xs text-muted" title={entry.path}>
        <FileMark path={entry.path} asset /><span className="truncate">{entry.name}</span>
      </span>}
    </li>)}
    {[...node.folders.values()].sort((a, b) => a.name.localeCompare(b.name)).map(child => <li key={child.name} className="min-w-0">
      <details open className="group/folder">
        <summary className={folderLabel}><span className="transition-transform group-open/folder:rotate-90" aria-hidden="true">›</span><span className="truncate" title={child.name}>{child.name}</span></summary>
        <div className="ml-2 border-l border-separator pl-2"><TreeBranch node={child} active={active} open={open} /></div>
      </details>
    </li>)}
  </ul>;
}

export function SourceTree({ name, files, readOnlyFiles, active, open }: { name: string; files: string[]; readOnlyFiles: string[]; active: string | undefined; open: (path: string) => void }) {
  return <details open className="group/root">
    <summary className={`${folderLabel} tracking-wide uppercase`}><span className="transition-transform group-open/root:rotate-90" aria-hidden="true">›</span><span className="truncate" title={name}>{name}</span></summary>
    <TreeBranch node={fileTree(files, readOnlyFiles)} active={active} open={open} />
  </details>;
}

export function SourceTabs({ paths, active, select, close, remove, canRemove, children }: {
  paths: string[]; active: string | undefined; select: (path: string) => void; close: (path: string) => string | undefined;
  remove: (path: string) => void; canRemove: boolean; children: React.ReactNode;
}) {
  const t = useText();
  const id = useId();
  const tabRefs = useRef(new Map<string, HTMLButtonElement>());
  const empty = useRef<HTMLDivElement>(null);
  function closeTab(path: string) {
    const next = close(path);
    if (next) tabRefs.current.get(next)?.focus();
    else requestAnimationFrame(() => empty.current?.focus());
  }
  function navigate(event: KeyboardEvent<HTMLButtonElement>, index: number, path: string) {
    if (event.key === 'Delete') {
      event.preventDefault(); closeTab(path); return;
    }
    const next = event.key === 'ArrowRight' ? (index + 1) % paths.length : event.key === 'ArrowLeft' ? (index + paths.length - 1) % paths.length
      : event.key === 'Home' ? 0 : event.key === 'End' ? paths.length - 1 : undefined;
    if (next === undefined) return;
    event.preventDefault();
    const nextPath = paths[next]!;
    select(nextPath);
    tabRefs.current.get(nextPath)?.focus();
  }
  return <>
    <div className="flex min-h-11 shrink-0 items-stretch border-b border-separator bg-surface">
      {paths.length > 0 && <div role="tablist" aria-label={t('Tệp đang mở', 'Open files')} className="flex min-w-0 flex-1 items-stretch overflow-x-auto">
        {paths.map((path, index) => <div role="presentation" key={path} className={`flex min-w-0 max-w-56 shrink-0 items-center gap-0.5 border-r border-b-2 border-r-separator pr-2 ${path === active ? 'border-b-accent bg-surface-secondary text-foreground' : 'border-b-transparent text-muted'}`}>
          <button ref={node => { if (node) tabRefs.current.set(path, node); else tabRefs.current.delete(path); }} type="button"
            role="tab" id={`${id}-${index}`} aria-selected={path === active} aria-controls={`${id}-panel`} tabIndex={path === active ? 0 : -1}
            className="flex h-full min-w-0 cursor-pointer items-center gap-2 pl-3 pr-1 text-xs hover:text-foreground focus-visible:-outline-offset-2" onClick={() => select(path)} onKeyDown={event => navigate(event, index, path)}>
            <FileMark path={path} /><span className="truncate" title={path}>{fileName(path)}</span>
          </button>
          <Button size="sm" variant="ghost" isIconOnly className="size-6 shrink-0 rounded-md text-muted" aria-label={`${t('Đóng tab', 'Close tab')} ${path}`} onPress={() => closeTab(path)}><span aria-hidden="true">×</span></Button>
        </div>)}
      </div>}
      {active && active !== 'index.html' && canRemove && <Button size="sm" className="m-1 shrink-0 rounded-md" variant="danger-soft" onPress={() => remove(active)}>{t('Xóa tệp', 'Remove file')}</Button>}
    </div>
    {active ? <div id={`${id}-panel`} role="tabpanel" aria-labelledby={`${id}-${paths.indexOf(active)}`} className="relative min-h-64 min-w-0 flex-1 lg:min-h-0">{children}</div>
      : <div ref={empty} tabIndex={-1} className="grid min-h-48 flex-1 place-items-center p-4 text-center text-sm text-muted">{t('Chọn một tệp trong Explorer để mở.', 'Select a file in Explorer to open it.')}</div>}
  </>;
}
