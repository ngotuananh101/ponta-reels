use super::{
    egress::{EgressError, RelayHeaders, RelayIncoming},
    proxy::ProxyRelayError,
};
use crate::contracts::AI_WIRE_BYTES;
use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    response::{IntoResponse, Response},
    routing::post,
    Extension, Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::{future::BoxFuture, stream, StreamExt};
use http::{header, HeaderMap, StatusCode};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use serde_json::json;
use std::{io, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
    time::{sleep_until, Instant},
};
use tokio_util::sync::CancellationToken;

const PATH: &str = "/private/ai/messages";
pub type Handler = Arc<
    dyn Fn(
            RelayIncoming,
            CancellationToken,
        ) -> BoxFuture<'static, Result<Response, ProxyRelayError>>
        + Send
        + Sync,
>;

struct RelayState {
    capability: String,
    handler: Handler,
    shutdown: CancellationToken,
}

pub struct RelayServer {
    pub port: u16,
    pub capability: String,
    pub url: String,
    shutdown: CancellationToken,
    task: Option<JoinHandle<io::Result<()>>>,
}
impl RelayServer {
    pub async fn start(
        capability: String,
        handler: Handler,
        shutdown: CancellationToken,
    ) -> io::Result<Self> {
        if capability.len() != 43
            || !URL_SAFE_NO_PAD
                .decode(&capability)
                .is_ok_and(|bytes| bytes.len() == 32)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let url = format!("http://127.0.0.1:{port}{PATH}");
        let shutdown = shutdown.child_token();
        let state = Arc::new(RelayState {
            capability: capability.clone(),
            handler,
            shutdown: shutdown.clone(),
        });
        let app = Router::new().route(PATH, post(forward)).with_state(state);
        let task = tokio::spawn(serve(listener, app, shutdown.clone()));
        Ok(Self {
            port,
            capability,
            url,
            shutdown,
            task: Some(task),
        })
    }
    pub async fn wait(mut self) -> io::Result<()> {
        self.task
            .take()
            .unwrap()
            .await
            .map_err(|_| io::Error::other("RELAY_STOPPED"))?
    }
}
impl Drop for RelayServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn serve(listener: TcpListener, app: Router, shutdown: CancellationToken) -> io::Result<()> {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                // One request per connection: the intake deadline starts at accept,
                // not after parsing the headers. No deadline on the outgoing SSE here.
                let deadline = Instant::now() + Duration::from_secs(10);
                let service = TowerToHyperService::new(app.clone().layer(Extension(deadline)));
                connections.spawn(async move {
                    let _ = http1::Builder::new()
                        .keep_alive(false)
                        .max_buf_size(16_384)
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5))
                        .serve_connection(TokioIo::new(socket), service)
                        .await;
                });
            }
        }
    }
    connections.shutdown().await;
    Ok(())
}

fn authorized(headers: &HeaderMap, expected: &str) -> bool {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let Some((scheme, token)) = auth
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
    else {
        return false;
    };
    if auth.next().is_some()
        || !scheme.eq_ignore_ascii_case("Bearer")
        || token.len() != expected.len()
    {
        return false;
    }
    // Fixed length. Keep the optimizer from substituting early-exit equality.
    let mut difference = 0u8;
    for (a, b) in token.bytes().zip(expected.bytes()) {
        difference |= std::hint::black_box(a ^ b);
    }
    difference == 0
}
fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"code":code}))).into_response()
}
fn denied() -> Response {
    error(StatusCode::FORBIDDEN, "ATTEMPT_DENIED")
}
fn too_large() -> Response {
    error(StatusCode::PAYLOAD_TOO_LARGE, "TOO_LARGE")
}

async fn forward(
    State(state): State<Arc<RelayState>>,
    Extension(deadline): Extension<Instant>,
    request: Request,
) -> Response {
    let headers = request.headers();
    if !authorized(headers, &state.capability) {
        return denied();
    }
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    if types.next().is_none_or(|v| v != "application/json") || types.next().is_some() {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "INVALID_REQUEST");
    }
    let read = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let headers = RelayHeaders {
        anthropic_version: read("anthropic-version"),
        anthropic_beta: read("anthropic-beta"),
    };
    let caller = state.shutdown.child_token();
    let guard = caller.clone().drop_guard();
    let body = tokio::select! {
        biased;
        _ = caller.cancelled() => return denied(),
        _ = sleep_until(deadline) => return error(StatusCode::REQUEST_TIMEOUT, "REQUEST_TIMEOUT"),
        result = to_bytes(request.into_body(), AI_WIRE_BYTES) => match result {
            Ok(data) => data.to_vec(),
            Err(_) => return too_large(),
        }
    };
    let incoming = RelayIncoming { headers, body };
    let result = tokio::select! {
        biased;
        _ = caller.cancelled() => return denied(),
        result = (state.handler)(incoming, caller.clone()) => result,
    };
    let response = match result {
        Err(ProxyRelayError::AttemptDenied) => return denied(),
        Err(ProxyRelayError::Egress(EgressError::InvalidRequest)) => {
            return error(StatusCode::BAD_REQUEST, "INVALID_REQUEST")
        }
        Err(ProxyRelayError::Egress(EgressError::TooLarge)) => return too_large(),
        Err(ProxyRelayError::Egress(_)) => {
            return error(StatusCode::BAD_GATEWAY, "PROVIDER_FAILED")
        }
        Ok(response) => response,
    };
    // During SSE, watch the socket for a peer FIN rather than cancelling when an
    // idle client finishes sending its half of the connection.
    let (parts, body) = response.into_parts();
    let stream = stream::try_unfold(
        (guard, caller, body.into_data_stream()),
        |(guard, caller, mut body)| async move {
            let next = tokio::select! {
                biased;
                _ = caller.cancelled() => return Err(EgressError::Unreachable),
                item = body.next() => item,
            };
            Ok(next
                .transpose()
                .map_err(|_| EgressError::Unreachable)?
                .map(|chunk| (chunk, (guard, caller, body))))
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{
        egress::tests::{snapshot, Fake, DATA},
        proxy::ProviderProxy,
    };
    use reqwest::Client;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn client() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        time::{timeout, Duration},
    };

    async fn intake_server(shutdown: &CancellationToken) -> RelayServer {
        RelayServer::start(
            "A".repeat(43),
            Arc::new(|_, _| Box::pin(async { Ok(Response::new(Body::from("unexpected"))) })),
            shutdown.clone(),
        )
        .await
        .unwrap()
    }
    async fn partial_request(server: &RelayServer, end: &str) -> TcpStream {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port))
            .await
            .unwrap();
        let wire=format!("POST /private/ai/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nConnection: close\r\n{end}",server.capability);
        socket.write_all(wire.as_bytes()).await.unwrap();
        socket
    }
    async fn expect_rejected(mut socket: TcpStream, within: u64) {
        let mut out = Vec::new();
        let result = timeout(Duration::from_secs(within), socket.read_to_end(&mut out))
            .await
            .expect("intake did not stop");
        if let Err(err) = result {
            assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
        }
        assert!(
            out.is_empty() || out.starts_with(b"HTTP/1.1 4"),
            "request reached handler"
        );
    }
    #[tokio::test]
    async fn valid_headers_and_body_forward_with_extra_whitespace() {
        let shutdown = CancellationToken::new();
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        let server = RelayServer::start(
            "A".repeat(43),
            Arc::new(move |incoming, _| {
                assert_eq!(incoming.body, DATA);
                assert_eq!(incoming.headers.anthropic_beta.as_deref(), Some("feature"));
                counter.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(Response::new(Body::from("ok"))) })
            }),
            shutdown.clone(),
        )
        .await
        .unwrap();
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port))
            .await
            .unwrap();
        let wire = format!(
            "POST /private/ai/messages HTTP/1.1\r\nHost: localhost\r\nAuthorization:  Bearer {}\r\nContent-Type:  application/json\r\nAnthropic-Beta: feature\r\nContent-Length: {}\r\n\r\n{}",
            server.capability, DATA.len(), String::from_utf8_lossy(DATA)
        );
        socket.write_all(wire.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        timeout(Duration::from_secs(1), socket.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        let text = String::from_utf8(response).unwrap();
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("transfer-encoding: chunked"), "{headers}");
        assert_eq!(body, "2\r\nok\r\n0\r\n\r\n", "{headers:?}");
        shutdown.cancel();
        server.wait().await.unwrap();
    }

    #[tokio::test]
    async fn oversized_headers_rejected_before_handler() {
        let shutdown = CancellationToken::new();
        let server = intake_server(&shutdown).await;
        let socket =
            partial_request(&server, &format!("X-Pad: {}\r\n\r\n", "x".repeat(16384))).await;
        expect_rejected(socket, 2).await;
        shutdown.cancel();
        server.wait().await.unwrap();
    }
    #[tokio::test]
    async fn incomplete_headers_and_body_expire_during_intake() {
        let shutdown = CancellationToken::new();
        let server = intake_server(&shutdown).await;
        let head = partial_request(&server, "X-Pad: incomplete").await;
        let body = partial_request(&server, "Content-Length: 4\r\n\r\n{").await;
        tokio::join!(expect_rejected(head, 7), expect_rejected(body, 12));
        shutdown.cancel();
        server.wait().await.unwrap();
    }
    #[tokio::test]
    async fn shutdown_interrupts_incomplete_headers_and_body() {
        let shutdown = CancellationToken::new();
        let server = intake_server(&shutdown).await;
        let head = partial_request(&server, "X-Pad: incomplete").await;
        let body = partial_request(&server, "Content-Length: 4\r\n\r\n{").await;
        tokio::task::yield_now().await;
        shutdown.cancel();
        timeout(Duration::from_secs(1), server.wait())
            .await
            .unwrap()
            .unwrap();
        tokio::join!(expect_rejected(head, 1), expect_rejected(body, 1));
    }
    #[tokio::test]
    async fn separate_ports_forward_only_matching_bearer_and_json() {
        let proxy = Arc::new(ProviderProxy::new(Arc::new(Fake::default())));
        let shutdown = CancellationToken::new();
        let deadline = crate::db::now_ms() + 20000;
        let run = proxy
            .open_run(snapshot(), deadline, shutdown.clone())
            .unwrap();
        let probe = proxy
            .open_probe(snapshot(), deadline, shutdown.clone())
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let start = |cap: String| {
            let handler_cap = cap.clone();
            let p = proxy.clone();
            let count = calls.clone();
            RelayServer::start(
                cap,
                Arc::new(move |incoming, caller| {
                    count.fetch_add(1, Ordering::SeqCst);
                    let p = p.clone();
                    let cap = handler_cap.clone();
                    Box::pin(async move {
                        assert_eq!(incoming.headers.anthropic_beta.as_deref(), Some("feature"));
                        assert_eq!(incoming.headers.anthropic_version.as_deref(), Some("v"));
                        p.relay(&cap, incoming, caller).await
                    })
                }),
                shutdown.clone(),
            )
        };
        let one = start(run.capability.clone()).await.unwrap();
        let two = start(probe.capability.clone()).await.unwrap();
        assert_ne!(one.port, two.port);
        assert_eq!(
            one.url,
            format!("http://127.0.0.1:{}/private/ai/messages", one.port)
        );
        let c = client();
        let post = || c.post(&one.url).header("content-type", "application/json");
        for req in [
            post(),
            post().bearer_auth(&two.capability),
            post().header("authorization", format!("Bearer  {}", one.capability)),
        ] {
            let res = req.send().await.unwrap();
            assert_eq!(res.status(), 403);
            assert_eq!(res.text().await.unwrap(), r#"{"code":"ATTEMPT_DENIED"}"#);
        }
        assert_eq!(c.get(&one.url).send().await.unwrap().status(), 405);
        assert_eq!(
            c.post(format!("{}/other", one.url))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        for ct in [
            "application/json; charset=utf-8",
            "text/plain",
            "Application/Json",
        ] {
            assert_eq!(
                c.post(&one.url)
                    .bearer_auth(&one.capability)
                    .header("content-type", ct)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                415
            );
        }
        assert_eq!(
            post()
                .bearer_auth(&one.capability)
                .body(vec![0; AI_WIRE_BYTES + 1])
                .send()
                .await
                .unwrap()
                .status(),
            413
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let res = post()
            .header("authorization", format!("bEaReR {}", one.capability))
            .header("anthropic-beta", "feature")
            .header("anthropic-version", "v")
            .body(DATA)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(res.headers()["content-type"], "text/event-stream");
        assert_eq!(res.text().await.unwrap(), "event");
        assert_eq!(run.completed(), 1);
        assert_eq!(probe.completed(), 0);
        shutdown.cancel();
        one.wait().await.unwrap();
        two.wait().await.unwrap();
    }
    #[tokio::test]
    async fn maps_handler_errors_without_details() {
        let shutdown = CancellationToken::new();
        let c = client();
        let server = RelayServer::start(
            "A".repeat(43),
            Arc::new(|incoming, _| {
                Box::pin(async move {
                    Err(match incoming.body[0] {
                        0 => ProxyRelayError::AttemptDenied,
                        1 => ProxyRelayError::Egress(EgressError::InvalidRequest),
                        2 => ProxyRelayError::Egress(EgressError::TooLarge),
                        _ => ProxyRelayError::Egress(EgressError::AuthFailed { status: Some(401) }),
                    })
                })
            }),
            shutdown.clone(),
        )
        .await
        .unwrap();
        for (i, status) in [403, 400, 413, 502].into_iter().enumerate() {
            let res = c
                .post(&server.url)
                .header("content-type", "application/json")
                .bearer_auth(&server.capability)
                .body(vec![i as u8])
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), status);
            assert!(!res.text().await.unwrap().contains("401"));
        }
        shutdown.cancel();
        server.wait().await.unwrap();
    }
}
