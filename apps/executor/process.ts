import { spawn } from 'node:child_process';

export function run(binary: string, args: string[], options: { cwd: string; env: NodeJS.ProcessEnv; signal: AbortSignal }): Promise<string> {
  options.signal.throwIfAborted();
  return new Promise((resolve, reject) => {
    const child = spawn(binary, args, { cwd: options.cwd, env: options.env, shell: false, detached: true, stdio: ['ignore', 'pipe', 'pipe'] });
    const output: Buffer[] = [];
    let total = 0;
    let failure: Error | undefined;
    const kill = () => {
      if (child.pid) {
        try { process.kill(-child.pid, 'SIGKILL'); }
        catch (error) { if ((error as NodeJS.ErrnoException).code !== 'ESRCH') failure = Error('Could not stop tool process group'); }
      }
    };
    const abort = () => { failure = Error('Tool interrupted'); kill(); };
    options.signal.addEventListener('abort', abort, { once: true });
    if (options.signal.aborted) abort();
    (['stdout', 'stderr'] as const).forEach((stream) => child[stream].on('data', (chunk: Buffer) => {
      total += chunk.length;
      if (total > 2 * 1024 * 1024) { failure = Error('Tool output limit exceeded'); kill(); }
      else if (stream === 'stdout') output.push(chunk);
    }));
    child.once('error', () => { failure = Error('Could not start media tool'); });
    child.once('exit', kill);
    child.once('close', code => {
      options.signal.removeEventListener('abort', abort);
      if (failure || code !== 0) reject(failure ?? Error(`Media tool failed (${code})`));
      else resolve(Buffer.concat(output).toString('utf8'));
    });
  });
}
