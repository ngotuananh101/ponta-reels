import { create } from 'zustand';
export { RequestError } from './bridge';

export interface Project { id: string; name: string; currentRevisionId: string }
export interface Revision { id: string; createdAt: number; source: string; files: Record<string, string>; assets: Record<string, string>; manifest: { files: { path: string }[] } }
export interface Asset { id: string; name: string; mimeType: string; bytes: number }
export interface Job { jobId: string; projectId: string; revisionId: string; state: string; phase: string | null; sequence: number; errorCode: string | null }
export type Locale = 'vi' | 'en';
interface UI { locale: Locale; localeTo: (locale: Locale) => void; }
function initialLocale(): Locale { try { return localStorage.getItem('ponta-locale') === 'en' ? 'en' : 'vi'; } catch { return 'vi'; } }
export const useUI = create<UI>(set => ({ locale: initialLocale(),
  localeTo: locale => { try { localStorage.setItem('ponta-locale', locale); } catch { /* optional preference */ } set({ locale }); } }));
interface Draft { project: string; base: string; files: Record<string, string>; assets: Record<string, string>; dirty: boolean;
  load: (project: string, revision: Revision) => void; reset: () => void; file: (name: string, text: string) => void; remove: (name: string) => void;
  attach: (path: string, id: string) => void; detach: (path: string) => void }
const emptyDraft = { project: '', base: '', files: {}, assets: {}, dirty: false };
export const useDraft = create<Draft>(set => ({ ...emptyDraft,
  reset: () => set(emptyDraft),
  load: (project, revision) => set({ project, base: revision.id, files: revision.files, assets: revision.assets, dirty: false }),
  file: (name, text) => set(draft => ({ files: { ...draft.files, [name]: text }, dirty: true })),
  remove: name => set(draft => ({ files: Object.fromEntries(Object.entries(draft.files).filter(([path]) => path !== name)), dirty: true })),
  attach: (path, id) => set(draft => ({ assets: { ...draft.assets, [path]: id }, dirty: true })),
  detach: path => set(draft => ({ assets: Object.fromEntries(Object.entries(draft.assets).filter(([key]) => key !== path)), dirty: true })),
}));
