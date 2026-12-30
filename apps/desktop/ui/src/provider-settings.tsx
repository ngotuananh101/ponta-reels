import { Button } from '@heroui/react/button';
import { Input } from '@heroui/react/input';
import { Label } from '@heroui/react/label';
import { ListBox } from '@heroui/react/list-box';
import { Select } from '@heroui/react/select';
import { TextField } from '@heroui/react/textfield';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import type { ProviderField, ProviderFieldErrors, ProviderKind, ProviderSettings } from './types';
import type { ProbeFailure, ProbeStatus } from './types';
import { api, RequestError } from './bridge';
import { Loading, PageIntro, Problem, useText } from './ui';

function fieldMessage(code: string, t: ReturnType<typeof useText>) {
  switch (code) {
    case 'INVALID_LABEL': return t('Nhập tên kết nối từ 1 đến 100 ký tự.', 'Enter a connection name of 1–100 characters.');
    case 'INVALID_KIND': return t('Chọn loại kết nối.', 'Choose a connection type.');
    case 'INVALID_CONNECTION': return t('Kiểm tra địa chỉ và xác thực cho loại kết nối này.', 'Check the URL and authentication for this connection type.');
    case 'INVALID_MODEL': return t('Nhập Model ID từ 1 đến 160 ký tự, không chứa ký tự điều khiển.', 'Enter a model ID of 1–160 characters without control characters.');
    case 'INVALID_AUTH': return t('Chọn API Key hoặc Bearer Token.', 'Choose API Key or Bearer Token.');
    case 'INVALID_CREDENTIAL': return t('Nhập khóa hoặc token, không kèm khoảng trắng hay tiền tố Bearer.', 'Enter the key or token without spaces or a Bearer prefix.');
    case 'REPLACE_CREDENTIAL': return t('Nhập khóa mới khi đổi loại kết nối, địa chỉ hoặc xác thực.', 'Enter a new credential when changing the type, URL or authentication.');
    case 'PUBLIC_HTTPS_REQUIRED': return t('Địa chỉ gateway phải sử dụng HTTPS công khai.', 'Enter a public HTTPS gateway base URL.');
    case 'DESTINATION_DENIED': return t('Không dùng localhost, mạng nội bộ hoặc địa chỉ không công khai.', 'Localhost, private networks and non-public addresses are not allowed.');
    case 'UNREACHABLE': return t('Không phân giải được tên miền gateway. Kiểm tra địa chỉ hoặc thử lại.', 'Could not resolve the gateway host. Check the URL or try again.');
    default: return t('Kiểm tra lại trường này.', 'Check this field.');
  }
}

function ProbeProblem({ failure }: { failure: ProbeFailure }) {
  const t = useText();
  const { status, message } = failure.upstream ?? {};
  function hint() {
    if (status === 401) return t('Kiểm tra khóa và cách gửi khóa (API Key hoặc Bearer Token).', 'Check the credential and authentication method (API Key or Bearer Token).');
    if (status === 403) return t('Nhà cung cấp từ chối truy cập. Kiểm tra quyền dùng model và chính sách truy cập.', 'Access denied. Check model permissions and access policies.');
    if (status === 404) return t('Kiểm tra URL gốc và Model ID.', 'Check the base URL and model ID.');
    if (status === 429) return t('Nhà cung cấp giới hạn yêu cầu. Kiểm tra hạn mức bên nhà cung cấp.', 'The provider limited requests. Check the provider quota.');
    if (status === 200) return t('Phản hồi không phải luồng text/event-stream.', 'Expected a text/event-stream response.');
    if (status && status >= 500) return t('Nhà cung cấp gặp lỗi máy chủ.', 'The provider returned a server error.');
    if (status && status >= 300 && status < 400) return t('Studio không tự chuyển hướng yêu cầu.', 'Studio does not follow redirects.');
    if (status) return t('Nhà cung cấp không trả về luồng phản hồi hợp lệ.', 'The provider did not return a valid stream.');
    switch (failure.code) {
      case 'TIMEOUT': return t('Hết thời gian kiểm tra kết nối.', 'Verification timed out.');
      case 'UNREACHABLE': return t('Không kết nối được với nhà cung cấp.', 'Could not reach the provider.');
      case 'AUTH_FAILED': return t('Không xác thực được. Kiểm tra khóa và phương thức xác thực.', 'Authentication failed. Check the credential and authentication method.');
      default: return t('Không hoàn tất được kiểm tra streaming và tool calls.', 'Could not complete the streaming and tool call check.');
    }
  }
  return <div role="alert" className="grid min-w-0 gap-1 text-sm">
    <strong className="text-danger">{t('Kiểm tra không thành công', 'Verification failed')} · {status ? `HTTP ${status}` : failure.code}</strong>
    {message && <p className="wrap-anywhere">{t('Nhà cung cấp', 'Provider')}: <bdi>{message}</bdi></p>}
    <p>{hint()}</p>
  </div>;
}

export function ProviderSettingsPage() {
  const t = useText();
  const client = useQueryClient();
  const providers = useQuery({ queryKey: ['provider-settings'], queryFn: () => api<ProviderSettings[]>('list_providers') });
  const settings = useQuery({ queryKey: ['settings'], queryFn: () => api<{ keyFileFallback: boolean; keyStoreError?: string | null }>('get_settings') });

  const [editing, setEditing] = useState<ProviderSettings | 'new'>();
  const [kind, setKind] = useState<ProviderKind>('claude_api');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>();
  const [errors, setErrors] = useState<ProviderFieldErrors>({});
  const [notice, setNotice] = useState('');
  const [failure, setFailure] = useState<{ id: string; version: number; result: ProbeFailure }>();
  const lock = useRef(false);
  const [credential, setCredential] = useState('');
  const formId = useId();
  function input(name: ProviderField) {
    return { id: `${formId}-${name}`, name, isInvalid: !!errors[name], isDisabled: busy,
      ...(errors[name] ? { 'aria-describedby': `${formId}-${name}-error` } : {}) };
  }
  function feedback(name: ProviderField) {
    const code = errors[name];
    return code && <span id={`${formId}-${name}-error`} role="alert" className="text-xs text-danger">{fieldMessage(code, t)}</span>;
  }
  function edit(value: ProviderSettings | 'new') {
    setCredential('');
    setErrors({});
    setEditing(value); setKind(value === 'new' ? 'claude_api' : value.kind); setError(undefined); setNotice('');
  }
  async function perform(action: () => Promise<unknown>, success: () => void = () => {}, form = false) {
    if (lock.current) return;
    lock.current = true; setBusy(true); setError(undefined); setNotice('');
    try { await action(); success(); }
    catch (caught) {
      if (caught instanceof RequestError && caught.fields) {
        if (form) setErrors(caught.fields);
        else setError(new Error(fieldMessage(Object.values(caught.fields)[0] ?? '', t)));
      }
      else setError(caught);
    }
    finally {
      await Promise.all([client.invalidateQueries({ queryKey: ['provider-settings'] }), client.invalidateQueries({ queryKey: ['provider-choices'] })]);
      lock.current = false; setBusy(false);
    }
  }

  const previous = editing && editing !== 'new' ? editing : undefined;

  return <main id="main-content" className="mx-auto grid w-full max-w-5xl min-w-0 gap-5 p-4 lg:p-6">
    <PageIntro label="Ponta Agent" title={t('Kết nối AI', 'AI connections')}>{t('Chọn Claude API hoặc gateway hỗ trợ Anthropic Messages API, streaming và tool calls.', 'Use Claude API or a gateway that supports Anthropic Messages API, streaming and tool calls.')}</PageIntro>

      {providers.isPending && <Loading>{t('Đang tải kết nối…', 'Loading connections…')}</Loading>}
      <Problem error={providers.error} />
      <Problem error={settings.error} />
      <Problem error={settings.data?.keyStoreError ? new RequestError(settings.data.keyStoreError, 'Secret key storage unavailable') : undefined} />
      {settings.data?.keyFileFallback && <p role="status">{t("Không có kho khóa hệ thống. Khóa mã hóa được lưu trong tệp riêng trên máy.", "System key storage is unavailable. The encryption key is stored in a private local file.")}</p>}
      {failure?.result.code === "UNREACHABLE" && <p role="alert">{t("Không thể kết nối AI. Kiểm tra mạng rồi thử lại.", "AI is offline. Check your network and try again.")}</p>}
      <Problem error={error} />
      {notice && <p role="status" className="text-sm text-muted">{notice}</p>}
      {providers.data && <>
        <div className="flex flex-wrap items-center justify-between gap-2"><h2 className="font-semibold">{t('Kết nối của không gian làm việc', 'Workspace connections')}</h2><Button size="sm" isDisabled={busy} onPress={() => edit('new')}>{t('Thêm kết nối', 'Add connection')}</Button></div>
        {providers.data.length === 0 && !editing && <p className="text-sm text-muted">{t('Chưa có kết nối. Hãy thêm và kiểm tra một kết nối trước khi dùng trợ lý.', 'Add and test a connection before using the assistant.')}</p>}
        {editing && <form noValidate key={previous?.id ?? 'new'} onChange={event => {
          const field = (event.target as HTMLInputElement).name as ProviderField;
          if (errors[field]) setErrors(current => { const next = { ...current }; delete next[field]; return next; });
        }} className="grid min-w-0 gap-3 rounded-lg border border-separator bg-surface p-4" onSubmit={event => {
          event.preventDefault();
          setErrors({});
          const fields = new FormData(event.currentTarget);
          const secret = String(fields.get('secret') ?? '');
          setCredential('');
          const common = { kind, label: String(fields.get('label')).trim(), model: String(fields.get('model')).trim() };
          const endpoint = kind === 'anthropic_gateway' ? { baseUrl: String(fields.get('baseUrl')).trim(), authHeader: String(fields.get('authHeader')) }
            : previous ? { baseUrl: null, authHeader: 'x-api-key' } : {};
          const input = { ...common, ...endpoint, ...(secret ? { secret } : {}) };
          void perform(() => previous ? api('update_provider', { id: previous.id, input }) : api('create_provider', { input }), () => setEditing(undefined), true);
        }}>
          <h3 className="font-semibold">{previous ? t('Sửa kết nối', 'Edit connection') : t('Kết nối mới', 'New connection')}</h3>
          <fieldset disabled={busy} className="grid min-w-0 gap-3 sm:grid-cols-2">
            <TextField {...input('label')} defaultValue={previous?.label ?? ''} isRequired maxLength={100}>
              <Label>{t('Tên kết nối', 'Connection name')}</Label>
              <Input />{feedback('label')}
            </TextField>
            <Select {...input('kind')} className="min-w-0" value={kind} isRequired onChange={key => {
              if (key !== 'claude_api' && key !== 'anthropic_gateway') return;
              setKind(key);
              setCredential('');
              setErrors({});
            }}>
              <Label>{t('Loại kết nối', 'Connection type')}</Label>
              <Select.Trigger><Select.Value className="truncate" /><Select.Indicator /></Select.Trigger>
              <Select.Popover><ListBox>
                <ListBox.Item id="claude_api">Claude API<ListBox.ItemIndicator /></ListBox.Item>
                <ListBox.Item id="anthropic_gateway">Anthropic-compatible gateway<ListBox.ItemIndicator /></ListBox.Item>
              </ListBox></Select.Popover>
              {feedback('kind')}
            </Select>
            {kind === 'anthropic_gateway' && <>
              <TextField {...input('baseUrl')} type="url" defaultValue={previous?.baseUrl ?? ''} isRequired maxLength={512}>
                <Label>Gateway HTTPS URL</Label>
                <Input placeholder="https://gateway.example.com" />
                {feedback('baseUrl')}
                <span className="text-xs text-muted">{t('URL gốc HTTPS công khai, không kèm /v1/messages, thông tin đăng nhập, ? hoặc #.', 'Public HTTPS base URL without /v1/messages, credentials, ? or #.')}</span>
              </TextField>
              <Select {...input('authHeader')} className="min-w-0" defaultValue={previous?.authHeader ?? 'x-api-key'} isRequired onChange={() => setErrors(current => { const next = { ...current }; delete next.authHeader; return next; })}>
                <Label>{t('Xác thực', 'Authentication')}</Label>
                <Select.Trigger><Select.Value className="truncate" /><Select.Indicator /></Select.Trigger>
                <Select.Popover><ListBox>
                  <ListBox.Item id="x-api-key">API Key (x-api-key)<ListBox.ItemIndicator /></ListBox.Item>
                  <ListBox.Item id="bearer">Bearer Token<ListBox.ItemIndicator /></ListBox.Item>
                </ListBox></Select.Popover>
                {feedback('authHeader')}
              </Select>
            </>}
            <TextField key={kind} {...input('model')} defaultValue={previous?.kind === kind ? previous.model : kind === 'claude_api' ? 'claude-opus-5-5' : ''} isRequired maxLength={160}>
              <Label>Model ID</Label>
              <Input placeholder={kind === 'anthropic_gateway' ? 'agentrouter/deepseek-v4.1-flash' : ''} />{feedback('model')}
            </TextField>
            <TextField {...input('secret')} value={credential} onChange={setCredential} type="password" autoComplete="new-password" isRequired={!previous || kind !== previous.kind} maxLength={4096}>
              <Label>{t('Khóa truy cập', 'API credential')}</Label>
              <Input placeholder={previous?.kind === kind ? t('Để trống nếu không đổi khóa', 'Leave blank to keep the credential') : ''} />{feedback('secret')}
            </TextField>
          </fieldset>
          <p className="text-xs text-muted">{t('Đổi loại kết nối, địa chỉ hoặc cách xác thực cần nhập khóa mới. Ô khóa được xóa sau mỗi lần gửi.', 'Changing the connection type, URL or authentication requires a new credential. The credential field clears after each submission.')}</p>
          <div className="flex flex-wrap gap-2"><Button size="sm" type="submit" isDisabled={busy}>{t('Lưu kết nối', 'Save connection')}</Button><Button size="sm" variant="ghost" isDisabled={busy} onPress={() => { setEditing(undefined); setCredential(''); setErrors({}); setError(undefined); }}>{t('Đóng', 'Close')}</Button></div>
        </form>}
        <p className="text-xs text-muted">{t('Kiểm tra chỉ gửi dữ liệu giả lập, không gửi mã dự án. Nhà cung cấp có thể tính phí.', 'Verification sends synthetic data only, never project source. Provider charges may apply.')}</p>
        <ul className="grid gap-3">{providers.data.map(provider => <li key={provider.id} className="grid min-w-0 gap-3 rounded-lg border border-separator bg-surface p-4">
          <div className="min-w-0"><h3 className="font-semibold break-all">{provider.label}</h3><p className="break-all text-xs text-muted">{provider.model} · {provider.recipient} · v{provider.configVersion}</p>
            <p className="mt-1 text-xs">{!provider.enabled ? t('Đã tắt', 'Disabled') : provider.verified ? t('Đã xác minh', 'Verified') : t('Cần kiểm tra kết nối', 'Connection test required')}{provider.isDefault ? ` · ${t('Mặc định', 'Default')}` : ''}{provider.lastTestCode && provider.lastTestCode !== 'VERIFIED' ? ` · ${provider.lastTestCode}` : ''}</p></div>
          {failure?.id === provider.id && failure.version === provider.configVersion && provider.enabled && !provider.verified &&
            <ProbeProblem failure={failure.result} />}
          <div className="flex flex-wrap gap-2">
            <Button size="sm" variant="outline" isDisabled={busy} onPress={() => edit(provider)}>{t('Sửa', 'Edit')}</Button>
            <Button size="sm" variant="outline" isDisabled={busy || !provider.enabled} onPress={() => void perform(async () => {
              setFailure(undefined);
              const result = await api<ProbeStatus>('test_provider', { id: provider.id });
              if (result.verified) setNotice(t('Đã xác minh kết nối.', 'Connection verified.'));
              else setFailure({ id: provider.id, version: provider.configVersion, result });
            })}>{t('Kiểm tra kết nối', 'Test connection')}</Button>
            <Button size="sm" variant="outline" isDisabled={busy || !provider.enabled || !provider.verified || provider.isDefault} onPress={() => void perform(() => api('set_default_provider', { id: provider.id }))}>{t('Đặt mặc định', 'Set default')}</Button>
            <Button size="sm" variant="secondary" isDisabled={busy} onPress={() => void perform(() => api('update_provider', { id: provider.id, input: { enabled: !provider.enabled } }))}>{provider.enabled ? t('Tắt', 'Disable') : t('Bật', 'Enable')}</Button>
            <Button size="sm" variant="danger-soft" isDisabled={busy} onPress={() => { if (confirm(t('Xóa kết nối này?', 'Delete this connection?'))) void perform(() => api('delete_provider', { id: provider.id })); }}>{t('Xóa', 'Delete')}</Button>

          </div>
        </li>)}</ul>
      </>}

  </main>;
}
