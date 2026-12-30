import { Button } from '@heroui/react/button';
import { Disclosure } from '@heroui/react/disclosure';
import { Tabs } from '@heroui/react/tabs';
import { useRef } from 'react';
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

const folderLabel = 'flex min-h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-xs text-muted hover:bg-default hover:text-foreground';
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
      <Disclosure defaultExpanded>
        <Disclosure.Heading><Disclosure.Trigger className={folderLabel}><Disclosure.Indicator className="ms-0 size-3 -rotate-90 data-[expanded=true]:rotate-0" /><span className="truncate" title={child.name}>{child.name}</span></Disclosure.Trigger></Disclosure.Heading>
        <Disclosure.Content><div className="ml-2 border-l border-separator pl-2"><TreeBranch node={child} active={active} open={open} /></div></Disclosure.Content>
      </Disclosure>
    </li>)}
  </ul>;
}

export function SourceTree({ name, files, readOnlyFiles, active, open }: { name: string; files: string[]; readOnlyFiles: string[]; active: string | undefined; open: (path: string) => void }) {
  return <Disclosure defaultExpanded>
    <Disclosure.Heading><Disclosure.Trigger className={`${folderLabel} tracking-wide uppercase`}><Disclosure.Indicator className="ms-0 size-3 -rotate-90 data-[expanded=true]:rotate-0" /><span className="truncate" title={name}>{name}</span></Disclosure.Trigger></Disclosure.Heading>
    <Disclosure.Content><TreeBranch node={fileTree(files, readOnlyFiles)} active={active} open={open} /></Disclosure.Content>
  </Disclosure>;
}

export function SourceTabs({ paths, active, select, close, remove, canRemove, children }: {
  paths: string[]; active: string | undefined; select: (path: string) => void; close: (path: string) => string | undefined;
  remove: (path: string) => void; canRemove: boolean; children: React.ReactNode;
}) {
  const t = useText();
  const tabRefs = useRef(new Map<string, HTMLDivElement>());
  const empty = useRef<HTMLDivElement>(null);
  function closeTab(path: string) {
    const next = close(path);
    if (next) requestAnimationFrame(() => tabRefs.current.get(next)?.focus());
    else requestAnimationFrame(() => empty.current?.focus());
  }
  return <Tabs selectedKey={active ?? ''} onSelectionChange={key => { if (typeof key === 'string') select(key); }} className="flex min-h-0 min-w-0 flex-1 flex-col gap-0">
    <div className="flex min-h-11 shrink-0 items-stretch border-b border-separator bg-surface" onKeyDownCapture={event => {
      if (event.key !== 'Delete') return;
      const path = [...tabRefs.current].find(([, node]) => node.contains(event.target as Node))?.[0];
      if (path) { event.preventDefault(); closeTab(path); }
    }}>
      {paths.length > 0 && <Tabs.List aria-label={t('Tệp đang mở', 'Open files')} className="flex min-w-0 flex-1 items-stretch gap-0 overflow-x-auto rounded-none bg-transparent p-0">
        {paths.map(path => <Tabs.Tab id={path} key={path} aria-label={fileName(path)} ref={node => { if (node) tabRefs.current.set(path, node); else tabRefs.current.delete(path); }}
          className={`flex min-w-0 max-w-56 shrink-0 items-center gap-2 rounded-none border-r border-b-2 border-r-separator py-0 pr-2 pl-3 text-xs focus-visible:-outline-offset-2 ${path === active ? 'border-b-accent bg-surface-secondary text-foreground' : 'border-b-transparent text-muted'}`}>
          <FileMark path={path} /><span className="truncate" title={path}>{fileName(path)}</span>
          <Button size="sm" variant="ghost" isIconOnly className="size-6 shrink-0 rounded-md text-muted" aria-label={`${t('Đóng tab', 'Close tab')} ${path}`} onPress={() => closeTab(path)}><span aria-hidden="true">×</span></Button>
        </Tabs.Tab>)}
      </Tabs.List>}
      {active && active !== 'index.html' && canRemove && <Button size="sm" className="m-1 shrink-0 rounded-md" variant="danger-soft" onPress={() => remove(active)}>{t('Xóa tệp', 'Remove file')}</Button>}
    </div>
    {active ? <Tabs.Panel id={active} className="relative mt-0 min-h-64 min-w-0 flex-1 p-0 lg:min-h-0">{children}</Tabs.Panel>
      : <div ref={empty} tabIndex={-1} className="grid min-h-48 flex-1 place-items-center p-4 text-center text-sm text-muted">{t('Chọn một tệp trong Explorer để mở.', 'Select a file in Explorer to open it.')}</div>}
  </Tabs>;
}
