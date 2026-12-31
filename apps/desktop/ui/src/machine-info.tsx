import { Button } from '@heroui/react/button';
import { Card } from '@heroui/react/card';
import { useQuery } from '@tanstack/react-query';
import { api } from './bridge';
import { useUI } from './state';
import { Loading, useText } from './ui';

export interface MachineInfo {
  operatingSystem: string | null;
  architecture: string;
  cpuModel: string | null;
  physicalCores: number | null;
  logicalCores: number;
  memoryTotalBytes: number;
  memoryAvailableBytes: number;
  gpus: string[];
  storage: { name: string; totalBytes: number; availableBytes: number } | null;
}

export function MachineInfoCard() {
  const t = useText();
  const locale = useUI(state => state.locale);
  const info = useQuery({
    queryKey: ['machine-info'],
    queryFn: () => api<MachineInfo>('get_machine_info'),
    staleTime: 30_000,
  });
  const data = info.data;
  const unknown = t('Chưa xác định', 'Unavailable');
  const size = (bytes: number) => bytes > 0
    ? new Intl.NumberFormat(locale === 'vi' ? 'vi-VN' : 'en', { maximumFractionDigits: 1 }).format(bytes / 1024 ** 3) + ' GiB'
    : bytes === 0 ? '0 GiB' : '—';

  return <aside aria-labelledby="machine-info-title" className="min-w-0 xl:sticky xl:top-6">
    <Card className="gap-0 border border-separator p-0 shadow-none">
      <Card.Header className="flex-row items-center justify-between gap-2 border-b border-separator px-4 py-3">
        <h2 id="machine-info-title" className="flex items-center gap-2 text-base font-semibold">
          <svg aria-hidden="true" className="size-4 shrink-0 text-muted" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><rect x="3" y="4" width="18" height="13" rx="2" /><path d="M8 21h8m-4-4v4" /></svg>
          {t('Thông tin máy', 'Machine details')}
        </h2>
        <Button size="sm" variant="ghost" className="shrink-0 px-2 text-xs" isPending={info.isFetching} aria-label={t('Làm mới thông tin máy', 'Refresh machine details')} onPress={() => void info.refetch()}>
          {t('Làm mới', 'Refresh')}
        </Button>
      </Card.Header>
      <Card.Content className="px-4 py-1" aria-busy={info.isFetching}>
        {info.isPending && <div className="py-4"><Loading>{t('Đang đọc cấu hình máy…', 'Reading machine details…')}</Loading></div>}
        {info.isError && <p role="alert" className="py-3 text-sm text-muted">{t('Không đọc được thông tin máy. Hãy thử làm mới.', 'Could not read machine details. Try refreshing.')}</p>}
        {data && <dl className="divide-y divide-separator text-sm">
          <div className="grid gap-1 py-3">
            <dt className="text-xs text-muted">{t('Hệ điều hành', 'Operating system')}</dt>
            <dd className="break-words font-medium">{data.operatingSystem ?? unknown}</dd>
            <dd className="text-xs text-muted">{data.architecture}</dd>
          </div>
          <div className="grid gap-1 py-3">
            <dt className="text-xs text-muted">CPU</dt>
            <dd className="break-words font-medium">{data.cpuModel ?? unknown}</dd>
            <dd className="text-xs text-muted">{[
              data.physicalCores ? `${data.physicalCores} ${t('nhân', 'cores')}` : null,
              data.logicalCores ? `${data.logicalCores} ${t('luồng', 'threads')}` : null,
            ].filter(Boolean).join(' · ') || unknown}</dd>
          </div>
          <div className="grid gap-1 py-3">
            <dt className="text-xs text-muted">GPU</dt>
            <dd className="break-words font-medium">{data.gpus.length ? <ul className="grid gap-1">{data.gpus.map(gpu => <li key={gpu}>{gpu}</li>)}</ul> : unknown}</dd>
          </div>
          <div className="grid gap-1 py-3">
            <dt className="text-xs text-muted">RAM</dt>
            <dd className="font-medium tabular-nums">{data.memoryTotalBytes > 0 ? size(data.memoryTotalBytes) : unknown}</dd>
            {data.memoryTotalBytes > 0 && <dd className="text-xs text-muted tabular-nums">{t('Khả dụng', 'Available')} {size(data.memoryAvailableBytes)}</dd>}
          </div>
          <div className="grid gap-1 py-3">
            <dt className="text-xs text-muted">{t('Ổ lưu dữ liệu', 'Data storage')}</dt>
            <dd className="font-medium tabular-nums">{data.storage ? `${size(data.storage.availableBytes)} ${t('trống', 'free')} / ${size(data.storage.totalBytes)}` : unknown}</dd>
            {data.storage && <dd className="break-words text-xs text-muted">{data.storage.name}</dd>}
            <dd className="text-xs text-muted">{t('Nơi lưu dự án và video của Ponta Studio.', 'Stores your Ponta Studio projects and videos.')}</dd>
          </div>
        </dl>}
      </Card.Content>
    </Card>
  </aside>;
}
