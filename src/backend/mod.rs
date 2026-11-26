pub mod local;
pub mod ssh;

use crate::buffer::{search, Snapshot};
use local::{Loaded, SaveResult, Stamp};
use std::{
    io,
    ops::Range,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc, oneshot};

pub enum Reply {
    Highlighted {
        generation: u64,
        highlight: Option<crate::syntax::Highlight>,
    },
    Completed(crate::lsp::CompletionResult),
    Directory(io::Result<(String, Vec<crate::daemon::protocol::DirectoryEntry>)>),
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
    runtime: Runtime,
    search: Arc<Mutex<search::Search>>,
}
impl Worker {
    pub fn new() -> io::Result<Self> {
        let (tx, rx) = mpsc::channel(8);
        Ok(Self {
            runtime: Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
            tx,
            rx,
            search: Default::default(),
        })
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
    pub fn connect(&self, uri: String) {
        self.runtime.spawn(ssh::run(uri, self.tx.clone()));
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
