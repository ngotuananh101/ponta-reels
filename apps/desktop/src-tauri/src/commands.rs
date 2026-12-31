use crate::{
    ai::{relay_agent, AiService, CandidateView},
    assets::{Asset, AssetService, AssetSummary},
    contracts::*,
    db::{self, Db},
    events::EventSink,
    preview::{self, PreviewDeps, PreviewRegistry},
    projects::{Project, ProjectService, RevisionDetail, RevisionSummary},
    providers::*,
    render::{RenderJobView, RenderLaunch, RenderService},
    sidecars::AgentLauncher,
    storage::BlobStore,
    AppError, AppResult,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tokio_util::sync::CancellationToken;

struct WindowEvents(AppHandle);
impl EventSink for WindowEvents {
    fn emit(&self, event: &str, payload: Value) {
        let _ = self.0.emit_to("main", event, payload);
    }
}
struct AppState {
    db: Db,
    projects: ProjectService,
    assets: AssetService,
    providers: Arc<ProviderService>,
    ai: AiService,
    render: RenderService,
    preview: PreviewRegistry,
    preview_data: PreviewDeps,
    fallback: bool,
    key_store_error: Option<String>,
    shutdown: CancellationToken,
    mutations: tokio::sync::Mutex<()>,
    closing: AtomicBool,
    probing: tokio::sync::Mutex<()>,
}
impl AppState {
    fn open(
        data: &Path,
        resources: &Path,
        key: AppResult<SecretKey>,
        events: Arc<dyn EventSink>,
        launch: RenderLaunch,
    ) -> AppResult<Self> {
        let conn = db::open_db(&data.join("ponta-studio.sqlite"))?;
        db::recover_interrupted(&conn, db::now_ms())?;
        let db = Db::new(conn);
        let store = BlobStore::new(data.join("blobs"))?;
        let projects = ProjectService::new(db.clone(), store.clone())
            .with_template_dir(resources.join("template"));
        let assets = AssetService::new(db.clone(), store.clone());
        let preview_data = PreviewDeps::load(db.clone(), store.clone(), resources)
            .map_err(|_| AppError::new("MISSING_RESOURCES", "Preview resources unavailable"))?;
        let fallback = key.as_ref().is_ok_and(|key| key.fallback);
        let key_store_error = key.as_ref().err().map(|error| error.code.clone());
        let proxy = Arc::new(ProviderProxy::new(Arc::new(ReqwestDialer)));
        let agent = relay_agent(
            proxy.clone(),
            Arc::new(AgentLauncher::from_resources(resources)),
        );
        let providers = Arc::new(ProviderService::with_key_status(
            db.clone(),
            key,
            Arc::new(RelayProbeRunner::new(proxy.clone(), agent.clone())),
        ));
        let ai = AiService::new(
            db.clone(),
            store.clone(),
            providers.clone(),
            proxy,
            agent,
            launch.clone(),
            events.clone(),
        );
        let render = RenderService::new(db.clone(), store, launch, events);
        Ok(Self {
            db,
            projects,
            assets,
            providers,
            ai,
            render,
            preview: PreviewRegistry::default(),
            preview_data,
            fallback,
            key_store_error,
            shutdown: CancellationToken::new(),
            mutations: Default::default(),
            closing: AtomicBool::new(false),
            probing: Default::default(),
        })
    }
    fn settings(&self) -> AppResult<Value> {
        self.db.with(|c| Ok(json!({"softwareRenderingOnly":db::software_rendering_only(c)?,"keyFileFallback":self.fallback,"keyStoreError":self.key_store_error})))
    }
    fn set_software(&self, value: bool) -> AppResult<()> {
        self.db
            .with(|c| db::set_setting(c, "software_rendering_only", if value { "1" } else { "0" }))
    }
    fn active_work(&self) -> AppResult<bool> {
        Ok(self.probing.try_lock().is_err()
            || self.ai.active_work()?
            || self.render.active_work()?)
    }
    async fn shutdown_now(&self) -> AppResult<()> {
        let _guard = self.mutations.lock().await;
        self.shutdown.cancel();
        let _probe = self.probing.lock().await;
        self.preview.revoke_all();
        let (a, r) = tokio::join!(self.ai.shutdown_now(), self.render.shutdown_now());
        a?;
        r
    }
}
type App<'a> = State<'a, AppState>;
#[tauri::command]
async fn get_machine_info(app: AppHandle) -> AppResult<crate::machine::MachineInfo> {
    let unavailable = || AppError::new("SYSTEM_INFO_UNAVAILABLE", "Cannot read machine information");
    let data_dir = app.path().app_data_dir().map_err(|_| unavailable())?;
    let info = tauri::async_runtime::spawn_blocking(move || {
        crate::machine::MachineInfo::read(&data_dir)
    })
    .await
    .map_err(|_| unavailable())?;
    Ok(info.with_gpus().await)
}
#[tauri::command]
fn get_settings(s: App<'_>) -> AppResult<Value> {
    s.settings()
}
#[tauri::command]
fn set_software_rendering_only(s: App<'_>, value: bool) -> AppResult<()> {
    s.set_software(value)
}
#[tauri::command]
fn list_projects(s: App<'_>) -> AppResult<Vec<Project>> {
    s.projects.list_projects()
}
#[tauri::command]
fn get_project(s: App<'_>, id: String) -> AppResult<Project> {
    s.projects.get_project(&id)
}
#[tauri::command]
fn create_project(s: App<'_>, name: String) -> AppResult<Project> {
    s.projects.create_project(&name)
}
#[tauri::command]
fn rename_project(s: App<'_>, id: String, name: String) -> AppResult<Project> {
    s.projects.rename_project(&id, &name)
}
#[tauri::command]
async fn delete_project(s: App<'_>, id: String) -> AppResult<()> {
    let _guard = s.mutations.lock().await;
    s.ai.cancel_project(&id).await?;
    s.render.cancel_project(&id).await?;
    s.preview.revoke_project(&id);
    s.projects.delete_project(&id)
}
#[tauri::command]
fn list_revisions(s: App<'_>, project_id: String) -> AppResult<Vec<RevisionSummary>> {
    s.projects.list_revisions(&project_id)
}
#[tauri::command]
fn get_revision(s: App<'_>, project_id: String, revision_id: String) -> AppResult<RevisionDetail> {
    s.projects.get_revision(&project_id, &revision_id)
}
#[tauri::command]
fn create_revision(
    s: App<'_>,
    project_id: String,
    base_revision_id: String,
    files: BTreeMap<String, String>,
    assets: BTreeMap<String, String>,
) -> AppResult<RevisionSummary> {
    s.projects
        .create_revision(&project_id, &base_revision_id, files, assets)
}
#[tauri::command]
fn restore_revision(
    s: App<'_>,
    project_id: String,
    revision_id: String,
    base_revision_id: String,
) -> AppResult<RevisionSummary> {
    s.projects
        .restore_revision(&project_id, &revision_id, &base_revision_id)
}
#[tauri::command]
fn preview_revision(s: App<'_>, project_id: String, revision_id: String) -> AppResult<Value> {
    s.db.with(|c| crate::projects::revision(c, &project_id, &revision_id))?;
    let t = s.preview.issue_revision(&project_id, &revision_id);
    Ok(json!({"url":format!("{}/preview/{t}/",preview::ORIGIN)}))
}
#[tauri::command]
fn preview_ai_candidate(s: App<'_>, run_id: String, candidate_id: String) -> AppResult<Value> {
    let p = s.ai.preview_grant_for_candidate(&run_id, &candidate_id)?;
    let t = s.preview.issue_candidate(&p, &run_id, &candidate_id);
    Ok(json!({"url":format!("{}/candidate-preview/{t}/",preview::ORIGIN)}))
}
#[tauri::command]
fn revoke_preview(s: App<'_>, url: String) {
    if let Some(token) = url.trim_end_matches('/').rsplit('/').next() {
        s.preview.revoke_token(token);
    }
}
#[tauri::command]
fn list_assets(s: App<'_>) -> AppResult<Vec<AssetSummary>> {
    s.assets.list()
}
#[tauri::command]
async fn upload_asset(s: App<'_>, name: String, bytes: Vec<u8>) -> AppResult<Asset> {
    s.assets.upload(&bytes, &name)
}
#[tauri::command]
fn delete_asset(s: App<'_>, id: String) -> AppResult<()> {
    s.assets.delete(&id)
}
#[tauri::command]
async fn get_asset_data_url(s: App<'_>, id: String) -> AppResult<Value> {
    let bytes = s.assets.read(&id)?;
    let (mime, _) = crate::assets::media_kind(&bytes).ok_or_else(io_error)?;
    Ok(json!({"url":format!("data:{mime};base64,{}",STANDARD.encode(bytes))}))
}
#[tauri::command]
fn list_providers(s: App<'_>) -> AppResult<Vec<ProviderSettings>> {
    s.providers.list_providers()
}
#[tauri::command]
fn list_provider_choices(s: App<'_>) -> AppResult<Vec<ProviderChoice>> {
    s.providers.list_choices()
}
#[tauri::command]
fn create_provider(s: App<'_>, input: Value) -> AppResult<ProviderSettings> {
    s.providers.create_provider(parse_create_provider(&input)?)
}
#[tauri::command]
fn update_provider(s: App<'_>, id: String, input: Value) -> AppResult<ProviderSettings> {
    s.providers
        .update_provider(&id, parse_update_provider(&input)?)
}
#[tauri::command]
fn set_default_provider(s: App<'_>, id: String) -> AppResult<ProviderSettings> {
    s.providers.set_default_provider(&id)
}
#[tauri::command]
fn delete_provider(s: App<'_>, id: String) -> AppResult<()> {
    s.providers.delete_provider(&id)
}
#[tauri::command]
async fn test_provider(s: App<'_>, id: String) -> AppResult<ProbeStatus> {
    let _probe = s
        .probing
        .try_lock()
        .map_err(|_| AppError::new("PROBE_BUSY", "Verification already running"))?;
    tokio::select! {
        biased;
        _ = s.shutdown.cancelled() => Err(AppError::new("CANCELLED_BY_QUIT", "Closing")),
        result = s.providers.test_provider(&id) => result,
    }
}
#[tauri::command]
fn list_ai_runs(
    s: App<'_>,
    project_id: String,
    before: Option<String>,
) -> AppResult<Vec<AiRunView>> {
    s.ai.list_ai_runs(&project_id, before.as_deref())
}
#[tauri::command]
fn get_ai_run(s: App<'_>, id: String) -> AppResult<AiRunView> {
    s.ai.get_ai_run(&id)
}
#[tauri::command]
async fn start_ai_run(
    s: App<'_>,
    project_id: String,
    input: Value,
    idempotency_key: String,
) -> AppResult<AiRunView> {
    let _guard = s.mutations.lock().await;
    s.ai.start_ai_run(&project_id, &input, &idempotency_key)
}
#[tauri::command]
fn cancel_ai_run(s: App<'_>, id: String) -> AppResult<AiRunView> {
    s.ai.cancel_ai_run(&id)
}
#[tauri::command]
fn get_ai_candidate(s: App<'_>, run_id: String, candidate_id: String) -> AppResult<CandidateView> {
    s.ai.get_ai_candidate(&run_id, &candidate_id)
}
#[tauri::command]
fn apply_ai_candidate(s: App<'_>, run_id: String, candidate_id: String) -> AppResult<Value> {
    let id = s.ai.apply_ai_candidate(&run_id, &candidate_id)?;
    Ok(json!({"revisionId":id}))
}
#[tauri::command]
async fn clear_ai_history(s: App<'_>, project_id: String) -> AppResult<()> {
    let _guard = s.mutations.lock().await;
    s.ai.cancel_project(&project_id).await?;
    s.projects.clear_ai_history(&project_id)
}
#[tauri::command]
fn list_renders(s: App<'_>, project_id: Option<String>) -> AppResult<Vec<RenderJobView>> {
    s.render.list_renders_filtered(project_id.as_deref())
}
#[tauri::command]
fn get_render(s: App<'_>, id: String) -> AppResult<RenderJobView> {
    s.render.get_render(&id)
}
#[tauri::command]
async fn start_render(
    s: App<'_>,
    project_id: String,
    revision_id: String,
    parameters: RenderParameters,
    idempotency_key: String,
) -> AppResult<RenderJobView> {
    let _guard = s.mutations.lock().await;
    s.render
        .start_render(&project_id, &revision_id, parameters, &idempotency_key)
}
#[tauri::command]
fn cancel_render(s: App<'_>, id: String) -> AppResult<RenderJobView> {
    s.render.cancel_render(&id)
}
#[tauri::command]
fn get_render_output(s: App<'_>, id: String) -> AppResult<Value> {
    Ok(json!({"path":s.render.render_output_path(&id)?}))
}
#[tauri::command]
async fn clear_render_history(s: App<'_>, project_id: String) -> AppResult<()> {
    let _guard = s.mutations.lock().await;
    s.render.clear_render_history(&project_id).await
}
fn io_error() -> AppError {
    AppError::new("IO_ERROR", "Could not save file")
}
fn destination(app: &AppHandle, name: &str) -> AppResult<Option<PathBuf>> {
    app.dialog()
        .file()
        .set_file_name(name)
        .blocking_save_file()
        .map(|file| file.into_path().map_err(|_| io_error()))
        .transpose()
}
fn write_file(path: &Path, bytes: &[u8]) -> AppResult<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(io_error)?)
        .map_err(|_| io_error())?;
    tmp.write_all(bytes).map_err(|_| io_error())?;
    tmp.persist(path).map_err(|_| io_error())?;
    Ok(())
}
#[tauri::command]
async fn save_render_output(app: AppHandle, s: App<'_>, id: String) -> AppResult<Value> {
    let path = destination(&app, "video.mp4")?;
    if let Some(p) = &path {
        s.render.copy_render_output_to(&id, p)?;
    }
    Ok(json!({"path":path}))
}
#[tauri::command]
async fn save_asset(app: AppHandle, s: App<'_>, id: String) -> AppResult<Value> {
    let asset = s
        .assets
        .list()?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| AppError::new("NOT_FOUND", "Asset not found"))?;
    let path = destination(&app, &asset.name)?;
    if let Some(p) = &path {
        write_file(p, &s.assets.read(&id)?)?;
    }
    Ok(json!({"path":path}))
}
#[tauri::command]
async fn export_project(
    app: AppHandle,
    s: App<'_>,
    project_id: String,
    revision_id: Option<String>,
) -> AppResult<Value> {
    let path = destination(&app, "project.zip")?;
    if let Some(p) = &path {
        let rev = revision_id.unwrap_or(s.projects.get_project(&project_id)?.current_revision_id);
        write_file(p, &s.projects.export_zip(&project_id, &rev)?)?;
    }
    Ok(json!({"path":path}))
}
#[tauri::command]
async fn confirm_quit(app: AppHandle, s: App<'_>) -> AppResult<()> {
    if let Err(e) = s.shutdown_now().await {
        s.closing.store(false, Ordering::Release);
        return Err(e);
    }
    app.exit(0);
    Ok(())
}
#[tauri::command]
fn cancel_quit(s: App<'_>) {
    s.closing.store(false, Ordering::Release);
}
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data = app.path().app_data_dir()?;
            let cache = app.path().app_cache_dir()?;
            let logs = app.path().app_log_dir()?;
            for dir in [&data, &cache, &logs] {
                fs::create_dir_all(dir)?;
            }
            let file = fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(logs.join("ponta-studio.log"))?;
            let _ = tracing_subscriber::fmt()
                .with_env_filter("ponta_studio=warn,ponta_studio::ai::diagnostics=info")
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .try_init();
            let root = if cfg!(debug_assertions) {
                crate::sidecars::environment_test_override("PONTA_RESOURCES_DIR")
                    .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"))
            } else {
                app.path().resource_dir()?.join("resources")
            };
            let key = load_key_with(
                &KeychainStore,
                &FileKeyStore {
                    path: data.join("provider.key"),
                },
            );
            let mut launch = RenderLaunch::from_resources(&root);
            launch.cache_dir = cache;
            launch.config_dir = data.clone();
            let state = AppState::open(
                &data,
                &root,
                key,
                Arc::new(WindowEvents(app.handle().clone())),
                launch,
            )?;
            app.manage(state);
            let state = app.state::<AppState>();
            tauri::async_runtime::block_on(async {
                state.render.resume_queued()?;
                state.ai.resume_queued()
            })?;
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol(
            "ponta-preview",
            |context, request, responder| {
                let app = context.app_handle().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let state = app.state::<AppState>();
                    responder.respond(preview::preview_response(
                        &state.preview,
                        &request,
                        &state.preview_data,
                    ));
                });
            },
        )
        .invoke_handler(tauri::generate_handler![
            get_settings,
            get_machine_info,
            set_software_rendering_only,
            list_projects,
            get_project,
            create_project,
            rename_project,
            delete_project,
            list_revisions,
            get_revision,
            create_revision,
            restore_revision,
            preview_revision,
            preview_ai_candidate,
            revoke_preview,
            list_assets,
            upload_asset,
            delete_asset,
            get_asset_data_url,
            list_providers,
            list_provider_choices,
            create_provider,
            update_provider,
            set_default_provider,
            delete_provider,
            test_provider,
            list_ai_runs,
            get_ai_run,
            start_ai_run,
            cancel_ai_run,
            get_ai_candidate,
            apply_ai_candidate,
            clear_ai_history,
            list_renders,
            get_render,
            start_render,
            cancel_render,
            get_render_output,
            clear_render_history,
            save_render_output,
            save_asset,
            export_project,
            confirm_quit,
            cancel_quit
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let Some(s) = window.try_state::<AppState>() else {
                    return;
                };
                if s.active_work().unwrap_or(true) {
                    api.prevent_close();
                    if !s.closing.swap(true, Ordering::AcqRel)
                        && window.emit("close-requested", ()).is_err()
                    {
                        s.closing.store(false, Ordering::Release);
                    }
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("Ponta Studio failed to start");
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    struct Sink;
    impl EventSink for Sink {
        fn emit(&self, _: &str, _: Value) {}
    }
    #[tokio::test]
    async fn offline_projects_remain_usable_when_provider_key_is_unavailable() {
        for code in ["KEY_STORE_UNAVAILABLE", "KEY_STORE_INVALID"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            fs::create_dir(root.join("preview")).unwrap();
            for name in ["player.js", "runtime.js"] {
                fs::write(root.join("preview").join(name), []).unwrap();
            }
            let state = AppState::open(
                root,
                root,
                Err(AppError::new(code, "Secret key storage unavailable")),
                Arc::new(Sink),
                RenderLaunch::from_resources(root),
            )
            .unwrap();
            assert_eq!(state.settings().unwrap()["keyStoreError"], code);
            assert_eq!(state.settings().unwrap()["keyFileFallback"], false);
            state.set_software(true).unwrap();
            assert_eq!(state.settings().unwrap()["softwareRenderingOnly"], true);
            let projects = ProjectService::new(
                state.db.clone(),
                BlobStore::new(root.join("blobs")).unwrap(),
            );
            let p = projects.create_project("Offline").unwrap();
            let mut revision = state
                .projects
                .get_revision(&p.id, &p.current_revision_id)
                .unwrap();
            revision
                .files
                .insert("styles.css".into(), "/* saved offline */".into());
            let saved = state
                .projects
                .create_revision(&p.id, &revision.id, revision.files, revision.assets)
                .unwrap();
            assert_eq!(
                state.projects.get_revision(&p.id, &saved.id).unwrap().files["styles.css"],
                "/* saved offline */"
            );
            let grant = state.preview.issue_revision(&p.id, &saved.id);
            assert!(!grant.is_empty());
            assert!(!state
                .projects
                .export_zip(&p.id, &saved.id)
                .unwrap()
                .is_empty());
            assert_eq!(state.providers.list_choices().unwrap_err().code, code);
            assert!(!state.active_work().unwrap());
            state.shutdown_now().await.unwrap();
        }
    }
    #[tokio::test]
    async fn offline_startup_settings_and_shutdown() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("preview")).unwrap();
        for name in ["player.js", "runtime.js"] {
            fs::write(root.join("preview").join(name), []).unwrap();
        }
        let mut launch = RenderLaunch::from_resources(root);
        launch.node = "/bin/sh".into();
        launch.hyperframes_cli = root.join("job.sh");
        fs::write(
            &launch.hyperframes_cli,
            "/bin/sleep 60 & echo $! > \"$0.pid\"; wait",
        )
        .unwrap();
        let s = AppState::open(
            root,
            root,
            Ok(SecretKey {
                key: [9; 32].into(),
                fallback: false,
            }),
            Arc::new(Sink),
            launch,
        )
        .unwrap();
        let p = ProjectService::new(s.db.clone(), BlobStore::new(root.join("blobs")).unwrap())
            .create_project("Tauri")
            .unwrap();
        assert!(!s.active_work().unwrap());
        s.set_software(true).unwrap();
        assert_eq!(s.settings().unwrap()["softwareRenderingOnly"], true);
        let j = s
            .render
            .start_render(
                &p.id,
                &p.current_revision_id,
                serde_json::from_value(json!({"format":"mp4","fps":24,"quality":"draft"})).unwrap(),
                "job",
            )
            .unwrap();
        assert!(s.active_work().unwrap());
        let pid = root.join("job.sh.pid");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !pid.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        s.shutdown_now().await.unwrap();
        assert_eq!(
            s.render
                .get_render(&j.job_id)
                .unwrap()
                .error_code
                .as_deref(),
            Some("CANCELLED_BY_QUIT")
        );
        assert!(!s.active_work().unwrap());
        #[cfg(target_os = "linux")]
        if let Ok(stat) = fs::read_to_string(format!(
            "/proc/{}/stat",
            fs::read_to_string(pid).unwrap().trim()
        )) {
            assert!(stat.contains(") Z "));
        }
    }
}
