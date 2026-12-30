import { Alert } from '@heroui/react/alert';
import { Spinner } from '@heroui/react/spinner';
import type { ReactNode } from 'react';
import { RequestError, useUI } from './state';

export function useText(): (vi: string, en: string) => string {
  const locale = useUI(state => state.locale);
  return locale === 'en' ? (_vi, en) => en : vi => vi;
}

export function Problem({ error }: { error: unknown }) {
  const t = useText();
  if (!error) return null;
  const keyUnavailable = error instanceof RequestError && ['KEY_STORE_UNAVAILABLE', 'KEY_STORE_INVALID'].includes(error.code);
  const message = keyUnavailable
    ? t('Không đọc được kho khóa AI. Bạn vẫn có thể biên tập và render trên máy. Mở lại ứng dụng sau khi khôi phục kho khóa. Giữ nguyên các tệp khóa hiện có.',
      'AI key storage could not be read. You can still edit and render locally. Reopen the app after restoring key storage. Keep existing key files intact.')
    : error instanceof RequestError && error.status === 409
    ? t('Dữ liệu đã thay đổi hoặc đang có lệnh render. Thay đổi chưa lưu vẫn được giữ.', 'Data changed or a render is in progress. Unsaved changes were kept.')
    : error instanceof Error ? error.message : t('Không thể hoàn thành yêu cầu.', 'Could not complete the request.');
  return <Alert status="danger" role="alert" className="[overflow-wrap:anywhere]"><Alert.Indicator /><Alert.Content>
    <Alert.Title>{t('Không thể hoàn thành', 'Could not complete')}</Alert.Title>
    <Alert.Description>{message}</Alert.Description>
  </Alert.Content></Alert>;
}

export function Loading({ children }: { children: ReactNode }) {
  return <p className="flex items-center gap-2 text-sm text-muted" role="status"><Spinner size="sm" aria-hidden="true" />{children}</p>;
}

export function PageIntro({ label, title, children }: { label: string; title: string; children?: ReactNode }) {
  return <header className="grid gap-1.5">
    <p className="text-xs font-semibold tracking-widest text-accent uppercase">{label}</p>
    <h1 className="text-2xl font-semibold tracking-tight sm:text-3xl">{title}</h1>
    {children && <p className="max-w-prose text-sm leading-relaxed text-muted">{children}</p>}
  </header>;
}

export function StudioMark() {
  return <svg aria-hidden="true" className="size-8 shrink-0 text-accent" viewBox="0 0 32 32" fill="none">
    <rect width="32" height="32" rx="9" fill="currentColor" />
    <path d="M9 11.5h14v11H9zM9 15h14m-9.5-3.5 2-3.5m3 3.5 2-3.5M9 11.5 11 8h12" stroke="var(--accent-foreground)" strokeWidth="1.45" strokeLinecap="round" strokeLinejoin="round" />
  </svg>;
}
