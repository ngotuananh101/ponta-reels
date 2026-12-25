use crate::error::{AppError, AppResult};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MIGRATION_001: &str = include_str!("../migrations/001_init.sql");

const MIGRATION_VERSION_001: i64 = 1;

fn db_error(_err: rusqlite::Error) -> AppError {
    AppError::new("INTERNAL", "Database error")
}

impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        db_error(err)
    }
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn open_db(path: &Path) -> AppResult<Connection> {
    let mut conn = Connection::open(path).map_err(db_error)?;
    configure(&conn)?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> AppResult<()> {
    conn.busy_timeout(Duration::from_secs(5)).map_err(db_error)?;
    conn.pragma_update(None, "journal_mode", "WAL").map_err(db_error)?;
    conn.pragma_update(None, "foreign_keys", "ON").map_err(db_error)?;
    conn.pragma_update(None, "synchronous", "NORMAL").map_err(db_error)?;
    Ok(())
}

pub fn migrate(conn: &mut Connection) -> AppResult<()> {
    let tx = conn.transaction().map_err(db_error)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (\
           version INTEGER PRIMARY KEY,\
           applied_at INTEGER\
         )",
    )
    .map_err(db_error)?;
    let applied: Option<i64> = tx
        .query_row(
            "SELECT version FROM schema_migrations WHERE version = ?1",
            params![MIGRATION_VERSION_001],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if applied.is_none() {
        tx.execute_batch(MIGRATION_001).map_err(db_error)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            params![MIGRATION_VERSION_001, now_ms()],
        )
        .map_err(db_error)?;
    }
    tx.commit().map_err(db_error)
}

pub fn recover_interrupted(conn: &Connection, now_ms: i64) -> AppResult<()> {
    conn.execute_batch("BEGIN IMMEDIATE").map_err(db_error)?;
    let result = (|| -> AppResult<()> {
        conn.execute(
            "UPDATE ai_runs SET state = 'failed', phase = 'done', error_code = 'INTERRUPTED', finished_at = ?1 \
             WHERE state IN ('running', 'cancelling')",
            params![now_ms],
        )
        .map_err(db_error)?;
        conn.execute(
            "UPDATE render_jobs SET state = 'failed', phase = 'done', error_code = 'INTERRUPTED', finished_at = ?1 \
             WHERE state IN ('running', 'cancelling')",
            params![now_ms],
        )
        .map_err(db_error)?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT").map_err(db_error),
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

#[derive(Clone)]
pub struct Db(pub Arc<Mutex<Connection>>);

impl Db {
    pub fn new(conn: Connection) -> Self {
        let _ = configure(&conn);
        Self(Arc::new(Mutex::new(conn)))
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut Connection) -> AppResult<T>) -> AppResult<T> {
        let mut conn = self
            .0
            .lock()
            .map_err(|_| AppError::new("INTERNAL", "Database error"))?;
        f(&mut conn)
    }
}

pub fn get_setting(conn: &Connection, key: &str) -> AppResult<Option<String>> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(db_error)
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> AppResult<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(db_error)?;
    Ok(())
}

pub fn software_rendering_only(conn: &Connection) -> AppResult<bool> {
    Ok(get_setting(conn, "software_rendering_only")?.as_deref() == Some("1"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::ErrorCode;
    use serde_json::json;

    fn open_temp() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_db(&dir.path().join("ponta-studio.sqlite")).unwrap();
        (dir, conn)
    }

    fn pragma_string(conn: &Connection, name: &str) -> String {
        conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get::<_, String>(0))
            .unwrap()
            .to_lowercase()
    }

    fn is_constraint_violation(err: rusqlite::Error) -> bool {
        matches!(
            err,
            rusqlite::Error::SqliteFailure(e, _) if e.code == ErrorCode::ConstraintViolation
        )
    }

    fn exec_err(conn: &Connection, sql: &str) -> rusqlite::Error {
        match conn.execute_batch(sql) {
            Err(err) => err,
            Ok(()) => panic!("statement should fail: {sql}"),
        }
    }

    fn insert_provider(conn: &Connection, id: &str, kind: &str, base_url: Option<&str>, auth_header: &str) {
        conn.execute(
            "INSERT INTO providers (id, kind, label, model, base_url, auth_header, sealed_secret, created_at, updated_at) \
             VALUES (?1, ?2, 'label', 'claude-sonnet-4-5', ?3, ?4, 'v1.sealed', 1, 1)",
            params![id, kind, base_url, auth_header],
        )
        .unwrap();
    }

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |_| Ok(()),
        )
        .optional()
        .unwrap()
        .is_some()
    }

    fn insert_ai_run(conn: &Connection, id: &str, project: &str, state: &str, key: &str) -> Result<usize, rusqlite::Error> {
        ensure_project(conn, project);
        conn.execute(
            "INSERT INTO ai_runs (id, project_id, base_revision_id, prompt, idempotency_key, request_hash, state, created_at) \
             VALUES (?1, ?2, 'rev', 'hello', ?3, 'hash', ?4, 1)",
            params![id, project, key, state],
        )
    }

    fn insert_render_job(conn: &Connection, id: &str, project: &str, state: &str, key: &str) -> Result<usize, rusqlite::Error> {
        ensure_project(conn, project);
        conn.execute(
            "INSERT INTO render_jobs (id, project_id, revision_id, idempotency_key, request_hash, parameters, state, created_at, updated_at) \
             VALUES (?1, ?2, 'rev', ?3, 'hash', '{}', ?4, 1, 1)",
            params![id, project, key, state],
        )
    }

    #[test]
    fn open_db_enables_wal_foreign_keys_and_sets_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("ponta-studio.sqlite");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(!path.exists());
        let conn = open_db(&path).unwrap();
        assert!(path.exists());
        assert_eq!(pragma_string(&conn, "journal_mode"), "wal");
        assert_eq!(conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        let busy_timeout: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        assert_eq!(busy_timeout, 5000);
    }

    #[test]
    fn migrate_twice_is_a_noop_and_records_version_one() {
        let (_dir, mut conn) = open_temp();
        let first_applied: i64 = conn
            .query_row("SELECT applied_at FROM schema_migrations WHERE version = 1", [], |r| r.get(0))
            .unwrap();
        migrate(&mut conn).unwrap();
        migrate(&mut conn).unwrap();
        let count: i64 = conn
            .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let applied: i64 = conn
            .query_row("SELECT applied_at FROM schema_migrations WHERE version = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(applied, first_applied);
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let expected = [
            "ai_candidates", "ai_runs", "assets", "projects", "provider_default", "providers",
            "render_jobs", "revision_assets", "revisions", "schema_migrations", "settings",
        ];
        for table in expected {
            assert!(table_exists(&conn, table), "missing table {table}");
            assert!(tables.iter().any(|t| t == table), "missing table {table}");
        }
    }

    #[test]
    fn providers_check_constraints_match_rules() {
        let (_dir, conn) = open_temp();
        insert_provider(&conn, "p-claude", "claude_api", None, "x-api-key");
        insert_provider(&conn, "p-gateway", "anthropic_gateway", Some("https://gateway.example.com"), "x-api-key");
        insert_provider(&conn, "p-bearer", "anthropic_gateway", Some("https://gateway.example.com"), "bearer");

        let raw_provider = |id: &str, kind: &str, base_url: Option<&str>, auth: &str, enabled: i64, verified: Option<i64>| {
            conn.execute(
                "INSERT INTO providers (id, kind, label, model, base_url, auth_header, sealed_secret, enabled, verified_version, created_at, updated_at) \
                 VALUES (?1, ?2, 'l', 'm', ?3, ?4, 's', ?5, ?6, 1, 1)",
                params![id, kind, base_url, auth, enabled, verified],
            )
        };
        assert!(is_constraint_violation(raw_provider("bad1", "claude_api", Some("https://gateway.example.com"), "x-api-key", 1, None).unwrap_err()));
        assert!(is_constraint_violation(raw_provider("bad2", "claude_api", None, "bearer", 1, None).unwrap_err()));
        assert!(is_constraint_violation(raw_provider("bad3", "anthropic_gateway", None, "x-api-key", 1, None).unwrap_err()));
        assert!(is_constraint_violation(raw_provider("bad4", "unknown", None, "x-api-key", 1, None).unwrap_err()));
        assert!(is_constraint_violation(raw_provider("bad5", "claude_api", None, "x-api-key", 0, Some(1)).unwrap_err()));
        assert!(is_constraint_violation(raw_provider("bad6", "claude_api", None, "bogus", 1, None).unwrap_err()));
        raw_provider("ok-verified", "claude_api", None, "x-api-key", 1, Some(1)).unwrap();
        raw_provider("disabled", "claude_api", None, "x-api-key", 0, Some(1)).unwrap_err();
        // provider_default is a single row keyed by id = 1
        conn.execute("INSERT INTO provider_default (id, provider_id) VALUES (1, 'p-claude')", []).unwrap();
        assert!(is_constraint_violation(exec_err(
            &conn,
            "INSERT INTO provider_default (id, provider_id) VALUES (2, 'p-claude')",
        )));
        assert!(is_constraint_violation(exec_err(
            &conn,
            "INSERT INTO provider_default (id, provider_id) VALUES (9, 'missing-provider')",
        )));
    }

    fn ensure_project(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT OR IGNORE INTO projects (id, name, created_at, updated_at) VALUES (?1, ?1, 1, 1)",
            params![id],
        )
        .unwrap();
    }

    fn ai_run_with_prompt(conn: &Connection, id: &str, key: &str, prompt: &str) -> Result<usize, rusqlite::Error> {
        ensure_project(conn, "p1");
        conn.execute(
            "INSERT INTO ai_runs (id, project_id, base_revision_id, prompt, idempotency_key, request_hash, state, created_at) \
             VALUES (?1, 'p1', 'rev', ?2, ?3, 'hash', 'queued', 1)",
            params![id, prompt, key],
        )
    }

    #[test]
    fn ai_runs_prompt_length_bounds_are_enforced_in_bytes() {
        let (_dir, conn) = open_temp();
        assert!(ai_run_with_prompt(&conn, "r0", "k0", "").is_err());
        let ok_8192 = "a".repeat(8192);
        ai_run_with_prompt(&conn, "r1", "k1", &ok_8192).unwrap();
        conn.execute("UPDATE ai_runs SET state = 'succeeded' WHERE id = 'r1'", []).unwrap();
        let too_long = "a".repeat(8193);
        assert!(ai_run_with_prompt(&conn, "r2", "k2", &too_long).is_err());
        // 2731 three-byte chars = 8193 bytes, would pass a char-count check but not a byte check
        let multibyte_8193 = "€".repeat(2731);
        assert_eq!(multibyte_8193.len(), 8193);
        assert!(is_constraint_violation(
            ai_run_with_prompt(&conn, "r3", "k3", &multibyte_8193).unwrap_err()
        ));
        // 2730 three-byte chars = 8190 bytes accepted
        let multibyte_8190 = "€".repeat(2730);
        ai_run_with_prompt(&conn, "r4", "k4", &multibyte_8190).unwrap();
    }

    #[test]
    fn ai_runs_idempotency_key_is_unique() {
        let (_dir, conn) = open_temp();
        insert_ai_run(&conn, "r1", "p1", "succeeded", "same-key").unwrap();
        let err = insert_ai_run(&conn, "r2", "p1", "succeeded", "same-key").unwrap_err();
        assert!(is_constraint_violation(err));
    }

    #[test]
    fn ai_runs_allows_only_one_active_run_app_wide() {
        let (_dir, conn) = open_temp();
        for (active_id, active_state) in [("r1", "queued"), ("r1b", "running"), ("r1c", "cancelling")] {
            insert_ai_run(&conn, active_id, "p1", active_state, active_id).unwrap();
            for (id, state) in [("r2", "queued"), ("r3", "running"), ("r4", "cancelling")] {
                let err = insert_ai_run(&conn, id, "p2", state, id).unwrap_err();
                assert!(is_constraint_violation(err), "second active run in state {state} must be rejected");
            }
            conn.execute("DELETE FROM ai_runs WHERE id = ?1", params![active_id]).unwrap();
        }
        insert_ai_run(&conn, "r5", "p2", "running", "k5").unwrap();
        // terminal rows stack up alongside each other and an active row
        insert_ai_run(&conn, "r1done", "p1", "succeeded", "k1done").unwrap();
        insert_ai_run(&conn, "r6", "p1", "failed", "k6").unwrap();
        insert_ai_run(&conn, "r7", "p1", "cancelled", "k7").unwrap();
        let terminal: i64 = conn
            .query_row(
                "SELECT count(*) FROM ai_runs WHERE state IN ('succeeded','failed','cancelled')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(terminal, 3);
    }

    #[test]
    fn renders_jobs_allows_one_active_job_per_project() {
        let (_dir, conn) = open_temp();
        insert_render_job(&conn, "j1", "p1", "queued", "k1").unwrap();
        insert_render_job(&conn, "j2", "p2", "running", "k2").unwrap();
        for (id, state) in [("j3", "running"), ("j4", "cancelling"), ("j4b", "queued")] {
            let err = insert_render_job(&conn, id, "p1", state, id).unwrap_err();
            assert!(is_constraint_violation(err), "second active job in state {state} must be rejected");
        }
        conn.execute("UPDATE render_jobs SET state = 'succeeded' WHERE id = 'j1'", []).unwrap();
        insert_render_job(&conn, "j5", "p1", "running", "k5").unwrap();
        // terminal jobs may repeat on the same project
        insert_render_job(&conn, "j6", "p1", "failed", "k6").unwrap();
        insert_render_job(&conn, "j7", "p2", "cancelled", "k7").unwrap();
        let err = insert_render_job(&conn, "j8", "p2", "failed", "k1").unwrap_err();
        assert!(is_constraint_violation(err));
    }

    #[test]
    fn recover_interrupted_fails_active_runs_and_jobs_but_keeps_queued() {
        let now = 1_700_000_000_000i64;
        for active_state in ["running", "cancelling"] {
            let (_dir, conn) = open_temp();
            insert_ai_run(&conn, "r-active", "p1", active_state, "kr1").unwrap();
            conn.execute("UPDATE ai_runs SET phase = 'editing', started_at = 5 WHERE id = 'r-active'", []).unwrap();
            insert_ai_run(&conn, "r-done", "p1", "succeeded", "kr4").unwrap();

            // render_jobs allows only one active per project, so give each active job its own project
            insert_render_job(&conn, "j-active", "p1", active_state, "kj1").unwrap();
            conn.execute("UPDATE render_jobs SET phase = 'rendering', started_at = 5 WHERE id = 'j-active'", []).unwrap();
            insert_render_job(&conn, "j-done", "p3", "succeeded", "kj4").unwrap();

            recover_interrupted(&conn, now).unwrap();

            let (state, phase, code, finished): (String, String, String, i64) = conn
                .query_row(
                    "SELECT state, phase, error_code, finished_at FROM ai_runs WHERE id = 'r-active'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap();
            assert_eq!(
                (state.as_str(), phase.as_str(), code.as_str(), finished),
                ("failed", "done", "INTERRUPTED", now),
                "ai run state {active_state}"
            );

            let done_run: String = conn
                .query_row("SELECT state FROM ai_runs WHERE id = 'r-done'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(done_run, "succeeded");
            // the failed update freed the app-wide active slot, so a queued run fits now
            insert_ai_run(&conn, "r-queued", "p1", "queued", "kr3").unwrap();
            recover_interrupted(&conn, now + 1).unwrap();
            let queued_run: (String, String, Option<i64>) = conn
                .query_row(
                    "SELECT state, phase, finished_at FROM ai_runs WHERE id = 'r-queued'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(queued_run, ("queued".to_string(), "queued".to_string(), None));

            let (state, phase, code, finished): (String, String, String, i64) = conn
                .query_row(
                    "SELECT state, phase, error_code, finished_at FROM render_jobs WHERE id = 'j-active'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap();
            assert_eq!(
                (state.as_str(), phase.as_str(), code.as_str(), finished),
                ("failed", "done", "INTERRUPTED", now),
                "render job state {active_state}"
            );

            let done_job: String = conn
                .query_row("SELECT state FROM render_jobs WHERE id = 'j-done'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(done_job, "succeeded");
            insert_render_job(&conn, "j-queued", "p1", "queued", "kj3").unwrap();
            recover_interrupted(&conn, now + 1).unwrap();
            let queued_job: (String, String, Option<i64>) = conn
                .query_row(
                    "SELECT state, phase, finished_at FROM render_jobs WHERE id = 'j-queued'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(queued_job, ("queued".to_string(), "queued".to_string(), None));
        }
    }

    #[test]
    fn settings_roundtrip_and_defaults() {
        let (_dir, conn) = open_temp();
        assert_eq!(get_setting(&conn, "software_rendering_only").unwrap(), None);
        assert!(!software_rendering_only(&conn).unwrap());
        assert_eq!(
            get_setting(&conn, "software_rendering_only").unwrap().unwrap_or_else(|| "0".to_string()),
            "0"
        );
        set_setting(&conn, "software_rendering_only", "1").unwrap();
        assert!(software_rendering_only(&conn).unwrap());
        set_setting(&conn, "software_rendering_only", "0").unwrap();
        assert!(!software_rendering_only(&conn).unwrap());
        set_setting(&conn, "other", "value").unwrap();
        assert_eq!(get_setting(&conn, "other").unwrap().as_deref(), Some("value"));
        set_setting(&conn, "other", "updated").unwrap();
        assert_eq!(get_setting(&conn, "other").unwrap().as_deref(), Some("updated"));
    }

    #[test]
    fn db_handle_runs_closure_under_mutex() {
        let (_dir, conn) = open_temp();
        let db = Db::new(conn);
        let cloned = db.clone();
        let before = db.with(|c| get_setting(c, "software_rendering_only")).unwrap();
        assert_eq!(before, None);
        cloned.with(|c| set_setting(c, "software_rendering_only", "1")).unwrap();
        assert!(db.with(|c| software_rendering_only(c)).unwrap());
    }

    #[test]
    fn db_handle_maps_errors_to_internal_code() {
        let (_dir, conn) = open_temp();
        let db = Db::new(conn);
        let err = db
            .with(|c| {
                c.execute("INSERT INTO provider_default (id, provider_id) VALUES (1, 'missing')", [])
                    .map_err(db_error)?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err.code, "INTERNAL");
        assert_eq!(err.message, "Database error");
        assert_eq!(serde_json::to_value(err).unwrap(), json!({"code":"INTERNAL","message":"Database error"}));
    }

    #[test]
    fn schema_supports_minimal_project_revision_graph_and_cascades() {
        let (_dir, conn) = open_temp();
        conn.execute("INSERT INTO projects (id, name, created_at, updated_at) VALUES ('p1', 'Demo', 1, 1)", []).unwrap();
        conn.execute(
            "INSERT INTO revisions (id, project_id, manifest, source, created_at) VALUES ('rev1', 'p1', '{}', 'editor', 2)",
            [],
        )
        .unwrap();
        conn.execute("UPDATE projects SET current_revision_id = 'rev1' WHERE id = 'p1'", []).unwrap();
        assert!(is_constraint_violation(exec_err(
            &conn,
            "INSERT INTO revisions (id, project_id, manifest, source, created_at) VALUES ('rev2', 'p1', '{}', 'bogus', 3)",
        )));
        conn.execute(
            "INSERT INTO assets (id, name, mime_type, sha256, bytes, created_at) VALUES ('a1', 'a.png', 'image/png', 'abc', 3, 4)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO revision_assets (revision_id, asset_id, path) VALUES ('rev1', 'a1', 'assets/a.png')", []).unwrap();
        assert!(is_constraint_violation(exec_err(
            &conn,
            "INSERT INTO revision_assets (revision_id, asset_id, path) VALUES ('rev1', 'missing', 'x')",
        )));
        conn.execute(
            "INSERT INTO ai_runs (id, project_id, base_revision_id, prompt, idempotency_key, request_hash, state, created_at) \
             VALUES ('run1', 'p1', 'rev1', 'edit this', 'k', 'h', 'succeeded', 5)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ai_candidates (id, run_id, manifest, changes, created_at) VALUES ('c1', 'run1', '{}', '[]', 6)",
            [],
        )
        .unwrap();
        // deleting a revision cascades its revision_assets rows; deleting a run cascades its candidates
        conn.execute("DELETE FROM revisions WHERE id = 'rev1'", []).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM revision_assets", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        conn.execute("DELETE FROM ai_runs WHERE id = 'run1'", []).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM ai_candidates", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn render_jobs_columns_and_state_checks_match_contract() {
        let (_dir, conn) = open_temp();
        ensure_project(&conn, "p1");
        ensure_project(&conn, "p2");
        ensure_project(&conn, "p3");
        conn.execute(
            "INSERT INTO render_jobs (id, project_id, revision_id, idempotency_key, request_hash, parameters, created_at, updated_at) \
             VALUES ('j1', 'p1', 'rev1', 'k1', 'h', '{}', 1, 1)",
            [],
        )
        .unwrap();
        let (state, phase, sequence, attempt): (String, String, i64, i64) = conn
            .query_row(
                "SELECT state, phase, sequence, attempt FROM render_jobs WHERE id = 'j1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((state.as_str(), phase.as_str(), sequence, attempt), ("queued", "queued", 0, 1));
        assert!(is_constraint_violation(exec_err(
            &conn,
            "UPDATE render_jobs SET state = 'bogus' WHERE id = 'j1'",
        )));
        assert!(is_constraint_violation(exec_err(
            &conn,
            "UPDATE render_jobs SET phase = 'bogus' WHERE id = 'j1'",
        )));
    }
}
