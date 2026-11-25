use super::protocol::DaemonResponse as Response;
use crate::lsp::rpc;
use std::{io, process::Stdio};
use tokio::{
    io::BufReader,
    process::{Child, Command},
    sync::mpsc,
    task::JoinHandle,
};

pub(super) struct Proxy {
    child: Child,
    input: mpsc::Sender<Vec<u8>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}
fn workspace_path(uri: &str) -> io::Result<String> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute file URI for the LSP workspace",
        )
    };
    let path = uri.strip_prefix("file://").ok_or_else(invalid)?;
    if !path.starts_with('/') {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity(path.len());
    let mut input = path.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let mut digit = || {
                input
                    .next()
                    .and_then(|c| char::from(c).to_digit(16))
                    .ok_or_else(invalid)
            };
            bytes.push((digit()? * 16 + digit()?) as u8);
        } else {
            bytes.push(byte)
        }
    }
    String::from_utf8(bytes).map_err(|_| invalid())
}
impl Proxy {
    pub async fn start(
        language: &str,
        root_uri: &str,
        out: mpsc::Sender<Response>,
    ) -> io::Result<Self> {
        let mut cmd = match language {
            "rust" => Command::new("rust-analyzer"),
            "c" | "cpp" => Command::new("clangd"),
            "python" => {
                let mut cmd = Command::new("pyright-langserver");
                cmd.arg("--stdio");
                cmd
            }
            _ => return Err(io::Error::other("unsupported language server")),
        };
        let mut child = cmd
            .current_dir(workspace_path(root_uri)?)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing LSP stdin"))?;
        let mut stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("missing LSP stdout"))?,
        );
        let (input, mut rx) = mpsc::channel::<Vec<u8>>(4);
        out.send(Response::LspStarted)
            .await
            .map_err(io::Error::other)?;
        let errors = out.clone();
        let writer = tokio::spawn(async move {
            while let Some(body) = rx.recv().await {
                if let Err(e) = rpc::write_message(&mut stdin, &body).await {
                    let _ = errors
                        .send(Response::LspError {
                            message: e.to_string(),
                        })
                        .await;
                    break;
                }
            }
        });
        let reader = tokio::spawn(async move {
            loop {
                let response = match rpc::read_message(&mut stdout).await {
                    Ok(Some(json_rpc)) => Response::LspRawMessage { json_rpc },
                    result => {
                        let message = result
                            .err()
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "language server closed stdout".into());
                        let _ = out.send(Response::LspError { message }).await;
                        break;
                    }
                };
                if out.send(response).await.is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            reader,
            writer,
        })
    }
    pub fn running(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_none() && !self.reader.is_finished())
    }
    pub fn send(&self, message: Vec<u8>) -> io::Result<()> {
        if !(1..=rpc::MAX_BODY).contains(&message.len()) {
            return Err(io::Error::other("invalid LSP body length"));
        }
        self.input
            .try_send(message)
            .map_err(|e| io::Error::other(e.to_string()))
    }
    pub async fn stop(mut self) {
        self.writer.abort();
        self.reader.abort();
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        let _ = self.writer.await;
        let _ = self.reader.await;
    }
}
