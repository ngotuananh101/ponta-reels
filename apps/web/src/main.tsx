import { lazy, Suspense, useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import { createRoot } from 'react-dom/client';
import { BrowserRouter, Link, Navigate, Route, Routes, useBeforeUnload, useNavigate, useParams } from 'react-router-dom';
import { QueryClient, QueryClientProvider, useQuery, useQueryClient } from '@tanstack/react-query';
import { request, RequestError, useDraft, useUI } from './state';
import type { Asset, Job, Membership, Project, Revision, Session } from './state';
import './style.css';

const SourceEditor = lazy(() => import('./monaco'));
const queries = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
function text() { return useUI(state => state.locale) === 'en' ? (_: string, en: string) => en : (vi: string) => vi; }
function Problem({ error }: { error: unknown }) {
  const t = text();
  if (!error) return null;
  return <p className="error" role="alert">{error instanceof RequestError && error.status === 409
    ? t('Dữ liệu đã thay đổi hoặc đang có lệnh render. Bản nháp vẫn được giữ.', 'Data changed or a render is in progress. Your draft was kept.')
    : error instanceof Error ? error.message : t('Không thể hoàn thành yêu cầu.', 'Could not complete the request.')}</p>;
}
function Login() {
  const t = text();
  const client = useQueryClient();
  const navigate = useNavigate();
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  async function submit(e: FormEvent<HTMLFormElement>) {
    e.preventDefault(); setError(undefined); setBusy(true);
    const data = new FormData(e.currentTarget);
    try {
      const user = await request<Session>('/auth/login', { method: 'POST', json: { email: data.get('email'), password: data.get('password') } });
      client.setQueryData(['session'], user); navigate('/projects', { replace: true });
    } catch (error) { setError(error); } finally { setBusy(false); }
  }
  return <main className="login"><section className="card"><span className="eyebrow">PONTA STUDIO</span>
    <h1>{t('Đăng nhập', 'Sign in')}</h1><form onSubmit={submit}>
    <label>Email<input name="email" type="email" autoComplete="username" required /></label>
    <label>{t('Mật khẩu', 'Password')}<input name="password" type="password" autoComplete="current-password" required /></label>
    <button className="primary" disabled={busy}>{t('Đăng nhập', 'Sign in')}</button><Problem error={error} /></form></section></main>;
}
interface Scope { session: Session; membership: Membership; write: boolean }
function Projects({ scope }: { scope: Scope }) {
  const t = text(); const navigate = useNavigate(); const client = useQueryClient();
  const workspace = scope.membership.workspaceId;
  const query = useQuery({ queryKey: ['projects', workspace], queryFn: () => request<Project[]>('/projects', { workspace }) });
  const [error, setError] = useState<unknown>(); const [busy, setBusy] = useState(false);
  async function create(e: FormEvent<HTMLFormElement>) {
    e.preventDefault(); setError(undefined); setBusy(true);
    try {
      const project = await request<Project>('/projects', { workspace, token: scope.session.csrfToken, method: 'POST', json: { name: new FormData(e.currentTarget).get('name') } });
      await client.invalidateQueries({ queryKey: ['projects', workspace] }); navigate(`/projects/${project.id}/editor`);
    } catch (error) { setError(error); } finally { setBusy(false); }
  }
  return <main className="page"><div className="intro"><span className="eyebrow">STUDIO / NATIVE HTML</span><h1>{t('Dự án video', 'Video projects')}</h1>
    <p>{t('Sửa mã nguồn HyperFrames và xuất MP4 ngay trên máy chủ của bạn.', 'Edit native HyperFrames source and export MP4 on your own server.')}</p></div>
    {scope.write && <form className="card row" onSubmit={create}><label>{t('Tên dự án', 'Project name')}<input required name="name" maxLength={120} /></label><button className="primary" disabled={busy}>{t('Tạo từ mẫu', 'Create from template')}</button></form>}
    <Problem error={error ?? query.error} />{query.isPending && <p role="status">{t('Đang tải…', 'Loading…')}</p>}
    {query.data?.length === 0 && <p>{t('Chưa có dự án.', 'No projects yet.')}</p>}
    <div className="grid-list">{query.data?.map(project => <Link className="card project" key={project.id} to={`/projects/${project.id}/editor`}><strong>{project.name}</strong><span>{t('Mở trình biên tập →', 'Open editor →')}</span></Link>)}</div></main>;
}
function Assets({ scope }: { scope: Scope }) {
  const t = text(); const client = useQueryClient(); const workspace = scope.membership.workspaceId;
  const queryKey = ['assets', workspace];
  const query = useQuery({ queryKey, queryFn: () => request<Asset[]>('/assets', { workspace }) });
  const [error, setError] = useState<unknown>(); const [busy, setBusy] = useState(false);
  async function upload(e: FormEvent<HTMLFormElement>) {
    e.preventDefault(); setError(undefined); setBusy(true);
    const form = e.currentTarget;
    try {
      await request('/assets', { method: 'POST', body: new FormData(form), workspace, token: scope.session.csrfToken });
      form.reset(); await client.invalidateQueries({ queryKey });
    } catch (e) { setError(e); } finally { setBusy(false); }
  }
  return <main className="page"><h1>{t('Tài nguyên', 'Assets')}</h1>
    {scope.write && <form className="card row" onSubmit={upload}><label>{t('Tệp media', 'Media file')}<input type="file" name="file" required /></label><button disabled={busy}>{t('Tải lên', 'Upload')}</button></form>}
    <Problem error={error ?? query.error} /><div className="card list">{query.data?.map(asset => <div key={asset.id} className="row item">
      <strong>{asset.name}</strong><span>{Math.ceil(asset.bytes / 1024)} KB</span><a href={`/api/v1/assets/${asset.id}/download`}>{t('Tải xuống', 'Download')}</a>
      {scope.write && <button onClick={async () => { setError(undefined); try { await request(`/assets/${asset.id}`, { method: 'DELETE', token: scope.session.csrfToken }); await client.invalidateQueries({ queryKey }); } catch (e) { setError(e); } }}>{t('Xóa', 'Delete')}</button>}
    </div>)}</div></main>;
}
const terminal = (state: string) => ['cancelled', 'succeeded', 'failed'].includes(state);
function JobRow({ job, scope, refresh }: { job: Job; scope: Scope; refresh: () => void }) {
  const t = text(); const [error, setError] = useState<unknown>();
  const states: Record<string, string> = { queued: t('Chờ xử lý', 'Queued'), running: t('Đang xử lý', 'Running'), cancelling: t('Đang hủy', 'Cancelling'), cancelled: t('Đã hủy', 'Cancelled'), succeeded: t('Hoàn thành', 'Succeeded'), failed: t('Thất bại', 'Failed') };
  const phases: Record<string, string> = { validating: t('Kiểm tra mã nguồn', 'Validating source'), rendering: t('Tạo video', 'Rendering video'), verifying: t('Kiểm tra MP4', 'Verifying MP4'), publishing: t('Lưu video', 'Saving video') };
  useEffect(() => {
    if (terminal(job.state)) return;
    const events = new EventSource(`/api/v1/jobs/${job.jobId}/events`);
    events.onmessage = refresh; events.onerror = refresh;
    return () => events.close();
  }, [job.jobId, job.state, refresh]);
  return <div className="item"><div className="row"><strong>{states[job.state] ?? job.state}</strong>{job.phase && <span>{phases[job.phase]}</span>}
    {job.errorCode && <code>{job.errorCode}</code>}
    {job.state === 'succeeded' && <a className="button primary" href={`/api/v1/renders/${job.jobId}/download`}>{t('Tải MP4', 'Download MP4')}</a>}
    {scope.write && ['queued', 'running'].includes(job.state) && <button onClick={async () => { try { await request(`/jobs/${job.jobId}/cancel`, { method: 'POST', token: scope.session.csrfToken }); refresh(); } catch (e) { setError(e); } }}>{t('Hủy render', 'Cancel render')}</button>}
    </div><Problem error={error} /></div>;
}
function Jobs({ scope, projectId }: { scope: Scope; projectId?: string }) {
  const t = text(); const workspace = scope.membership.workspaceId;
  const { data, error, refetch } = useQuery({ queryKey: ['jobs', workspace], queryFn: () => request<Job[]>('/jobs', { workspace }), refetchInterval: 3500 });
  const jobs = data?.filter(job => !projectId || job.projectId === projectId);
  return <section className="card list"><h2>{t('Lệnh render', 'Render jobs')}</h2><Problem error={error} />
    {jobs?.length === 0 && <p>{t('Chưa có lệnh render.', 'No render jobs yet.')}</p>}
    {jobs?.map(job => <JobRow refresh={refetch} key={job.jobId} job={job} scope={scope} />)}</section>;
}
function Editor({ scope }: { scope: Scope }) {
  const t = text(); const { id } = useParams(); const client = useQueryClient(); const navigate = useNavigate();
  const [file, setFile] = useState('index.html'); const [preview, setPreview] = useState(''); const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(); const [fps, setFps] = useState(30); const [quality, setQuality] = useState('high');
  const [selectedAsset, setAsset] = useState(''); const [assetPath, setAssetPath] = useState('');
  const draft = useDraft();
  const p = useQuery({ queryKey: ['project', id], queryFn: () => request<Project>(`/projects/${id}`) });
  const rid = p.data?.currentRevisionId;
  const revision = useQuery({ queryKey: ['revision', id, rid], enabled: Boolean(rid), queryFn: () => request<Revision>(`/projects/${id}/revisions/${rid}`) });
  const history = useQuery({ queryKey: ['history', id], queryFn: () => request<Revision[]>(`/projects/${id}/revisions`) });
  const workspace = scope.membership.workspaceId;
  const assets = useQuery({ queryKey: ['assets', workspace], enabled: scope.write, queryFn: () => request<Asset[]>('/assets', { workspace }) });
  const token = scope.session.csrfToken;
  useEffect(() => {
    const value = revision.data;
    if (value && id) {
      const state = useDraft.getState();
      if (state.project !== id || (!state.dirty && value.id !== state.base)) state.load(id, value);
    }
  }, [id, revision.data]);
  useBeforeUnload(event => { if (draft.dirty) { event.preventDefault(); event.returnValue = ''; } });
  async function perform(action: () => Promise<void>) {
    setBusy(true); setError(undefined); try { await action(); } catch (e) { setError(e); } finally { setBusy(false); }
  }
  async function refresh(nextId: string) {
    const next = await client.fetchQuery({ queryKey: ['revision', id, nextId], queryFn: () => request<Revision>(`/projects/${id}/revisions/${nextId}`) });
    if (id) useDraft.getState().load(id, next);
    if (!Object.hasOwn(next.files, file)) setFile('index.html');
    setPreview('');
    await Promise.all([p.refetch(), history.refetch()]);
  }
  function save() { return perform(async () => {
    const next = await request<{ id: string }>(`/projects/${id}/revisions`, { method: 'POST', token, json: { baseRevisionId: draft.base, files: draft.files, assets: draft.assets } });
    await refresh(next.id);
  }); }
  if (!p.data || !revision.data || !draft.base || draft.project !== id) return <main className="page"><Problem error={p.error ?? revision.error} />{!p.error && !revision.error && <p>{t('Đang tải dự án…', 'Loading project…')}</p>}</main>;
  const canChange = scope.write && !busy;
  return <main className="page studio"><header><div className="row"><Link to="/projects" onClick={e => { if (draft.dirty && !confirm(t('Rời dự án mà không lưu?', 'Leave without saving?'))) e.preventDefault(); }}>{t('← Dự án', '← Projects')}</Link>
    <span className="eyebrow">HYPERFRAMES</span></div><h1>{p.data.name}</h1>
    <div className="row toolbar">
      <span className="state" role="status">{draft.dirty ? t('Chưa lưu', 'Unsaved') : t('Đã lưu', 'Saved')}</span>
      {scope.write && <button className="primary" disabled={!canChange || !draft.dirty} onClick={() => void save()}>{t('Lưu phiên bản', 'Save revision')}</button>}
      <button disabled={busy} onClick={() => void perform(async () => {
        const next = await request<{ url: string }>(`/projects/${id}/preview`, { method: 'POST', token, json: { revisionId: draft.base } }); setPreview(next.url);
      })}>{t('Xem bản đã lưu', 'Preview saved revision')}</button>
      <a className="button" href={`/api/v1/projects/${id}/export?revisionId=${draft.base}`}>{t('Xuất ZIP', 'Export ZIP')}</a>
      {scope.write && <button disabled={!canChange} onClick={() => {
        const name = prompt(t('Tên dự án mới', 'New project name'), p.data.name); if (!name) return;
        void perform(async () => { await request(`/projects/${id}`, { method: 'PATCH', token, json: { name } }); await p.refetch(); await client.invalidateQueries({ queryKey: ['projects'] }); });
      }}>{t('Đổi tên', 'Rename')}</button>}
      {scope.write && <button disabled={!canChange} onClick={() => {
        if (!confirm(t('Xóa dự án này?', 'Delete this project?'))) return;
        void perform(async () => { await request(`/projects/${id}`, { method: 'DELETE', token }); await client.invalidateQueries({ queryKey: ['projects'] }); navigate('/projects'); });
      }}>{t('Xóa dự án', 'Delete project')}</button>}
    </div><Problem error={error} /></header>
    <div className="workspace"><section className="card code"><h2>{t('Mã nguồn', 'Source')}</h2>
      <div className="row">{Object.keys(draft.files).map(name => <button aria-pressed={file === name} key={name} onClick={() => setFile(name)}>{name}</button>)}
        {scope.write && <button disabled={!canChange} onClick={() => { const next = prompt('path.html / .css / .js'); if (next && /^[\w./-]+\.(html|css|js)$/.test(next) && !(next in draft.files)) { draft.file(next, ''); setFile(next); } }}>{t('+ Tệp nguồn', '+ Source file')}</button>}
        {scope.write && file !== 'index.html' && <button disabled={!canChange} onClick={() => { draft.remove(file); setFile('index.html'); }}>{t('Xóa tệp', 'Remove file')}</button>}
      </div>
      <Suspense fallback={<p>{t('Đang tải Monaco…', 'Loading Monaco…')}</p>}><SourceEditor key={`${draft.base}:${file}`} path={file} value={draft.files[file] ?? ''} readOnly={!canChange} change={value => draft.file(file, value)} /></Suspense>
      <div className="bindings"><h3>{t('Tài nguyên của bản này', 'Revision assets')}</h3>
      {Object.entries(draft.assets).map(([path, asset]) => <div key={path} className="row"><code>{path}</code><span>{assets.data?.find(item => item.id === asset)?.name}</span>
      {scope.write && <button disabled={!canChange} onClick={() => draft.detach(path)}>{t('Gỡ', 'Detach')}</button>}</div>)}
      {scope.write && <form className="row" onSubmit={e => { e.preventDefault(); if (selectedAsset && assetPath) { draft.attach(assetPath, selectedAsset); setAssetPath(''); } }}>
        <label>{t('Tài nguyên', 'Asset')}<select value={selectedAsset} onChange={e => setAsset(e.target.value)} required><option value="">—</option>{assets.data?.map(a => <option key={a.id} value={a.id}>{a.name}</option>)}</select></label>
        <label>{t('Đường dẫn trong bundle', 'Bundle path')}<input placeholder="assets/logo.png" value={assetPath} onChange={e => setAssetPath(e.target.value)} required /></label>
        <button disabled={!canChange}>{t('Đính kèm', 'Attach')}</button></form>}
      </div></section>
    <div className="stack"><section className="card preview"><h2>{t('Xem trước', 'Preview')}</h2>
      {preview ? <iframe title={t('Bản xem trước HyperFrames', 'HyperFrames preview')} sandbox="allow-scripts allow-same-origin" referrerPolicy="no-referrer" src={preview} /> : <p>{t('Mở bản đã lưu để xem bằng HyperFrames Player.', 'Open a saved revision in HyperFrames Player.')}</p>}
      {scope.write && <form className="row" onSubmit={e => { e.preventDefault(); void perform(async () => {
        await request(`/projects/${id}/renders`, { method: 'POST', token, headers: { 'idempotency-key': crypto.randomUUID() }, json: { revisionId: draft.base, format: 'mp4', fps, quality } });
        await client.invalidateQueries({ queryKey: ['jobs', workspace] });
      }); }}><label>FPS<select value={fps} onChange={e => setFps(Number(e.target.value))}>{[24,25,30].map(n => <option key={n}>{n}</option>)}</select></label>
      <label>{t('Chất lượng', 'Quality')}<select value={quality} onChange={e => setQuality(e.target.value)}><option value="draft">{t('Nháp', 'Draft')}</option><option value="standard">{t('Chuẩn', 'Standard')}</option><option value="high">{t('Cao', 'High')}</option></select></label>
      <button className="primary" disabled={!canChange || draft.dirty}>{t('Render MP4', 'Render MP4')}</button></form>}</section>
      <Jobs scope={scope} projectId={p.data.id} /></div></div>
    <section className="card list"><h2>{t('Lịch sử phiên bản', 'Revision history')}</h2><Problem error={history.error} />
      {history.data?.map(item => <div className="row item" key={item.id}><code>{item.id.slice(0,8)}</code><time>{new Date(item.createdAt).toLocaleString(useUI.getState().locale === 'vi' ? 'vi-VN' : 'en-GB')}</time><span>{item.source}</span>
        {scope.write && item.id !== rid && <button disabled={!canChange || draft.dirty} onClick={() => void perform(async () => { const next = await request<{ id: string }>(`/projects/${id}/revisions/${item.id}/restore`, { method: 'POST', token, json: { baseRevisionId: draft.base } }); await refresh(next.id); })}>{t('Khôi phục thành bản mới', 'Restore as new revision')}</button>}
      </div>)}
    </section></main>;
}
function EditorRoute({ scope }: { scope: Scope }) { const { id } = useParams(); return <Editor key={id} scope={scope} />; }
function App() {
  const t = text(); const { locale, workspaceId, localeTo, workspaceTo } = useUI(); const client = useQueryClient(); const navigate = useNavigate();
  const [error, setError] = useState<unknown>();
  const session = useQuery({ queryKey: ['session'], queryFn: () => request<Session>('/auth/me') });
  const membership = session.data?.memberships.find(item => item.workspaceId === workspaceId) ?? session.data?.memberships[0];
  const scope = session.data && membership ? { session: session.data, membership, write: membership.role !== 'viewer' } : undefined;
  useEffect(() => { document.documentElement.lang = locale === 'vi' ? 'vi-VN' : 'en'; }, [locale]);
  return <><nav className="top"><Link to="/projects" className="brand">PONTA<span> / </span>STUDIO</Link>
    {scope && <><Link to="/projects">{t('Dự án', 'Projects')}</Link><Link to="/assets">{t('Tài nguyên', 'Assets')}</Link><Link to="/renders">Render</Link>
      <select aria-label={t('Không gian làm việc', 'Workspace')} value={membership?.workspaceId} onChange={event => { workspaceTo(event.target.value); navigate('/projects'); }}>
        {session.data?.memberships.map(m => <option key={m.workspaceId} value={m.workspaceId}>{m.name}</option>)}
      </select><button onClick={async () => {
        setError(undefined);
        try { await request('/auth/logout', { method: 'POST', token: scope.session.csrfToken }); useDraft.getState().reset(); client.clear(); navigate('/login'); } catch (e) { setError(e); }
      }}>{t('Đăng xuất', 'Sign out')}</button></>}
    <button className="locale" onClick={() => localeTo(locale === 'vi' ? 'en' : 'vi')}>{locale === 'vi' ? 'EN' : 'VI'}</button></nav>
    <Problem error={error ?? (session.error instanceof RequestError && session.error.status === 401 ? undefined : session.error)} />
    {session.isPending ? <main className="page" role="status">{t('Đang tải…', 'Loading…')}</main> : <Routes>
      <Route path="/login" element={scope ? <Navigate to="/projects" replace /> : <Login />} />
      <Route path="/projects" element={scope ? <Projects scope={scope} /> : <Navigate to="/login" replace />} />
      <Route path="/projects/:id/editor" element={scope ? <EditorRoute scope={scope} /> : <Navigate to="/login" replace />} />
      <Route path="/assets" element={scope ? <Assets scope={scope} /> : <Navigate to="/login" replace />} />
      <Route path="/renders" element={scope ? <main className="page"><Jobs scope={scope} /></main> : <Navigate to="/login" replace />} />
      <Route path="*" element={<Navigate to={scope ? '/projects' : '/login'} replace />} />
    </Routes>}</>;
}
createRoot(document.getElementById('root')!).render(<QueryClientProvider client={queries}><BrowserRouter><App /></BrowserRouter></QueryClientProvider>);
