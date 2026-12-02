import { z } from 'zod';
import { database, transaction } from '../../packages/database/connection.js';
import { emailSchema, hashPassword } from './auth.js';

const url = process.env.DATABASE_URL;
if (!url) throw new Error('DATABASE_URL is required');
const email = emailSchema.parse(process.env.OWNER_EMAIL);
const password = z.string().min(16).max(512).parse(process.env.OWNER_PASSWORD);
const name = z.string().trim().min(1).max(120).parse(process.env.WORKSPACE_NAME);
const { pool } = database(url);
try {
  const digest = await hashPassword(password);
  await transaction(pool, async client => {
    const { id } = (await client.query<{ id: string }>('INSERT INTO users(email,password_hash) VALUES($1,$2) RETURNING id', [email, digest])).rows[0]!;
    const workspace = (await client.query<{ id: string }>('INSERT INTO workspaces(name,owner_id) VALUES($1,$2) RETURNING id', [name, id])).rows[0]!;
    await client.query("INSERT INTO memberships(workspace_id,user_id,role) VALUES($1,$2,'owner')", [workspace.id, id]);
    await client.query("INSERT INTO audit_events(workspace_id,actor_id,action,target_id) VALUES($1,$2,'workspace.bootstrap',$1)", [workspace.id, id]);
  });
  console.log('Owner and workspace created.');
} finally { await pool.end(); }
