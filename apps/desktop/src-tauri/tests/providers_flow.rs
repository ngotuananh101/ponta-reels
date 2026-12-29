pub mod common;
use futures_util::future::BoxFuture;
use ponta_studio::{
    contracts::{parse_create_provider, parse_update_provider, ProbeResponse},
    providers::{probe::*, *},
};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Probe {
    started: Notify,
    finish: Notify,
}
impl ProbeRunner for Probe {
    fn run_probe(
        &self,
        snapshot: ProbeSnapshot,
        _: CancellationToken,
    ) -> BoxFuture<'_, ProbeOutcome> {
        Box::pin(async move {
            match snapshot.secret.as_str() {
                "wrong" => failed_status(
                    "AUTH_FAILED".into(),
                    Some(ProbeResponse {
                        status: 401,
                        message: None,
                    }),
                ),
                "delay" => {
                    self.started.notify_one();
                    self.finish.notified().await;
                    verified_status()
                }
                "valid" => verified_status(),
                _ => panic!("Unexpected fixture credential"),
            }
        })
    }
}
#[tokio::test]
async fn replace_credentials_then_invalidate_an_inflight_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let (db, _) = common::open(tmp.path());
    let probe = Arc::new(Probe::default());
    let service = ProviderService::new(
        db,
        SecretKey {
            key: [4; 32].into(),
            fallback: false,
        },
        probe.clone(),
    );
    let input = json!({"kind":"anthropic_gateway","label":"Gateway","baseUrl":"https://gateway.example.com","authHeader":"bearer","secret":"wrong","model":"m"});
    let id = service
        .create_provider(parse_create_provider(&input).unwrap())
        .unwrap()
        .id;
    let status = service.test_provider(&id).await.unwrap();
    assert_eq!(
        probe_message_json(&status),
        json!({"verified":false,"code":"AUTH_FAILED","upstream":{"status":401}})
    );
    let replace = |key: &str| {
        service
            .update_provider(&id, parse_update_provider(&json!({"secret":key})).unwrap())
            .unwrap()
    };
    replace("valid");
    assert_eq!(
        probe_message_json(&service.test_provider(&id).await.unwrap())["code"],
        "VERIFIED"
    );
    assert_eq!(service.list_choices().unwrap().len(), 1);
    replace("delay");
    let change = async {
        probe.started.notified().await;
        replace("wrong");
        probe.finish.notify_one();
    };
    let (result, ()) = tokio::join!(service.test_provider(&id), change);
    assert_eq!(result.err().unwrap().code, "PROVIDER_CHANGED");
    assert!(service.list_choices().unwrap().is_empty());
    assert!(!service.get_provider(&id).unwrap().verified);
}
