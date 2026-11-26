use blaze::backend::Worker;
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, sync::oneshot};

type CommandLine = (&'static str, &'static [&'static str]);

#[derive(Clone, Copy)]
struct SystemClipboard {
    copy: CommandLine,
    paste: CommandLine,
}

impl SystemClipboard {
    fn detect() -> Option<Self> {
        if cfg!(target_os = "macos") {
            Some(Self {
                copy: ("pbcopy", &[]),
                paste: ("pbpaste", &[]),
            })
        } else if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty()) {
            Some(Self {
                copy: ("wl-copy", &["--type", "text/plain;charset=utf-8"]),
                paste: ("wl-paste", &["--no-newline", "--type", "text"]),
            })
        } else if std::env::var_os("DISPLAY").is_some_and(|name| !name.is_empty()) {
            Some(Self {
                copy: ("xclip", &["-selection", "clipboard", "-in"]),
                paste: ("xclip", &["-selection", "clipboard", "-out"]),
            })
        } else {
            None
        }
    }
}

fn command((program, args): CommandLine) -> Command {
    let mut command = Command::new(program);
    command.args(args).stderr(Stdio::null()).kill_on_drop(true);
    command
}

enum Operation {
    Copy(Arc<str>),
    Paste,
}

pub struct Clipboard {
    system: Option<SystemClipboard>,
    copied: Option<Arc<str>>,
    pending: Option<oneshot::Receiver<Option<Arc<str>>>>,
}

impl Clipboard {
    pub fn new() -> Self {
        Self {
            system: SystemClipboard::detect(),
            copied: None,
            pending: None,
        }
    }

    pub fn copy(&mut self, worker: &Worker, text: Arc<str>) {
        self.copied = Some(text.clone());
        self.start(worker, Operation::Copy(text));
    }

    pub fn paste(&mut self, worker: &Worker) -> Option<Arc<str>> {
        if self.start(worker, Operation::Paste) {
            return None;
        }
        self.copied.clone()
    }

    fn start(&mut self, worker: &Worker, operation: Operation) -> bool {
        let Some(system) = self.system else {
            return false;
        };
        let (send, receive) = oneshot::channel();
        self.pending = Some(receive);
        let fallback = self.copied.clone();
        worker.spawn(async move {
            let result = match operation {
                Operation::Copy(text) => {
                    let _ = tokio::time::timeout(Duration::from_millis(500), async {
                        let mut child = command(system.copy)
                            .stdin(Stdio::piped())
                            .stdout(Stdio::null())
                            .spawn()?;
                        if let Some(mut input) = child.stdin.take() {
                            input.write_all(text.as_bytes()).await?;
                        }
                        child.wait().await
                    })
                    .await;
                    None
                }
                Operation::Paste => tokio::time::timeout(
                    Duration::from_millis(500),
                    command(system.paste).stdin(Stdio::null()).output(),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .map(Arc::from)
                .or(fallback),
            };
            let _ = send.send(result);
        });
        true
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn poll(&mut self) -> Option<Arc<str>> {
        let result = match self.pending.as_mut()?.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return None,
            result => result,
        };
        self.pending = None;
        result.ok().flatten()
    }
}
