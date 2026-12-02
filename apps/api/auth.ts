import { argon2, randomBytes, timingSafeEqual } from 'node:crypto';
import { promisify } from 'node:util';
import type { FastifyInstance, FastifyReply, FastifyRequest } from 'fastify';
import type { Pool } from 'pg';
import { z } from 'zod';
import { sha256 } from '../../packages/contracts/task.js';

const derive = promisify(argon2);
const derivePassword = (password: string, nonce: Buffer) => derive('argon2id', { message: password, nonce, parallelism: 1, memory: 19_456, passes: 2, tagLength: 32 });
export const emailSchema = z.email().max(254).transform(value => value.toLowerCase());
export async function hashPassword(password: string) {
  const salt = randomBytes(16);
  return `argon2id-v1:${salt.toString('hex')}:${(await derivePassword(password, salt)).toString('hex')}`;
}
async function verifyPassword(password: string, encoded?: string) {
  const [, salt, digest] = (encoded ?? '').split(':');
  const actual = await derivePassword(password, salt ? Buffer.from(salt, 'hex') : Buffer.alloc(16));
  return Boolean(digest && timingSafeEqual(actual, Buffer.from(digest, 'hex')));
}
export class ApiError extends Error { constructor(readonly statusCode: number, readonly code: string, message: string) { super(message); } }
export function fail(status: number, code: string, message: string): never { throw new ApiError(status, code, message); }
export type Role = 'owner' | 'editor' | 'viewer';
interface AuthState { user: { id: string; email: string }; csrfToken: string }

export function registerAuth(app: FastifyInstance, db: Pool, origin: string) {
  const secure = new URL(origin).protocol === 'https:';
  const cookie = secure ? '__Host-ponta-session' : 'ponta-session-dev';
  const ttl = 12 * 3600;
  const cookieOptions = { httpOnly: true, secure, sameSite: 'strict' as const, path: '/' };
  const states = new WeakMap<FastifyRequest, Promise<AuthState>>();
  function session(request: FastifyRequest) {
    let cached = states.get(request);
    if (!cached) {
      cached = (async () => {
        const token = request.cookies[cookie];
        if (!token || !/^[A-Za-z0-9_-]{43}$/.test(token)) fail(401, 'AUTH_REQUIRED', 'Sign in required');
        const user = (await db.query<{ id: string; email: string; csrf_token: string }>(
          `SELECT u.id,u.email,s.csrf_token FROM sessions s JOIN users u ON u.id=s.user_id
           WHERE s.token_hash=$1 AND s.expires_at>now()`, [sha256(token)])).rows[0];
        if (!user) fail(401, 'AUTH_REQUIRED', 'Sign in required');
        return { user: { id: user.id, email: user.email }, csrfToken: user.csrf_token };
      })();
      states.set(request, cached);
    }
    return cached;
  }
  async function summary(state: AuthState) {
    const memberships = (await db.query<{ workspaceId: string; name: string; role: Role }>(`SELECT m.workspace_id AS "workspaceId",w.name,m.role
      FROM memberships m JOIN workspaces w ON w.id=m.workspace_id WHERE m.user_id=$1 ORDER BY w.name,w.id`, [state.user.id])).rows;
    return { ...state, memberships };
  }
  function checkOrigin(request: FastifyRequest) {
    if (request.headers.origin !== origin) fail(403, 'BAD_ORIGIN', 'Request origin is not allowed');
  }
  async function checkCsrf(request: FastifyRequest) {
    checkOrigin(request);
    const { csrfToken } = await session(request);
    const token = request.headers['x-csrf-token'];
    if (typeof token !== 'string' || token.length !== csrfToken.length || !timingSafeEqual(Buffer.from(sha256(token), 'hex'), Buffer.from(sha256(csrfToken), 'hex'))) {
      fail(403, 'CSRF_REQUIRED', 'Missing or invalid request token');
    }
  }
  async function workspace(request: FastifyRequest, write: boolean, id?: string) {
    const { user } = await session(request);
    const workspaceId = z.uuid().parse(id ?? request.headers['x-workspace-id']);
    const membership = (await db.query<{ role: Role }>('SELECT role FROM memberships WHERE workspace_id=$1 AND user_id=$2', [workspaceId, user.id])).rows[0];
    if (!membership) fail(404, 'NOT_FOUND', 'Workspace not found');
    if (write && membership.role === 'viewer') fail(403, 'FORBIDDEN', 'Editor permission required');
    return workspaceId;
  }
  async function logout(request: FastifyRequest, reply: FastifyReply) {
    const token = request.cookies[cookie];
    if (token) await db.query('DELETE FROM sessions WHERE token_hash=$1', [sha256(token)]);
    reply.clearCookie(cookie, cookieOptions);
  }
  app.post('/api/v1/auth/login', { config: { rateLimit: { max: 12, timeWindow: '1 minute' } } }, async (request, reply) => {
    checkOrigin(request);
    const { email, password } = z.strictObject({ email: emailSchema, password: z.string().min(1).max(512) }).parse(request.body);
    const result = (await db.query<{ id: string; email: string; password_hash: string }>('SELECT id,email,password_hash FROM users WHERE email=$1', [email])).rows[0];
    if (!await verifyPassword(password, result?.password_hash) || !result) fail(401, 'INVALID_LOGIN', 'Invalid email or password');
    await logout(request, reply);
    const token = randomBytes(32).toString('base64url');
    const csrfToken = randomBytes(32).toString('base64url');
    await db.query(`INSERT INTO sessions (token_hash,user_id,csrf_token,expires_at) VALUES($1,$2,$3,now()+make_interval(secs=>$4))`, [sha256(token), result.id, csrfToken, ttl]);
    await db.query("INSERT INTO audit_events(actor_id,action) VALUES($1,'login')", [result.id]);
    reply.header('Cache-Control', 'private, no-store').setCookie(cookie, token, { ...cookieOptions, maxAge: ttl });
    return summary({ user: { id: result.id, email: result.email }, csrfToken });
  });
  app.get('/api/v1/auth/me', async request => summary(await session(request)));
  app.post('/api/v1/auth/logout', async (request, reply) => { await checkCsrf(request); await logout(request, reply); return reply.code(204).send(); });
  return { session, workspace, checkCsrf };
}