mod local_complete;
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
}

pub fn identifier_character(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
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

enum Transport {
    Local {
        _child: Child,
        reader: Box<dyn AsyncBufRead + Unpin + Send>,
        writer: Box<dyn AsyncWrite + Unpin + Send>,
    },
    Remote(crate::backend::ssh::LspChannel),
}
impl Transport {
    async fn write(&mut self, value: Value) -> io::Result<()> {
        let bytes = serde_json::to_vec(&value)?;
        match self {
            Self::Local { writer, .. } => rpc::write_message(writer, &bytes).await,
            Self::Remote(channel) => channel.send(bytes).await,
        }
    }
    async fn read(&mut self) -> io::Result<Value> {
        let message = match self {
            Self::Local { reader, .. } => rpc::read_message(reader)
                .await?
                .ok_or(io::ErrorKind::UnexpectedEof.into()),
            Self::Remote(channel) => channel.receive().await,
        }?;
        Ok(serde_json::from_slice(&message)?)
    }
    async fn call(&mut self, id: u64, method: &str, params: Value) -> io::Result<Value> {
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let value = self.read().await?;
            if value.get("id") == Some(&json!(id)) && value.get("method").is_none() {
                return value
                    .get("result")
                    .cloned()
                    .ok_or_else(|| io::Error::other("language server request failed"));
            }
            if let (Some(request_id), Some(method)) =
                (value.get("id"), value.get("method").and_then(Value::as_str))
            {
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
            }
        }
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
            Transport::Remote(remote.start_lsp(language.into(), root.clone()).await?)
        } else {
            let mut child = Command::new(program)
                .args(args)
                .current_dir(parent)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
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
            Transport::Local {
                _child: child,
                reader,
                writer,
            }
        };
        let init=transport.call(1,"initialize",json!({"processId":null,"rootUri":root,"capabilities":{"general":{"positionEncodings":["utf-16"]}}})).await?;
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
    let mut session = None;
    let mut tried = false;
    while requests.changed().await.is_ok() {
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
        let complete = req.trigger != CompletionTrigger::Sync;
        if req.doc.rope.len_bytes() > MAX_DOCUMENT_BYTES {
            session = None;
            tried = true;
        }

        let range = local_complete::prefix(&req.doc.rope, req.cursor);
        if !tried {
            tried = true;
            if let (Some(grammar), Some(path)) =
                (grammar, path.as_ref().filter(|_| local || remote.is_some()))
            {
                session = timeout(
                    Duration::from_secs(8),
                    Session::start(grammar, path, &req.doc, remote.as_ref()),
                )
                .await
                .ok()
                .and_then(Result::ok);
            }
        }
        let mut items = Vec::new();
        if let Some(s) = &mut session {
            match timeout(Duration::from_secs(4), async {
                s.sync(&req.doc).await?;
                if complete {
                    s.complete(&req, range.clone()).await
                } else {
                    Ok(Vec::new())
                }
            })
            .await
            {
                Ok(Ok(result)) => items = result,
                _ => session = None,
            }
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
                trigger: req.trigger,
            }))
            .await
            .is_err()
        {
            return;
        }
    }
}
