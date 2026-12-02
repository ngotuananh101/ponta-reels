import { tmpdir } from 'node:os';
import { expect, it } from 'vitest';
import { run } from './process.js';

it('returns actual child output without inheriting the caller environment', async () => {
  const result = await run(process.execPath, ['-p', 'JSON.stringify([process.env.HOME, process.env.PONTA_TEST_SECRET])'], {
    cwd: tmpdir(), env: { HOME: '/tmp' }, signal: AbortSignal.timeout(3000),
  });
  expect(JSON.parse(result)).toEqual(['/tmp', null]);
});

it('interrupts a running process and bounds captured bytes', async () => {
  await expect(run(process.execPath, ['-e', 'setInterval(() => {}, 500)'], {
    cwd: tmpdir(), env: {}, signal: AbortSignal.timeout(150),
  })).rejects.toThrow('interrupted');
  await expect(run(process.execPath, ['-e', 'process.stdout.write("x".repeat(3000000))'], {
    cwd: tmpdir(), env: {}, signal: AbortSignal.timeout(3000),
  })).rejects.toThrow('output limit');
});
