pub mod common;
use http::Request;
use ponta_studio::{preview::*, projects::ProjectService};
use std::fs;

#[test]
fn protocol_maps_absolute_requests_to_sandboxed_scoped_content() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (db, store) = common::open(root);
    let projects = ProjectService::new(db.clone(), store.clone());
    let p = projects.create_project("Preview").unwrap();
    fs::create_dir(root.join("preview")).unwrap();
    for js in ["player.js", "runtime.js"] {
        fs::write(root.join("preview").join(js), js).unwrap();
    }
    let deps = PreviewDeps::load(db, store, root).unwrap();
    let registry = PreviewRegistry::default();
    let token = registry.issue_revision(&p.id, &p.current_revision_id);
    let read = |path: &str| {
        let req = Request::builder()
            .uri(format!("{ORIGIN}/preview/{token}/{path}"))
            .header("Range", "bytes=0-3")
            .body(vec![])
            .unwrap();
        preview_response(&registry, &req, &deps)
    };
    let html = read("content/index.html");
    assert_eq!(html.status(), 200);
    let policy = html.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("sandbox allow-scripts") && !policy.contains("allow-same-origin"));
    assert!(policy.contains("default-src 'none'"));
    assert!(policy.contains(ORIGIN));
    assert_eq!(read("player.js").body(), b"player.js");
    let audio = read("content/assets/tone.wav");
    assert_eq!(audio.status(), 206);
    assert_eq!(audio.body(), b"RIFF");
    assert_eq!(audio.headers()["content-range"], "bytes 0-3/480044");
    registry.revoke_project(&p.id);
    assert_eq!(read("content/index.html").status(), 404);
}
