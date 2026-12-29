use ponta_studio::{
    db::{self, Db},
    events::EventSink,
    storage::BlobStore,
};
use std::path::Path;

pub fn open(root: &Path) -> (Db, BlobStore) {
    let conn = db::open_db(&root.join("studio.sqlite")).unwrap();
    db::recover_interrupted(&conn, db::now_ms()).unwrap();
    (Db::new(conn), BlobStore::new(root.join("blobs")).unwrap())
}

pub struct Events;
impl EventSink for Events {
    fn emit(&self, _: &str, _: serde_json::Value) {}
}
