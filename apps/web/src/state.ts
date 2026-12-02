import { create } from 'zustand';
export interface Membership { workspaceId: string; name: string; role: 'owner' | 'editor' | 'viewer' }
export interface Session { user: { id: string; email: string }; memberships: Membership[]; csrfToken: string }
export interface Project { id: string; name: string; currentRevisionId: string; workspaceId: string }
export interface Revision { id: string; createdAt: string; source: string; files: Record<string, string>; assets: Record<string, string> }
export interface Asset { id: string; name: string; mimeType: string; bytes: number }
export interface Job { jobId: string; projectId: string; revisionId: string; state: string; phase: string | null; sequence: number; errorCode: string | null }
export type Locale = 'vi' | 'en';
interface UI { locale: Locale; workspaceId: string; localeTo: (locale: Locale) => void; workspaceTo: (workspaceId: string) => void }
function initialLocale(): Locale { try { return localStorage.getItem('ponta-locale') === 'en' ? 'en' : 'vi'; } catch { return 'vi'; } }
export const useUI = create<UI>(set => ({ locale: initialLocale(), workspaceId: '', workspaceTo: workspaceId => set({ workspaceId }),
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
export class RequestError extends Error { constructor(readonly status: number, readonly code: string, message: string) { super(message); } }
export async function request<T>(path: string, options: RequestInit & { json?: unknown; token?: string; workspace?: string } = {}): Promise<T> {
  const { json, token, workspace, ...init } = options;
  const headers = new Headers(init.headers);
  if (json !== undefined) { headers.set('content-type', 'application/json'); init.body = JSON.stringify(json); }
  if (token) headers.set('x-csrf-token', token);
  if (workspace) headers.set('x-workspace-id', workspace);
  const response = await fetch(`/api/v1${path}`, { ...init, headers, credentials: 'same-origin' });
  if (!response.ok) {
    const responseBody = await response.json().catch(() => ({})) as { error?: { code?: string; message?: string } };
    throw new RequestError(response.status, responseBody.error?.code ?? 'NETWORK', responseBody.error?.message ?? `Request failed (${response.status})`);
  }
  if (response.status === 204) return undefined as T;
  return response.json() as Promise<T>;
}