import { Button } from '@heroui/react/button';
import { Chip } from '@heroui/react/chip';
import { Disclosure } from '@heroui/react/disclosure';
import { Label } from '@heroui/react/label';
import { ListBox } from '@heroui/react/list-box';
import { Select } from '@heroui/react/select';
import { TextField } from '@heroui/react/textfield';
import { TextArea } from '@heroui/react/textarea';
import { useInfiniteQuery, useQuery, useQueryClient, type InfiniteData } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { Link } from 'react-router-dom';
import type { SourceChange } from './types';
import type { AiRunView } from './types';
import type { ProviderChoice } from './types';
import { api, RequestError, previewUrl } from './bridge';
import { Problem, useText } from './ui';

function editError(code: string | null, t: ReturnType<typeof useText>) {
  const status = /^PROVIDER_HTTP_([1-5]\d\d)$/.exec(code ?? '')?.[1];
  if (status) {
    const detail = status === '200' ? t('Phản hồi không phải luồng text/event-stream.', 'Expected a text/event-stream response.')
      : status === '429' ? t('Nhà cung cấp giới hạn yêu cầu. Kiểm tra hạn mức.', 'Provider request limit reached. Check quota.')
      : status === '401' || status === '403' ? t('Kiểm tra xác thực và quyền dùng model.', 'Check authentication and model permissions.')
      : t('Nhà cung cấp không trả về luồng hợp lệ.', 'The provider did not return a valid stream.');
    return `HTTP ${status} · ${detail}`;
  }
  switch (code) {
    case 'AGENT_LAUNCH_FAILED': return t('Không nhận được kết quả hợp lệ từ AI Launcher.', 'No valid result from the AI launcher.');
    case 'AGENT_NO_RESPONSE': return t('Trợ lý dừng trước khi nhận đủ phản hồi đầu tiên.', 'Agent stopped before the first response completed.');
    case 'AGENT_AFTER_RESPONSE': return t('Đã nhận phản hồi nhưng trợ lý không hoàn tất chỉnh sửa.', 'A response arrived but the agent did not finish editing.');
    case 'PROVIDER_UNREACHABLE': return t('Không kết nối được với nhà cung cấp.', 'Could not reach the provider.');
    case 'PROVIDER_STREAM_INTERRUPTED': return t('Luồng phản hồi bị gián đoạn.', 'Response stream interrupted.');
    case 'RELAY_REQUEST_REJECTED': return t('Studio từ chối chuyển tiếp yêu cầu của trợ lý.', 'Studio rejected the agent request.');
    case 'AGENT_FAILED': return t('Trợ lý dừng mà không có thông tin lỗi chi tiết (AGENT_FAILED).', 'Agent stopped without detailed diagnostics (AGENT_FAILED).');
    default: return code ?? '';
  }
}

const active = (run: AiRunView) => ['queued', 'running', 'cancelling'].includes(run.state);
const unavailable = (error: unknown) => error instanceof RequestError && error.status === 404;
const connectionVersion = (choice: ProviderChoice) => `${choice.id}:${choice.configVersion}`;
type Candidate = { id: string; expiresAt: null; changes: SourceChange[] };
type Props = { projectId: string; baseRevisionId: string; serverRevisionId: string; basic: boolean;
  canEdit: boolean; dirty: boolean; canLeave: () => boolean; onApply: (run: AiRunView, candidateId: string) => Promise<void> };

export function ProjectAssistant({ projectId, baseRevisionId, serverRevisionId, basic, canEdit, dirty, canLeave, onApply }: Props) {

  const t = useText();
  const client = useQueryClient();
  const runKey = ['ai-runs', projectId];
  const choices = useQuery({ queryKey: ['provider-choices'], queryFn: () => api<ProviderChoice[]>('list_provider_choices') });

  const runs = useInfiniteQuery({ queryKey: runKey, gcTime: 0,
    initialPageParam: '',
    queryFn: ({ pageParam }) => api<AiRunView[]>('list_ai_runs', { projectId, before: pageParam || null }),
    getNextPageParam: page => page.length === 100 ? page.at(-1)?.id : undefined,
    refetchInterval: query => query.state.data?.pages[0]?.some(active) ? 4000 : false });
  const history = runs.data?.pages.flat() ?? [];
  const [pinnedConnection, setPinnedConnection] = useState('');
  const [selectedRunId, setSelectedRunId] = useState('');
  const [prompt, setPrompt] = useState('');
  const [pending, setPending] = useState('');
  const [error, setError] = useState<unknown>();
  const [preview, setPreview] = useState<{ id: string; url: string }>();
  const lock = useRef(false);
  const submission = useRef<{ body: string; key: string } | undefined>(undefined);
  const availableProviders = choices.data ?? [];
  const provider = pinnedConnection ? availableProviders.find(value => connectionVersion(value) === pinnedConnection)
    : availableProviders.find(value => value.isDefault) ?? availableProviders[0];
  const run = history.find(value => value.id === selectedRunId) ?? history.find(active) ?? history[0];
  const hasActiveRun = history.some(active);
  const candidate = useQuery({ queryKey: ['ai-candidate', projectId, run?.id, run?.candidateId],
    enabled: !!run?.candidateId && !run.appliedRevisionId, gcTime: 0,
    queryFn: () => api<Candidate>('get_ai_candidate', { runId: run?.id, candidateId: run?.candidateId }) });
  useEffect(() => () => { if (preview) void api('revoke_preview', { url: preview.url }); }, [preview]);
  const hasPreview = preview && preview.id === candidate.data?.id;
  const currentBase = baseRevisionId === serverRevisionId;
  const canSend = !!(canEdit && !dirty && currentBase && provider && runs.data && !hasActiveRun && !pending && prompt.trim() && new TextEncoder().encode(prompt).length <= 8192);
  async function perform(action: string, operation: () => Promise<void>) {
    if (lock.current) return;
    lock.current = true; setPending(action); setError(undefined);
    try { await operation(); } catch (caught) { setError(caught); }
    finally { lock.current = false; setPending(''); }
  }
  const saveRun = (next: AiRunView) => client.setQueryData<InfiniteData<AiRunView[]>>(runKey, data => {
    const values = data?.pages.flat() ?? [];
    const previous = values.find(value => value.id === next.id);
    if (previous && previous.sequence > next.sequence) return data;
    const updated = previous ? values.map(value => value.id === next.id ? next : value) : [next, ...values].slice(0, (data?.pages.length ?? 1) * 100);
    const pages: AiRunView[][] = [];
    for (let i = 0; i < updated.length; i += 100) pages.push(updated.slice(i, i + 100));
    return { pages, pageParams: pages.map((_, i) => i ? pages[i - 1]?.at(-1)?.id : '') };
  });

  return <aside className={`flex min-h-75 min-w-0 flex-col border-t border-separator bg-surface lg:col-start-3 lg:row-start-1 lg:border-t-0 lg:border-l ${basic ? '' : 'lg:row-span-2'}`} aria-label={t('Trợ lý', 'Assistant')}>
    <header className="flex min-h-12 flex-wrap items-center justify-between gap-2 border-b border-separator px-4 py-2">
      <h2 className="text-xs font-semibold"><span aria-hidden="true" className="mr-2 text-accent">✦</span>Ponta Agent</h2>
      <Chip size="sm" variant="soft">Claude</Chip>
    </header>
    <div className="grow space-y-3 p-3 text-xs">
        <Problem error={choices.error} /><Problem error={runs.error} />
        {run?.errorCode === 'PROVIDER_UNREACHABLE' && <p role="alert">{t('Mất kết nối AI. Bạn vẫn có thể biên tập và render trên máy.', 'AI is offline. Editing and rendering still work locally.')}</p>}
        {!!history.length && <Button size="sm" variant="danger-soft" isDisabled={!!pending} onPress={() => {
          if (confirm(t('Hủy tác vụ AI và xóa vĩnh viễn lịch sử cùng các đề xuất của dự án?', 'Cancel AI work and permanently delete this project’s requests and proposals?'))) void perform('clear', async () => {
            await api('clear_ai_history', { projectId }); setPreview(undefined); setSelectedRunId('');
            client.removeQueries({ queryKey: ['ai-candidate', projectId] }); await client.resetQueries({ queryKey: runKey });
          });
        }}>{t('Xóa lịch sử AI', 'Clear AI history')}</Button>}

        {<Link className="text-accent hover:underline" to="/settings/providers" onClick={event => { if (!canLeave()) event.preventDefault(); }}>{t('Cài đặt kết nối AI', 'AI connection settings')}</Link>}
        {choices.data && !choices.data.length && <p>{t('Chưa có kết nối đã xác minh.', 'No verified connections yet.')}</p>}
        <Problem error={error} />
        {!!history.length && <Select className="min-w-0" value={run?.id ?? null} isDisabled={!!pending} onChange={key => {
          if (typeof key === 'string') { setSelectedRunId(key); setPreview(undefined); setError(undefined); }
        }}>
          <Label>{t('Lượt chỉnh sửa', 'Edit run')}</Label>
          <Select.Trigger><Select.Value className="truncate" /><Select.Indicator /></Select.Trigger>
          <Select.Popover><ListBox items={history}>{value => {
            const label = `${value.prompt ? `${value.prompt.slice(0, 55)}${value.prompt.length > 55 ? '…' : ''}` : value.provider.label} · ${value.id.slice(0, 8)}${active(value) ? ` · ${t('Đang chạy', 'Active')}` : ''}`;
            return <ListBox.Item id={value.id} textValue={label}>{label}<ListBox.ItemIndicator /></ListBox.Item>;
          }}</ListBox></Select.Popover>
        </Select>}
        {runs.hasNextPage && <Button size="sm" variant="ghost" isDisabled={runs.isFetching || !!pending} onPress={() => void runs.fetchNextPage()}>{t('Tải thêm lượt cũ', 'Load older runs')}</Button>}
        {run && <div className="min-w-0 space-y-2 rounded-lg border border-separator bg-surface-secondary p-3">
          {run.prompt && <div className="space-y-1">
            <div className="flex flex-wrap items-center justify-between gap-1">
              <strong>{t('Yêu cầu của bạn', 'Your request')}</strong>
              <Button size="sm" variant="ghost" isDisabled={!!pending || !!prompt || !provider} onPress={() => {
                if (provider && run.prompt && !prompt) { setPinnedConnection(connectionVersion(provider)); setPrompt(run.prompt); }
              }}>{t('Dùng lại yêu cầu', 'Reuse request')}</Button>
            </div>
            <p className="max-h-52 overflow-y-auto whitespace-pre-wrap wrap-anywhere text-sm">{run.prompt}</p>
          </div>}
          <p className="break-all text-muted">{run.provider.model} · {run.provider.recipient} · v{run.provider.configVersion}</p>
          <p role="status">{run.state === 'queued' ? t('Đang chờ', 'Queued') : run.state === 'cancelling' ? t('Đang hủy', 'Cancelling')
            : run.state === 'running' ? run.phase === 'validating' ? t('Đang kiểm tra video', 'Validating video') : t('Đang chỉnh sửa', 'Editing')
            : run.state === 'cancelled' ? t('Đã hủy', 'Cancelled') : run.state === 'failed' ? `${t('Không hoàn thành', 'Failed')}: ${editError(run.errorCode, t)}`
            : run.appliedRevisionId ? t('Đã áp dụng', 'Applied') : run.candidateId ? t('Có thay đổi cần duyệt', 'Changes ready for review') : t('Không có thay đổi', 'No changes')}</p>
          {run.usage && <p className="text-muted">{run.usage.inputTokens ?? '—'} in / {run.usage.outputTokens ?? '—'} out · {run.usage.estimatedCostUsd === null ? t('Chưa rõ chi phí', 'Cost unavailable') : `$${run.usage.estimatedCostUsd}`}</p>}
          {(run.state === 'queued' || run.state === 'running') && <Button size="sm" variant="outline" isDisabled={!!pending} onPress={() => void perform('cancel', async () => { saveRun(await api<AiRunView>('cancel_ai_run', { id: run.id })); })}>{t('Hủy lượt chạy', 'Cancel run')}</Button>}
          {candidate.error && (unavailable(candidate.error) ? <p>{t('Bản đề xuất đã hết hạn.', 'The candidate has expired.')}</p> : <Problem error={candidate.error} />)}
          {candidate.data && (() => {
            const proposed = candidate.data;
            return <>
              <Disclosure>
                <Disclosure.Heading><Disclosure.Trigger className="flex w-full items-center gap-2 text-left font-medium">{t('Xem thay đổi mã nguồn', 'Review source changes')} ({proposed.changes.length})<Disclosure.Indicator /></Disclosure.Trigger></Disclosure.Heading>
                <Disclosure.Content><div className="mt-2 max-h-64 space-y-2 overflow-auto">{proposed.changes.map(change => <Disclosure key={change.path} className="rounded border border-separator p-2">
                  <Disclosure.Heading><Disclosure.Trigger className="flex w-full items-center gap-2 text-left break-all">{change.path} · {change.before === null ? t('Thêm', 'Added') : change.after === null ? t('Xóa', 'Removed') : t('Sửa', 'Modified')}<Disclosure.Indicator /></Disclosure.Trigger></Disclosure.Heading>
                  <Disclosure.Content>
                  {change.before !== null && <><p className="mt-2 font-semibold">{t('Trước', 'Before')}</p><pre className="whitespace-pre-wrap break-all rounded bg-danger-soft p-2 text-danger-soft-foreground">{change.before}</pre></>}
                  {change.after !== null && <><p className="mt-2 font-semibold">{t('Sau', 'After')}</p><pre className="whitespace-pre-wrap break-all rounded bg-success-soft p-2 text-success-soft-foreground">{change.after}</pre></>}
                  </Disclosure.Content>
                </Disclosure>)}</div></Disclosure.Content>
              </Disclosure>
              {hasPreview && <iframe className="block aspect-[16/10] w-full rounded border-0 bg-black" title={t('Xem trước bản AI đề xuất', 'AI candidate preview')} sandbox="allow-scripts allow-same-origin" referrerPolicy="no-referrer" src={previewUrl(preview.url)} />}
              <div className="flex flex-wrap gap-2">
                <Button size="sm" variant="outline" isDisabled={!!pending} onPress={() => void perform('preview', async () => {
                  const { url } = await api<{ url: string }>('preview_ai_candidate', { runId: run.id, candidateId: proposed.id });
                  setPreview({ id: proposed.id, url });
                })}>{t('Xem trước đề xuất', 'Preview candidate')}</Button>
                <Button size="sm" isDisabled={!!pending || !canEdit || dirty || !currentBase || run.baseRevisionId !== baseRevisionId} onPress={() => void perform('apply', async () => {
                  await onApply(run, proposed.id);
                  setPreview(undefined);
                  await client.invalidateQueries({ queryKey: runKey });
                })}>{t('Áp dụng', 'Apply')}</Button>
              </div>
              {run.baseRevisionId !== serverRevisionId && <p>{t('Dự án đã có phiên bản khác. Hãy tạo đề xuất mới.', 'The project has a newer revision. Request a new candidate.')}</p>}
            </>;
          })()}
        </div>}

    </div>
    <form className="grid gap-2 border-t border-separator p-3 text-xs" onSubmit={event => {
      event.preventDefault();
      if (!canSend || !provider) return;
      const json = { baseRevisionId, providerId: provider.id, configVersion: provider.configVersion, prompt };
      const body = JSON.stringify(json);
      if (submission.current?.body !== body) submission.current = { body, key: crypto.randomUUID() };
      const key = submission.current.key;
      void perform('send', async () => {
        const next = await api<AiRunView>('start_ai_run', { projectId, input: json, idempotencyKey: key });
        saveRun(next); setSelectedRunId(next.id); setPrompt(''); setPreview(undefined); submission.current = undefined;
      });
    }}>
      <Select className="min-w-0" placeholder={t('Chọn kết nối', 'Select a connection')} value={provider?.id ?? null} isDisabled={!!pending || !availableProviders.length} onChange={key => {
        const selected = availableProviders.find(value => value.id === key);
        if (selected) setPinnedConnection(connectionVersion(selected));
      }}>
        <Label>{t('Kết nối dùng cho lượt này', 'Connection for this run')}</Label>
        <Select.Trigger><Select.Value className="truncate" /><Select.Indicator /></Select.Trigger>
        <Select.Popover><ListBox items={availableProviders}>{value => {
          const label = `${value.label}${value.isDefault ? ` · ${t('Mặc định', 'Default')}` : ''}`;
          return <ListBox.Item id={value.id} textValue={label}>{label}<ListBox.ItemIndicator /></ListBox.Item>;
        }}</ListBox></Select.Popover>
      </Select>
      {pinnedConnection && !provider && choices.data && <p role="status">{t('Kết nối đã thay đổi hoặc không còn khả dụng. Hãy chọn lại kết nối.', 'The connection changed or is no longer available. Select a connection again.')}</p>}
      {provider && <p className="break-all text-muted">{provider.model} · {provider.recipient} · v{provider.configVersion}</p>}
      <p className="text-muted">{t('Gửi yêu cầu và mã nguồn bản đã lưu đến địa chỉ trên. Có thể phát sinh phí. Chỉ tạo phiên bản mới khi bạn bấm Áp dụng.', 'This sends your prompt and saved source to the destination shown above. Charges may apply. A new revision is created only when you apply it.')}</p>
      <p className="text-muted">{t('Yêu cầu đã gửi được lưu trong lịch sử của bạn, không tự hết hạn.', 'Submitted prompts stay in your history without automatic expiry.')}</p>
      {(dirty || !currentBase) && <p role="status">{t('Cần lưu phiên bản mới nhất trước khi dùng trợ lý.', 'Save the current revision before using the assistant.')}</p>}
      <TextField aria-label={t('Yêu cầu cho trợ lý', 'Assistant request')} value={prompt} onChange={text => {
        if (text && provider && !pinnedConnection) setPinnedConnection(connectionVersion(provider));
        setPrompt(text);
      }} maxLength={8192} isDisabled={!!pending || !provider}>
        <TextArea className="w-full resize-y rounded-lg text-xs" rows={3} placeholder={t('Mô tả điều bạn muốn thay đổi…', 'Describe what you would like to change…')} />
      </TextField>
      <Button size="sm" type="submit" isDisabled={!canSend} isPending={pending === 'send'}>{t('Gửi yêu cầu', 'Send request')}</Button>
    </form>
  </aside>;
}
