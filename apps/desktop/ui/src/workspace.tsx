import { Button } from '@heroui/react/button';
import { Card } from '@heroui/react/card';
import { Checkbox } from '@heroui/react/checkbox';
import { Chip } from '@heroui/react/chip';
import { Input } from '@heroui/react/input';
import { Label } from '@heroui/react/label';

import { SearchField } from '@heroui/react/search-field';
import { Table } from '@heroui/react/table';
import { TextField } from '@heroui/react/textfield';
import { useEffect, useId, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Link, useNavigate } from 'react-router-dom';
import { api, onEvent } from './bridge';
import type { Asset, Job, Project } from './state';
import { Loading, PageIntro, Problem, useText } from './ui';
import { MachineInfoCard } from './machine-info';

function ProjectCards({ projects }: { projects: Project[] }) {
  const t = useText();
  return <ul className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
    {projects.map(project => <li key={project.id} className="min-w-0"><Card className="h-full gap-0 overflow-hidden border border-separator p-0 shadow-none hover:border-accent/50">
      <Card.Content>
        <Link className="group grid h-full gap-3 focus-visible:outline-offset-[-2px]" to={`/projects/${project.id}/editor`}>
          <span aria-hidden="true" className="grid aspect-[2/1] place-items-center border-b border-separator bg-linear-to-br from-accent/10 to-surface-secondary font-mono text-3xl text-accent">&lt;/&gt;</span>
          <span className="grid gap-1 px-4 pb-4">
            <span className="font-semibold break-words">{project.name}</span>
            <span className="text-sm text-muted group-hover:text-accent">{t('Mở trình biên tập', 'Open editor')} <span aria-hidden="true">↗</span></span>
          </span>
        </Link>
      </Card.Content>
    </Card></li>)}
  </ul>;
}

export function useRenderJobs(projectId?: string) {
  return useQuery({ queryKey: ['jobs', projectId ?? 'all'], queryFn: () => api<Job[]>('list_renders', { projectId }) });
}

export function Overview() {
  const t = useText();

  const projects = useQuery({ queryKey: ['projects'], queryFn: () => api<Project[]>('list_projects') });
  const assets = useQuery({ queryKey: ['assets'], queryFn: () => api<Asset[]>('list_assets') });
  const jobs = useRenderJobs();
  const stats = [
    { label: t('Dự án', 'Projects'), value: projects.data?.length },
    { label: t('Tài nguyên', 'Assets'), value: assets.data?.length },
    { label: t('Lệnh render gần đây', 'Recent render jobs'), value: jobs.data?.length },
  ];
  return <main className="mx-auto grid max-w-7xl min-w-0 gap-6 px-4 py-6 lg:px-6" id="main-content">
    <PageIntro label="Ponta Studio" title={t('Tổng quan', 'Overview')}>{t('Trên máy này', 'On this device')}</PageIntro>
    <Card className="relative isolate overflow-hidden border border-accent/20 bg-linear-to-r from-accent/10 via-surface to-surface-secondary p-5 shadow-none sm:p-7">
      <Card.Header className="max-w-md">
        <p className="text-xs font-semibold tracking-widest text-accent uppercase">{t('Không gian sáng tạo', 'Creative workspace')}</p>
        <h2 className="text-3xl font-semibold tracking-tight sm:text-4xl">{t('Bắt đầu từ một ý tưởng.', 'Start with an idea.')}</h2>
        <Card.Description>{t('Biên tập HyperFrames, xem bản đã lưu và xuất MP4 trong cùng một không gian.', 'Edit HyperFrames, preview saved revisions, and export MP4 in one workspace.')}</Card.Description>
      </Card.Header>
      <Card.Footer><Link className="rounded-full bg-accent px-4 py-2 text-sm font-medium text-accent-foreground hover:opacity-90" to="/projects">{t('Tạo dự án mới', 'Create a project')} →</Link></Card.Footer>
      <span aria-hidden="true" className="absolute top-1/2 right-10 -z-10 hidden size-24 -translate-y-1/2 place-items-center rounded-2xl border border-accent/30 bg-surface/70 text-4xl text-accent lg:grid">▶</span>
    </Card>
    <Problem error={projects.error ?? assets.error ?? jobs.error} />
    <dl className="grid gap-3 sm:grid-cols-3">
      {stats.map(stat => <div key={stat.label} className="rounded-xl border border-separator bg-surface p-4">
        <dt className="text-sm text-muted">{stat.label}</dt>
        <dd className="mt-1 text-2xl font-semibold tabular-nums">{stat.value === undefined ? '—' : stat.value === 100 ? '100+' : stat.value}</dd>
      </div>)}
    </dl>
    <section className="grid gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-lg font-semibold">{t('Dự án gần đây', 'Recent projects')}</h2>
        <Link className="text-sm text-accent hover:underline" to="/projects">{t('Xem tất cả', 'View all')} →</Link>
      </div>
      {projects.isPending && <Loading>{t('Đang tải dự án…', 'Loading projects…')}</Loading>}
      {projects.data?.length === 0 && <p className="rounded-xl border border-dashed border-separator p-4 text-sm text-muted">{t('Chưa có dự án.', 'No projects yet.')}</p>}
      {projects.data && <ProjectCards projects={projects.data.slice(0, 3)} />}
    </section>
  </main>;
}

export function Projects() {
  const t = useText();
  const navigate = useNavigate();
  const client = useQueryClient();

  const queryKey = ['projects'];
  const query = useQuery({ queryKey, queryFn: () => api<Project[]>('list_projects') });
  const [search, setSearch] = useState('');
  const filter = search.trim().toLocaleLowerCase();
  const projects = query.data?.filter(project => project.name.toLocaleLowerCase().includes(filter));
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const name = new FormData(event.currentTarget).get('name');
    setError(undefined);
    setBusy(true);
    try {
      const project = await api<Project>('create_project', { name });
      await client.invalidateQueries({ queryKey });
      navigate(`/projects/${project.id}/editor`);
    } catch (error) { setError(error); } finally { setBusy(false); }
  }
  return <main className="mx-auto grid max-w-7xl min-w-0 gap-6 px-4 py-6 lg:px-6" id="main-content">
    <PageIntro label={t('Trên máy này', 'On this device')} title={t('Dự án video', 'Video projects')}>
      {t('Mở một dự án để sửa mã nguồn, xem trước và xuất video.', 'Open a project to edit source, preview, and export video.')}
    </PageIntro>
    <Card className="border border-separator shadow-none"><Card.Content>
      <form className="flex flex-wrap items-end gap-3" onSubmit={create}>
        <TextField className="w-full sm:w-80" name="name" maxLength={120} isRequired><Label>{t('Tên dự án', 'Project name')}</Label><Input placeholder={t('Ví dụ: Giới thiệu sản phẩm', 'e.g. Product introduction')} /></TextField>
        <Button type="submit" isPending={busy}>{t('Tạo từ mẫu', 'Create from template')}</Button>
      </form>
    </Card.Content></Card>
    <SearchField className="w-full sm:w-80" aria-label={t('Tìm dự án', 'Search projects')} value={search} onChange={setSearch}>
      <SearchField.Group><SearchField.SearchIcon /><SearchField.Input placeholder={t('Tìm theo tên dự án…', 'Search by project name…')} /><SearchField.ClearButton /></SearchField.Group>
    </SearchField>
    <Problem error={error ?? query.error} />
    {query.isPending && <Loading>{t('Đang tải dự án…', 'Loading projects…')}</Loading>}
    {projects?.length === 0 && <p className="rounded-xl border border-dashed border-separator p-4 text-sm text-muted" role="status">{filter && query.data?.length ? t('Không tìm thấy dự án phù hợp.', 'No matching projects.') : t('Chưa có dự án.', 'No projects yet.')}</p>}
    {projects && projects.length > 0 && <ProjectCards projects={projects} />}
  </main>;
}

export function Assets() {
  const t = useText();
  const client = useQueryClient();

  const queryKey = ['assets'];
  const query = useQuery({ queryKey, queryFn: () => api<Asset[]>('list_assets') });
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  const [deleting, setDeleting] = useState('');
  const fileInput = useRef<HTMLInputElement>(null);
  const fileDescriptionId = useId();
  const [fileName, setFileName] = useState('');
  async function upload(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const form = event.currentTarget;
    setError(undefined);
    setBusy(true);
    try {
      const file = new FormData(form).get('file');
      if (!(file instanceof File) || file.size > 32 * 1024 * 1024) throw new Error(t('Chọn tệp tối đa 32 MiB.', 'Select a file up to 32 MiB.'));
      await api('upload_asset', { name: file.name, bytes: Array.from(new Uint8Array(await file.arrayBuffer())) });
      form.reset();
      setFileName('');
      await client.invalidateQueries({ queryKey });
    } catch (error) { setError(error); } finally { setBusy(false); }
  }
  async function remove(id: string) {
    setError(undefined);
    setDeleting(id);
    try {
      await api('delete_asset', { id });
      await client.invalidateQueries({ queryKey });
    } catch (error) { setError(error); } finally { setDeleting(''); }
  }
  return <main className="mx-auto grid max-w-7xl min-w-0 gap-6 px-4 py-6 lg:px-6" id="main-content">
    <PageIntro label={t('Trên máy này', 'On this device')} title={t('Tài nguyên', 'Assets')}>
      {t('Quản lý tệp media có thể đính kèm vào các dự án.', 'Manage the media files available to attach to projects.')}
    </PageIntro>
    <Card className="border border-separator shadow-none"><Card.Content>
      <form className="flex flex-wrap items-end gap-3" onSubmit={upload}>
        <div className="grid min-w-0 gap-1 text-sm">
          <Input ref={fileInput} className="hidden" type="file" name="file" aria-label={t('Tệp media', 'Media file')} tabIndex={-1} disabled={busy} onChange={event => setFileName(event.target.files?.[0]?.name ?? '')} />
          <Button variant="secondary" isDisabled={busy} aria-describedby={fileDescriptionId} onPress={() => fileInput.current?.click()}>{t('Chọn tệp media', 'Choose media file')}</Button>
          <span id={fileDescriptionId} role="status" className="max-w-80 truncate text-xs text-muted" title={fileName}>{fileName || t('Chưa chọn tệp', 'No file selected')}</span>
        </div>
        <Button type="submit" isPending={busy} isDisabled={!fileName}>{t('Tải lên', 'Upload')}</Button>
      </form>
    </Card.Content></Card>
    <Problem error={error ?? query.error} />
    {query.isPending && <Loading>{t('Đang tải tài nguyên…', 'Loading assets…')}</Loading>}
    {query.data?.length === 0 && <p className="rounded-xl border border-dashed border-separator p-4 text-sm text-muted">{t('Chưa có tài nguyên.', 'No assets yet.')}</p>}
    {Boolean(query.data?.length) && <Table className="min-w-0">
      <Table.ScrollContainer className="overflow-x-auto rounded-xl border border-separator">
        <Table.Content aria-label={t('Danh sách tài nguyên', 'Asset list')} className="min-w-[30rem]">
          <Table.Header>
            <Table.Column isRowHeader>{t('Tên tệp', 'File name')}</Table.Column>
            <Table.Column>{t('Loại', 'Type')}</Table.Column>
            <Table.Column>{t('Kích thước', 'Size')}</Table.Column>
            <Table.Column>{t('Thao tác', 'Actions')}</Table.Column>
          </Table.Header>
          <Table.Body items={query.data ?? []}>{asset => <Table.Row id={asset.id}>
            <Table.Cell className="max-w-56 font-medium [overflow-wrap:anywhere]">{asset.name}</Table.Cell>
            <Table.Cell><Chip size="sm" variant="soft">{asset.mimeType}</Chip></Table.Cell>
            <Table.Cell className="whitespace-nowrap text-muted tabular-nums">{Math.ceil(asset.bytes / 1024)} KB</Table.Cell>
            <Table.Cell><div className="flex items-center gap-3 whitespace-nowrap">
              <Button size="sm" variant="ghost" onPress={() => void api('save_asset', { id: asset.id }).catch(setError)}>{t('Lưu tệp', 'Save file')}</Button>
              {<Button size="sm" variant="danger-soft" isPending={deleting === asset.id} isDisabled={Boolean(deleting && deleting !== asset.id)} onPress={() => void remove(asset.id)}>{t('Xóa', 'Delete')}</Button>}
            </div></Table.Cell>
          </Table.Row>}</Table.Body>
        </Table.Content>
      </Table.ScrollContainer>
    </Table>}
  </main>;
}

function JobStatus({ job }: { job: Job }) {
  const t = useText();
  const states: Record<string, string> = {
    queued: t('Chờ xử lý', 'Queued'), running: t('Đang xử lý', 'Running'), cancelling: t('Đang hủy', 'Cancelling'),
    cancelled: t('Đã hủy', 'Cancelled'), succeeded: t('Hoàn thành', 'Succeeded'), failed: t('Thất bại', 'Failed'),
  };
  const color = job.state === 'succeeded' ? 'success' : job.state === 'failed' ? 'danger' : job.state === 'running' ? 'accent' : job.state === 'cancelling' ? 'warning' : 'default';
  return <Chip size="sm" color={color} variant="soft">{states[job.state] ?? job.state}</Chip>;
}

function JobPhase({ job }: { job: Job }) {
  const t = useText();
  const [percent, setPercent] = useState<number>();
  useEffect(() => {
    const stop = onEvent('render-progress', payload => {
      const value = payload as { jobId: string; percent: number };
      if (value.jobId === job.jobId) setPercent(value.percent);
    });
    return () => void stop.then(unlisten => unlisten());
  }, [job.jobId]);
  const phases: Record<string, string> = {
    validating: t('Kiểm tra mã nguồn', 'Validating source'), rendering: t('Tạo video', 'Rendering video'),
    verifying: t('Kiểm tra MP4', 'Verifying MP4'), publishing: t('Lưu video', 'Saving video'),
  };
  return <div className="grid gap-1 text-xs text-muted [overflow-wrap:anywhere]">
    <span>{job.phase ? phases[job.phase] ?? job.phase : '—'}{job.phase === 'rendering' && percent !== undefined && ' · ' + percent + '%'}</span>{job.errorCode && <code>{job.errorCode}</code>}
  </div>;
}

function JobActions({ job, refresh }: { job: Job; refresh: () => void }) {
  const t = useText();
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);

  async function cancel() {
    setError(undefined);
    setBusy(true);
    try {
      await api('cancel_render', { id: job.jobId });
      refresh();
    } catch (error) { setError(error); } finally { setBusy(false); }
  }
  return <div className="min-w-0">
    {job.state === 'succeeded' ? <Button size="sm" variant="ghost" onPress={() => void api('save_render_output', { id: job.jobId }).catch(setError)}>{t('Lưu MP4', 'Save MP4')}</Button>
      : ['queued', 'running'].includes(job.state) ? <Button size="sm" variant="secondary" isPending={busy} onPress={() => void cancel()}>{t('Hủy render', 'Cancel render')}</Button> : '—'}
    <Problem error={error} />
  </div>;
}

export function Jobs({ projectId }: { projectId?: string }) {
  const t = useText();
  const [clearError, setClearError] = useState<unknown>();
  const { data, isPending, error, refetch } = useRenderJobs(projectId);
  const jobs = projectId ? data?.filter(job => job.projectId === projectId).slice(0, 5) : data;
  const status = <>
    <Problem error={clearError ?? error} />
    {projectId && !!jobs?.length && <Button size="sm" variant="danger-soft" onPress={() => {
      if (confirm(t('Hủy render và xóa toàn bộ video đã xuất của dự án trên máy?', 'Cancel rendering and delete all stored renders for this project?'))) {
        void api('clear_render_history', { projectId }).then(() => refetch()).catch(setClearError);
      }
    }}>{t('Xóa lịch sử render', 'Clear render history')}</Button>}
    {isPending && <Loading>{t('Đang tải lệnh render…', 'Loading render jobs…')}</Loading>}
    {jobs?.length === 0 && <p className="text-sm text-muted">{t('Chưa có lệnh render.', 'No render jobs yet.')}</p>}
  </>;
  if (projectId) return <div className="grid gap-3">{status}
    {Boolean(jobs?.length) && <ul className="divide-y divide-separator">{jobs?.map(job => <li key={job.jobId} className="flex flex-wrap items-center justify-between gap-2 py-2 text-sm">
      <div className="flex flex-wrap items-center gap-2"><code>#{job.jobId.slice(0, 8)}</code><JobStatus job={job} /><JobPhase job={job} /></div>
      <JobActions job={job} refresh={refetch} />
    </li>)}</ul>}
  </div>;
  return <section className="grid min-w-0 gap-3">{status}
    {Boolean(jobs?.length) && <Table className="min-w-0">
      <Table.ScrollContainer className="overflow-x-auto rounded-xl border border-separator">
        <Table.Content aria-label={t('Danh sách lệnh render', 'Render job list')} className="min-w-[32rem]">
          <Table.Header>
            <Table.Column isRowHeader>{t('Lệnh', 'Job')}</Table.Column>
            <Table.Column>{t('Trạng thái', 'Status')}</Table.Column>
            <Table.Column>{t('Giai đoạn', 'Phase')}</Table.Column>
            <Table.Column>{t('Thao tác', 'Actions')}</Table.Column>
          </Table.Header>
          <Table.Body items={jobs ?? []}>{job => <Table.Row id={job.jobId}>
            <Table.Cell><div className="grid gap-1"><strong>MP4</strong><code className="text-xs text-muted">#{job.jobId.slice(0, 8)}</code></div></Table.Cell>
            <Table.Cell><JobStatus job={job} /></Table.Cell>
            <Table.Cell><JobPhase job={job} /></Table.Cell>
            <Table.Cell><JobActions job={job} refresh={refetch} /></Table.Cell>
          </Table.Row>}</Table.Body>
        </Table.Content>
      </Table.ScrollContainer>
    </Table>}
  </section>;
}

export function Renders() {
  const t = useText();
  return <main className="mx-auto grid max-w-7xl min-w-0 gap-6 px-4 py-6 lg:px-6" id="main-content">
    <PageIntro label={t('Trên máy này', 'On this device')} title={t('Lệnh render', 'Render jobs')}>
      {t('Theo dõi tiến độ và tải các video đã hoàn thành.', 'Track progress and download completed videos.')}
    </PageIntro>
    <div className="grid min-w-0 items-start gap-6 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <div className="grid min-w-0 gap-5">
        <SoftwareRendering />
        <Jobs />
      </div>
      <MachineInfoCard />
    </div>
  </main>;
}

function SoftwareRendering() {
  const t = useText();
  const settings = useQuery({ queryKey: ['settings'], queryFn: () => api<{ softwareRenderingOnly: boolean }>('get_settings') });
  const [error, setError] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  return <div><Checkbox isDisabled={!settings.data || busy}
    isSelected={settings.data?.softwareRenderingOnly ?? false} onChange={value => {
      setError(undefined);
      setBusy(true);
      void api('set_software_rendering_only', { value }).then(() => settings.refetch()).catch(setError).finally(() => setBusy(false));
    }}>
      <Checkbox.Content><Checkbox.Control><Checkbox.Indicator /></Checkbox.Control><Label>{t('Chỉ render bằng CPU', 'Use software rendering only')}</Label></Checkbox.Content>
    </Checkbox><Problem error={error ?? settings.error} /></div>;
}
