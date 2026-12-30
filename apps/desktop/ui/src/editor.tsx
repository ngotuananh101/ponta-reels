import { Alert } from '@heroui/react/alert';
import { Button } from '@heroui/react/button';
import { Chip } from '@heroui/react/chip';
import { Disclosure } from '@heroui/react/disclosure';
import { Input } from '@heroui/react/input';
import { Label } from '@heroui/react/label';

import { ListBox } from '@heroui/react/list-box';
import { Modal } from '@heroui/react/modal';
import { Select } from '@heroui/react/select';
import { Spinner } from '@heroui/react/spinner';
import { TextField } from '@heroui/react/textfield';
import { ToggleButton } from '@heroui/react/toggle-button';
import { ToggleButtonGroup } from '@heroui/react/toggle-button-group';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { lazy, Suspense, useEffect, useId, useRef, useState } from 'react';
import { Link, useBeforeUnload, useNavigate } from 'react-router-dom';
import type { AiRunView } from './types';
import { SavedPreview } from './preview';
import { ProjectAssistant } from './project-assistant';
import { SourceTabs, SourceTree } from './source-files';
import { api } from './bridge';
import { RequestError, useDraft, useUI } from './state';
import type { Asset, Project, Revision } from './state';
import { Loading, Problem, useText } from './ui';

import { Jobs, useRenderJobs } from './workspace';

const SourceEditor = lazy(() => import('./monaco'));
type Dialog = 'rename' | 'add-file' | 'delete';
type Mode = 'basic' | 'advanced';

const paneHeader = 'flex min-h-12 flex-wrap items-center justify-between gap-2 border-b border-separator px-4 py-2';

export function Editor({ id, canLeave }: { id: string; canLeave: () => boolean }) {
  const t = useText();
  const locale = useUI(state => state.locale);
  const client = useQueryClient();
  const navigate = useNavigate();
  const draft = useDraft();
  const [mode, setMode] = useState<Mode>('basic');
  const [tabs, setTabs] = useState<{ paths: string[]; selected: string | undefined }>({ paths: ['index.html'], selected: 'index.html' });
  const paths = tabs.paths.filter(path => Object.hasOwn(draft.files, path));
  const file = tabs.selected && paths.includes(tabs.selected) ? tabs.selected : paths[0];
  function openFile(path: string) {
    setTabs({ paths: paths.includes(path) ? paths : [...paths, path], selected: path });
  }
  function closeFile(path: string) {
    const remaining = paths.filter(openPath => openPath !== path);
    const next = file === path ? remaining[Math.min(paths.indexOf(path), remaining.length - 1)] : file;
    setTabs({ paths: remaining, selected: next });
    return next;
  }
  const [busy, setBusy] = useState<'save' | 'render' | 'restore' | 'project' | 'apply'>();
  const actionLock = useRef(false);
  const [error, setError] = useState<unknown>();
  const [dialog, setDialog] = useState<Dialog>();
  const [dialogError, setDialogError] = useState('');
  const [fps, setFps] = useState(30);
  const [quality, setQuality] = useState('high');
  const [selectedAsset, setAsset] = useState('');
  const [assetPath, setAssetPath] = useState('');
  const active = useRef(false);
  useEffect(() => { active.current = true; return () => { active.current = false; }; }, []);

  const projectKey = ['project', id];
  const project = useQuery({ queryKey: projectKey, queryFn: () => api<Project>('get_project', { id }) });

  const rid = project.data?.currentRevisionId;
  const revision = useQuery({ queryKey: ['revision', id, rid], enabled: Boolean(rid), queryFn: () => api<Revision>('get_revision', { projectId: id, revisionId: rid }) });
  const history = useQuery({ queryKey: ['history', id], queryFn: () => api<Pick<Revision, 'id' | 'source' | 'createdAt'>[]>('list_revisions', { projectId: id }) });
  const assets = useQuery({ queryKey: ['assets'], queryFn: () => api<Asset[]>('list_assets') });
  const jobs = useRenderJobs(id);
  const isRendering = jobs.data?.some(job => job.projectId === id && ['queued', 'running', 'cancelling'].includes(job.state));
  const renderStatusId = useId();

  useEffect(() => {
    const value = revision.data;
    if (!value) return;
    const state = useDraft.getState();
    if (state.project !== id || (!state.dirty && value.id !== state.base)) state.load(id, value);
  }, [id, revision.data]);
  useBeforeUnload(event => { if (draft.project === id && draft.dirty) { event.preventDefault(); event.returnValue = ''; } });

  async function perform(kind: NonNullable<typeof busy>, action: () => Promise<void>) {
    if (actionLock.current) return;
    actionLock.current = true;
    setBusy(kind);
    setError(undefined);
    try { await action(); } catch (caught) { setError(caught); } finally { actionLock.current = false; setBusy(undefined); }
  }
  async function refresh(nextId: string, preserveDraft = false) {
    const next = await client.fetchQuery({ queryKey: ['revision', id, nextId], queryFn: () => api<Revision>('get_revision', { projectId: id, revisionId: nextId }) });
    const currentDraft = useDraft.getState();
    if (active.current && currentDraft.project === id && (!preserveDraft || !currentDraft.dirty)) {
      currentDraft.load(id, next);
      setTabs(current => {
        const remaining = current.paths.filter(path => Object.hasOwn(next.files, path));
        return { paths: remaining, selected: current.selected && remaining.includes(current.selected) ? current.selected : remaining[0] };
      });
    }
    client.setQueryData<Project>(projectKey, current => current ? { ...current, currentRevisionId: nextId } : current);
    await Promise.all([project.refetch(), history.refetch()]);
  }
  function save() { return perform('save', async () => {
    const next = await api<{ id: string }>('create_revision', { projectId: id, baseRevisionId: draft.base, files: draft.files, assets: draft.assets });
    await refresh(next.id);
  }); }
  function render() { return perform('render', async () => {
    await api('start_render', { projectId: id, idempotencyKey: crypto.randomUUID(), revisionId: draft.base, parameters: { format: 'mp4', fps, quality } });
    await client.invalidateQueries({ queryKey: ['jobs'] });
  }); }
  function restore(revisionId: string) { return perform('restore', async () => {
    const next = await api<{ id: string }>('restore_revision', { projectId: id, revisionId, baseRevisionId: draft.base });
    await refresh(next.id);
  }); }
  async function apply(run: AiRunView, candidateId: string) {
    const current = useDraft.getState();
    if (actionLock.current || current.project !== id || current.dirty || current.base !== run.baseRevisionId) {
      throw new Error(t('Hãy lưu bản hiện tại trước khi áp dụng đề xuất.', 'Save the current revision before applying a candidate.'));
    }
    actionLock.current = true; setBusy('apply');
    try {
      const { revisionId } = await api<{ revisionId: string }>('apply_ai_candidate', { runId: run.id, candidateId });
      await refresh(revisionId, true);
    } catch (caught) {
      if (caught instanceof RequestError && caught.code === 'STALE_REVISION') await project.refetch();
      throw caught;
    } finally { actionLock.current = false; setBusy(undefined); }
  }
  function openDialog(next: Dialog) { setDialogError(''); setDialog(next); }

  if (!project.data || !revision.data || !draft.base || draft.project !== id) {
    const failure = project.error ?? revision.error;
    return <main className="grid gap-3 p-4 lg:p-6" id="main-content">
      <Link className="w-fit text-sm text-accent hover:underline" to="/projects">{t('← Dự án', '← Projects')}</Link>
      <Problem error={failure} />
      {!failure && <Loading>{t('Đang tải dự án…', 'Loading project…')}</Loading>}

    </main>;
  }
  const canChange = !busy;
  const projectName = project.data.name;

  const dialogTitle = dialog === 'rename' ? t('Đổi tên dự án', 'Rename project') : dialog === 'delete' ? t('Xóa dự án', 'Delete project') : t('Thêm tệp nguồn', 'Add source file');
  const isBasic = mode === 'basic';
  const sourcePaths = Object.keys(draft.files);
  const attachedPaths = Object.keys(draft.assets);
  const saved = client.getQueryData<Revision>(['revision', id, draft.base]);
  // Fixed bundle entries are visible but cannot be opened or changed in Monaco.
  const fixedPaths = saved ? saved.manifest.files.map(entry => entry.path)
    .filter(path => !Object.hasOwn(saved.files, path) && !Object.hasOwn(saved.assets, path)) : [];
  const renderSettings = <div className="grid gap-3">
    <Select value={String(fps)} isDisabled={!canChange} onChange={key => { if (typeof key === 'string') setFps(Number(key)); }}>
      <Label className="text-xs">{t('Tốc độ khung hình', 'Frame rate')}</Label><Select.Trigger className="rounded-lg"><Select.Value /><Select.Indicator /></Select.Trigger>
      <Select.Popover><ListBox>{[24, 25, 30].map(rate => <ListBox.Item key={rate} id={String(rate)}>{`${rate} fps`}<ListBox.ItemIndicator /></ListBox.Item>)}</ListBox></Select.Popover>
    </Select>
    <Select value={quality} isDisabled={!canChange} onChange={key => { if (typeof key === 'string') setQuality(key); }}>
      <Label className="text-xs">{t('Chất lượng', 'Quality')}</Label><Select.Trigger className="rounded-lg"><Select.Value /><Select.Indicator /></Select.Trigger>
      <Select.Popover><ListBox>
        <ListBox.Item id="draft">{t('Nháp', 'Draft')}<ListBox.ItemIndicator /></ListBox.Item>
        <ListBox.Item id="standard">{t('Chuẩn', 'Standard')}<ListBox.ItemIndicator /></ListBox.Item>
        <ListBox.Item id="high">{t('Cao', 'High')}<ListBox.ItemIndicator /></ListBox.Item>
      </ListBox></Select.Popover>
    </Select>
  </div>;
  return <main className="min-w-0" id="main-content">
    <div className="@container/editor flex min-w-0 flex-col lg:min-h-[calc(100svh-4rem)]">
      <header className="grid items-center gap-3 border-b border-separator px-4 py-3 sm:grid-cols-[minmax(0,1fr)_auto] lg:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] lg:px-[18px]">
        <div className="flex min-w-0 items-center gap-2.5">
          <Link className="grid size-8 shrink-0 place-items-center rounded-md text-muted hover:bg-default hover:text-foreground" to="/projects" aria-label={t('Quay lại dự án', 'Back to projects')} onClick={event => {
            if (draft.dirty && !confirm(t('Rời dự án mà không lưu?', 'Leave without saving?'))) event.preventDefault();
          }}>
            <svg aria-hidden="true" className="size-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="m12 5-7 7 7 7M5 12h14" /></svg>
          </Link>
          <div className="min-w-0">
            <h1 className="text-sm font-semibold [overflow-wrap:anywhere]">{projectName}</h1>
            <p className="flex flex-wrap items-center gap-x-2 text-xs text-muted">

              <span>{t('Phiên bản', 'Revision')} <code title={draft.base}>#{draft.base.slice(0, 8)}</code></span>
              {draft.dirty && <span role="status" className="text-warning-soft-foreground">{t('Chưa lưu', 'Unsaved')}</span>}
            </p>
          </div>
        </div>
        <ToggleButtonGroup className="w-fit gap-0.5 rounded-lg border border-separator bg-default p-0.5 lg:col-start-2 lg:justify-self-center" aria-label={t('Chế độ biên tập', 'Editing mode')} selectionMode="single" disallowEmptySelection selectedKeys={[mode]} onSelectionChange={keys => setMode(keys.has('advanced') ? 'advanced' : 'basic')} size="sm">
          <ToggleButton className="rounded-md text-xs data-[selected]:bg-surface-secondary data-[selected]:text-foreground" id="basic">{t('Cơ bản', 'Basic')}</ToggleButton>
          <ToggleButton className="rounded-md text-xs data-[selected]:bg-surface-secondary data-[selected]:text-foreground" id="advanced">{t('Nâng cao', 'Advanced')}</ToggleButton>
        </ToggleButtonGroup>
        <div role="group" aria-label={t('Thao tác dự án', 'Project actions')} className="flex min-w-0 flex-wrap items-center gap-1 sm:col-span-2 lg:col-span-1 lg:col-start-3 lg:justify-end">
          <span id={renderStatusId} role="status" className="sr-only">{isRendering ? t('Đang render video…', 'Rendering video…') : ''}</span>
          <Modal>
            <Button className="gap-1.5 rounded-md px-2 text-xs" size="sm" variant="ghost" aria-label={t('Lịch sử render', 'Render history')} aria-describedby={renderStatusId}>
              <span className="grid size-4 shrink-0 place-items-center" aria-hidden="true">
                {isRendering ? <Spinner size="sm" color="accent" /> :
                  <svg className="m-0 size-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="M3 12a9 9 0 1 0 2.7-6.4L3 8m0-5v5h5m4-1v5l3 2" /></svg>}
              </span>
              <span className="hidden @min-[72rem]/editor:inline">{t('Lịch sử render', 'Render history')}</span>
            </Button>
            <Modal.Backdrop>
              <Modal.Container scroll="inside">
                <Modal.Dialog className="w-full max-w-xl rounded-xl">
                  <Modal.Header><Modal.Heading>{t('Lịch sử render', 'Render history')}</Modal.Heading></Modal.Header>
                  <Modal.Body><Jobs projectId={id} /></Modal.Body>
                  <Modal.Footer><Button className="rounded-md" variant="secondary" slot="close">{t('Đóng', 'Close')}</Button></Modal.Footer>
                </Modal.Dialog>
              </Modal.Container>
            </Modal.Backdrop>
          </Modal>
          <Button size="sm" variant="ghost" aria-label={t('Xuất ZIP', 'Export ZIP')} onPress={() => void api('export_project', { projectId: id, revisionId: draft.base }).catch(setError)}>
            <svg aria-hidden="true" className="size-4 lg:@min-[60rem]/editor:hidden max-lg:hidden" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="M12 3v12m-4-4 4 4 4-4M4 16v4h16v-4" /></svg>
            <span className="lg:@max-[60rem]/editor:hidden">{t('Xuất ZIP', 'Export ZIP')}</span>
          </Button>

            <Button className="rounded-md px-2 text-xs" size="sm" variant="ghost" aria-label={t('Đổi tên', 'Rename')} isDisabled={!canChange} onPress={() => openDialog('rename')}>
              <svg aria-hidden="true" className="size-4 lg:@min-[60rem]/editor:hidden max-lg:hidden" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="m14 5 5 5M4 20l5-1L21 7l-5-5L4 14z" /></svg>
              <span className="lg:@max-[60rem]/editor:hidden">{t('Đổi tên', 'Rename')}</span>
            </Button>
            <Button className="rounded-md px-2 text-xs" size="sm" variant="danger-soft" aria-label={t('Xóa dự án', 'Delete project')} isDisabled={!canChange} onPress={() => openDialog('delete')}>
              <svg aria-hidden="true" className="size-4 lg:@min-[60rem]/editor:hidden max-lg:hidden" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="M3 6h18M9 6V3h6v3m4 0-1 15H6L5 6m5 4v7m4-7v7" /></svg>
              <span className="lg:@max-[60rem]/editor:hidden">{t('Xóa dự án', 'Delete project')}</span>
            </Button>
            <div className="flex items-center gap-1.5 border-l border-separator pl-1.5">
              <Button className="rounded-md px-2 text-xs" size="sm" variant="outline" isPending={busy === 'save'} isDisabled={!canChange || !draft.dirty} aria-label={t('Lưu phiên bản', 'Save revision')} onPress={() => void save()}>{t('Lưu', 'Save')}</Button>
              <Button className="rounded-md px-2.5 text-xs" size="sm" isPending={busy === 'render'} isDisabled={!canChange || draft.dirty} onPress={() => void render()}>
                <svg aria-hidden="true" className="size-3" viewBox="0 0 24 24" fill="currentColor"><path d="M7 4v16l13-8Z" /></svg>Render MP4
              </Button>
            </div>

        </div>
        {Boolean(error) && <div className="lg:col-span-full"><Problem error={error} /></div>}
      </header>

      <div className={isBasic
        ? 'grid min-w-0 grow lg:grid-cols-[190px_minmax(0,1fr)_270px] xl:grid-cols-[290px_minmax(0,1fr)_310px]'
        : 'grid min-w-0 grow lg:grid-cols-[190px_minmax(0,1fr)_270px] lg:grid-rows-[minmax(13rem,1fr)_auto] xl:grid-cols-[225px_minmax(0,1fr)_310px]'}>
        {isBasic ? <aside className="min-w-0 bg-surface lg:border-r lg:border-separator" aria-labelledby="video-settings-heading">
          <header className={paneHeader}>
            <h2 id="video-settings-heading" className="text-xs font-semibold tracking-wide uppercase">{t('Thiết lập video', 'Video settings')}</h2>
            <span aria-hidden="true" className="text-sm text-muted">⚙</span>
          </header>
          <div className="grid gap-4 p-4">
            {renderSettings}
            <Alert status="warning" className="rounded-lg border border-warning/20 bg-warning-soft p-2.5"><Alert.Content>
              <Alert.Description className="text-xs text-warning-soft-foreground">{t('Thiết lập ở đây chỉ áp dụng khi xuất MP4. Để sửa nội dung video, dùng chế độ Nâng cao.', 'These settings only apply to MP4 exports. Switch to Advanced to edit the video content.')}</Alert.Description>
            </Alert.Content></Alert>
          </div>
        </aside> : <aside className="min-w-0 bg-surface lg:relative lg:col-start-1 lg:row-span-2 lg:row-start-1 lg:border-r lg:border-separator" aria-labelledby="explorer-heading">
          <div className="flex min-w-0 flex-col lg:absolute lg:inset-0">
            <header className={`${paneHeader} shrink-0`}>
              <h2 id="explorer-heading" className="text-xs font-semibold uppercase">Explorer</h2>
              {<Button className="rounded-md px-1.5 text-xs" size="sm" variant="ghost" isDisabled={!canChange} onPress={() => openDialog('add-file')}>{t('+ Tệp nguồn', '+ Source file')}</Button>}
            </header>
            <div className="min-h-0 min-w-0 lg:overflow-y-auto">
              <div className="p-2"><SourceTree name={projectName} files={sourcePaths} readOnlyFiles={[...fixedPaths, ...attachedPaths]} active={file} open={openFile} /></div>
              <p className="px-4 pb-4 text-xs text-muted">{t('Cấu trúc nguồn HyperFrames', 'HyperFrames source structure')}</p>
              <Disclosure className="border-t border-separator">
                <Disclosure.Heading><Disclosure.Trigger className="flex w-full items-center gap-2 px-4 py-2 text-left text-xs font-semibold">{t('Tài nguyên đính kèm', 'Attached assets')}<Disclosure.Indicator /></Disclosure.Trigger></Disclosure.Heading>
                <Disclosure.Content><div className="grid min-w-0 grid-cols-1 gap-2 px-3 pb-3">
                  <Problem error={assets.error} />
                  {assets.isPending && <Loading>{t('Đang tải tài nguyên…', 'Loading assets…')}</Loading>}
                  {Object.keys(draft.assets).length === 0 && <p className="text-xs text-muted">{t('Chưa có tài nguyên đính kèm.', 'No attached assets.')}</p>}
                  <ul className="divide-y divide-separator">{Object.entries(draft.assets).map(([path, assetId]) => <li className="flex flex-wrap items-center justify-between gap-2 py-2" key={path}>
                    <div className="grid min-w-0 gap-1 text-xs [overflow-wrap:anywhere]"><code>{path}</code><span className="text-muted">{assets.data?.find(asset => asset.id === assetId)?.name}</span></div>
                    {<Button size="sm" variant="ghost" isDisabled={!canChange} onPress={() => draft.detach(path)}>{t('Gỡ', 'Detach')}</Button>}
                  </li>)}</ul>
                  <form className="grid grid-cols-1 gap-2" onSubmit={event => { event.preventDefault(); if (canChange && selectedAsset && assetPath.trim()) { draft.attach(assetPath.trim(), selectedAsset); setAssetPath(''); } }}>
                    <Select className="min-w-0" placeholder={t('Chọn tệp…', 'Select a file…')} value={selectedAsset || null} onChange={key => setAsset(typeof key === 'string' ? key : '')} isDisabled={!canChange}>
                      <Label>{t('Tài nguyên', 'Asset')}</Label><Select.Trigger><Select.Value className="truncate" /><Select.Indicator /></Select.Trigger>
                      <Select.Popover><ListBox items={assets.data ?? []}>{asset => <ListBox.Item id={asset.id} textValue={asset.name}>{asset.name}<ListBox.ItemIndicator /></ListBox.Item>}</ListBox></Select.Popover>
                    </Select>
                    <TextField isRequired isDisabled={!canChange} value={assetPath} onChange={setAssetPath}><Label>{t('Đường dẫn trong bundle', 'Bundle path')}</Label><Input className="w-full" placeholder="assets/logo.png" /></TextField>
                    <Button size="sm" variant="secondary" type="submit" isDisabled={!canChange || !selectedAsset || !assetPath.trim()}>{t('Đính kèm', 'Attach')}</Button>
                  </form>
                </div></Disclosure.Content>
              </Disclosure>
              <Disclosure className="border-t border-separator">
                <Disclosure.Heading><Disclosure.Trigger className="flex w-full items-center gap-2 px-4 py-2 text-left text-xs font-semibold">{t('Lịch sử', 'History')}<Disclosure.Indicator /></Disclosure.Trigger></Disclosure.Heading>
                <Disclosure.Content><div className="grid min-w-0 gap-2 px-3 pb-3">
                  <Problem error={history.error} />
                  {history.isPending && <Loading>{t('Đang tải lịch sử…', 'Loading history…')}</Loading>}
                  <ul className="divide-y divide-separator">{history.data?.map(item => <li className="grid gap-2 py-2" key={item.id}>
                    <div className="flex flex-wrap items-center gap-2"><code className="text-xs">#{item.id.slice(0, 8)}</code>
                      {item.id === rid && <Chip size="sm" color="accent" variant="soft">{t('Hiện tại', 'Current')}</Chip>}</div>
                    <time className="text-xs text-muted" dateTime={new Date(item.createdAt).toISOString()}>{new Date(item.createdAt).toLocaleString(locale === 'vi' ? 'vi-VN' : 'en-GB')}</time>
                    {item.id !== rid && <Button size="sm" variant="ghost" className="h-auto min-h-8 justify-start px-1 text-left whitespace-normal" isDisabled={!canChange || draft.dirty} onPress={() => void restore(item.id)}>{t('Khôi phục thành bản mới', 'Restore as new revision')}</Button>}
                  </li>)}</ul>
                </div></Disclosure.Content>
              </Disclosure>
              <Disclosure className="border-t border-separator">
                <Disclosure.Heading><Disclosure.Trigger className="flex w-full items-center gap-2 px-4 py-2 text-left text-xs font-semibold">{t('Thiết lập xuất MP4', 'MP4 export settings')}<Disclosure.Indicator /></Disclosure.Trigger></Disclosure.Heading>
                <Disclosure.Content><div className="p-3">{renderSettings}</div></Disclosure.Content>
              </Disclosure>
            </div>
          </div>
        </aside>}

        {mode === 'advanced' && <section aria-label={t('Mã nguồn', 'Source')} className="flex min-h-0 min-w-0 flex-col overflow-hidden border-t border-separator bg-[#1e1e1e] lg:col-start-2 lg:row-start-1 lg:border-t-0">
          <SourceTabs paths={paths} active={file} select={openFile} close={closeFile} remove={path => { closeFile(path); draft.remove(path); }} canRemove={Boolean(canChange)}>
            {file && <Suspense fallback={<div className="editor-surface grid place-items-center"><Loading>{t('Đang tải Monaco…', 'Loading Monaco…')}</Loading></div>}>
              <SourceEditor key={`${draft.base}:${file}`} path={file} value={draft.files[file] ?? ''} readOnly={!canChange} change={value => draft.file(file, value)} />
            </Suspense>}
          </SourceTabs>
        </section>}

        <SavedPreview projectId={id} revisionId={draft.base} basic={isBasic} />
        <ProjectAssistant projectId={id} baseRevisionId={draft.base} serverRevisionId={project.data.currentRevisionId}
          basic={isBasic} canEdit={canChange} dirty={draft.dirty} canLeave={canLeave} onApply={apply} />

      </div>
    </div>

    {dialog && <Modal><Modal.Backdrop isOpen onOpenChange={open => { if (!open) setDialog(undefined); }}>
      <Modal.Container><Modal.Dialog className="w-full max-w-md">
        <Modal.Header><Modal.Heading>{dialogTitle}</Modal.Heading></Modal.Header>
        <form className="grid gap-3" onSubmit={event => {
          event.preventDefault();
          if (!canChange) return;
          const value = String(new FormData(event.currentTarget).get('value') ?? '').trim();
          if (dialog === 'add-file') {
            if (!/^[\w./-]+\.(html|css|js)$/.test(value) || value.split('/').some(segment => !segment || segment === '.' || segment === '..') || Object.hasOwn(draft.files, value)) {
              setDialogError(t('Đường dẫn tệp không hợp lệ hoặc đã tồn tại.', 'The file path is invalid or already exists.'));
              return;
            }
            draft.file(value, ''); openFile(value);
          } else if (dialog === 'rename') {
            if (!value) { setDialogError(t('Nhập tên dự án.', 'Enter a project name.')); return; }
            void perform('project', async () => {
              await api('rename_project', { id, name: value });
              await Promise.all([project.refetch(), client.invalidateQueries({ queryKey: ['projects'] })]);
            });
          } else {
            void perform('project', async () => {
              await api('delete_project', { id });
              await client.invalidateQueries({ queryKey: ['projects'] });
              if (active.current) { useDraft.getState().reset(); navigate('/projects'); }
            });
          }
          setDialog(undefined);
        }}>
          <Modal.Body>
            {dialog === 'delete' ? <p>{t('Xóa vĩnh viễn dự án, lịch sử AI và các video đã xuất trên máy?', 'Permanently delete this project, AI history and saved renders?')}</p>
              : <TextField name="value" isRequired defaultValue={dialog === 'rename' ? projectName : ''} maxLength={dialog === 'add-file' ? 240 : 120} autoFocus>
                <Label>{dialog === 'rename' ? t('Tên dự án mới', 'New project name') : t('Đường dẫn tệp', 'File path')}</Label>
                <Input {...(dialog === 'add-file' ? { placeholder: 'scene.html' } : {})} />
              </TextField>}
            {dialogError && <p role="alert">{dialogError}</p>}
          </Modal.Body>
          <Modal.Footer><Button variant="secondary" slot="close">{t('Hủy', 'Cancel')}</Button>
            <Button type="submit" variant={dialog === 'delete' ? 'danger' : 'primary'} isDisabled={!canChange}>{dialog === 'delete' ? t('Xóa dự án', 'Delete project') : t('Xác nhận', 'Confirm')}</Button>
          </Modal.Footer>
        </form>
      </Modal.Dialog></Modal.Container>
    </Modal.Backdrop></Modal>}
  </main>;
}
