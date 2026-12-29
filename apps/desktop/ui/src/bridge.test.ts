import { afterEach, expect, it } from 'vitest';
import { api, onEvent, setInvoker, setRegistrar, RequestError } from './bridge';
afterEach(() => { setInvoker(); setRegistrar(); });
it('preserves command arguments, rejection codes and field errors', async () => {
  setInvoker(async (name, args) => {
    if (name === 'get_project') return args;
    throw { code: 'INVALID_REQUEST', fields: { model: 'INVALID_MODEL' }, message: 'Bad model' };
  });
  await expect(api('get_project', { id: 'abc' })).resolves.toEqual({ id: 'abc' });
  await expect(api('unknown')).rejects.toBeInstanceOf(RequestError);
  await expect(api('unknown')).rejects.toMatchObject({ code: 'INVALID_REQUEST', fields: { model: 'INVALID_MODEL' } });
});
it('forwards event payload and unregisters the listener', async () => {
  let emit: ((payload: unknown) => void) | undefined;
  setRegistrar(async (_, cb) => { emit = cb; return () => { emit = undefined; }; });
  const seen: unknown[] = [];
  const stop = await onEvent('ai-run-updated', value => seen.push(value));
  emit?.(42); stop(); emit?.(0); expect(seen).toEqual([42]);
});
