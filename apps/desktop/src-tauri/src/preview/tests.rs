use super::*;
use crate::{
    contracts::{build_ai_candidate, read_editable_sources},
    db::open_db,
    projects::{Project, ProjectService},
};
use serde_json::json;
fn setup() -> (tempfile::TempDir, PreviewDeps, Project) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::new(open_db(&tmp.path().join("db")).unwrap());
    let store = BlobStore::new(tmp.path().join("blobs")).unwrap();
    let project = ProjectService::new(db.clone(), store.clone())
        .create_project("Preview")
        .unwrap();
    (
        tmp,
        PreviewDeps {
            db,
            store,
            player_js: vec![1],
            runtime_js: vec![2],
        },
        project,
    )
}
fn req(path: &str, range: &str) -> Request<Vec<u8>> {
    Request::builder()
        .uri(path)
        .header("Range", range)
        .body(vec![])
        .unwrap()
}
#[test]
fn shell_content_ranges_and_expiry() {
    let (_dir, d, p) = setup();
    let reg = PreviewRegistry::default();
    let t = reg.issue_revision(&p.id, &p.current_revision_id);
    assert_eq!(t.len(), 43);
    let root = format!("/preview/{t}/");
    let read = |name: &str, r: &str| preview_response(&reg, &req(&format!("{root}{name}"), r), &d);
    let shell = read("", "");
    assert_eq!(shell.status(), 200);
    assert!(!shell.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("sandbox"));
    assert!(String::from_utf8_lossy(shell.body()).contains("./player.js"));
    let html = read("content/index.html", "");
    assert!(html.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("sandbox allow-scripts"));
    assert!(String::from_utf8_lossy(html.body()).contains("__ponta_runtime.js\"></script></body>"));
    for path in [
        "content/../index.html",
        "content/%2e%2e/index.html",
        "content/index.html?x=1",
        "content/unknown.js",
    ] {
        assert_eq!(read(path, "").status(), 404)
    }
    let audio = |r: &str| read("content/assets/tone.wav", r);
    let full = audio("");
    let n = full.body().len();
    assert_eq!(full.headers()["access-control-allow-origin"], "null");
    assert_eq!(audio("bytes=0-3").body(), b"RIFF");
    assert_eq!(audio("bytes=8-").body(), &full.body()[8..]);
    assert_eq!(audio("bytes=-5").body(), &full.body()[n - 5..]);
    assert_eq!(audio("bytes=-5").status(), 206);
    let bad = audio("bytes=9000000-");
    assert_eq!(bad.status(), 416);
    assert_eq!(bad.headers()["content-range"], format!("bytes */{n}"));
    reg.grants.lock().unwrap().get_mut(&t).unwrap().expires_at = 0;
    assert_eq!(read("", "").status(), 404);
    assert!(read("", "").headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("no-store"));
    assert_eq!(
        preview_response(&reg, &req("/preview/missing/", ""), &d).status(),
        404
    );
}
#[test]
fn proposal_content_is_scoped_to_grant_and_revoked_on_apply() {
    let (_t, d, p) = setup();
    let reg = PreviewRegistry::default();
    let token = reg.issue_candidate(&p.id, "run", "change");
    let read = |route: &str| {
        preview_response(
            &reg,
            &req(&format!("/{route}/{token}/content/styles.css"), ""),
            &d,
        )
    };
    d.db.with(|c| {
        let (_, base) = projects::revision(c, &p.id, &p.current_revision_id)?;
        let sources = read_editable_sources(&base, &d.store)?;
        let change = build_ai_candidate(&base, &sources, &[("styles.css".into(), Some("/* proposed */".into()))].into()).unwrap();
        c.execute("INSERT INTO ai_runs(id,project_id,base_revision_id,prompt,idempotency_key,request_hash,state,candidate_id,created_at) VALUES('run',?,?,'edit','k','hash','succeeded','change',0)", [&p.id, &p.current_revision_id])?;
        c.execute("INSERT INTO ai_candidates VALUES ('change','run',?,?,0)", [json!(change.manifest).to_string(), json!(change.changes).to_string()])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(read("candidate-preview").body(), b"/* proposed */");
    assert_eq!(read("preview").status(), 404);
    d.db.with(|c| {
        c.execute("UPDATE ai_runs SET applied_revision_id='applied'", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(read("candidate-preview").status(), 404);
    reg.revoke_all();
    assert!(reg.grants.lock().unwrap().is_empty());
}
