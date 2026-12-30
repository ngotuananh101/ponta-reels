use super::{
    probe::{
        failure_parts, run_probe_with_deadline, sanitize_status, ProbeRunner, ProbeSnapshot,
        CANCEL_GRACE, PROBE_DEADLINE,
    },
    secrets::{open_secret, seal_secret, SecretKey},
};
use crate::contracts::{
    validate_label, validate_model, validate_secret, AuthHeader,
    CreateProvider, ProbeStatus, ProviderChoice, ProviderKind, ProviderPatch, ProviderSettings,
    CLAUDE_ORIGIN,
};
use crate::db::{new_id, now_ms, Db};
use crate::error::{AppError, AppResult};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

/// Provider CRUD, versioning rules, and probe orchestration.
pub struct ProviderService {
    db: Db,
    key: AppResult<SecretKey>,
    probe_lock: Arc<Mutex<()>>,
    worker: Arc<dyn ProbeRunner>,
    probe_deadline: Duration,
    probe_grace: Duration,
}

struct ProviderRow {
    id: String,
    kind: ProviderKind,
    label: String,
    model: String,
    base_url: Option<String>,
    auth_header: AuthHeader,
    sealed_secret: String,
    enabled: bool,
    config_version: i64,
    verified_version: Option<i64>,
    last_test_code: Option<String>,
    is_default: bool,
}

impl ProviderRow {
    fn ready(&self) -> bool {
        self.enabled && self.verified_version == Some(self.config_version)
    }

    fn recipient(&self) -> String {
        self.base_url
            .clone()
            .unwrap_or_else(|| CLAUDE_ORIGIN.to_owned())
    }

    fn choice(&self) -> ProviderChoice {
        ProviderChoice {
            id: self.id.clone(),
            config_version: self.config_version,
            label: self.label.clone(),
            kind: self.kind,
            model: self.model.clone(),
            recipient: self.recipient(),
            is_default: self.is_default,
        }
    }

    fn settings(&self) -> ProviderSettings {
        ProviderSettings {
            id: self.id.clone(),
            config_version: self.config_version,
            label: self.label.clone(),
            kind: self.kind,
            model: self.model.clone(),
            recipient: self.recipient(),
            is_default: self.is_default,
            enabled: self.enabled,
            verified: self.ready(),
            has_secret: true,
            base_url: self.base_url.clone(),
            auth_header: self.auth_header,
            last_test_code: self.last_test_code.clone(),
        }
    }
}

fn not_found() -> AppError {
    AppError::new("NOT_FOUND", "Connection not found")
}

fn invalid_field(field: &str, code: &str) -> AppError {
    AppError::field(
        "INVALID_REQUEST",
        "Invalid connection settings",
        field,
        code,
    )
}

fn replace_credential() -> AppError {
    AppError::field(
        "REPLACE_CREDENTIAL",
        "A new credential is required for this connection change",
        "secret",
        "REPLACE_CREDENTIAL",
    )
}

fn provider_not_ready() -> AppError {
    AppError::new("PROVIDER_NOT_READY", "Verify an enabled connection first")
}

fn provider_changed() -> AppError {
    AppError::new("PROVIDER_CHANGED", "Connection changed; reload before editing")
}

fn probe_busy() -> AppError {
    AppError::new(
        "PROBE_BUSY",
        "Another provider verification is already running",
    )
}

fn kind_str(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::ClaudeApi => "claude_api",
        ProviderKind::AnthropicGateway => "anthropic_gateway",
    }
}

fn parse_kind(raw: &str) -> rusqlite::Result<ProviderKind> {
    match raw {
        "claude_api" => Ok(ProviderKind::ClaudeApi),
        "anthropic_gateway" => Ok(ProviderKind::AnthropicGateway),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn parse_auth(raw: &str) -> rusqlite::Result<AuthHeader> {
    match raw {
        "x-api-key" => Ok(AuthHeader::XApiKey),
        "bearer" => Ok(AuthHeader::Bearer),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn auth_str(auth: AuthHeader) -> &'static str {
    match auth {
        AuthHeader::XApiKey => "x-api-key",
        AuthHeader::Bearer => "bearer",
    }
}

const SELECT_PROVIDER: &str = "SELECT p.id,p.kind,p.label,p.model,p.base_url,p.auth_header,p.sealed_secret,\
p.enabled,p.config_version,p.verified_version,p.last_test_code,\
EXISTS(SELECT 1 FROM provider_default d WHERE d.id=1 AND d.provider_id=p.id) \
FROM providers p";

fn provider_row(row: &Row<'_>) -> rusqlite::Result<ProviderRow> {
    Ok(ProviderRow {
        id: row.get(0)?,
        kind: parse_kind(&row.get::<_, String>(1)?)?,
        label: row.get(2)?,
        model: row.get(3)?,
        base_url: row.get(4)?,
        auth_header: parse_auth(&row.get::<_, String>(5)?)?,
        sealed_secret: row.get(6)?,
        enabled: row.get::<_, i64>(7)? != 0,
        config_version: row.get(8)?,
        verified_version: row.get(9)?,
        last_test_code: row.get(10)?,
        is_default: row.get::<_, i64>(11)? != 0,
    })
}

fn read_provider_opt(conn: &Connection, id: &str) -> AppResult<Option<ProviderRow>> {
    Ok(conn
        .query_row(
            &format!("{SELECT_PROVIDER} WHERE p.id=?1"),
            [id],
            provider_row,
        )
        .optional()?)
}

fn read_provider(conn: &Connection, id: &str) -> AppResult<ProviderRow> {
    read_provider_opt(conn, id)?.ok_or_else(not_found)
}

fn list_rows(conn: &Connection, only_ready: bool) -> AppResult<Vec<ProviderRow>> {
    let filter = if only_ready {
        "WHERE p.enabled=1 AND p.verified_version=p.config_version"
    } else {
        ""
    };
    let sql = format!("{SELECT_PROVIDER} {filter} ORDER BY p.created_at ASC, p.id ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], provider_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Effective connection fields of a patch resolved against the stored row.
struct ResolvedUpdate {
    kind: ProviderKind,
    label: String,
    model: String,
    base_url: Option<String>,
    auth_header: AuthHeader,
    enabled: bool,
    changed: bool,
    secret: Option<String>,
}

fn resolve_update(row: &ProviderRow, patch: ProviderPatch) -> AppResult<ResolvedUpdate> {
    let kind = patch.kind.unwrap_or(row.kind);
    let default_auth = if kind == row.kind {
        row.auth_header
    } else {
        AuthHeader::XApiKey
    };
    let auth_header = patch.auth_header.unwrap_or(if kind == ProviderKind::ClaudeApi {
        AuthHeader::XApiKey
    } else {
        default_auth
    });
    let raw_base = match patch.base_url {
        Some(value) => value,
        None if kind == ProviderKind::ClaudeApi => None,
        None => row.base_url.clone(),
    };
    if kind == ProviderKind::ClaudeApi && (raw_base.is_some() || auth_header != AuthHeader::XApiKey)
    {
        return Err(invalid_field("kind", "INVALID_CONNECTION"));
    }
    if kind == ProviderKind::AnthropicGateway && raw_base.is_none() {
        return Err(invalid_field("kind", "INVALID_CONNECTION"));
    }
    let base_url = match raw_base {
        Some(raw) => Some(
            super::egress::checked_gateway_base(&raw)
                .map_err(|_| invalid_field("baseUrl", "PUBLIC_HTTPS_REQUIRED"))?,
        ),
        None => None,
    };
    let label = match patch.label {
        Some(raw) => validate_label(&raw).map_err(|_| invalid_field("label", "INVALID_LABEL"))?,
        None => row.label.clone(),
    };
    let model = match patch.model {
        Some(raw) => validate_model(&raw).map_err(|_| invalid_field("model", "INVALID_MODEL"))?,
        None => row.model.clone(),
    };
    let secret = match patch.secret {
        Some(raw) => Some(
            validate_secret(&raw).map_err(|_| invalid_field("secret", "INVALID_CREDENTIAL"))?,
        ),
        None => None,
    };
    let moved = kind != row.kind || auth_header != row.auth_header || base_url != row.base_url;
    let edited = moved || label != row.label || model != row.model;
    if edited && secret.is_none() {
        return Err(replace_credential());
    }
    let enabled = patch.enabled.unwrap_or(row.enabled);
    let changed = edited || enabled != row.enabled || secret.is_some();
    Ok(ResolvedUpdate {
        kind,
        label,
        model,
        base_url,
        auth_header,
        enabled,
        changed,
        secret,
    })
}

impl ProviderService {
    pub(crate) fn edit_choice(conn: &Connection, id: &str, version: i64) -> AppResult<ProviderChoice> {
        let row = read_provider_opt(conn, id)?.ok_or_else(provider_changed)?;
        if !row.enabled || row.config_version != version {
            return Err(provider_changed());
        }
        if !row.ready() {
            return Err(provider_not_ready());
        }
        Ok(row.choice())
    }

    // Re-open only for the exact configuration selected by the user. Called on
    // every relay request so a previous attempt cannot use a rotated credential.
    pub(crate) fn edit_snapshot(&self, choice: &ProviderChoice) -> AppResult<ProbeSnapshot> {
        self.db.with(|conn| {
            let row = read_provider_opt(conn, &choice.id)?.ok_or_else(provider_changed)?;
            if !row.ready() || row.config_version != choice.config_version {
                return Err(provider_changed());
            }
            let secret = open_secret(&self.secret_key()?.key, &row.id, row.kind, &row.sealed_secret)?;
            Ok(ProbeSnapshot {
                id: row.id,
                kind: row.kind,
                model: row.model,
                base_url: row.base_url,
                auth_header: row.auth_header,
                secret,
            })
        })
    }

    pub fn new(db: Db, key: SecretKey, worker: Arc<dyn ProbeRunner>) -> Self {
        Self::with_key_status(db, Ok(key), worker)
    }

    // Keep provider metadata and offline project work accessible when the
    // selected key store cannot be opened. Never manufacture a replacement key.
    pub(crate) fn with_key_status(
        db: Db,
        key: AppResult<SecretKey>,
        worker: Arc<dyn ProbeRunner>,
    ) -> Self {
        Self {
            db,
            key,
            probe_lock: Arc::new(Mutex::new(())),
            worker,
            probe_deadline: PROBE_DEADLINE,
            probe_grace: CANCEL_GRACE,
        }
    }

    fn secret_key(&self) -> AppResult<&SecretKey> {
        self.key.as_ref().map_err(Clone::clone)
    }

    /// Shortens the probe deadline and cancellation grace for tests only.
    #[cfg(test)]
    pub(crate) fn with_probe_deadline(mut self, deadline: Duration, grace: Duration) -> Self {
        self.probe_deadline = deadline;
        self.probe_grace = grace;
        self
    }

    fn write<T>(&self, f: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
        self.db.with(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let result = f(&tx)?;
            tx.commit()?;
            Ok(result)
        })
    }

    pub fn list_providers(&self) -> AppResult<Vec<ProviderSettings>> {
        self.db.with(|conn| {
            Ok(list_rows(conn, false)?
                .iter()
                .map(ProviderRow::settings)
                .collect())
        })
    }

    pub fn list_choices(&self) -> AppResult<Vec<ProviderChoice>> {
        self.secret_key()?;
        self.db.with(|conn| {
            Ok(list_rows(conn, true)?
                .iter()
                .map(ProviderRow::choice)
                .collect())
        })
    }

    pub fn get_provider(&self, id: &str) -> AppResult<ProviderSettings> {
        self.db
            .with(|conn| read_provider(conn, id).map(|row| row.settings()))
    }

    pub fn create_provider(&self, input: CreateProvider) -> AppResult<ProviderSettings> {
        let label =
            validate_label(&input.label).map_err(|_| invalid_field("label", "INVALID_LABEL"))?;
        let model =
            validate_model(&input.model).map_err(|_| invalid_field("model", "INVALID_MODEL"))?;
        let secret = validate_secret(&input.secret)
            .map_err(|_| invalid_field("secret", "INVALID_CREDENTIAL"))?;
        let (base_url, auth_header) = match input.kind {
            ProviderKind::ClaudeApi => {
                if input.base_url.is_some() {
                    return Err(invalid_field("baseUrl", "INVALID_CONNECTION"));
                }
                if input.auth_header.is_some_and(|a| a != AuthHeader::XApiKey) {
                    return Err(invalid_field("authHeader", "INVALID_AUTH"));
                }
                (None, AuthHeader::XApiKey)
            }
            ProviderKind::AnthropicGateway => {
                let raw = input
                    .base_url
                    .as_deref()
                    .ok_or_else(|| invalid_field("baseUrl", "INVALID_CONNECTION"))?;
                let base = super::egress::checked_gateway_base(raw)
                    .map_err(|_| invalid_field("baseUrl", "PUBLIC_HTTPS_REQUIRED"))?;
                (Some(base), input.auth_header.unwrap_or(AuthHeader::XApiKey))
            }
        };
        let id = new_id();
        let sealed = seal_secret(&self.secret_key()?.key, &id, input.kind, &secret)?;
        let now = now_ms();
        self.write(|conn| {
            conn.execute(
                "INSERT INTO providers (id,kind,label,model,base_url,auth_header,sealed_secret,\
                 enabled,config_version,verified_version,last_test_code,created_at,updated_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,1,1,NULL,NULL,?8,?8)",
                params![
                    id,
                    kind_str(input.kind),
                    label,
                    model,
                    base_url,
                    auth_str(auth_header),
                    sealed,
                    now
                ],
            )?;
            read_provider(conn, &id).map(|row| row.settings())
        })
    }

    pub fn update_provider(&self, id: &str, patch: ProviderPatch) -> AppResult<ProviderSettings> {
        self.write(|conn| {
            let row = read_provider(conn, id)?;
            let next = resolve_update(&row, patch)?;
            let sealed = match &next.secret {
                Some(secret) => Some(seal_secret(&self.secret_key()?.key, &row.id, next.kind, secret)?),
                None => None,
            };
            let bump: i64 = i64::from(next.changed);
            if next.changed {
                conn.execute(
                    "DELETE FROM provider_default WHERE id=1 AND provider_id=?1",
                    [&row.id],
                )?;
            }
            conn.execute(
                "UPDATE providers SET kind=?2,label=?3,model=?4,base_url=?5,auth_header=?6,\
                 enabled=?7,sealed_secret=COALESCE(?8,sealed_secret),\
                 config_version=config_version+?9,\
                 verified_version=CASE WHEN ?9 THEN NULL ELSE verified_version END,\
                 last_test_code=CASE WHEN ?9 THEN NULL ELSE last_test_code END,\
                 updated_at=?10 WHERE id=?1",
                params![
                    row.id,
                    kind_str(next.kind),
                    next.label,
                    next.model,
                    next.base_url,
                    auth_str(next.auth_header),
                    i64::from(next.enabled),
                    sealed,
                    bump,
                    now_ms()
                ],
            )?;
            read_provider(conn, &row.id).map(|row| row.settings())
        })
    }

    pub fn set_default_provider(&self, id: &str) -> AppResult<ProviderSettings> {
        self.secret_key()?;
        self.write(|conn| {
            let row = read_provider(conn, id)?;
            if !row.ready() {
                return Err(provider_not_ready());
            }
            conn.execute(
                "INSERT INTO provider_default (id,provider_id) VALUES (1,?1) \
                 ON CONFLICT(id) DO UPDATE SET provider_id=excluded.provider_id",
                [&row.id],
            )?;
            read_provider(conn, &row.id).map(|row| row.settings())
        })
    }

    pub fn delete_provider(&self, id: &str) -> AppResult<()> {
        self.write(|conn| {
            read_provider(conn, id)?;
            conn.execute(
                "DELETE FROM provider_default WHERE id=1 AND provider_id=?1",
                [id],
            )?;
            conn.execute("DELETE FROM providers WHERE id=?1", [id])?;
            Ok(())
        })
    }

    /// Runs one provider verification and records the safe outcome.
    pub async fn test_provider(&self, id: &str) -> AppResult<ProbeStatus> {
        let guard: MutexGuard<'_, ()> = self.probe_lock.try_lock().map_err(|_| probe_busy())?;
        let (snapshot, config_version) = self.db.with(|conn| {
            let row = read_provider(conn, id)?;
            if !row.enabled {
                return Err(provider_changed());
            }
            let secret = open_secret(&self.secret_key()?.key, &row.id, row.kind, &row.sealed_secret)?;
            Ok((
                ProbeSnapshot {
                    id: row.id,
                    kind: row.kind,
                    model: row.model,
                    base_url: row.base_url,
                    auth_header: row.auth_header,
                    secret,
                },
                row.config_version,
            ))
        })?;
        let (outcome, timed_out) = run_probe_with_deadline(
            self.worker.as_ref(),
            snapshot,
            self.probe_deadline,
            self.probe_grace,
        )
        .await;
        let _ = &guard;
        let status = sanitize_status(&outcome);
        self.write(|conn| {
            let row = read_provider_opt(conn, id)?.ok_or_else(provider_changed)?;
            if !row.enabled || row.config_version != config_version {
                return Err(provider_changed());
            }
            let (code, _) = failure_parts(&status);
            let verified = !timed_out && matches!(status, ProbeStatus::Verified { .. });
            if verified {
                conn.execute(
                    "UPDATE providers SET verified_version=config_version,\
                     last_test_code='VERIFIED',updated_at=?2 WHERE id=?1",
                    params![row.id, now_ms()],
                )?;
            } else {
                conn.execute(
                    "UPDATE providers SET verified_version=NULL,last_test_code=?2,updated_at=?3 \
                     WHERE id=?1",
                    params![row.id, code, now_ms()],
                )?;
                conn.execute(
                    "DELETE FROM provider_default WHERE id=1 AND provider_id=?1",
                    [&row.id],
                )?;
            }
            Ok(())
        })?;
        Ok(status)
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{
        parse_create_provider, parse_update_provider, ProbeResponse, CLAUDE_ORIGIN,
    };
    use crate::db::open_db;
    use crate::providers::{probe_message_json, ProbeOutcome};
    use futures_util::future::BoxFuture;
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex as StdMutex,
    };
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    type Handler = Box<dyn Fn(ProbeSnapshot, CancellationToken) -> ProbeOutcome + Send + Sync>;

    struct FakeRunner {
        calls: AtomicUsize,
        handler: StdMutex<Handler>,
        entered: Notify,
    }

    impl FakeRunner {
        fn returning(outcome: ProbeOutcome) -> Arc<Self> {
            let outcome = Arc::new(StdMutex::new(Some(outcome)));
            Self::with_handler(move |_, _| {
                outcome
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap_or_else(super::super::probe::timeout_status)
            })
        }

        fn with_handler(
            handler: impl Fn(ProbeSnapshot, CancellationToken) -> ProbeOutcome + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                handler: StdMutex::new(Box::new(handler)),
                entered: Notify::new(),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl ProbeRunner for FakeRunner {
        fn run_probe(
            &self,
            provider: ProbeSnapshot,
            signal: CancellationToken,
        ) -> BoxFuture<'_, ProbeOutcome> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_waiters();
            let outcome = (self.handler.lock().unwrap())(provider, signal);
            Box::pin(async move { outcome })
        }
    }

    async fn expect_err(result: AppResult<ProbeStatus>) -> AppError {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(err) => err,
        }
    }

    /// Ignores cancellation and returns VERIFIED after the deadline.
    struct LateRunner {
        delay: Duration,
    }

    impl ProbeRunner for LateRunner {
        fn run_probe(
            &self,
            _provider: ProbeSnapshot,
            _signal: CancellationToken,
        ) -> BoxFuture<'_, ProbeOutcome> {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                super::super::probe::verified_status()
            })
        }
    }

    struct BlockingRunner {
        release: Arc<Notify>,
        started: Arc<Notify>,
        signal_seen: Arc<StdMutex<Option<bool>>>,
    }

    impl ProbeRunner for BlockingRunner {
        fn run_probe(
            &self,
            _provider: ProbeSnapshot,
            signal: CancellationToken,
        ) -> BoxFuture<'_, ProbeOutcome> {
            let release = self.release.clone();
            let started = self.started.clone();
            let signal_seen = self.signal_seen.clone();
            Box::pin(async move {
                started.notify_waiters();
                let cancelled = tokio::select! {
                    _ = release.notified() => false,
                    _ = signal.cancelled() => true,
                };
                *signal_seen.lock().unwrap() = Some(cancelled);
                if cancelled {
                    super::super::probe::timeout_status()
                } else {
                    super::super::probe::verified_status()
                }
            })
        }
    }

    const SECRET: &str = "fixture-secret-canary-123";
    const KEY: [u8; 32] = [7u8; 32];

    struct Harness {
        _dir: tempfile::TempDir,
        db: Db,
        runner: Arc<FakeRunner>,
        service: ProviderService,
    }

    fn harness_with(runner: Arc<FakeRunner>) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        let key = SecretKey {
            key: zeroize::Zeroizing::new(KEY),
            fallback: false,
        };
        let service = ProviderService::new(db.clone(), key, runner.clone());
        Harness {
            _dir: dir,
            db,
            runner,
            service,
        }
    }

    fn harness() -> Harness {
        harness_with(FakeRunner::with_handler(|_, _| {
            super::super::probe::verified_status()
        }))
    }

    #[tokio::test]
    async fn unavailable_key_keeps_metadata_and_blocks_credential_operations_without_writes() {
        let h = harness();
        let provider = h.service.create_provider(claude_create()).unwrap();
        h.service.test_provider(&provider.id).await.unwrap();
        h.service.set_default_provider(&provider.id).unwrap();
        let before = serde_json::to_value(h.service.get_provider(&provider.id).unwrap()).unwrap();
        let sealed_before: String =
            h.db.with(|c| {
                Ok(c.query_row(
                    "SELECT sealed_secret FROM providers WHERE id=?1",
                    [&provider.id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        let calls = h.runner.calls();
        for code in ["KEY_STORE_UNAVAILABLE", "KEY_STORE_INVALID"] {
            let service = ProviderService::with_key_status(
                h.db.clone(),
                Err(AppError::new(code, "Secret key storage unavailable")),
                h.runner.clone(),
            );
            assert_eq!(service.list_providers().unwrap().len(), 1);
            assert_eq!(service.list_choices().unwrap_err().code, code);
            assert_eq!(
                service.create_provider(claude_create()).unwrap_err().code,
                code
            );
            assert_eq!(
                service
                    .update_provider(&provider.id, patch(json!({"secret": "replacement"})))
                    .unwrap_err()
                    .code,
                code
            );
            assert_eq!(
                service.set_default_provider(&provider.id).unwrap_err().code,
                code
            );
            assert_eq!(
                expect_err(service.test_provider(&provider.id).await)
                    .await
                    .code,
                code
            );
            let choice = h.service.list_choices().unwrap().remove(0);
            assert_eq!(service.edit_snapshot(&choice).unwrap_err().code, code);
            assert_eq!(
                serde_json::to_value(service.get_provider(&provider.id).unwrap()).unwrap(),
                before
            );
            let sealed: String =
                h.db.with(|c| {
                    Ok(c.query_row(
                        "SELECT sealed_secret FROM providers WHERE id=?1",
                        [&provider.id],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            assert_eq!(sealed, sealed_before);
        }
        assert_eq!(h.runner.calls(), calls);
        h.service.test_provider(&provider.id).await.unwrap();
        assert_eq!(h.runner.calls(), calls + 1);
    }

    fn claude_create() -> CreateProvider {
        parse_create_provider(&json!({
            "kind": "claude_api",
            "label": " Claude ",
            "model": " claude-opus-5-5 ",
            "secret": SECRET
        }))
        .unwrap()
    }

    fn gateway_create() -> CreateProvider {
        parse_create_provider(&json!({
            "kind": "anthropic_gateway",
            "label": "Gateway",
            "model": "agentrouter/deepseek-v4.1-flash",
            "baseUrl": " HTTPS://Gateway.Example.com/prefix/ ",
            "authHeader": "bearer",
            "secret": SECRET
        }))
        .unwrap()
    }

    fn patch(value: Value) -> ProviderPatch {
        parse_update_provider(&value).unwrap()
    }

    fn settings_json(s: &ProviderSettings) -> Value {
        serde_json::to_value(s).unwrap()
    }

    fn create_claude(s: &ProviderService) -> ProviderSettings {
        s.create_provider(claude_create()).unwrap()
    }

    async fn verify(s: &ProviderService, id: &str) -> ProviderSettings {
        s.test_provider(id).await.unwrap();
        s.get_provider(id).unwrap()
    }

    type RawRow = (
        String,
        i64,
        Option<i64>,
        Option<String>,
        String,
        String,
        Option<String>,
        Option<String>,
    );

    fn raw_row(db: &Db, id: &str) -> RawRow {
        db.with(|c| {
            c.query_row(
                "SELECT sealed_secret,config_version,verified_version,last_test_code,kind,auth_header,base_url,label FROM providers WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
            .map_err(Into::into)
        })
        .unwrap()
    }

    fn default_id(db: &Db) -> Option<String> {
        db.with(|c| {
            c.query_row("SELECT provider_id FROM provider_default WHERE id=1", [], |r| r.get(0))
                .optional()
                .map_err(Into::into)
        })
        .unwrap()
    }

    #[tokio::test]
    async fn create_claude_api_rejects_base_url_and_unsupported_auth() {
        let h = harness();
        let mut input = claude_create();
        input.base_url = Some("https://gateway.example.com".into());
        let err = h.service.create_provider(input).unwrap_err();
        assert_eq!(err.code, "INVALID_REQUEST");
        let mut input = claude_create();
        input.auth_header = Some(AuthHeader::Bearer);
        let err = h.service.create_provider(input).unwrap_err();
        assert_eq!(err.code, "INVALID_REQUEST");
        assert_eq!(err.fields.unwrap()["authHeader"], "INVALID_AUTH");
        assert!(h.service.list_providers().unwrap().is_empty());
        assert!(h.service.list_choices().unwrap().is_empty());
    }

    #[tokio::test]
    async fn gateway_creation_and_updates_require_public_hosts_without_dns() {
        let h = harness();
        let mut public = gateway_create();
        public.base_url = Some("https://8.8.8.8/x".into());
        let created = h.service.create_provider(public).unwrap();
        for url in ["https://localhost", "https://host.local", "https://10.0.0.1"] {
            let mut input = gateway_create();
            input.base_url = Some(url.into());
            let err = h.service.create_provider(input).unwrap_err();
            assert_eq!(err.fields.unwrap()["baseUrl"], "PUBLIC_HTTPS_REQUIRED");
            let change = patch(json!({"baseUrl":url,"secret":SECRET}));
            let err = h.service.update_provider(&created.id, change).unwrap_err();
            assert_eq!(err.fields.unwrap()["baseUrl"], "PUBLIC_HTTPS_REQUIRED");
        }
        assert_eq!(h.service.get_provider(&created.id).unwrap().base_url, created.base_url);
    }

    #[tokio::test]
    async fn create_gateway_requires_valid_https_base_and_defaults_auth() {
        let h = harness();
        let mut missing = gateway_create();
        missing.base_url = None;
        let err = h.service.create_provider(missing).unwrap_err();
        assert_eq!(err.fields.unwrap()["baseUrl"], "INVALID_CONNECTION");

        let mut plain = gateway_create();
        plain.base_url = Some("http://gateway.example.com".into());
        let err = h.service.create_provider(plain).unwrap_err();
        assert_eq!(err.code, "INVALID_REQUEST");
        assert_eq!(err.fields.unwrap()["baseUrl"], "PUBLIC_HTTPS_REQUIRED");
        assert!(h.service.list_providers().unwrap().is_empty());

        let mut input = gateway_create();
        input.auth_header = None;
        let created = h.service.create_provider(input).unwrap();
        assert_eq!(created.auth_header, AuthHeader::XApiKey);
        assert_eq!(created.base_url.as_deref(), Some("https://gateway.example.com/prefix"));
        assert_eq!(created.recipient, "https://gateway.example.com/prefix");
        assert_eq!(created.kind, ProviderKind::AnthropicGateway);
        assert!(!serde_json::to_string(&created).unwrap().contains(SECRET));
    }

    #[tokio::test]
    async fn created_provider_is_enabled_unverified_and_hidden_from_choices() {
        let h = harness();
        let created = create_claude(&h.service);
        assert!(created.enabled);
        assert!(!created.verified);
        assert!(created.has_secret);
        assert_eq!(created.config_version, 1);
        assert_eq!(created.label, "Claude");
        assert_eq!(created.model, "claude-opus-5-5");
        assert_eq!(created.recipient, CLAUDE_ORIGIN);
        assert_eq!(created.base_url, None);
        assert_eq!(created.auth_header, AuthHeader::XApiKey);
        assert_eq!(created.last_test_code, None);
        assert!(!created.is_default);
        assert_eq!(h.service.get_provider(&created.id).unwrap(), created);
        assert!(h.service.list_choices().unwrap().is_empty());
        let listed = h.service.list_providers().unwrap();
        assert_eq!(listed, vec![created.clone()]);
        let json = settings_json(&created);
        assert_eq!(json["kind"], "claude_api");
        assert_eq!(json["authHeader"], "x-api-key");
        assert_eq!(json["baseUrl"], Value::Null);
        assert_eq!(json["lastTestCode"], Value::Null);
        assert!(!json.to_string().contains(SECRET));
    }

    #[tokio::test]
    async fn list_order_is_created_at_then_id() {
        let h = harness();
        let first = create_claude(&h.service);
        let second = h.service.create_provider(gateway_create()).unwrap();
        let third = create_claude(&h.service);
        // Force timestamps: first and second share created_at; ordering falls back to id.
        h.db.with(|c| {
            c.execute("UPDATE providers SET created_at=10 WHERE id=?1", [&first.id])?;
            c.execute("UPDATE providers SET created_at=10 WHERE id=?1", [&second.id])?;
            c.execute("UPDATE providers SET created_at=5 WHERE id=?1", [&third.id])?;
            Ok(())
        })
        .unwrap();
        let listed: Vec<String> = h
            .service
            .list_providers()
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        let mut tied = [first.id.clone(), second.id.clone()];
        tied.sort();
        assert_eq!(listed, vec![third.id.clone(), tied[0].clone(), tied[1].clone()]);
    }

    #[tokio::test]
    async fn successful_probe_verifies_and_enables_default_and_choices() {
        let h = harness();
        let created = create_claude(&h.service);
        let status = h.service.test_provider(&created.id).await.unwrap();
        assert_eq!(
            probe_message_json(&status),
            json!({"verified": true, "code": "VERIFIED"})
        );
        assert_eq!(h.runner.calls(), 1);
        let verified = h.service.get_provider(&created.id).unwrap();
        assert!(verified.verified);
        assert_eq!(verified.last_test_code.as_deref(), Some("VERIFIED"));
        assert_eq!(verified.config_version, 1);

        let choices = h.service.list_choices().unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].id, created.id);
        assert_eq!(choices[0].recipient, CLAUDE_ORIGIN);
        assert!(!choices[0].is_default);

        let defaulted = h.service.set_default_provider(&created.id).unwrap();
        assert!(defaulted.is_default);
        assert_eq!(default_id(&h.db).as_deref(), Some(created.id.as_str()));
        let choices = h.service.list_choices().unwrap();
        assert!(choices[0].is_default);
        let listed = h.service.list_providers().unwrap();
        assert!(listed[0].is_default);
    }

    #[tokio::test]
    async fn probe_snapshot_carries_opened_secret_and_connection_fields() {
        let h = harness();
        let created = h.service.create_provider(gateway_create()).unwrap();
        let seen = Arc::new(StdMutex::new(None));
        let seen_runner = seen.clone();
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        let (sealed, ..) = raw_row(&h.db, &created.id);
        db.with(|c| {
            c.execute(
                "INSERT INTO providers (id,kind,label,model,base_url,auth_header,sealed_secret,enabled,config_version,verified_version,last_test_code,created_at,updated_at) \
                 VALUES (?1,'anthropic_gateway','Gateway','agentrouter/deepseek-v4.1-flash','https://gateway.example.com/prefix','bearer',?2,1,1,NULL,NULL,1,1)",
                params![created.id, sealed],
            )?;
            Ok(())
        })
        .unwrap();
        let runner = FakeRunner::with_handler(move |snapshot, _signal| {
            let mut slot = seen_runner.lock().unwrap();
            *slot = Some((
                snapshot.id.clone(),
                snapshot.kind,
                snapshot.model.clone(),
                snapshot.base_url.clone(),
                snapshot.auth_header,
                snapshot.secret.to_string(),
                format!("{snapshot:?}"),
            ));
            super::super::probe::verified_status()
        });
        let service = ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            runner,
        );
        let outcome = service.test_provider(&created.id).await.unwrap();
        assert_eq!(
            probe_message_json(&outcome),
            json!({"verified": true, "code": "VERIFIED"})
        );
        let (id, kind, model, base_url, auth_header, secret, debug) =
            seen.lock().unwrap().clone().unwrap();
        assert_eq!(id, created.id);
        assert_eq!(kind, ProviderKind::AnthropicGateway);
        assert_eq!(model, "agentrouter/deepseek-v4.1-flash");
        assert_eq!(base_url.as_deref(), Some("https://gateway.example.com/prefix"));
        assert_eq!(auth_header, AuthHeader::Bearer);
        assert_eq!(secret, SECRET);
        assert!(!debug.contains(SECRET), "secret leaked in Debug: {debug}");
        assert!(debug.contains("[redacted]"));
        // The opened secret came from the current-kind AAD.
        let (sealed_after, ..) = raw_row(&db, &created.id);
        assert_eq!(
            open_secret(&KEY, &created.id, ProviderKind::AnthropicGateway, &sealed_after)
                .unwrap()
                .as_str(),
            SECRET
        );
    }

    #[tokio::test]
    async fn failed_probe_stores_code_clears_verification_and_default() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();
        assert_eq!(default_id(&h.db).as_deref(), Some(created.id.as_str()));

        let failing = FakeRunner::returning(super::super::probe::failed_status(
            "AUTH_FAILED".into(),
            Some(ProbeResponse {
                status: 401,
                message: Some("Missing bearer token.".into()),
            }),
        ));
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        let service = ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            failing,
        );
        // Mirror the provider row + default into the new DB.
        let (sealed, ..) = raw_row(&h.db, &created.id);
        db.with(|c| {
            c.execute(
                "INSERT INTO providers (id,kind,label,model,base_url,auth_header,sealed_secret,enabled,config_version,verified_version,last_test_code,created_at,updated_at) \
                 VALUES (?1,'claude_api','Claude','claude-opus-5-5',NULL,'x-api-key',?2,1,1,1,'VERIFIED',1,1)",
                params![created.id, sealed],
            )?;
            c.execute("INSERT INTO provider_default (id,provider_id) VALUES (1,?1)", [&created.id])?;
            Ok(())
        })
        .unwrap();

        let status = service.test_provider(&created.id).await.unwrap();
        assert_eq!(
            probe_message_json(&status),
            json!({
                "verified": false,
                "code": "AUTH_FAILED",
                "upstream": {"status": 401, "message": "Missing bearer token."}
            })
        );
        let after = service.get_provider(&created.id).unwrap();
        assert!(!after.verified);
        assert!(!after.is_default);
        assert_eq!(after.last_test_code.as_deref(), Some("AUTH_FAILED"));
        assert_eq!(after.config_version, 1);
        assert_eq!(default_id(&db), None);
        assert!(service.list_choices().unwrap().is_empty());
    }

    #[tokio::test]
    async fn set_default_requires_enabled_and_verified() {
        let h = harness();
        let created = create_claude(&h.service);
        let err = h.service.set_default_provider(&created.id).unwrap_err();
        assert_eq!(err.code, "PROVIDER_NOT_READY");
        assert_eq!(default_id(&h.db), None);

        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();

        // Disabling clears verification and default.
        let disabled = h.service.update_provider(
            &created.id,
            patch(json!({"enabled": false})),
        ).unwrap();
        assert!(!disabled.enabled);
        assert!(!disabled.verified);
        assert_eq!(disabled.config_version, 2);
        assert_eq!(default_id(&h.db), None);
        let err = h.service.set_default_provider(&created.id).unwrap_err();
        assert_eq!(err.code, "PROVIDER_NOT_READY");
    }

    #[tokio::test]
    async fn missing_provider_ids_return_not_found() {
        let h = harness();
        let missing = "00000000-0000-4000-8000-000000000000";
        assert_eq!(h.service.get_provider(missing).unwrap_err().code, "NOT_FOUND");
        assert_eq!(h.service.update_provider(missing, patch(json!({"enabled": false}))).unwrap_err().code, "NOT_FOUND");
        assert_eq!(h.service.set_default_provider(missing).unwrap_err().code, "NOT_FOUND");
        assert_eq!(h.service.delete_provider(missing).unwrap_err().code, "NOT_FOUND");
        assert_eq!(
            expect_err(h.service.test_provider(missing).await).await.code,
            "NOT_FOUND"
        );
    }

    #[tokio::test]
    async fn edit_model_without_secret_requires_replacement_credential() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();
        let before = raw_row(&h.db, &created.id);

        let err = h
            .service
            .update_provider(&created.id, patch(json!({"model": "vendor/next"})))
            .unwrap_err();
        assert_eq!(err.code, "REPLACE_CREDENTIAL");
        assert_eq!(err.fields.as_ref().unwrap()["secret"], "REPLACE_CREDENTIAL");
        assert_eq!(raw_row(&h.db, &created.id), before);
        assert_eq!(default_id(&h.db).as_deref(), Some(created.id.as_str()));
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            json!({
                "code": "REPLACE_CREDENTIAL",
                "message": "A new credential is required for this connection change",
                "fields": {"secret": "REPLACE_CREDENTIAL"}
            })
        );
        assert!(!serde_json::to_value(&err).unwrap().to_string().contains(SECRET));
        let _ = h.runner;
    }

    #[tokio::test]
    async fn label_only_without_secret_is_rejected_and_leaves_row_untouched() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();
        let before = raw_row(&h.db, &created.id);

        let err = h
            .service
            .update_provider(&created.id, patch(json!({"label": "Renamed"})))
            .unwrap_err();
        assert_eq!(err.code, "REPLACE_CREDENTIAL");
        assert_eq!(err.fields.as_ref().unwrap()["secret"], "REPLACE_CREDENTIAL");
        assert_eq!(raw_row(&h.db, &created.id), before);
        assert_eq!(before.1, 1, "config_version must not bump");
        assert!(before.2.is_some(), "verified_version must remain");
        assert_eq!(default_id(&h.db).as_deref(), Some(created.id.as_str()));
        let current = h.service.get_provider(&created.id).unwrap();
        assert_eq!(current.label, "Claude");
        assert!(current.verified);
        assert!(current.is_default);
    }

    #[tokio::test]
    async fn label_and_model_with_secret_bumps_version_and_clears_verification_and_default() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();
        let sealed_before = raw_row(&h.db, &created.id).0;

        let updated = h
            .service
            .update_provider(
                &created.id,
                patch(json!({"label": " Renamed ", "model": " vendor/next ", "secret": "new-secret-value"})),
            )
            .unwrap();
        assert_eq!(updated.label, "Renamed");
        assert_eq!(updated.model, "vendor/next");
        assert_eq!(updated.config_version, 2);
        assert!(!updated.verified);
        assert!(!updated.is_default);
        assert_eq!(updated.last_test_code, None);
        assert_eq!(default_id(&h.db), None);
        assert!(h.service.list_choices().unwrap().is_empty());
        let (sealed_after, config_version, verified_version, last_test_code, ..) =
            raw_row(&h.db, &created.id);
        assert_ne!(sealed_after, sealed_before);
        assert_eq!((config_version, verified_version, last_test_code), (2, None, None));
        // The new secret opens with the same provider id + kind AAD.
        let opened = open_secret(&KEY, &created.id, ProviderKind::ClaudeApi, &sealed_after).unwrap();
        assert_eq!(opened.as_str(), "new-secret-value");
        assert!(!serde_json::to_string(&updated).unwrap().contains("new-secret-value"));
    }

    #[tokio::test]
    async fn identity_patch_does_not_bump_version_or_drop_default() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();
        let before = raw_row(&h.db, &created.id);
        for value in [
            json!({"label": "Claude"}),
            json!({"label": " Claude "}),
            json!({"model": "claude-opus-5-5"}),
            json!({"kind": "claude_api", "enabled": true}),
            json!({"baseUrl": null, "authHeader": "x-api-key"}),
        ] {
            let updated = h.service.update_provider(&created.id, patch(value)).unwrap();
            assert_eq!(updated.config_version, 1);
            assert!(updated.verified);
            assert!(updated.is_default);
            assert_eq!(raw_row(&h.db, &created.id), before);
            assert_eq!(default_id(&h.db).as_deref(), Some(created.id.as_str()));
        }
    }

    fn invalid_model_patch() -> ProviderPatch {
        ProviderPatch {
            model: Some("bad\tmodel".into()),
            ..ProviderPatch::default()
        }
    }

    #[tokio::test]
    async fn invalid_edits_never_mutate_row() {
        let h = harness();
        let gateway = h.service.create_provider(gateway_create()).unwrap();
        verify(&h.service, &gateway.id).await;
        h.service.set_default_provider(&gateway.id).unwrap();
        let before = raw_row(&h.db, &gateway.id);
        let cases: Vec<(ProviderPatch, &str)> = vec![
            (invalid_model_patch(), "INVALID_REQUEST"),
            (
                ProviderPatch {
                    base_url: Some(Some("http://bad.example.com".into())),
                    secret: Some(SECRET.into()),
                    ..ProviderPatch::default()
                },
                "INVALID_REQUEST",
            ),
            (
                ProviderPatch {
                    kind: Some(ProviderKind::ClaudeApi),
                    auth_header: Some(AuthHeader::Bearer),
                    secret: Some(SECRET.into()),
                    ..ProviderPatch::default()
                },
                "INVALID_REQUEST",
            ),
            (patch(json!({"kind": "claude_api", "baseUrl": null, "authHeader": "x-api-key"})), "REPLACE_CREDENTIAL"),
            (patch(json!({"baseUrl": "https://other.example.com"})), "REPLACE_CREDENTIAL"),
            (patch(json!({"authHeader": "x-api-key"})), "REPLACE_CREDENTIAL"),
        ];
        for (case, code) in cases {
            let err = h.service.update_provider(&gateway.id, case).unwrap_err();
            assert_eq!(err.code, code);
            assert_eq!(raw_row(&h.db, &gateway.id), before);
            assert_eq!(default_id(&h.db).as_deref(), Some(gateway.id.as_str()));
        }
    }

    #[tokio::test]
    async fn kind_base_and_auth_changes_require_secret_and_seal_with_new_kind_aad() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        let sealed_v1 = raw_row(&h.db, &created.id).0;

        // Gateway with a base requires a secret and a valid HTTPS base.
        let err = h
            .service
            .update_provider(
                &created.id,
                patch(json!({"kind": "anthropic_gateway", "baseUrl": "https://gw.example.com/"})),
            )
            .unwrap_err();
        assert_eq!(err.code, "REPLACE_CREDENTIAL");
        let err = h
            .service
            .update_provider(
                &created.id,
                patch(json!({"kind": "anthropic_gateway"})),
            )
            .unwrap_err();
        assert_eq!(err.code, "INVALID_REQUEST");
        assert_eq!(err.fields.unwrap()["kind"], "INVALID_CONNECTION");
        assert_eq!(raw_row(&h.db, &created.id).0, sealed_v1);

        let updated = h
            .service
            .update_provider(
                &created.id,
                patch(json!({
                    "kind": "anthropic_gateway",
                    "baseUrl": "HTTPS://GW.Example.com/v2/",
                    "secret": "gateway-secret"
                })),
            )
            .unwrap();
        assert_eq!(updated.kind, ProviderKind::AnthropicGateway);
        assert_eq!(updated.base_url.as_deref(), Some("https://gw.example.com/v2"));
        assert_eq!(updated.auth_header, AuthHeader::XApiKey);
        assert_eq!(updated.config_version, 2);
        assert!(!updated.verified);
        let (sealed_v2, ..) = raw_row(&h.db, &created.id);
        assert!(open_secret(&KEY, &created.id, ProviderKind::AnthropicGateway, &sealed_v2).is_ok());
        assert_eq!(
            open_secret(&KEY, &created.id, ProviderKind::ClaudeApi, &sealed_v2)
                .unwrap_err()
                .code,
            "SECRET_UNREADABLE"
        );

        // Same-kind auth change requires a secret too, and a bad base is rejected.
        let err = h
            .service
            .update_provider(&created.id, patch(json!({"authHeader": "bearer"})))
            .unwrap_err();
        assert_eq!(err.code, "REPLACE_CREDENTIAL");
        let err = h
            .service
            .update_provider(
                &created.id,
                ProviderPatch {
                    base_url: Some(Some("http://bad.example.com".into())),
                    secret: Some("x".into()),
                    ..ProviderPatch::default()
                },
            )
            .unwrap_err();
        assert_eq!(err.code, "INVALID_REQUEST");
        assert_eq!(err.fields.unwrap()["baseUrl"], "PUBLIC_HTTPS_REQUIRED");
        let updated = h
            .service
            .update_provider(
                &created.id,
                patch(json!({"authHeader": "bearer", "secret": "bearer-secret"})),
            )
            .unwrap();
        assert_eq!(updated.auth_header, AuthHeader::Bearer);
        assert_eq!(updated.config_version, 3);

        // Switching back to claude_api forces base null + x-api-key.
        let updated = h
            .service
            .update_provider(
                &created.id,
                patch(json!({"kind": "claude_api", "secret": "claude-again"})),
            )
            .unwrap();
        assert_eq!(updated.kind, ProviderKind::ClaudeApi);
        assert_eq!(updated.base_url, None);
        assert_eq!(updated.auth_header, AuthHeader::XApiKey);
        assert_eq!(updated.recipient, CLAUDE_ORIGIN);
        assert_eq!(updated.config_version, 4);
    }

    #[tokio::test]
    async fn secret_only_update_bumps_version_and_clears_state() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();
        let (sealed_before, ..) = raw_row(&h.db, &created.id);
        let updated = h
            .service
            .update_provider(&created.id, patch(json!({"secret": "rotated-secret"})))
            .unwrap();
        assert_eq!(updated.config_version, 2);
        assert!(!updated.verified);
        assert_eq!(updated.last_test_code, None);
        assert_eq!(default_id(&h.db), None);
        let (sealed_after, ..) = raw_row(&h.db, &created.id);
        assert_ne!(sealed_after, sealed_before);
        assert_eq!(
            open_secret(&KEY, &created.id, ProviderKind::ClaudeApi, &sealed_after)
                .unwrap()
                .as_str(),
            "rotated-secret"
        );
    }

    #[tokio::test]
    async fn enable_only_toggle_needs_no_secret_but_bumps_version_and_clears_verification() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        h.service.set_default_provider(&created.id).unwrap();
        let (_, config_version, verified_version, ..) = raw_row(&h.db, &created.id);
        assert_eq!((config_version, verified_version), (1, Some(1)));

        let disabled = h
            .service
            .update_provider(&created.id, patch(json!({"enabled": false})))
            .unwrap();
        assert!(!disabled.enabled);
        assert!(!disabled.verified);
        assert_eq!(disabled.config_version, 2);
        assert_eq!(disabled.last_test_code, None);
        assert_eq!(default_id(&h.db), None);

        let enabled = h
            .service
            .update_provider(&created.id, patch(json!({"enabled": true})))
            .unwrap();
        assert!(enabled.enabled);
        assert!(!enabled.verified);
        assert_eq!(enabled.config_version, 3);
        assert!(h.service.list_choices().unwrap().is_empty());
    }

    #[tokio::test]
    async fn disabled_provider_cannot_be_tested() {
        let h = harness();
        let created = create_claude(&h.service);
        h.service
            .update_provider(&created.id, patch(json!({"enabled": false})))
            .unwrap();
        let err = expect_err(h.service.test_provider(&created.id).await).await;
        assert_eq!(err.code, "PROVIDER_CHANGED");
        assert_eq!(h.runner.calls(), 0);
    }

    #[tokio::test]
    async fn config_change_during_probe_returns_provider_changed_and_keeps_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        let runner_db = db.clone();
        let target = Arc::new(StdMutex::new(String::new()));
        let target_in_runner = target.clone();
        let runner = FakeRunner::with_handler(move |snapshot, _signal| {
            let id = snapshot.id.clone();
            assert_eq!(snapshot.secret.as_str(), SECRET);
            runner_db
                .with(|c| {
                    c.execute("UPDATE providers SET config_version=config_version+1 WHERE id=?1", [&id])?;
                    Ok(())
                })
                .unwrap();
            *target_in_runner.lock().unwrap() = id;
            super::super::probe::verified_status()
        });
        let service = ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            runner,
        );
        let created = create_claude(&service);
        let err = expect_err(service.test_provider(&created.id).await).await;
        assert_eq!(err.code, "PROVIDER_CHANGED");
        let (_, config_version, verified_version, last_test_code, ..) = raw_row(&db, &created.id);
        assert_eq!(config_version, 2);
        assert_eq!(verified_version, None);
        assert_eq!(last_test_code, None);
        assert!(service.list_choices().unwrap().is_empty());
    }

    #[tokio::test]
    async fn provider_disabled_or_deleted_during_probe_returns_provider_changed() {
        for (label, mutate) in [
            ("disabled", "UPDATE providers SET enabled=0,verified_version=NULL WHERE id=?1"),
            ("deleted", "DELETE FROM providers WHERE id=?1"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
            let runner_db = db.clone();
            let runner = FakeRunner::with_handler(move |snapshot, _signal| {
                runner_db
                    .with(|c| {
                        c.execute(mutate, [&snapshot.id])?;
                        Ok(())
                    })
                    .unwrap();
                super::super::probe::verified_status()
            });
            let service = ProviderService::new(
                db.clone(),
                SecretKey {
                    key: zeroize::Zeroizing::new(KEY),
                    fallback: false,
                },
                runner,
            );
            let created = create_claude(&service);
            let err = expect_err(service.test_provider(&created.id).await).await;
            assert_eq!(err.code, "PROVIDER_CHANGED", "{label}");
            if label == "disabled" {
                let (_, config_version, verified_version, ..) = raw_row(&db, &created.id);
                assert_eq!((config_version, verified_version), (1, None));
            } else {
                assert_eq!(service.list_providers().unwrap().len(), 0);
            }
        }
    }

    #[tokio::test]
    async fn concurrent_second_probe_fails_immediately_with_probe_busy() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        let release = Arc::new(Notify::new());
        let started = Arc::new(Notify::new());
        let signal_seen = Arc::new(StdMutex::new(None));
        let runner = Arc::new(BlockingRunner {
            release: release.clone(),
            started: started.clone(),
            signal_seen: signal_seen.clone(),
        });
        let service = Arc::new(ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            runner,
        ));
        let created = create_claude(&service);
        let first = {
            let service = service.clone();
            let id = created.id.clone();
            tokio::spawn(async move { service.test_provider(&id).await })
        };
        started.notified().await;
        // The first probe is mid-flight; a second attempt fails immediately.
        let second = expect_err(service.test_provider(&created.id).await).await;
        assert_eq!(second.code, "PROBE_BUSY");
        release.notify_one();
        let outcome = first.await.unwrap().unwrap();
        assert_eq!(
            probe_message_json(&outcome),
            json!({"verified": true, "code": "VERIFIED"})
        );
        assert!(*signal_seen.lock().unwrap() == Some(false));
        assert!(service.get_provider(&created.id).unwrap().verified);
    }

    #[tokio::test]
    async fn immediate_retry_after_failure_succeeds_without_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_runner = attempts.clone();
        struct FlakyRunner(Arc<AtomicUsize>);
        impl ProbeRunner for FlakyRunner {
            fn run_probe(
                &self,
                _provider: ProbeSnapshot,
                _signal: CancellationToken,
            ) -> BoxFuture<'_, ProbeOutcome> {
                let attempt = self.0.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if attempt == 0 {
                        super::super::probe::failed_status(
                            "AUTH_FAILED".into(),
                            Some(ProbeResponse {
                                status: 401,
                                message: None,
                            }),
                        )
                    } else {
                        super::super::probe::verified_status()
                    }
                })
            }
        }
        let service = ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            Arc::new(FlakyRunner(attempts_runner)),
        );
        let created = create_claude(&service);
        let failed = service.test_provider(&created.id).await.unwrap();
        assert_eq!(
            probe_message_json(&failed),
            json!({"verified": false, "code": "AUTH_FAILED", "upstream": {"status": 401}})
        );
        let row_after_failure = service.get_provider(&created.id).unwrap();
        assert!(!row_after_failure.verified);
        assert_eq!(row_after_failure.last_test_code.as_deref(), Some("AUTH_FAILED"));

        // Rotate to a working credential and retry immediately.
        service
            .update_provider(&created.id, patch(json!({"secret": "good-secret"})))
            .unwrap();
        let verified = service.test_provider(&created.id).await.unwrap();
        assert_eq!(
            probe_message_json(&verified),
            json!({"verified": true, "code": "VERIFIED"})
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(service.get_provider(&created.id).unwrap().verified);
    }

    #[tokio::test]
    async fn probe_deadline_persists_timeout_and_rejects_late_verification() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        let service = ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            Arc::new(LateRunner {
                delay: Duration::from_millis(60),
            }),
        )
        .with_probe_deadline(Duration::from_millis(20), Duration::from_millis(400));
        let created = create_claude(&service);
        let started = std::time::Instant::now();
        let outcome = service.test_provider(&created.id).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(
            probe_message_json(&outcome),
            json!({"verified": false, "code": "TIMEOUT"})
        );
        let row = service.get_provider(&created.id).unwrap();
        assert!(!row.verified);
        assert_eq!(row.last_test_code.as_deref(), Some("TIMEOUT"));
        assert_eq!(raw_row(&db, &created.id).2, None);
        assert!(service.list_choices().unwrap().is_empty());
        // The probe lock is released after a timeout, so a retry is allowed.
        let retry = service.test_provider(&created.id).await.unwrap();
        assert_eq!(
            probe_message_json(&retry),
            json!({"verified": false, "code": "TIMEOUT"})
        );
    }

    #[tokio::test]
    async fn timeout_clears_verified_state_and_default_for_existing_provider() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
        // Seed a verified provider with default, then run a slow timed-out probe.
        let runner = FakeRunner::with_handler(|_, _| super::super::probe::verified_status());
        let setup = ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            runner,
        );
        let created = create_claude(&setup);
        setup.test_provider(&created.id).await.unwrap();
        setup.set_default_provider(&created.id).unwrap();
        assert!(setup.get_provider(&created.id).unwrap().verified);

        let timed = ProviderService::new(
            db.clone(),
            SecretKey {
                key: zeroize::Zeroizing::new(KEY),
                fallback: false,
            },
            Arc::new(LateRunner {
                delay: Duration::from_millis(60),
            }),
        )
        .with_probe_deadline(Duration::from_millis(20), Duration::from_millis(400));
        let outcome = timed.test_provider(&created.id).await.unwrap();
        assert_eq!(
            probe_message_json(&outcome),
            json!({"verified": false, "code": "TIMEOUT"})
        );
        let row = timed.get_provider(&created.id).unwrap();
        assert!(!row.verified);
        assert!(!row.is_default);
        assert_eq!(row.last_test_code.as_deref(), Some("TIMEOUT"));
        assert_eq!(row.config_version, 1);
        assert_eq!(default_id(&db), None);
        assert!(timed.list_choices().unwrap().is_empty());
    }

    #[tokio::test]
    async fn timeout_during_config_change_returns_provider_changed() {
        struct SlowMutatingRunner {
            delay: Duration,
            mutation: &'static str,
        }
        impl ProbeRunner for SlowMutatingRunner {
            fn run_probe(
                &self,
                provider: ProbeSnapshot,
                _signal: CancellationToken,
            ) -> BoxFuture<'_, ProbeOutcome> {
                let delay = self.delay;
                let mutation = self.mutation;
                // Deliberately ignores cancellation and mutates the row before returning.
                let runner_db = MUTATE_DB.lock().unwrap().clone().unwrap();
                Box::pin(async move {
                    tokio::time::sleep(delay).await;
                    runner_db
                        .with(|c| {
                            c.execute(mutation, [&provider.id])?;
                            Ok(())
                        })
                        .unwrap();
                    super::super::probe::verified_status()
                })
            }
        }
        static MUTATE_DB: StdMutex<Option<Db>> = StdMutex::new(None);
        for (label, mutation) in [
            ("config", "UPDATE providers SET config_version=config_version+1 WHERE id=?1"),
            ("disabled", "UPDATE providers SET enabled=0,verified_version=NULL WHERE id=?1"),
            ("deleted", "DELETE FROM providers WHERE id=?1"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = Db::new(open_db(&dir.path().join("test.sqlite")).unwrap());
            *MUTATE_DB.lock().unwrap() = Some(db.clone());
            let service = ProviderService::new(
                db.clone(),
                SecretKey {
                    key: zeroize::Zeroizing::new(KEY),
                    fallback: false,
                },
                Arc::new(SlowMutatingRunner {
                    delay: Duration::from_millis(80),
                    mutation,
                }),
            )
            .with_probe_deadline(Duration::from_millis(20), Duration::from_millis(400));
            let created = create_claude(&service);
            let err = expect_err(service.test_provider(&created.id).await).await;
            assert_eq!(err.code, "PROVIDER_CHANGED", "{label}");
            match label {
                "config" => {
                    let (_, config_version, verified_version, last_test_code, ..) =
                        raw_row(&db, &created.id);
                    assert_eq!((config_version, verified_version, last_test_code), (2, None, None));
                }
                "disabled" => {
                    let (_, config_version, verified_version, last_test_code, ..) =
                        raw_row(&db, &created.id);
                    assert_eq!((config_version, verified_version, last_test_code), (1, None, None));
                }
                "deleted" => {
                    assert!(service.list_providers().unwrap().is_empty());
                }
                _ => unreachable!(),
            }
        }
        *MUTATE_DB.lock().unwrap() = None;
    }

    #[tokio::test]
    async fn deleting_provider_removes_default_and_get_returns_not_found() {
        let h = harness();
        let first = create_claude(&h.service);
        let second = create_claude(&h.service);
        verify(&h.service, &first.id).await;
        verify(&h.service, &second.id).await;
        h.service.set_default_provider(&first.id).unwrap();
        h.service.delete_provider(&first.id).unwrap();
        assert_eq!(default_id(&h.db), None);
        assert_eq!(h.service.get_provider(&first.id).unwrap_err().code, "NOT_FOUND");
        assert_eq!(h.service.list_providers().unwrap().len(), 1);
        assert_eq!(h.service.list_choices().unwrap().len(), 1);
        // Deleting the second (non-default) provider works too and does not touch default-less state.
        h.service.set_default_provider(&second.id).unwrap();
        h.service.delete_provider(&second.id).unwrap();
        assert_eq!(default_id(&h.db), None);
        assert!(h.service.list_providers().unwrap().is_empty());
    }

    #[tokio::test]
    async fn sealed_and_raw_secret_never_appear_in_settings_json_choices_or_errors() {
        let h = harness();
        let created = create_claude(&h.service);
        verify(&h.service, &created.id).await;
        let (sealed, ..) = raw_row(&h.db, &created.id);
        let mut outputs = vec![
            settings_json(&created),
            settings_json(&h.service.get_provider(&created.id).unwrap()),
            serde_json::to_value(h.service.list_providers().unwrap()).unwrap(),
            serde_json::to_value(h.service.list_choices().unwrap()).unwrap(),
        ];
        let mut errors = vec![
            h.service.update_provider(&created.id, patch(json!({"model": "x"}))).unwrap_err(),
            h.service
                .update_provider(
                    &created.id,
                    parse_update_provider(&json!({"kind": "anthropic_gateway", "secret": SECRET})).unwrap(),
                )
                .unwrap_err(),
            h.service
                .update_provider(&created.id, invalid_model_patch())
                .unwrap_err(),
        ];
        let unverified = create_claude(&h.service);
        errors.push(h.service.set_default_provider(&unverified.id).unwrap_err());
        assert_eq!(errors[2].code, "INVALID_REQUEST");
        assert_eq!(errors[3].code, "PROVIDER_NOT_READY");
        for err in errors.drain(..) {
            outputs.push(serde_json::to_value(&err).unwrap());
            let text = format!("{err:?} {err}");
            assert!(!text.contains(SECRET));
            assert!(!text.contains(&sealed));
        }
        for value in &outputs {
            let text = value.to_string();
            assert!(!text.contains(SECRET), "leak in {text}");
            assert!(!text.contains(&sealed), "sealed leak in {text}");
            assert!(!text.contains("v1."), "sealed prefix leak in {text}");
        }
        // DB errors stay generic and never include SQLite text or secret material.
        let db_err = h
            .db
            .with(|c| {
                c.execute("INSERT INTO provider_default (id,provider_id) VALUES (1,'missing')", [])
                    .map_err(crate::error::AppError::from)?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(db_err.code, "INTERNAL");
        assert_eq!(db_err.message, "Database error");
    }

    #[tokio::test]
    async fn malformed_sealed_secret_returns_secret_unreadable_without_leaking() {
        let h = harness();
        let created = create_claude(&h.service);
        let sealed = raw_row(&h.db, &created.id).0;
        h.db.with(|c| {
            c.execute("UPDATE providers SET sealed_secret='v1.bad' WHERE id=?1", [&created.id])?;
            Ok(())
        })
        .unwrap();
        let err = expect_err(h.service.test_provider(&created.id).await).await;
        assert_eq!(err.code, "SECRET_UNREADABLE");
        assert!(!format!("{err:?}").contains(&sealed));
        assert!(!format!("{err:?}").contains(SECRET));
    }
}
