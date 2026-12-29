import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export class RequestError extends Error {
  constructor(readonly code: string, message: string, readonly fields?: Record<string, string>, readonly status = 0) { super(message); }
}
type Args = Record<string, unknown>;
type Invoker = (command: string, args: Args) => Promise<unknown>;
type EventName = 'ai-run-updated' | 'render-job-updated' | 'render-progress' | 'close-requested';
type Registrar = (name: EventName, cb: (payload: unknown) => void) => Promise<() => void>;
let invoker: Invoker | undefined;
let registrar: Registrar | undefined;
export function setInvoker(fn?: Invoker) { invoker = fn; }
export function setRegistrar(fn?: Registrar) { registrar = fn; }
function native() { return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window; }
export async function api<T>(command: string, args: Args = {}): Promise<T> {
  try {
    if (invoker) return await invoker(command, args) as T;
    if (native()) return await invoke<T>(command, args);
    if (import.meta.env.DEV) return (await import('./mock')).mock(command, args) as T;
    throw new RequestError('NO_RUNTIME', 'Ponta Studio requires the desktop runtime.');
  } catch (error) {
    if (error instanceof RequestError) throw error;
    const e = error as Partial<RequestError> | null;
    const status = e?.code === 'NOT_FOUND' ? 404 : ['STALE_REVISION', 'PROJECT_BUSY', 'CONFLICT'].includes(e?.code ?? '') ? 409 : 0;
    throw new RequestError(e?.code ?? 'INTERNAL', e?.message ?? 'Desktop command failed', e?.fields, status);
  }
}
export async function onEvent(name: EventName, cb: (payload: unknown) => void) {
  if (registrar) return registrar(name, cb);
  if (!native() && import.meta.env.DEV) return () => {};
  return listen(name, event => cb(event.payload));
}
export function previewUrl(path: string) { return new URL(path, import.meta.env.VITE_PREVIEW_ORIGIN || undefined).href; }
