import { readFile } from 'node:fs/promises';
import { database, transaction } from './connection.js';

const url = process.env.DATABASE_URL;
if (!url) throw new Error('DATABASE_URL required');
const { pool } = database(url);
try {
  await transaction(pool, async db => {
    await db.query('SELECT pg_advisory_xact_lock(554190420122)');
    await db.query('CREATE TABLE IF NOT EXISTS studio_migrations (name text PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now())');
    for (const path of ['packages/database/001-studio.sql', 'packages/jobs/001-render.sql']) {
      const found = await db.query('SELECT 1 FROM studio_migrations WHERE name=$1', [path]);
      if (!found.rowCount) {
        await db.query(await readFile(path, 'utf8'));
        await db.query('INSERT INTO studio_migrations(name) VALUES($1)', [path]);
        console.log(`Applied ${path}`);
      }
    }
  });
} finally { await pool.end(); }
