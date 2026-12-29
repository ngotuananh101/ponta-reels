import { useEffect } from 'react';
import { Button } from '@heroui/react/button';
import { Card } from '@heroui/react/card';
import { Chip } from '@heroui/react/chip';
import { useQuery } from '@tanstack/react-query';
import { api, previewUrl } from './bridge';
import { Loading, Problem, useText } from './ui';

export function SavedPreview({ projectId, revisionId, basic }: { projectId: string; revisionId: string; basic: boolean }) {
  const t = useText();
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['preview', projectId, revisionId],
    queryFn: () => api<{ url: string }>('preview_revision', { projectId, revisionId }),
    refetchInterval: 14 * 60_000,

    gcTime: 0,
    refetchOnReconnect: false,
  });
  useEffect(() => () => { if (data?.url) void api('revoke_preview', { url: data.url }); }, [data?.url]);
  const playerSize = `aspect-[16/10] min-h-44 w-full ${basic ? '' : 'lg:max-h-[clamp(11rem,32svh,21rem)]'}`;
  return <section aria-labelledby="preview-heading" className={basic
    ? 'flex min-h-75 min-w-0 flex-col justify-center border-t border-separator bg-background p-4 lg:border-t-0 xl:p-6'
    : 'min-w-0 border-t border-separator bg-surface-secondary px-4 py-3 lg:col-start-2 lg:row-start-2'}>
    {/* Changing HeroUI's Card variant changes the provider tree and would remount the iframe. */}
    <Card variant="transparent" className={`mx-auto w-full min-w-0 gap-2.5 rounded-lg p-0 shadow-none ${basic ? 'max-w-[54rem]' : ''}`}>
      <Card.Header className="flex-row flex-wrap items-center justify-between gap-2">
        <h2 id="preview-heading" className="text-xs font-semibold">{t('Xem trước video', 'Video preview')}</h2>
        <Chip className="rounded-md" size="sm" variant="soft">{t('Bản đã lưu', 'Saved revision')}</Chip>
      </Card.Header>
      <Card.Content className="overflow-hidden rounded-lg border border-separator bg-[#0a0c0e]">
        {data && !error ? <iframe className={`block border-0 ${playerSize}`} title={t('Bản xem trước HyperFrames', 'HyperFrames preview')} sandbox="allow-scripts allow-same-origin" referrerPolicy="no-referrer" src={previewUrl(data.url)} />
          : <div className={`grid items-center p-3 ${playerSize}`}>
            {error ? <Problem error={error} /> : <Loading>{t('Đang tải bản đã lưu…', 'Loading saved revision…')}</Loading>}
          </div>}
      </Card.Content>
      <Card.Footer className={basic ? 'flex flex-wrap items-center justify-center gap-x-2 gap-y-0.5' : 'flex flex-wrap items-center justify-between gap-2'}>
        {basic ? <p className="text-center text-xs leading-relaxed text-muted">{t('Bản xem trước cập nhật sau khi lưu hoặc khôi phục phiên bản.', 'The preview updates when a revision is saved or restored.')}</p>
          : <code className="text-xs text-muted" title={revisionId}>#{revisionId.slice(0, 8)}</code>}
        <Button className="rounded-md" size="sm" variant="ghost" isPending={isFetching} onPress={() => void refetch()}>
          {error ? t('Thử lại xem trước', 'Retry preview') : t('Làm mới xem trước', 'Refresh preview')}
        </Button>
      </Card.Footer>
    </Card>
  </section>;
}
