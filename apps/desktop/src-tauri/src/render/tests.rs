use super::*;
use crate::{
    db::{self, Db},
    events::EventSink,
    projects::ProjectService,
    storage::BlobStore,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

fn params() -> RenderParameters {
    serde_json::from_value(json!({"format":"mp4","fps":30,"quality":"draft"})).unwrap()
}
#[test]
fn strict_parameters_and_gpu_policy() {
    for v in [
        json!(["mp4", 30, "draft"]),
        json!({"format":"mp4","fps":29,"quality":"draft"}),
        json!({"format":"mp4","fps":30,"quality":"draft","args":[]}),
        json!({"format":"mp4","fps":24,"quality":"--gpu"}),
    ] {
        assert!(serde_json::from_value::<RenderParameters>(v).is_err());
    }
    let args = |soft| hyperframes_render_args(Path::new("test out.mp4"), &params(), soft);
    assert!(args(false)
        .windows(3)
        .any(|v| v == ["--workers", "auto", "--gpu"]));
    assert!(!args(false).contains(&"--no-browser-gpu".into()));
    assert!(args(true)
        .windows(3)
        .any(|v| v == ["--workers", "1", "--no-browser-gpu"]));
    assert!(!args(true).contains(&"--gpu".into()));
}
#[test]
fn probe_requires_exact_video_and_valid_audio() {
    let c = crate::contracts::Composition {
        width: 1280,
        height: 720,
        seconds: 5.,
    };
    let good = json!({"format":{"format_name":"mov,mp4","duration":"5.02"},"streams":[{"codec_type":"video","codec_name":"h264","width":1280,"height":720,"avg_frame_rate":"60/2"},{"codec_type":"audio","codec_name":"aac"}]});
    let read = |v: &Value| verify::duration_ms(v, &params(), c);
    assert_eq!(read(&good).unwrap(), 5020);
    for (key, val) in [
        ("/format/duration", "5.04"),
        ("/format/duration", "NaN"),
        ("/format/format_name", "mp41"),
        ("/streams/1/codec_name", "opus"),
        ("/streams/0/avg_frame_rate", "30/0"),
        ("/streams/0/width", "1280"),
        ("/streams/0/codec_name", "vp8"),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(key).unwrap() = json!(val);
        assert!(read(&bad).is_err(), "{key}");
    }
    let mut duplicate = good.clone();
    duplicate["streams"][1] = good["streams"][0].clone();
    assert!(read(&duplicate).is_err());
}
#[derive(Default)]
struct Events(Mutex<Vec<(String, Value)>>);
impl EventSink for Events {
    fn emit(&self, name: &str, p: Value) {
        self.0.lock().unwrap().push((name.into(), p));
    }
}
#[cfg(unix)]
fn setup(dir: &Path, script: &str) -> (RenderService, ProjectService, Db, Arc<Events>) {
    let db = Db::new(db::open_db(&dir.join("test.db")).unwrap());
    let store = BlobStore::new(dir.join("blobs")).unwrap();
    let mut launch = RenderLaunch::from_resources(dir);
    launch.node = "/bin/sh".into();
    launch.hyperframes_cli = dir.join("test.sh");
    fs::write(&launch.hyperframes_cli, script).unwrap();
    for (name, path) in [
        ("ffmpeg", &mut launch.ffmpeg),
        ("ffprobe", &mut launch.ffprobe),
    ] {
        if let Some(p) = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|d| d.join(name))
            .find(|p| p.is_file())
        {
            *path = p;
        }
    }
    let events = Arc::new(Events::default());
    (
        RenderService::new(db.clone(), store.clone(), launch, events.clone()),
        ProjectService::new(db.clone(), store),
        db,
        events,
    )
}
async fn until(s: &RenderService, id: &str, phase: &str) -> RenderJobView {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let j = s.get_render(id).unwrap();
            if j.phase.as_deref() == Some(phase) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
#[cfg(unix)]
#[tokio::test]
async fn queue_idempotency_cancel_and_restart() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let (s,p,db,_)=setup(dir,"if [ \"$1\" = check ]; then echo '{\"ok\":true,\"browserSkipped\":false}'; else /bin/sleep 60 & echo $! > \"$0.pid\"; wait; fi");
    let a = p.create_project("A").unwrap();
    let b = p.create_project("B").unwrap();
    let start = |p: &crate::projects::Project, k: &str| {
        s.start_render(&p.id, &p.current_revision_id, params(), k)
    };
    let id = start(&a, "key").unwrap().job_id;
    assert_eq!(start(&a, "key").unwrap().job_id, id);
    assert_eq!(start(&b, "key").unwrap_err().code, "IDEMPOTENCY_CONFLICT");
    assert_eq!(start(&a, "new").unwrap_err().code, "PROJECT_BUSY");
    until(&s, &id, "rendering").await;
    let pid_path = dir.join("test.sh.pid");
    for _ in 0..100 {
        if pid_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let pid = fs::read_to_string(pid_path).unwrap();
    let second = start(&b, "second").unwrap();
    assert_eq!(s.cancel_render(&second.job_id).unwrap().state, "cancelled");
    let third = start(&b, "third").unwrap();
    assert_eq!(s.get_render(&third.job_id).unwrap().state, "queued");
    s.cancel_render(&id).unwrap();
    assert_eq!(until(&s, &id, "done").await.state, "cancelled");
    until(&s, &third.job_id, "rendering").await;
    #[cfg(target_os = "linux")]
    if let Ok(stat) = fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
        assert!(stat.contains(") Z "));
    }
    s.shutdown_now().await.unwrap();
    assert_eq!(
        s.get_render(&third.job_id).unwrap().error_code.as_deref(),
        Some("CANCELLED_BY_QUIT")
    );
    assert!(start(&b, "four").is_err());
    db.with(|c| {
        c.execute("UPDATE render_jobs SET state='running' WHERE id=?", [&id])?;
        c.execute(
            "UPDATE render_jobs SET state='queued',phase='queued' WHERE id=?",
            [&third.job_id],
        )?;
        db::recover_interrupted(c, db::now_ms())
    })
    .unwrap();
    let (restarted, _, _, _) = setup(dir, "echo '{\"ok\":true,\"browserSkipped\":true}'");
    restarted.resume_queued().unwrap();
    assert_eq!(
        restarted.get_render(&id).unwrap().error_code.as_deref(),
        Some("INTERRUPTED")
    );
    assert_eq!(
        until(&restarted, &third.job_id, "done")
            .await
            .error_code
            .as_deref(),
        Some("INVALID_COMPOSITION")
    );
}
#[cfg(unix)]
#[tokio::test]
async fn publish_verify_copy_and_collect() {
    if ["ffmpeg", "ffprobe"].iter().any(|n| {
        std::process::Command::new(n)
            .arg("-version")
            .output()
            .is_err()
    }) {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let (s, p, _, events) = setup(
        dir,
        r#"set -eu
[ "$PRODUCER_BROWSER_GPU_MODE" = auto ] && [ "$PRODUCER_RESTRICT_PAGE_NETWORK" = 1 ] && [ -z "${USER:-}" ] || exit 2
if [ "$1" = check ]; then echo '{"ok":true,"browserSkipped":false}'; exit 0; fi
echo '50%' >&2
"$FFMPEG_PATH" -v error -f lavfi -i color=size=1280x720:rate=30 -t 5 -c:v libx264 -preset ultrafast -threads 1 "$3"
"#,
    );
    let a = p.create_project("movie").unwrap();
    let id = s
        .start_render(&a.id, &a.current_revision_id, params(), "one")
        .unwrap()
        .job_id;
    let done = until(&s, &id, "done").await;
    assert_eq!(done.state, "succeeded", "{done:?}");
    let out = s.render_output_path(&id).unwrap().unwrap();
    let dst = dir.join("saved.mp4");
    s.copy_render_output_to(&id, &dst).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), fs::read(&out).unwrap());
    assert!(events
        .0
        .lock()
        .unwrap()
        .iter()
        .any(|(name, v)| name == "render-progress" && v["percent"] == 50));
    s.clear_render_history(&a.id).await.unwrap();
    assert!(!out.exists());
    assert!(s.list_renders(&a.id).unwrap().is_empty());
}
#[tokio::test]
async fn oversized_file_is_rejected_before_probe() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("video");
    fs::File::create(&p)
        .unwrap()
        .set_len(MAX_OUTPUT_BYTES + 1)
        .unwrap();
    let c = crate::contracts::Composition {
        width: 64,
        height: 64,
        seconds: 1.,
    };
    assert_eq!(
        verify_output(&p, &p, &p, &params(), c).await.unwrap_err(),
        "OUTPUT_TOO_LARGE"
    );
}
#[cfg(unix)]
#[tokio::test]
async fn validate_stages_offline_policy_before_any_script_and_requires_browser() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut launch = RenderLaunch::from_resources(root);
    launch.node = "/bin/sh".into();
    launch.hyperframes_cli = root.join("cli.sh");
    fs::write(root.join("index.html"), "<script>fetch('/')</script>").unwrap();
    fs::write(
        &launch.hyperframes_cli,
        r#"[ "$CI" = 1 ] && [ "$1" = check ] && [ "$2" = "$PWD" ] && [ "$3" = --json ] || exit 2
/usr/bin/grep -q 'Content-Security-Policy.*connect-src.*<script>' index.html || exit 3
echo '{"ok":true,"browserSkipped":false}'"#,
    )
    .unwrap();
    validate_candidate(&launch, root, CancellationToken::new())
        .await
        .unwrap();
    fs::write(&launch.hyperframes_cli, "echo '{\"ok\":true}'").unwrap();
    assert_eq!(
        validate_candidate(&launch, root, CancellationToken::new())
            .await
            .unwrap_err(),
        "INVALID_CANDIDATE"
    );
}

#[tokio::test]
async fn long_edit_validation_remains_cancellable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut launch = RenderLaunch::from_resources(root);
    launch.node = "/bin/sh".into();
    launch.hyperframes_cli = root.join("cli.sh");
    fs::write(root.join("index.html"), "<main></main>").unwrap();
    fs::write(&launch.hyperframes_cli, "exec /bin/sleep 30").unwrap();
    let signal = CancellationToken::new();
    let check = validate_candidate(&launch, root, signal.clone());
    tokio::pin!(check);
    tokio::time::pause();
    assert!(futures_util::poll!(&mut check).is_pending());
    tokio::time::advance(Duration::from_secs(3600)).await;
    assert!(futures_util::poll!(&mut check).is_pending());
    signal.cancel();
    assert_eq!(check.await.unwrap_err(), "CANCELLED");
}
