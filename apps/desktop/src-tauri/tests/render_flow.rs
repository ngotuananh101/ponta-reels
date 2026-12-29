#![cfg(target_os = "linux")]
mod common;
use ponta_studio::{
    contracts::{Composition, RenderParameters},
    db,
    projects::ProjectService,
    render::*,
    sidecars::resource_root,
};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};

async fn wait(job: &str, service: &RenderService, phase: &str) -> RenderJobView {
    timeout(Duration::from_secs(180), async {
        loop {
            let view = service.get_render(job).unwrap();
            if view.phase.as_deref() == Some(phase) {
                return view;
            }
            assert_ne!(view.phase.as_deref(), Some("done"), "{view:?}");
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn packaged_render_cancel_recover_and_collect() {
    if std::env::var("PONTA_REAL_SIDECAR").as_deref() != Ok("1") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = resource_root();
    let (db, store) = common::open(tmp.path());
    let projects =
        ProjectService::new(db.clone(), store.clone()).with_template_dir(root.join("template"));
    let project = projects.create_project("Demo").unwrap();
    let params: RenderParameters =
        serde_json::from_str(r#"{"format":"mp4","fps":24,"quality":"draft"}"#).unwrap();
    let args = hyperframes_render_args(Path::new("demo.mp4"), &params, false);
    assert!(args.windows(3).any(|a| a == ["--workers", "auto", "--gpu"]));
    assert!(!args.iter().any(|a| a == "--no-browser-gpu"));
    db.with(|c| db::set_setting(c, "software_rendering_only", "1"))
        .unwrap();
    let mut launch = RenderLaunch::from_resources(&root);
    launch.cache_dir = tmp.path().join("cache");
    fs::create_dir(&launch.cache_dir).unwrap();
    let service = RenderService::new(db.clone(), store, launch.clone(), Arc::new(common::Events));
    let start = |key: &str| {
        service
            .start_render(
                &project.id,
                &project.current_revision_id,
                params.clone(),
                key,
            )
            .unwrap()
            .job_id
    };
    let job = start("render");
    let done = wait(&job, &service, "done").await;
    assert_eq!(done.state, "succeeded", "{done:?}");
    let path = service.render_output_path(&job).unwrap().unwrap();
    let info = verify_output(
        &launch.ffprobe,
        &launch.ffmpeg,
        &path,
        &params,
        Composition {
            width: 1280,
            height: 720,
            seconds: 5.,
        },
    )
    .await
    .unwrap();
    assert_eq!(info.bytes, path.metadata().unwrap().len());
    let id = start("cancel");
    wait(&id, &service, "rendering").await;
    // Cancel only once the browser is actually running in this job's input directory.
    let browser = fs::canonicalize(&launch.browser).unwrap();
    timeout(Duration::from_secs(30), async {
        loop {
            let running = fs::read_dir("/proc").unwrap().flatten().any(|entry| {
                let path = entry.path();
                fs::read_link(path.join("cwd")).is_ok_and(|p| p.starts_with(&launch.cache_dir))
                    && fs::read_link(path.join("exe")).is_ok_and(|p| p == browser)
            });
            if running {
                break;
            }
            assert_eq!(service.get_render(&id).unwrap().state, "running");
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    service.cancel_render(&id).unwrap();
    assert_eq!(wait(&id, &service, "done").await.state, "cancelled");
    sleep(Duration::from_millis(300)).await;
    // A detached helper can recreate the temporary home after the job ends.
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        if let Ok(cwd) = fs::read_link(entry.path().join("cwd")) {
            assert!(
                !cwd.starts_with(&launch.cache_dir),
                "process still in {cwd:?}"
            );
        }
    }
    assert_eq!(fs::read_dir(&launch.cache_dir).unwrap().count(), 0);
    service.shutdown_now().await.unwrap();
    db.with(|c| {
        c.execute("UPDATE render_jobs SET state='running' WHERE id=?", [&id])?;
        Ok(())
    })
    .unwrap();
    let (db, store) = common::open(tmp.path());
    let restarted = RenderService::new(db, store, launch, Arc::new(common::Events));
    assert_eq!(
        restarted.get_render(&id).unwrap().error_code.as_deref(),
        Some("INTERRUPTED")
    );
    restarted.clear_render_history(&project.id).await.unwrap();
    assert!(!path.exists());
    assert!(restarted.list_renders(&project.id).unwrap().is_empty());
}
