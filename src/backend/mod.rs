pub mod local;
pub mod ssh;

use crate::buffer::{search, Snapshot};
use local::{Loaded, SaveResult, Stamp};
use std::{
    ffi::OsString,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc, oneshot};

pub struct DirectoryListing {
    pub path: PathBuf,
    pub entries: Vec<(OsString, bool)>,
}

pub fn list_directory(path: &Path) -> io::Result<DirectoryListing> {
    let path = fs::canonicalize(path)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(&path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let directory = kind.is_dir()
            || (kind.is_symlink() && fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir()));
        entries.push((entry.file_name(), directory));
        if entries.len() > 100_000 {
            return Err(io::Error::other("Directory has too many entries"));
        }
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(DirectoryListing { path, entries })
}

pub enum Reply {
    Highlighted {
        generation: u64,
        highlight: Option<crate::syntax::Highlight>,
    },
    Completed(crate::lsp::CompletionResult),
    LspAction(crate::lsp::ActionResult),
    Diagnostics(crate::lsp::Diagnostics),
    Directory(io::Result<DirectoryListing>),
    PathDirectory(u64, io::Result<DirectoryListing>),
    SshPassword {
        account: String,
        answer: oneshot::Sender<String>,
    },
    HostKey {
        host: String,
        algorithm: String,
        fingerprint: String,
        answer: oneshot::Sender<bool>,
    },
    Connected(String, ssh::Remote),
    Disconnected(String),
    Recovery(io::Result<PathBuf>),
    Loaded(io::Result<Loaded>),
    Saved {
        result: io::Result<SaveResult>,
        state: u64,
        delta_count: usize,
    },
    Found {
        generation: u64,
        version: u64,
        hit: Option<Range<usize>>,
    },
}
pub struct Worker {
    pub rx: mpsc::Receiver<Reply>,
    tx: mpsc::Sender<Reply>,
    runtime: Arc<Runtime>,
    ssh: Option<tokio::task::JoinHandle<()>>,
    search: Arc<Mutex<search::Search>>,
}
impl Worker {
    pub fn new() -> io::Result<Self> {
        let (tx, rx) = mpsc::channel(8);
        Ok(Self {
            runtime: Arc::new(
                Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()?,
            ),
            ssh: None,
            tx,
            rx,
            search: Default::default(),
        })
    }
    pub fn spawn(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(task);
    }
    fn run(&self, task: impl FnOnce() -> Reply + Send + 'static) {
        let tx = self.tx.clone();
        self.runtime.spawn_blocking(move || {
            let _ = tx.blocking_send(task());
        });
    }
    pub fn highlight(
        &self,
        generation: u64,
        grammar: crate::syntax::Grammar,
        state: std::sync::Arc<std::sync::Mutex<Option<crate::syntax::Syntax>>>,
        doc: Snapshot,
        lines: Range<usize>,
    ) {
        self.run(move || Reply::Highlighted {
            generation,
            highlight: state.lock().ok().and_then(|mut s| {
                if s.is_none() {
                    *s = crate::syntax::Syntax::new(grammar);
                }
                s.as_mut().and_then(|s| s.highlight(doc, lines))
            }),
        });
    }
    pub fn completion_worker(
        &self,
        path: Option<PathBuf>,
        remote: Option<ssh::Remote>,
        local: bool,
    ) -> tokio::sync::watch::Sender<Option<crate::lsp::Request>> {
        let (sender, requests) = tokio::sync::watch::channel(None);
        self.runtime.spawn(crate::lsp::complete_loop(
            path,
            remote,
            local,
            requests,
            self.tx.clone(),
        ));
        sender
    }
    pub fn fork(&self) -> Self {
        let (tx, rx) = mpsc::channel(8);
        Self {
            rx,
            tx,
            runtime: self.runtime.clone(),
            search: Default::default(),
            ssh: None,
        }
    }
    pub fn connect(&mut self, uri: String) {
        self.ssh = Some(self.runtime.spawn(ssh::run(uri, self.tx.clone())));
    }
    pub fn browse(&self, path: PathBuf) {
        self.run(move || Reply::Directory(list_directory(&path)));
    }
    pub fn path_directory(&self, id: u64, path: PathBuf) {
        self.run(move || Reply::PathDirectory(id, list_directory(&path)));
    }
    pub fn scan_project(
        &self,
        root: PathBuf,
        query: Option<String>,
        remote: Option<ssh::Remote>,
    ) -> mpsc::Receiver<crate::project::Event> {
        use crate::project::{self, Event};
        let (tx, rx) = mpsc::channel(4);
        if let Some(remote) = remote {
            self.runtime.spawn(async move {
                let result = remote
                    .scan_project(root.to_string_lossy().into_owned(), query, &tx)
                    .await;
                let _ = tx
                    .send(match result {
                        Ok(limited) => Event::Done { limited },
                        Err(error) => Event::Error(error.to_string()),
                    })
                    .await;
            });
        } else {
            self.runtime.spawn_blocking(move || {
                let result = project::scan(&root, query.as_deref(), |batch| {
                    tx.blocking_send(Event::Batch(batch))
                        .map_err(io::Error::other)
                });
                let _ = tx.blocking_send(match result {
                    Ok(limited) => Event::Done { limited },
                    Err(error) => Event::Error(error.to_string()),
                });
            });
        }
        rx
    }
    pub fn open_path(&self, path: PathBuf) {
        self.run(move || match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => Reply::Directory(list_directory(&path)),
            _ => Reply::Loaded(local::load(&path)),
        });
    }
    pub fn open_new(&self, path: PathBuf) {
        self.run(move || {
            Reply::Loaded((|| {
                match fs::symlink_metadata(&path) {
                    Ok(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "File already exists",
                        ))
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                let file = local::load(&path)?;
                if file.stamp.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "File already exists",
                    ));
                }
                Ok(file)
            })())
        });
    }
    pub fn recover(&self, path: PathBuf, doc: Snapshot) {
        self.run(move || {
            Reply::Recovery(match local::save(&path, &doc.rope, None, false) {
                Ok(SaveResult::Saved(_)) => Ok(path),
                Ok(SaveResult::Conflict) => Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Choose a new path for the local copy",
                )),
                Err(e) => Err(e),
            })
        });
    }
    pub fn load(&self, path: PathBuf) {
        self.run(move || Reply::Loaded(local::load(&path)))
    }
    pub fn save(
        &self,
        path: PathBuf,
        snapshot: Snapshot,
        stamp: Option<Stamp>,
        force: bool,
        delta_count: usize,
    ) {
        self.run(move || Reply::Saved {
            result: local::save(&path, &snapshot.rope, stamp.as_ref(), force),
            state: snapshot.state,
            delta_count,
        })
    }
    pub fn search(
        &self,
        doc: Snapshot,
        query: String,
        from: usize,
        backward: bool,
        generation: u64,
    ) {
        let search = self.search.clone();
        self.run(move || Reply::Found {
            generation,
            version: doc.version,
            hit: search
                .lock()
                .ok()
                .and_then(|mut scratch| scratch.find(&doc.rope, &query, from, backward)),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(ssh) = self.ssh.take() {
            ssh.abort();
        }
    }
}
