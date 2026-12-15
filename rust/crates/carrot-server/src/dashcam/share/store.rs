use super::{json, Json};
use std::sync::Arc;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tokio::sync::Mutex;

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 10 && id.bytes().all(|c| c.is_ascii_alphanumeric())
}

pub(super) struct Store {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

fn read(path: &Path) -> io::Result<Vec<Json>> {
    let mut items: Vec<Json> = match fs::File::open(path) {
        Ok(f) => serde_json::from_reader(f)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    items.retain(|item| item["id"].as_str().is_some_and(valid_id));
    Ok(items)
}

impl Store {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Arc::new(Mutex::new(())),
        }
    }
    async fn load(&self) -> Vec<Json> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || read(&path).unwrap_or_default())
            .await
            .unwrap_or_default()
    }
    pub(super) async fn public(&self) -> Vec<Json> {
        self.load()
            .await
            .into_iter()
            .rev()
            .take(100)
            .map(|item| {
                let mut public = json!({});
                for field in [
                    "id",
                    "url",
                    "title",
                    "note",
                    "segment",
                    "start",
                    "end",
                    "durationS",
                    "created",
                    "state",
                    "video",
                    "expiresAt",
                ] {
                    public[field] = item[field].clone();
                }
                public
            })
            .collect()
    }
    pub(super) async fn key(&self, id: &str) -> Option<String> {
        let item = self.load().await.into_iter().find(|s| s["id"] == id)?;
        item["deleteKey"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
    }
    async fn edit(&self, edit: impl FnOnce(&mut Vec<Json>) + Send + 'static) -> io::Result<()> {
        let guard = self.lock.clone().lock_owned().await;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            // A cancelled request must not release the lock while this write is pending.
            let _guard = guard;
            let mut entries = read(&path)?;
            edit(&mut entries);
            let dir = path
                .parent()
                .ok_or_else(|| io::Error::other("missing share state directory"))?;
            fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(&mut temp, &entries)?;
            temp.flush()?;
            temp.as_file().sync_all()?;
            temp.persist(path)?;
            Ok(())
        })
        .await?
    }
    pub(super) async fn add(&self, item: Json) -> io::Result<()> {
        self.edit(move |entries| {
            entries.retain(|s| s["id"] != item["id"]);
            entries.push(item);
        })
        .await
    }
    pub(super) async fn remove(&self, id: &str) -> io::Result<()> {
        let id = id.to_owned();
        self.edit(move |entries| entries.retain(|s| s["id"] != id))
            .await
    }
    pub(super) async fn mark(&self, id: &str, state: &'static str) -> io::Result<()> {
        let id = id.to_owned();
        self.edit(move |entries| {
            for item in entries.iter_mut().filter(|s| s["id"] == id) {
                item["state"] = json!(state);
            }
        })
        .await
    }
}
