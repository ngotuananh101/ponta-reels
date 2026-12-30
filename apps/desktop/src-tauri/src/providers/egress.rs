use super::ProbeSnapshot;
use crate::contracts::{
    normalize_gateway_base, validate_probe_message, AuthHeader, ProbeResponse, ProviderKind,
    AI_RUN_TIMEOUT_MS, AI_WIRE_BYTES, CLAUDE_ORIGIN,
};
use axum::{body::Body, response::Response};
use bytes::Bytes;
use futures_util::{future::BoxFuture, stream, Stream, StreamExt};
use http::{header, HeaderValue};
use reqwest::Url;
use serde_json::Value;
use std::{
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    time::Duration,
};
use tokio::time::{timeout, timeout_at, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EgressError {
    #[error("DESTINATION_DENIED")]
    DestinationDenied,
    #[error("INVALID_REQUEST")]
    InvalidRequest,
    #[error("UNREACHABLE")]
    Unreachable,
    #[error("AUTH_FAILED")]
    AuthFailed { status: Option<u16> },
    #[error("INCOMPATIBLE")]
    Incompatible { status: u16 },
    #[error("TOO_LARGE")]
    TooLarge,
}
use EgressError::{DestinationDenied, InvalidRequest, TooLarge, Unreachable};

pub fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_documentation()
                && !matches!(
                    v4.octets(),
                    [0 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [192, 31, 196, _]
                        | [192, 52, 193, _]
                        | [192, 175, 48, _]
                        | [198, 18..=19, ..]
                )
        }
        IpAddr::V6(v6) => {
            // Global unicast only, excluding special protocols, 6to4 and documentation.
            let [a, b, ..] = v6.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(v6.segments(), [0x2620, 0x4f, 0x8000, ..])
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

fn host_ok(host: &str) -> bool {
    if let Ok(ip) = host.parse() {
        return public_address(ip);
    }
    host.contains('.')
        && host.len() <= 253
        && host != "home.arpa"
        && ![".localhost", ".local", ".internal", ".home.arpa"]
            .iter()
            .any(|s| host.ends_with(s))
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn hostname(url: &Url) -> Result<&str, EgressError> {
    Ok(url
        .host_str()
        .ok_or(DestinationDenied)?
        .trim_matches(['[', ']']))
}

pub(super) fn checked_gateway_base(raw: &str) -> Result<String, EgressError> {
    let base = normalize_gateway_base(raw).map_err(|_| DestinationDenied)?;
    let url = Url::parse(&base).map_err(|_| DestinationDenied)?;
    if !host_ok(hostname(&url)?) {
        return Err(DestinationDenied);
    }
    Ok(base)
}

pub fn gateway_rules_ok(base: &str) -> bool {
    checked_gateway_base(base).is_ok()
}

fn checked_answers(answers: io::Result<Vec<IpAddr>>) -> Result<Vec<IpAddr>, EgressError> {
    let ips = answers.map_err(|_| Unreachable)?;
    if !(1..=64).contains(&ips.len()) || !ips.iter().copied().all(public_address) {
        return Err(DestinationDenied);
    }
    Ok(ips)
}

type Resolver<'a> = dyn Fn(&str, u16) -> io::Result<Vec<IpAddr>> + 'a;
pub fn resolve_public(
    host: &str,
    port: u16,
    resolve: &Resolver<'_>,
) -> Result<Vec<IpAddr>, EgressError> {
    if !host_ok(host) {
        return Err(DestinationDenied);
    }
    if let Ok(ip) = host.parse() {
        return Ok(vec![ip]);
    }
    checked_answers(resolve(host, port))
}

#[derive(Default)]
pub struct RelayHeaders {
    pub anthropic_version: Option<String>,
    pub anthropic_beta: Option<String>,
}

pub struct RelayIncoming {
    pub headers: RelayHeaders,
    pub body: Vec<u8>,
}

/// The callback only receives the bytes of validated, trimmed prose, never raw JSON.
type ProbeCallback<'a> = dyn Fn(u16, Option<&[u8]>) -> Option<ProbeResponse> + Sync + 'a;
pub struct RelayPolicy<'a> {
    pub tool_names: &'a [&'a str],
    pub on_probe_response: Option<&'a ProbeCallback<'a>>,
}

// Contains provider authorization. Deliberately neither Debug nor serializable.
pub struct DialRequest {
    pub address: IpAddr,
    pub servername: String,
    pub port: u16,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

type DialBody = Pin<Box<dyn Stream<Item = Result<Bytes, EgressError>> + Send>>;
pub struct DialResponse {
    pub status: u16,
    pub content_type: String,
    pub body: DialBody,
}

pub trait PinnedDialer: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>>;
    fn dial(
        &self,
        request: DialRequest,
        signal: CancellationToken,
    ) -> BoxFuture<'_, Result<DialResponse, EgressError>>;
}

pub struct ReqwestDialer;
impl PinnedDialer for ReqwestDialer {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            Ok(tokio::net::lookup_host((host, port))
                .await?
                .take(65)
                .map(|addr| addr.ip())
                .collect())
        })
    }
    fn dial(
        &self,
        request: DialRequest,
        signal: CancellationToken,
    ) -> BoxFuture<'_, Result<DialResponse, EgressError>> {
        Box::pin(async move {
            let host = &request.servername;
            let authority = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.clone()
            };
            let url = Url::parse(&format!(
                "https://{authority}:{}{}",
                request.port, request.path
            ))
            .map_err(|_| DestinationDenied)?;
            if !public_address(request.address)
                || !host_ok(host)
                || hostname(&url)? != host
                || host.parse::<IpAddr>().is_ok_and(|ip| ip != request.address)
            {
                return Err(DestinationDenied);
            }
            // Per-request client: never reuse a pooled connection or follow a second destination.
            let client = reqwest::Client::builder()
                .use_rustls_tls()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .https_only(true)
                .resolve(host, SocketAddr::new(request.address, request.port))
                .build()
                .map_err(|_| Unreachable)?;
            let mut post = client.post(url).body(request.body);
            for (name, value) in request.headers {
                let mut header = HeaderValue::from_str(&value).map_err(|_| InvalidRequest)?;
                header.set_sensitive(matches!(name.as_str(), "authorization" | "x-api-key"));
                post = post.header(name, header);
            }
            let response = tokio::select! {
                biased;
                _ = signal.cancelled() => return Err(Unreachable),
                res = post.send() => res.map_err(|_| Unreachable)?,
            };
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let body = Box::pin(
                response
                    .bytes_stream()
                    .map(|result| result.map_err(|_| Unreachable)),
            );
            Ok(DialResponse {
                status,
                content_type,
                body: bounded_body(body, signal, transfer_deadline()),
            })
        })
    }
}

fn transfer_deadline() -> Instant {
    Instant::now() + Duration::from_millis(AI_RUN_TIMEOUT_MS as u64)
}
fn bounded_body(body: DialBody, signal: CancellationToken, deadline: Instant) -> DialBody {
    Box::pin(stream::try_unfold(
        (body, AI_WIRE_BYTES, signal),
        move |(mut body, left, signal)| async move {
            let next = tokio::select! {
                biased;
                _ = signal.cancelled() => return Err(Unreachable),
                item = timeout_at(deadline, body.next()) => item.map_err(|_| Unreachable)?,
            };
            let Some(chunk) = next.transpose()? else {
                return Ok(None);
            };
            let left = left.checked_sub(chunk.len()).ok_or(TooLarge)?;
            Ok(Some((chunk, (body, left, signal))))
        },
    ))
}

fn reflected(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(s) => s.contains(secret),
        Value::Array(items) => items.iter().any(|item| reflected(item, secret)),
        Value::Object(fields) => fields.values().any(|item| reflected(item, secret)),
        _ => false,
    }
}

// Parse data as the SSE consumer will, but forward the original event verbatim.
// A short credential can also be a field name, delimiter, or JSON syntax.
fn check_event(event: &[u8], secret: &str) -> Result<(), EgressError> {
    use EgressError::Unreachable as Blocked;
    let text = std::str::from_utf8(event).map_err(|_| EgressError::InvalidRequest)?;
    let mut data = String::new();
    for line in text.trim_start_matches('\u{feff}').split(['\r', '\n']) {
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        if name == "data" {
            data.push_str(value);
            data.push('\n');
        } else if value.contains(secret)
            || (!matches!(name, "event" | "id" | "retry") && name.contains(secret))
        {
            return Err(Blocked);
        }
    }
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(());
    }
    let leaked = if data.starts_with(['{', '[', '"']) {
        let json = serde_json::from_str(data).map_err(|_| Blocked)?;
        reflected(&json, secret)
    } else {
        data.contains(secret)
    };
    if leaked {
        return Err(Blocked);
    }
    Ok(())
}

// Input is already bounded by AI_WIRE_BYTES. Hold one complete SSE event until
// its blank terminator arrives, including split CR/LF, UTF-8 and JSON escapes.
// Valid events are forwarded verbatim; a rejected event releases no bytes.
#[derive(Default)]
struct SseGuard {
    event: Vec<u8>,
    line_len: usize,
    pending_cr: bool,
}
impl SseGuard {
    fn finish_event(&mut self, secret: &str, output: &mut Vec<u8>) -> Result<(), EgressError> {
        if self.event.is_empty() {
            return Ok(());
        }
        check_event(&self.event, secret)?;
        output.append(&mut self.event);
        Ok(())
    }
    fn push(&mut self, chunk: Bytes, secret: &str) -> Result<Vec<u8>, EgressError> {
        let mut output = Vec::new();
        let mut offset = 0;
        while offset < chunk.len() {
            let byte = chunk[offset];
            if self.pending_cr {
                self.pending_cr = false;
                if byte == b'\n' {
                    self.event.push(byte);
                    offset += 1;
                    if self.line_len == 0 {
                        self.finish_event(secret, &mut output)?;
                    } else {
                        self.line_len = 0;
                    }
                    continue;
                }
                // The CR was a standalone line ending; decide its effect before
                // processing the next byte.
                if self.line_len == 0 {
                    self.finish_event(secret, &mut output)?;
                } else {
                    self.line_len = 0;
                }
            }
            match byte {
                b'\r' => {
                    self.event.push(byte);
                    self.pending_cr = true;
                }
                b'\n' => {
                    self.event.push(byte);
                    if self.line_len == 0 {
                        self.finish_event(secret, &mut output)?;
                    } else {
                        self.line_len = 0;
                    }
                }
                _ => {
                    self.event.push(byte);
                    self.line_len += 1;
                }
            }
            offset += 1;
        }
        Ok(output)
    }
}
fn guard_credential(body: DialBody, secret: zeroize::Zeroizing<String>) -> DialBody {
    Box::pin(stream::try_unfold(
        (body.fuse(), secret, SseGuard::default()),
        |(mut body, secret, mut guard)| async move {
            while let Some(chunk) = body.next().await {
                let output = guard.push(chunk?, &secret)?;
                if !output.is_empty() {
                    return Ok(Some((Bytes::from(output), (body, secret, guard))));
                }
            }
            if guard.event.is_empty() && !guard.pending_cr {
                return Ok(None);
            }
            guard.pending_cr = false;
            let mut output = Vec::new();
            guard.finish_event(&secret, &mut output)?;
            if output.is_empty() {
                return Ok(None);
            }
            Ok(Some((Bytes::from(output), (body, secret, guard))))
        },
    ))
}

fn validate_body(request: &[u8], model: &str, tools: &[&str]) -> Result<Bytes, EgressError> {
    if request.len() > AI_WIRE_BYTES {
        return Err(TooLarge);
    }
    let value: Value = serde_json::from_slice(request).map_err(|_| InvalidRequest)?;
    let json = value.as_object().ok_or(InvalidRequest)?;
    if value["model"] != model
        || value["stream"] != true
        || !value["messages"].is_array()
        || ["mcp_servers", "container", "fallbacks"]
            .iter()
            .any(|key| json.contains_key(*key))
    {
        return Err(InvalidRequest);
    }
    if let Some(list) = json.get("tools") {
        for tool in list.as_array().ok_or(InvalidRequest)? {
            if tool.get("type").is_some_and(|kind| kind != "custom")
                || !tool["name"]
                    .as_str()
                    .is_some_and(|name| tools.contains(&name))
                || !tool["input_schema"].is_object()
            {
                return Err(InvalidRequest);
            }
        }
    }
    let body = serde_json::to_vec(&value).map_err(|_| InvalidRequest)?;
    if body.len() > AI_WIRE_BYTES {
        return Err(TooLarge);
    }
    Ok(body.into())
}

fn safe_header(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .filter(|v| (1..=1024).contains(&v.len()) && v.bytes().all(|b| (0x20..=0x7e).contains(&b)))
}

fn upstream_headers(
    url: &Url,
    conn: &ProbeSnapshot,
    headers: &RelayHeaders,
    size: usize,
) -> Vec<(String, String)> {
    let mut out = vec![
        ("host".into(), url.authority().to_string()),
        ("content-type".into(), "application/json".into()),
        ("accept".into(), "text/event-stream".into()),
        ("content-length".into(), size.to_string()),
        (
            "anthropic-version".into(),
            safe_header(&headers.anthropic_version)
                .unwrap_or("2023-06-01")
                .to_string(),
        ),
    ];
    if let Some(beta) = safe_header(&headers.anthropic_beta) {
        out.push(("anthropic-beta".into(), beta.to_string()));
    }
    if conn.kind == ProviderKind::ClaudeApi || conn.auth_header == AuthHeader::XApiKey {
        out.push(("x-api-key".into(), conn.secret.to_string()));
    } else {
        out.push((
            "authorization".into(),
            format!("Bearer {}", conn.secret.as_str()),
        ));
    }
    out
}

async fn probe_message(mut body: DialBody, secret: &str) -> Option<String> {
    let mut bytes = Vec::new();
    while let Some(item) = body.next().await {
        let chunk = item.ok()?;
        if chunk.len() > 8192 - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let json: Value = serde_json::from_slice(&bytes).ok()?;
    let candidate = json
        .pointer("/error/message")
        .filter(|v| !v.is_null())
        .or_else(|| json.get("message"))?
        .as_str()?;
    if candidate.to_lowercase().contains(&secret.to_lowercase()) {
        return None;
    }
    let message = validate_probe_message(candidate)?;
    let trimmed = message.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub async fn relay_messages(
    request: &[u8],
    conn: &ProbeSnapshot,
    policy: &RelayPolicy<'_>,
    dial: &dyn PinnedDialer,
    signal: CancellationToken,
) -> Result<Response, EgressError> {
    relay_messages_with_headers(
        request,
        &RelayHeaders::default(),
        conn,
        policy,
        dial,
        signal,
    )
    .await
}

pub async fn relay_messages_with_headers(
    request: &[u8],
    headers: &RelayHeaders,
    conn: &ProbeSnapshot,
    policy: &RelayPolicy<'_>,
    dial: &dyn PinnedDialer,
    signal: CancellationToken,
) -> Result<Response, EgressError> {
    relay_for_call(
        request,
        headers,
        conn,
        policy,
        dial,
        signal.clone(),
        &signal,
    )
    .await
}

pub(super) async fn relay_for_call(
    request: &[u8],
    headers: &RelayHeaders,
    conn: &ProbeSnapshot,
    policy: &RelayPolicy<'_>,
    dial: &dyn PinnedDialer,
    signal: CancellationToken,
    caller: &CancellationToken,
) -> Result<Response, EgressError> {
    let deadline = transfer_deadline();
    let cancelled = || signal.is_cancelled() || caller.is_cancelled() || Instant::now() >= deadline;
    let send = async {
        let body = validate_body(request, &conn.model, policy.tool_names)?;
        if !(1..=4096).contains(&conn.secret.len())
            || !conn.secret.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(EgressError::AuthFailed { status: None });
        }
        let base = match conn.kind {
            ProviderKind::ClaudeApi => CLAUDE_ORIGIN.to_owned(),
            ProviderKind::AnthropicGateway => {
                checked_gateway_base(conn.base_url.as_deref().ok_or(DestinationDenied)?)?
            }
        };
        let url = Url::parse(&base).map_err(|_| DestinationDenied)?;
        let host = hostname(&url)?;
        let port = url.port().unwrap_or(443);
        let address = match host.parse() {
            Ok(ip) => ip,
            Err(_) => {
                tracing::info!(target: "ponta_studio::ai::diagnostics", "provider_resolving");
                let address = checked_answers(dial.resolve(host, port).await)?[0];
                tracing::info!(target: "ponta_studio::ai::diagnostics", "provider_resolved");
                address
            }
        };
        if cancelled() {
            return Err(Unreachable);
        }
        tracing::info!(target: "ponta_studio::ai::diagnostics", "provider_dispatch");
        let upstream = dial
            .dial(
                DialRequest {
                    address,
                    servername: host.to_string(),
                    port,
                    path: format!("{}/v1/messages", url.path().trim_end_matches('/')),
                    headers: upstream_headers(&url, conn, headers, body.len()),
                    body,
                },
                signal.clone(),
            )
            .await?;
        let status = upstream.status;
        tracing::info!(target: "ponta_studio::ai::diagnostics", status, "provider_headers");
        let media = upstream
            .content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if status == 200 && media == "text/event-stream" {
            let body = bounded_body(upstream.body, signal.clone(), deadline);
            let mut response = Response::new(Body::from_stream(guard_credential(
                body,
                conn.secret.clone(),
            )));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            return Ok(response);
        }
        if let Some(callback) = policy
            .on_probe_response
            .filter(|_| (100..=599).contains(&status))
        {
            let message = if matches!(
                media.as_str(),
                "application/json" | "application/problem+json"
            ) && (status == 200 || status >= 400)
            {
                timeout(
                    Duration::from_millis(500),
                    probe_message(upstream.body, &conn.secret),
                )
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            if cancelled() {
                return Err(Unreachable);
            }
            callback(status, message.as_deref().map(str::as_bytes));
        }
        Err(if matches!(status, 401 | 403) {
            EgressError::AuthFailed {
                status: Some(status),
            }
        } else {
            EgressError::Incompatible { status }
        })
    };
    tokio::select! {
        biased;
        _ = signal.cancelled() => Err(Unreachable),
        _ = caller.cancelled() => Err(Unreachable),
        result = timeout_at(deadline, send) => result.unwrap_or(Err(Unreachable)),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use futures_util::stream;
    use serde_json::json;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    pub const DATA: &[u8] = br#"{"model":"demo","messages":[],"stream":true}"#;
    pub fn snapshot() -> ProbeSnapshot {
        ProbeSnapshot {
            id: "id".into(),
            kind: ProviderKind::AnthropicGateway,
            model: "demo".into(),
            base_url: Some("https://Gateway.Example:8443/prefix///".into()),
            auth_header: AuthHeader::Bearer,
            secret: String::from("DummyKey").into(),
        }
    }
    #[derive(Default)]
    pub struct Fake {
        pub requests: Mutex<Vec<DialRequest>>,
        resolutions: AtomicUsize,
        pub cancel_on_resolve: Option<CancellationToken>,
        answers: Option<Vec<IpAddr>>,
        reply: Mutex<Option<Result<DialResponse, EgressError>>>,
    }
    impl Fake {
        pub fn once(reply: DialResponse) -> Self {
            Self::with_result(Ok(reply))
        }
        pub fn with_result(reply: Result<DialResponse, EgressError>) -> Self {
            Self {
                reply: Mutex::new(Some(reply)),
                ..Self::default()
            }
        }
    }
    pub fn response(status: u16, media: &str, data: Vec<u8>) -> DialResponse {
        DialResponse {
            status,
            content_type: media.into(),
            body: Box::pin(stream::iter([Ok(data.into())])),
        }
    }
    impl PinnedDialer for Fake {
        fn resolve<'a>(
            &'a self,
            host: &'a str,
            port: u16,
        ) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
            Box::pin(async move {
                assert!(matches!(
                    (host, port),
                    ("gateway.example", 8443) | ("api.anthropic.com", 443)
                ));
                let n = self.resolutions.fetch_add(1, Ordering::SeqCst);
                if let Some(caller) = &self.cancel_on_resolve {
                    caller.cancel();
                }
                Ok(self
                    .answers
                    .clone()
                    .unwrap_or_else(|| vec![IpAddr::from([1, 1, 1, n as u8 + 1])]))
            })
        }
        fn dial(
            &self,
            request: DialRequest,
            _: CancellationToken,
        ) -> BoxFuture<'_, Result<DialResponse, EgressError>> {
            Box::pin(async move {
                self.requests.lock().unwrap().push(request);
                self.reply.lock().unwrap().take().unwrap_or_else(|| {
                    Ok(response(
                        200,
                        "Text/Event-Stream; charset=utf-8",
                        b"event".to_vec(),
                    ))
                })
            })
        }
    }
    const POLICY: RelayPolicy<'static> = RelayPolicy {
        tool_names: &["allowed"],
        on_probe_response: None,
    };

    #[test]
    fn rejects_nonpublic_and_reserved_addresses() {
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "127.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "192.0.2.1",
            "192.31.196.1",
            "192.52.193.1",
            "192.175.48.1",
            "2620:4f:8000::1",
            "198.19.1.2",
            "198.51.100.1",
            "203.0.113.10",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
            "4000::1",
        ] {
            assert!(!public_address(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "8.8.8.8", "2606:4700::1111"] {
            assert!(public_address(ip.parse().unwrap()));
        }
    }
    #[test]
    fn gateway_checks_labels_suffixes_and_canonical_ip() {
        for host in [
            "localhost",
            "foo.localhost",
            "foo.local",
            "foo.internal",
            "foo.home.arpa",
            "home.arpa",
            "foo",
            "host.",
            "-a.test",
            "a-.test",
            "a..b",
            "bad_name.test",
            "127.1",
            "[::1]",
            "[fe80::1%25eth]",
            &format!("{}.test", "x".repeat(64)),
            &"test.".repeat(51),
        ] {
            assert!(!gateway_rules_ok(&format!("https://{host}")), "{host}");
        }
        for url in [
            "https://8.8.8.8/x",
            "https://[2606:4700::1111]",
            " HTTPS://A-B.Example:8443/path/ ",
        ] {
            assert!(gateway_rules_ok(url));
        }
    }
    #[test]
    fn only_bounded_all_public_answers_and_literals_pass() {
        let ip = IpAddr::from([8, 8, 8, 8]);
        for answers in [vec![], vec![ip, IpAddr::from([127, 0, 0, 1])], vec![ip; 65]] {
            assert_eq!(
                resolve_public("gw.test", 443, &|_, _| Ok(answers.clone())),
                Err(EgressError::DestinationDenied)
            );
        }
        assert_eq!(
            resolve_public("gw.test", 443, &|_, _| Err(io::ErrorKind::NotFound.into())),
            Err(EgressError::Unreachable)
        );
        assert_eq!(
            resolve_public("gw.test", 443, &|_, _| Ok(vec![ip; 64]))
                .unwrap()
                .len(),
            64
        );
        assert_eq!(
            resolve_public("8.8.8.8", 443, &|_, _| panic!()).unwrap(),
            vec![ip]
        );
        for invalid in ["127.0.0.1", "::1%zone", "bad..test"] {
            assert_eq!(
                resolve_public(invalid, 443, &|_, _| panic!()),
                Err(EgressError::DestinationDenied)
            );
        }
    }
    #[tokio::test]
    async fn invalid_input_never_resolves_or_dials() {
        let fake = Fake::default();
        for (key, val) in [
            ("model", json!("other")),
            ("stream", json!(false)),
            ("messages", json!({})),
            ("mcp_servers", json!(null)),
            ("container", json!(false)),
            ("fallbacks", json!([])),
            ("tools", json!({})),
            ("tools", json!([null])),
            ("tools", json!([{"name":"wrong","input_schema":{}}])),
            ("tools", json!([{"name":"allowed","input_schema":[]}])),
            (
                "tools",
                json!([{"type":"server","name":"allowed","input_schema":{}}]),
            ),
        ] {
            let mut value: serde_json::Value = serde_json::from_slice(DATA).unwrap();
            value[key] = val;
            assert_eq!(
                relay_messages(
                    value.to_string().as_bytes(),
                    &snapshot(),
                    &POLICY,
                    &fake,
                    CancellationToken::new()
                )
                .await
                .unwrap_err(),
                EgressError::InvalidRequest
            );
        }
        for bad in [b"[]".as_slice(), b"{", b"null"] {
            assert_eq!(
                relay_messages(bad, &snapshot(), &POLICY, &fake, CancellationToken::new())
                    .await
                    .unwrap_err(),
                EgressError::InvalidRequest
            );
        }
        let mut large = DATA.to_vec();
        large.resize(AI_WIRE_BYTES + 1, b' ');
        assert_eq!(
            relay_messages(
                &large,
                &snapshot(),
                &POLICY,
                &fake,
                CancellationToken::new()
            )
            .await
            .unwrap_err(),
            EgressError::TooLarge
        );
        let mut expanding = br#"{"model":"demo","messages":[1e10],"stream":true,"pad":""#.to_vec();
        expanding.resize(AI_WIRE_BYTES - 2, b'x');
        expanding.extend_from_slice(br#""}"#);
        assert_eq!(
            relay_messages(
                &expanding,
                &snapshot(),
                &POLICY,
                &fake,
                CancellationToken::new()
            )
            .await
            .unwrap_err(),
            EgressError::TooLarge
        );
        for key in ["", "x y", "x\n", "ä", &"x".repeat(4097)] {
            let mut conn = snapshot();
            conn.secret = key.to_owned().into();
            assert_eq!(
                relay_messages(DATA, &conn, &POLICY, &fake, CancellationToken::new())
                    .await
                    .unwrap_err(),
                EgressError::AuthFailed { status: None }
            );
        }
        assert_eq!(fake.resolutions.load(Ordering::SeqCst), 0);
        assert!(fake.requests.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn pins_each_request_and_rebuilds_headers_and_path() {
        let fake = Fake::default();
        let mut conn = snapshot();
        let data=br#"{ "model":"demo","messages":[],"stream":true,"tools":[{"type":"custom","name":"allowed","input_schema":{}}]}"#;
        for (i, (version, beta)) in [
            ("new", "feature"),
            ("old\r\n", "\t"),
            ("", &"a".repeat(1025)[..]),
        ]
        .into_iter()
        .enumerate()
        {
            if i == 1 {
                conn.auth_header = AuthHeader::XApiKey;
            }
            if i == 2 {
                conn.kind = ProviderKind::ClaudeApi;
                conn.auth_header = AuthHeader::Bearer;
            }
            let headers = RelayHeaders {
                anthropic_version: Some(version.into()),
                anthropic_beta: Some(beta.into()),
            };
            let res = relay_messages_with_headers(
                data,
                &headers,
                &conn,
                &POLICY,
                &fake,
                CancellationToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(res.headers()["content-type"], "text/event-stream");
            assert_eq!(
                axum::body::to_bytes(res.into_body(), 10).await.unwrap(),
                "event"
            );
            let requests = fake.requests.lock().unwrap();
            let req = &requests[i];
            assert_eq!(req.address, IpAddr::from([1, 1, 1, i as u8 + 1]));
            let get = |name: &str| {
                req.headers
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.as_str())
            };
            if i == 2 {
                assert_eq!(req.servername, "api.anthropic.com");
                assert_eq!(req.port, 443);
                assert_eq!(req.path, "/v1/messages");
                assert_eq!(get("host"), Some("api.anthropic.com"));
            } else {
                assert_eq!(req.servername, "gateway.example");
                assert_eq!(req.port, 8443);
                assert_eq!(req.path, "/prefix/v1/messages");
                assert_eq!(get("host"), Some("gateway.example:8443"));
            }
            assert_eq!(
                get("anthropic-version"),
                Some(if i == 0 { "new" } else { "2023-06-01" })
            );
            assert_eq!(get("anthropic-beta"), (i == 0).then_some("feature"));
            assert_eq!(get("authorization"), (i == 0).then_some("Bearer DummyKey"));
            assert_eq!(get("x-api-key"), (i != 0).then_some("DummyKey"));
            assert_eq!(
                get("content-length").unwrap().parse::<usize>().unwrap(),
                req.body.len()
            );
            assert!(!req.body.contains(&b' '));
        }
    }
    #[tokio::test]
    async fn no_redirects_or_error_body_reads_for_edits() {
        for status in [301, 302, 303, 307, 308, 401, 403, 200] {
            let fake = Fake::once(unreadable(status));
            let err = relay_messages(DATA, &snapshot(), &POLICY, &fake, CancellationToken::new())
                .await
                .unwrap_err();
            assert_eq!(
                err,
                if matches!(status, 401 | 403) {
                    EgressError::AuthFailed {
                        status: Some(status),
                    }
                } else {
                    EgressError::Incompatible { status }
                }
            );
            assert_eq!(fake.requests.lock().unwrap().len(), 1);
        }
        fn unreadable(status: u16) -> DialResponse {
            DialResponse {
                status,
                content_type: "application/json".into(),
                body: Box::pin(stream::poll_fn(|_| panic!("read edit body"))),
            }
        }
    }
    #[tokio::test]
    async fn probe_detail_only_contains_validated_prose() {
        for (reply, want) in [
            (
                response(
                    401,
                    "application/problem+json",
                    br#"{"error":{"message":" Model access denied. "}}"#.to_vec(),
                ),
                Some("Model access denied."),
            ),
            (
                response(
                    200,
                    "application/json",
                    br#"{"message":"Try later."}"#.to_vec(),
                ),
                Some("Try later."),
            ),
            (
                response(
                    403,
                    "application/json",
                    br#"{"message":"DUMMYKEY invalid."}"#.to_vec(),
                ),
                None,
            ),
            (
                response(
                    400,
                    "application/json",
                    br#"{"message":"password exposed"}"#.to_vec(),
                ),
                None,
            ),
            (response(500, "application/json", b"bad".to_vec()), None),
            (
                response(
                    500,
                    "application/json",
                    [br#"{"message":"Hello."}"#.as_slice(), &[b' '; 8192]].concat(),
                ),
                None,
            ),
            (
                response(302, "application/json", br#"{"message":"Moved."}"#.to_vec()),
                None,
            ),
            (
                response(400, "text/plain", br#"{"message":"Hello."}"#.to_vec()),
                None,
            ),
            (
                DialResponse {
                    status: 400,
                    content_type: "application/json".into(),
                    body: Box::pin(stream::iter([Err(EgressError::Unreachable)])),
                },
                None,
            ),
        ] {
            let status = reply.status;
            let fake = Fake::once(reply);
            let detail = Mutex::new(None);
            let callback = |status, bytes: Option<&[u8]>| {
                *detail.lock().unwrap() = Some((
                    status,
                    bytes.map(|b| String::from_utf8(b.to_vec()).unwrap()),
                ));
                None
            };
            let policy = RelayPolicy {
                on_probe_response: Some(&callback),
                ..POLICY
            };
            assert!(
                relay_messages(DATA, &snapshot(), &policy, &fake, CancellationToken::new())
                    .await
                    .is_err()
            );
            assert_eq!(
                detail.into_inner().unwrap(),
                Some((status, want.map(str::to_string)))
            );
        }
    }
    #[tokio::test]
    async fn cancellation_during_probe_read_skips_callback() {
        let token = CancellationToken::new();
        let cancel = token.clone();
        let fake = Fake::once(DialResponse {
            status: 401,
            content_type: "application/json".into(),
            body: Box::pin(stream::poll_fn(move |_| {
                cancel.cancel();
                std::task::Poll::Pending
            })),
        });
        let policy = RelayPolicy {
            on_probe_response: Some(&|_, _| panic!("stale callback")),
            ..POLICY
        };
        assert_eq!(
            relay_messages(DATA, &snapshot(), &policy, &fake, token)
                .await
                .unwrap_err(),
            EgressError::Unreachable
        );
    }
    #[tokio::test]
    async fn relay_rejects_mixed_dns_before_dial() {
        let fake = Fake {
            answers: Some(vec![
                IpAddr::from([1, 1, 1, 1]),
                IpAddr::from([10, 0, 0, 1]),
            ]),
            ..Fake::default()
        };
        let result =
            relay_messages(DATA, &snapshot(), &POLICY, &fake, CancellationToken::new()).await;
        assert_eq!(result.unwrap_err(), EgressError::DestinationDenied);
        assert!(fake.requests.lock().unwrap().is_empty());
    }

    async fn sse_chunks(secret: &str, wire: &str) -> axum::body::BodyDataStream {
        let mut conn = snapshot();
        conn.secret = secret.to_owned().into();
        let chunks = wire
            .bytes()
            .map(|b| Ok(Bytes::from(vec![b])))
            .collect::<Vec<_>>();
        let fake = Fake::once(DialResponse {
            status: 200,
            content_type: "text/event-stream".into(),
            body: Box::pin(stream::iter(chunks)),
        });
        relay_messages(DATA, &conn, &POLICY, &fake, CancellationToken::new())
            .await
            .unwrap()
            .into_body()
            .into_data_stream()
    }

    #[tokio::test]
    async fn rejects_decoded_json_reflection_before_releasing_any_event_bytes() {
        for (key, encoded) in [
            (r#"ab"cd"#, r#"ab\"cd"#),
            (r"ab\cd", r"ab\\cd"),
            ("DummyKey", r"D\u0075mmy\u004bey"),
        ] {
            for newline in ["\r\n", "\n", "\r"] {
                let value = format!("{{\"value\":\"Bearer {encoded}\"}}");
                let parts = ["{\"items\":[", &value, "]}"];
                let wire = format!(
                    "event: ping{newline}{}{newline}",
                    parts
                        .iter()
                        .map(|part| format!("data: {part}"))
                        .collect::<Vec<_>>()
                        .join(newline)
                );
                assert_eq!(wire.matches("data: {\"items\":[").count(), 1);
                assert!(wire.contains(&value));
                for formatting in ["normal", "no-space", "crlf-split"] {
                    let mut raw = wire.clone();
                    let mut chunks = Vec::new();
                    if formatting == "no-space" {
                        raw = wire.replace("data: ", "data:");
                    }
                    for byte in raw.bytes() {
                        if formatting == "crlf-split" && byte == b'\r' {
                            chunks.push(Ok(Bytes::from_static(b"\r")));
                        } else {
                            chunks.push(Ok(Bytes::from(vec![byte])));
                        }
                    }
                    let fake = Fake::once(DialResponse {
                        status: 200,
                        content_type: "text/event-stream".into(),
                        body: Box::pin(stream::iter(chunks)),
                    });
                    let mut conn = snapshot();
                    conn.secret = key.to_owned().into();
                    let mut body =
                        relay_messages(DATA, &conn, &POLICY, &fake, CancellationToken::new())
                            .await
                            .unwrap()
                            .into_body()
                            .into_data_stream();
                    let mut seen = Vec::new();
                    while let Some(chunk) = body.next().await {
                        if let Ok(bytes) = chunk {
                            seen.extend_from_slice(&bytes);
                        }
                    }
                    assert!(
                        seen.is_empty(),
                        "{key:?} {encoded:?} {newline:?} {formatting} leaked {seen:?}"
                    );
                }
                let mut body = sse_chunks(key, &wire).await;
                let output = timeout(Duration::from_secs(1), async {
                    let mut output = Vec::new();
                    while let Some(chunk) = body.next().await {
                        if let Ok(bytes) = chunk {
                            output.extend_from_slice(&bytes);
                        }
                    }
                    output
                })
                .await
                .unwrap();
                assert!(
                    output.is_empty(),
                    "{key:?} {encoded:?} {newline:?} leaked {output:?}"
                );
                let valid = format!("event: ping{newline}data: {{\"items\":[{newline}data: {{\"value\":\"ok\"}}]}}{newline}{newline}");
                let mut body = sse_chunks(key, &valid).await;
                let mut output = Vec::new();
                while let Some(chunk) = body.next().await {
                    output.extend_from_slice(&chunk.unwrap());
                }
                assert_eq!(output, valid.as_bytes(), "{key:?}");
            }
        }
    }

    #[tokio::test]
    async fn short_credentials_do_not_match_sse_or_json_syntax() {
        let wire = "event: ping\r\ndata: {\"data\":\"ok\"}\r\n\r\ndata: {\"type\":\"ping\"}\n\n";
        for key in ["a", "data", "\"", ":", "{"] {
            let mut body = sse_chunks(key, wire).await;
            let mut output = Vec::new();
            while let Some(chunk) = body.next().await {
                output.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(output, wire.as_bytes());
        }
        let mut reflected = sse_chunks("a", "data: {\"text\":\"a\"}\n\n").await;
        assert!(reflected.next().await.unwrap().is_err());
    }

    #[tokio::test]
    async fn complete_event_streams_without_waiting_for_eof() {
        let event = Bytes::from_static(b"data: {\"type\":\"ping\"}\n\n");
        let fake = Fake::once(DialResponse {
            status: 200,
            content_type: "text/event-stream".into(),
            body: Box::pin(stream::iter([Ok(event.clone())]).chain(stream::pending())),
        });
        let mut body = relay_messages(DATA, &snapshot(), &POLICY, &fake, CancellationToken::new())
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        assert_eq!(
            timeout(Duration::from_secs(1), body.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            event
        );
    }

    #[tokio::test]
    async fn never_forwards_reflected_credentials_even_across_sse_chunks() {
        for (end, reflected) in [("myKey", true), ("myEvent", false)] {
            let fake = Fake::once(DialResponse {
                status: 200,
                content_type: "text/event-stream".into(),
                body: Box::pin(stream::iter([
                    Ok(Bytes::from_static(b"data: Dum")),
                    Ok(Bytes::from_static(end.as_bytes())),
                ])),
            });
            let mut body =
                relay_messages(DATA, &snapshot(), &POLICY, &fake, CancellationToken::new())
                    .await
                    .unwrap()
                    .into_body()
                    .into_data_stream();
            let mut output = Vec::new();
            while let Some(Ok(chunk)) = body.next().await {
                output.extend_from_slice(&chunk);
            }
            assert_eq!(
                output,
                if reflected {
                    b"".as_slice()
                } else {
                    b"data: DummyEvent"
                }
            );
        }
    }

    #[tokio::test]
    async fn stalled_probe_error_read_returns_only_status() {
        let fake = Fake::once(DialResponse {
            status: 403,
            content_type: "application/json".into(),
            body: Box::pin(stream::pending()),
        });
        let count = AtomicUsize::new(0);
        let capture = |status, bytes: Option<&[u8]>| {
            assert_eq!(status, 403);
            assert!(bytes.is_none());
            count.fetch_add(1, Ordering::SeqCst);
            None
        };
        let policy = RelayPolicy {
            on_probe_response: Some(&capture),
            ..POLICY
        };
        let conn = snapshot();
        let result = timeout(
            Duration::from_secs(2),
            relay_messages(DATA, &conn, &policy, &fake, CancellationToken::new()),
        )
        .await
        .unwrap();
        assert_eq!(
            result.unwrap_err(),
            EgressError::AuthFailed { status: Some(403) }
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stream_is_bounded_across_chunks_and_stops_on_cancel() {
        for cancel in [true, false] {
            let signal = CancellationToken::new();
            let fake = Fake::once(DialResponse {
                status: 200,
                content_type: "text/event-stream".into(),
                body: Box::pin(stream::iter([
                    Ok([vec![b'x'; AI_WIRE_BYTES - 2], b"\n\n".to_vec()]
                        .concat()
                        .into()),
                    Ok(Bytes::from_static(b"x")),
                ])),
            });
            let mut body = relay_messages(DATA, &snapshot(), &POLICY, &fake, signal.clone())
                .await
                .unwrap()
                .into_body()
                .into_data_stream();
            if cancel {
                signal.cancel();
            } else {
                assert_eq!(body.next().await.unwrap().unwrap().len(), AI_WIRE_BYTES);
            }
            assert!(body.next().await.unwrap().is_err());
        }
    }
}
