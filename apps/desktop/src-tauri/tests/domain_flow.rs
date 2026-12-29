pub mod common;
use ponta_studio::{contracts::sha256_hex, projects::ProjectService};

#[test]
fn reopen_edit_delete_and_collect_only_unshared_blobs() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, saved) = {
        let (db, store) = common::open(tmp.path());
        let projects = ProjectService::new(db, store);
        let a = projects.create_project("First").unwrap();
        let b = projects.create_project("Second").unwrap();
        let mut base = projects
            .get_revision(&a.id, &a.current_revision_id)
            .unwrap();
        base.files
            .insert("styles.css".into(), "/* Only first */".into());
        let saved = projects
            .create_revision(&a.id, &base.id, base.files.clone(), base.assets.clone())
            .unwrap();
        assert_eq!(
            projects
                .create_revision(&a.id, &base.id, base.files, base.assets)
                .unwrap_err()
                .code,
            "STALE_REVISION"
        );
        (a, b, saved)
    };
    let (db, store) = common::open(tmp.path());
    let projects = ProjectService::new(db, store.clone());
    assert_eq!(
        projects.get_project(&a.id).unwrap().current_revision_id,
        saved.id
    );
    let hash = sha256_hex(b"/* Only first */");
    assert_eq!(store.read(&hash).unwrap(), b"/* Only first */");
    projects.delete_project(&a.id).unwrap();
    assert!(store.read(&hash).is_err());
    drop(projects);
    let (db, store) = common::open(tmp.path());
    let projects = ProjectService::new(db, store.clone());
    assert_eq!(projects.list_projects().unwrap().len(), 1);
    let other = projects
        .get_revision(&b.id, &b.current_revision_id)
        .unwrap();
    for file in other.manifest.files {
        assert_eq!(sha256_hex(&store.read(&file.sha256).unwrap()), file.sha256);
    }
}
