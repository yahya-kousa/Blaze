pub mod local;

use crate::buffer::{search, Snapshot};
use local::{Loaded, SaveResult, Stamp};
use std::{
    io,
    ops::Range,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
};
use tokio::runtime::{Builder, Runtime};

pub enum Reply {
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
    runtime: Runtime,
    tx: mpsc::SyncSender<Reply>,
    pub rx: Receiver<Reply>,
}
impl Worker {
    pub fn new() -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(4);
        Ok(Self {
            runtime: Builder::new_multi_thread().worker_threads(2).build()?,
            tx,
            rx,
        })
    }
    fn run(&self, task: impl FnOnce() -> Reply + Send + 'static) {
        let tx = self.tx.clone();
        self.runtime.spawn_blocking(move || {
            let _ = tx.send(task());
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
        self.run(move || Reply::Found {
            generation,
            version: doc.version,
            hit: search::find(&doc.rope, &query, from, backward),
        })
    }
}
