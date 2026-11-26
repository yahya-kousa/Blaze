mod features;
mod local_complete;
pub use features::{Action, ActionResult, Diagnostic, Diagnostics, Output};
pub mod rpc;

use crate::{backend::Reply, buffer::Snapshot, syntax::Grammar};
use serde_json::{json, Value};
use std::{io, ops::Range, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader},
    process::{Child, Command},
    sync::{mpsc, watch},
    time::timeout,
};

const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Completion {
    pub label: String,
    pub text: String,
    pub range: Range<usize>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CompletionTrigger {
    Sync,
    Automatic,
    Manual,
    Action(Action),
}

pub fn identifier_character(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

pub(crate) fn launch_error(program: &std::ffi::OsStr, error: io::Error) -> io::Error {
    let program = program.to_string_lossy();
    let message = if error.kind() == io::ErrorKind::NotFound {
        format!("{program} not found on PATH")
    } else {
        format!("Could not start {program}: {error}")
    };
    io::Error::new(error.kind(), message)
}

pub struct CompletionResult {
    pub session: u64,
    pub generation: u64,
    pub version: u64,
    pub cursor: usize,
    pub items: Vec<Completion>,
    pub server: Option<&'static str>,
    pub trigger: CompletionTrigger,
}
#[derive(Clone)]
pub struct Request {
    pub session: u64,
    pub generation: u64,
    pub doc: Snapshot,
    pub cursor: usize,
    pub trigger: CompletionTrigger,
}

enum Writer {
    Local {
        _child: Child,
        writer: Box<dyn AsyncWrite + Unpin + Send>,
    },
    Remote(crate::backend::ssh::LspWriter),
}
enum Reader {
    Local(Box<dyn AsyncBufRead + Unpin + Send>),
    Remote(crate::backend::ssh::LspReader),
}

struct Transport {
    writer: Writer,
    messages: mpsc::Receiver<io::Result<Value>>,
    reader_task: tokio::task::JoinHandle<()>,
    uri: String,
    diagnostics: Option<Value>,
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

impl Transport {
    fn new(uri: String, writer: Writer, mut reader: Reader) -> Self {
        let (send, messages) = mpsc::channel(4);
        // Keep framing in a dedicated reader. Selecting between new requests
        // and notifications must never cancel a partially read frame.
        let reader_task = tokio::spawn(async move {
            loop {
                let result = match &mut reader {
                    Reader::Local(reader) => match rpc::read_message(reader).await {
                        Ok(Some(message)) => Ok(message),
                        Ok(None) => Err(io::ErrorKind::UnexpectedEof.into()),
                        Err(error) => Err(error),
                    },
                    Reader::Remote(reader) => reader.receive().await,
                }
                .and_then(|bytes| serde_json::from_slice(&bytes).map_err(Into::into));
                let failed = result.is_err();
                if send.send(result).await.is_err() || failed {
                    break;
                }
            }
        });
        Self {
            writer,
            messages,
            reader_task,
            uri,
            diagnostics: None,
        }
    }

    async fn write(&mut self, value: Value) -> io::Result<()> {
        let bytes = serde_json::to_vec(&value)?;
        match &mut self.writer {
            Writer::Local { writer, .. } => rpc::write_message(writer, &bytes).await,
            Writer::Remote(channel) => channel.send(bytes).await,
        }
    }

    async fn read(&mut self) -> io::Result<Value> {
        self.messages
            .recv()
            .await
            .ok_or(io::ErrorKind::UnexpectedEof)?
    }
    async fn call(&mut self, id: u64, method: &str, params: Value) -> io::Result<Value> {
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let value = self.read().await?;
            if value.get("id") == Some(&json!(id)) && value.get("method").is_none() {
                return value.get("result").cloned().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        value["error"]["message"]
                            .as_str()
                            .unwrap_or("Language server request failed"),
                    )
                });
            }
            self.handle_message(value).await?;
        }
    }

    async fn handle_message(&mut self, value: Value) -> io::Result<()> {
        let method = value.get("method").and_then(Value::as_str);
        if let (Some(request_id), Some(method)) = (value.get("id"), method) {
            let reply = match method {
                "workspace/configuration" => {
                    json!({"jsonrpc":"2.0","id":request_id,"result":vec![Value::Null;value["params"]["items"].as_array().map_or(0,Vec::len)]})
                }
                "window/workDoneProgress/create" | "client/registerCapability" => {
                    json!({"jsonrpc":"2.0","id":request_id,"result":null})
                }
                _ => {
                    json!({"jsonrpc":"2.0","id":request_id,"error":{"code":-32601,"message":"Method not supported"}})
                }
            };
            self.write(reply).await?;
        } else if method == Some("textDocument/publishDiagnostics")
            && value["params"]["uri"].as_str() == Some(&self.uri)
        {
            self.diagnostics = value.get("params").cloned();
        }
        Ok(())
    }

    async fn notify(&mut self, method: &str, params: Value) -> io::Result<()> {
        self.write(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await
    }
}
struct Session {
    transport: Transport,
    doc: Snapshot,
    uri: String,
    incremental: bool,
    id: u64,
}
impl Session {
    async fn start(
        grammar: Grammar,
        path: &std::path::Path,
        doc: &Snapshot,
        remote: Option<&crate::backend::ssh::Remote>,
    ) -> io::Result<Self> {
        let (language, program, args) = grammar.server();
        let path = if remote.is_some() || path.is_absolute() {
            path.to_owned()
        } else {
            std::env::current_dir()?.join(path)
        };
        let parent = path.parent().unwrap_or(&path);
        let root = if remote.is_none() {
            parent
                .ancestors()
                .find(|part| part.join(".git").exists() || part.join("Cargo.toml").is_file())
                .unwrap_or(parent)
        } else {
            parent
        };
        let uri = crate::uri::file_uri(&path);
        let root = crate::uri::file_uri(root);
        let mut transport = if let Some(remote) = remote {
            let (reader, writer) = remote.start_lsp(language.into(), root.clone()).await?;
            Transport::new(uri.clone(), Writer::Remote(writer), Reader::Remote(reader))
        } else {
            let mut child = Command::new(program)
                .args(args)
                .current_dir(parent)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| launch_error(program.as_ref(), error))?;
            let reader = Box::new(BufReader::new(
                child
                    .stdout
                    .take()
                    .ok_or_else(|| io::Error::other("LSP stdout unavailable"))?,
            ));
            let writer = Box::new(
                child
                    .stdin
                    .take()
                    .ok_or_else(|| io::Error::other("LSP stdin unavailable"))?,
            );
            Transport::new(
                uri.clone(),
                Writer::Local {
                    _child: child,
                    writer,
                },
                Reader::Local(reader),
            )
        };
        let init=transport.call(1,"initialize",json!({"processId":null,"rootUri":root,"capabilities":{"general":{"positionEncodings":["utf-16"]},"textDocument":{"publishDiagnostics":{"versionSupport":true},"definition":{"linkSupport":true},"hover":{"contentFormat":["plaintext","markdown"]}}}})).await?;
        let sync = &init["capabilities"]["textDocumentSync"];
        let incremental = sync.as_u64().or_else(|| sync["change"].as_u64()) == Some(2);
        transport.notify("initialized", json!({})).await?;
        transport.notify("textDocument/didOpen",json!({"textDocument":{"uri":uri,"version":doc.version,"languageId":language,"text":doc.rope.to_string()}})).await?;
        Ok(Self {
            transport,
            doc: doc.clone(),
            uri,
            incremental,
            id: 1,
        })
    }
    async fn sync(&mut self, doc: &Snapshot) -> io::Result<()> {
        if self.doc.version != doc.version {
            let change = if self.incremental {
                if let Some(edit) = doc
                    .last_edit
                    .as_ref()
                    .filter(|_| self.doc.version + 1 == doc.version)
                {
                    let old = &self.doc.rope;
                    json!({"range":{"start":position(&self.doc,old.byte_to_char(edit.start_byte)), "end":position(&self.doc,old.byte_to_char(edit.end_byte))},"text":edit.replacement.to_string()})
                } else {
                    let old = &self.doc.rope;
                    let new = &doc.rope;
                    let start = old
                        .chars()
                        .zip(new.chars())
                        .take_while(|(a, b)| a == b)
                        .count();
                    let tail = old
                        .chars_at(old.len_chars())
                        .reversed()
                        .zip(new.chars_at(new.len_chars()).reversed())
                        .take(old.len_chars().min(new.len_chars()) - start)
                        .take_while(|(a, b)| a == b)
                        .count();
                    json!({"range":{"start":position(&self.doc,start),"end":position(&self.doc,old.len_chars()-tail)},"text":new.slice(start..new.len_chars()-tail).to_string()})
                }
            } else {
                json!({"text":doc.rope.to_string()})
            };
            self.transport.notify("textDocument/didChange",json!({"textDocument":{"uri":self.uri,"version":doc.version},"contentChanges":[change]})).await?;
            self.doc = doc.clone();
        }
        Ok(())
    }
    async fn complete(
        &mut self,
        req: &Request,
        range: Range<usize>,
    ) -> io::Result<Vec<Completion>> {
        self.id += 1;
        let value = self
            .transport
            .call(
                self.id,
                "textDocument/completion",
                json!({"textDocument":{"uri":self.uri},"position":position(&req.doc,req.cursor)}),
            )
            .await?;
        let items = value.as_array().or_else(|| value["items"].as_array());
        Ok(items
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let label = item["label"].as_str()?;
                if item["insertTextFormat"].as_i64() == Some(2)
                    || item["additionalTextEdits"]
                        .as_array()
                        .is_some_and(|edits| !edits.is_empty())
                {
                    return None;
                }
                let edit = &item["textEdit"];
                let (text, range) = if edit.is_null() {
                    (item["insertText"].as_str().unwrap_or(label), range.clone())
                } else {
                    let range = edit.get("range").or_else(|| edit.get("insert"))?;
                    let a = offset(&req.doc, &range["start"])?;
                    let b = offset(&req.doc, &range["end"])?;
                    if a > b || req.cursor < a || req.cursor > b {
                        return None;
                    }
                    (edit["newText"].as_str()?, a..b)
                };
                Some(Completion {
                    label: label.into(),
                    text: text.into(),
                    range,
                })
            })
            .take(40)
            .collect())
    }

    async fn action(
        &mut self,
        action: Action,
        request: &Request,
    ) -> io::Result<Result<Output, String>> {
        self.id += 1;
        let (method, params) = action.request(&self.uri, request);
        let response = self.transport.call(self.id, method, params).await?;
        Ok(action.result(&response, request))
    }

    async fn publish_diagnostics(&mut self, session: u64, out: &mpsc::Sender<Reply>) {
        if let Some(items) = self
            .transport
            .diagnostics
            .take()
            .and_then(|params| features::diagnostics(&params, &self.doc))
        {
            let _ = out
                .send(Reply::Diagnostics(Diagnostics {
                    session,
                    version: self.doc.version,
                    items,
                }))
                .await;
        }
    }
}
fn position(doc: &Snapshot, offset: usize) -> Value {
    let (line, character) = doc.utf16_position(offset);
    json!({"line":line,"character":character})
}
fn offset(doc: &Snapshot, pos: &Value) -> Option<usize> {
    let r = &doc.rope;
    let line = usize::try_from(pos["line"].as_u64()?).ok()?;
    let col = usize::try_from(pos["character"].as_u64()?).ok()?;
    let line_start = r.try_line_to_char(line).ok()?;
    let utf16 = r.char_to_utf16_cu(line_start).checked_add(col)?;
    let chars = r.try_utf16_cu_to_char(utf16).ok()?;
    (r.char_to_line(chars) == line && r.char_to_utf16_cu(chars) == utf16).then_some(chars)
}
pub(crate) async fn complete_loop(
    path: Option<PathBuf>,
    remote: Option<crate::backend::ssh::Remote>,
    local: bool,
    mut requests: watch::Receiver<Option<Request>>,
    out: mpsc::Sender<Reply>,
) {
    let grammar = path.as_deref().and_then(Grammar::for_path);
    let mut session: Option<Session> = None;
    let mut tried = false;
    let mut startup_failure = None;
    let mut active_epoch = 0;
    loop {
        let changed = if let Some(server) = &mut session {
            tokio::select! {
                changed = requests.changed() => changed,
                message = server.transport.read() => {
                    let alive = if let Ok(value) = message {
                        matches!(timeout(Duration::from_secs(4), server.transport.handle_message(value)).await, Ok(Ok(())))
                    } else {
                        false
                    };
                    if alive {
                        server.publish_diagnostics(active_epoch, &out).await;
                    } else {
                        let version = server.doc.version;
                        session = None;
                        let _ = out.send(Reply::Completed(CompletionResult {
                            session: active_epoch, generation: 0, version, cursor: 0,
                            items: Vec::new(), server: None, trigger: CompletionTrigger::Sync,
                        })).await;
                    }
                    continue;
                }
            }
        } else {
            requests.changed().await
        };
        if changed.is_err() {
            return;
        }
        // Wait for a brief pause in typing. A newer request replaces the pending
        // snapshot, and an explicit request can bypass the wait.
        loop {
            let trigger = requests
                .borrow_and_update()
                .as_ref()
                .map(|request| request.trigger);
            let wait = match trigger {
                Some(CompletionTrigger::Automatic) => Duration::from_millis(120),
                Some(CompletionTrigger::Sync) => Duration::from_millis(40),
                _ => break,
            };
            match timeout(wait, requests.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return,
                Err(_) => break,
            }
        }
        let Some(req) = requests.borrow_and_update().clone() else {
            continue;
        };
        active_epoch = req.session;
        let action = if let CompletionTrigger::Action(action) = req.trigger {
            Some(action)
        } else {
            None
        };
        let complete = matches!(
            req.trigger,
            CompletionTrigger::Automatic | CompletionTrigger::Manual
        );
        if req.doc.rope.len_bytes() > MAX_DOCUMENT_BYTES {
            session = None;
            tried = false;
            startup_failure = Some("Language server disabled for files over 4 MiB".into());
        } else if !tried {
            tried = true;
            startup_failure = None;
            if let (Some(grammar), Some(path)) =
                (grammar, path.as_ref().filter(|_| local || remote.is_some()))
            {
                match timeout(
                    Duration::from_secs(8),
                    Session::start(grammar, path, &req.doc, remote.as_ref()),
                )
                .await
                {
                    Ok(Ok(started)) => session = Some(started),
                    Ok(Err(error)) => startup_failure = Some(error.to_string()),
                    Err(_) => {
                        startup_failure = Some(format!("{} startup timed out", grammar.server().1))
                    }
                }
            }
        }
        let range = local_complete::prefix(&req.doc.rope, req.cursor);
        let mut items = Vec::new();
        let mut action_output = None;
        if let Some(s) = &mut session {
            match timeout(Duration::from_secs(4), async {
                s.sync(&req.doc).await?;
                if let Some(action) = action {
                    action_output = Some(s.action(action, &req).await?);
                } else if complete {
                    items = s.complete(&req, range.clone()).await?;
                }
                Ok::<(), io::Error>(())
            })
            .await
            {
                Ok(Ok(())) => s.publish_diagnostics(active_epoch, &out).await,
                Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidInput => {
                    s.publish_diagnostics(active_epoch, &out).await;
                    action_output = Some(Err(error.to_string()));
                }
                _ => session = None,
            }
        }
        if action.is_some()
            && out
                .send(Reply::LspAction(ActionResult {
                    session: req.session,
                    generation: req.generation,
                    version: req.doc.version,
                    result: action_output.unwrap_or_else(|| {
                        Err(startup_failure
                            .clone()
                            .unwrap_or_else(|| "Language server unavailable".into()))
                    }),
                }))
                .await
                .is_err()
        {
            return;
        }
        if complete && items.is_empty() {
            let doc = req.doc.rope.clone();
            items = tokio::task::spawn_blocking(move || {
                local_complete::words(&doc, range.clone())
                    .into_iter()
                    .map(|text| Completion {
                        label: text.clone(),
                        text,
                        range: range.clone(),
                    })
                    .collect()
            })
            .await
            .unwrap_or_default();
        }
        let server = session.as_ref().and(grammar).map(|lang| lang.server().1);
        if out
            .send(Reply::Completed(CompletionResult {
                session: req.session,
                generation: req.generation,
                version: req.doc.version,
                cursor: req.cursor,
                items,
                server,
                trigger: if action.is_some() {
                    CompletionTrigger::Sync
                } else {
                    req.trigger
                },
            }))
            .await
            .is_err()
        {
            return;
        }
    }
}
