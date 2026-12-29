import { Breadcrumbs } from '@heroui/react/breadcrumbs';
import { Button } from '@heroui/react/button';
import { api, onEvent } from './bridge';

import { useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { HashRouter, Link, NavLink, Navigate, Route, Routes, useLocation, useParams } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { useDraft, useUI } from './state';

import { StudioMark, useText } from './ui';

import { Assets, Overview, Projects, Renders } from './workspace';
import { Editor } from './editor';
import { ProviderSettingsPage } from './provider-settings';
import './style.css';

const queries = new QueryClient({ defaultOptions: { queries: { networkMode: 'always', retry: false, refetchOnWindowFocus: false } } });

const navigation = [
  { path: '/overview', vi: 'Tổng quan', en: 'Overview', icon: 'M3 10 12 3l9 7v10h-6v-6H9v6H3z' },
  { path: '/projects', vi: 'Dự án', en: 'Projects', icon: 'M3 7h7l2 2h9v11H3z' },
  { path: '/assets', vi: 'Tài nguyên', en: 'Assets', icon: 'M3 4h18v16H3zm0 13 5-5 3 3 4-5 6 6' },
  { path: '/renders', vi: 'Render', en: 'Render', icon: 'M3 4h18v16H3zm7 4 6 4-6 4z' },
  { path: '/settings/providers', vi: 'Kết nối AI', en: 'AI connections', icon: 'M12 2v5m0 10v5M2 12h5m10 0h5M12 7l5 5-5 5-5-5z' },
] as const;

function EditorRoute({ canLeave }: { canLeave: () => boolean }) {
  const { id } = useParams();
  return id ? <Editor key={id} id={id} canLeave={canLeave} /> : <Navigate to="/projects" replace />;
}

function App() {
  const t = useText();
  const { locale, localeTo } = useUI();

  const location = useLocation();

  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  useEffect(() => {
    const listeners = [
      onEvent('ai-run-updated', () => void queries.invalidateQueries({ queryKey: ['ai-runs'] })),
      onEvent('render-job-updated', () => void queries.invalidateQueries({ queryKey: ['jobs'] })),
      onEvent('close-requested', () => {
        const vi = useUI.getState().locale === 'vi';
        const stop = confirm(vi ? 'Thoát và hủy các tác vụ đang chạy?' : 'Quit and cancel active jobs?');
        void api(stop ? 'confirm_quit' : 'cancel_quit');
      }),
    ];
    return () => listeners.forEach(listener => void listener.then(stop => stop()));
  }, []);

  const isEditor = /^\/projects\/[^/]+\/editor$/.test(location.pathname);
  const section = navigation.find(item => item.path === location.pathname) ?? navigation[1];

  useEffect(() => { document.documentElement.lang = locale === 'vi' ? 'vi-VN' : 'en'; }, [locale]);

  function canLeaveEditor() {
    return !isEditor || !useDraft.getState().dirty || confirm(t('Rời dự án mà không lưu?', 'Leave without saving?'));
  }

  const localeButton = <Button size="sm" variant="outline" onPress={() => localeTo(locale === 'vi' ? 'en' : 'vi')}>{locale === 'vi' ? 'EN' : 'VI'}</Button>;

  const sidebarColumns = sidebarCollapsed ? 'md:grid-cols-[4rem_minmax(0,1fr)]'
    : isEditor ? 'md:grid-cols-[12.5rem_minmax(0,1fr)] xl:grid-cols-[14.5rem_minmax(0,1fr)]' : 'md:grid-cols-[13rem_minmax(0,1fr)]';
  const workspaceLabel = t('Trên máy này', 'On this device');
  const sidebarToggle = sidebarCollapsed ? t('Mở rộng thanh bên', 'Expand sidebar') : t('Thu gọn thanh bên', 'Collapse sidebar');
  return <div className={`min-h-svh md:grid ${sidebarColumns}`}>
    <a className="sr-only focus:not-sr-only focus:absolute focus:z-30 focus:bg-surface focus:p-3" href="#main-content">{t('Đến nội dung chính', 'Skip to main content')}</a>
    <aside aria-label={t('Thanh bên ứng dụng', 'App sidebar')} className={`flex min-w-0 border-b border-separator bg-surface py-3 md:sticky md:top-0 md:h-svh md:flex-col md:overflow-y-auto md:border-r md:border-b-0 md:py-5 ${sidebarCollapsed ? 'items-center gap-2 px-2 md:gap-4' : 'flex-col gap-3 px-4 md:gap-7'}`}>
      <div className={`flex items-center gap-1 ${sidebarCollapsed ? 'md:flex-col' : 'justify-between'}`}>
        <Link to="/projects" aria-label="Ponta Studio" className="flex min-w-0 items-center gap-2.5 font-semibold tracking-tight" onClick={event => { if (!canLeaveEditor()) event.preventDefault(); }}><StudioMark />{!sidebarCollapsed && <span className="truncate">Ponta Studio</span>}</Link>
        <Button size="sm" variant="ghost" isIconOnly className="shrink-0 rounded-md text-muted" aria-label={sidebarToggle} aria-controls="app-navigation" aria-expanded={!sidebarCollapsed} onPress={() => setSidebarCollapsed(value => !value)}>
          <svg aria-hidden="true" className="size-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round"><path d="M3 5h18v14H3zM9 5v14"/><path d={sidebarCollapsed ? 'm13 9 3 3-3 3' : 'm16 9-3 3 3 3'} /></svg>
        </Button>
      </div>
      <nav id="app-navigation" aria-label={t('Điều hướng chính', 'Main navigation')}>
        {!sidebarCollapsed && <p className="mb-2 hidden pl-2 text-xs font-medium tracking-wider text-muted uppercase md:block">{workspaceLabel}</p>}
        <div className={sidebarCollapsed ? 'flex flex-wrap gap-1 md:flex-col' : 'grid grid-cols-2 gap-1 md:grid-cols-1'}>
          {navigation.map(item => <NavLink key={item.path} to={item.path} end={item.path === '/overview'} aria-label={t(item.vi, item.en)} title={sidebarCollapsed ? t(item.vi, item.en) : undefined}
            onClick={event => { if (!canLeaveEditor()) event.preventDefault(); }}
            className={({ isActive }) => `flex items-center gap-2 rounded-md text-sm font-medium ${sidebarCollapsed ? 'size-9 justify-center' : 'px-2.5 py-2'} ${isActive ? 'bg-accent-soft text-accent-soft-foreground' : 'text-muted hover:bg-default hover:text-foreground'}`}>
            <svg aria-hidden="true" className="size-4 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinejoin="round"><path d={item.icon} /></svg>
            {!sidebarCollapsed && t(item.vi, item.en)}
          </NavLink>)}
        </div>
      </nav>
    </aside>
    <div className="min-w-0">
      <header className={`flex flex-wrap items-center justify-between gap-2 border-b border-separator bg-surface px-4 py-2 lg:px-6 ${isEditor ? 'min-h-16' : 'min-h-14'}`}>
        <Breadcrumbs aria-label={t('Đường dẫn trang', 'Breadcrumb')}>
          <Breadcrumbs.Item>{t('Trên máy này', 'On this device')}</Breadcrumbs.Item>
          <Breadcrumbs.Item>{t(section.vi, section.en)}</Breadcrumbs.Item>
          {isEditor && <Breadcrumbs.Item>{t('Biên tập', 'Editor')}</Breadcrumbs.Item>}
        </Breadcrumbs>
        {localeButton}
      </header>
      <Routes>
        <Route path="/overview" element={<Overview />} />
        <Route path="/projects" element={<Projects />} />
        <Route path="/projects/:id/editor" element={<EditorRoute canLeave={canLeaveEditor} />} />
        <Route path="/assets" element={<Assets />} />
        <Route path="/renders" element={<Renders />} />
        <Route path="/settings/providers" element={<ProviderSettingsPage />} />
        <Route path="*" element={<Navigate to="/projects" replace />} />
      </Routes>
    </div>
  </div>;
}

createRoot(document.getElementById('root')!).render(<QueryClientProvider client={queries}><HashRouter><App /></HashRouter></QueryClientProvider>);
