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
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::{future::BoxFuture, stream, StreamExt};
use http::{header, HeaderMap, StatusCode};
use serde_json::json;
use std::{io, net::Ipv4Addr, sync::Arc};
use tokio::{net::TcpListener, task::JoinHandle};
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
        let stop = shutdown.clone().cancelled_owned();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(stop)
                .await
        });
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

async fn forward(State(state): State<Arc<RelayState>>, request: Request) -> Response {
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
    // Disconnects must cancel the handler even after headers have been sent.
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
