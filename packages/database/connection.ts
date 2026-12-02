import { drizzle } from 'drizzle-orm/node-postgres';
import { sql } from 'drizzle-orm';
import { Pool } from 'pg';
import type { PoolClient } from 'pg';

export function database(url: string) {
  const pool = new Pool({ connectionString: url, connectionTimeoutMillis: 5000, statement_timeout: 8000, max: 16 });
  pool.on('error', () => console.warn('Database connection interrupted'));
  const orm = drizzle(pool);
  return { pool, ready: () => orm.execute(sql`select 1 from projects limit 1`) };
}
export type Database = ReturnType<typeof database>;
export async function transaction<T>(pool: Pool, fn: (client: PoolClient) => Promise<T>): Promise<T> {
  const client = await pool.connect();
  try {
    await client.query('BEGIN');
    const value = await fn(client);
    await client.query('COMMIT');
    return value;
  } catch (error) { await client.query('ROLLBACK'); throw error; }
  finally { client.release(); }
}