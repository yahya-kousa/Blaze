mod files;
mod lsp;
pub mod protocol;

pub use files::apply_deltas;
use files::Files;
use lsp::Proxy;
use protocol::{
    read_frame, write_frame, DaemonRequest as Request, DaemonResponse as Response, VERSION,
};
use std::{
    io::{self, Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
};
use tokio::{runtime::Builder, sync::mpsc};

/// One authenticated SSH exec channel owns one session. EOF releases its mirrors
/// and language server. All outbound frames pass through one writer.
pub fn serve(input: impl Read, mut output: impl Write + Send) -> io::Result<()> {
    thread::scope(|scope| {
        let (tx, mut rx) = mpsc::channel(4);
        let writer = scope.spawn(move || -> io::Result<()> {
            while let Some(response) = rx.blocking_recv() {
                write_frame(&mut output, &response)?;
            }
            Ok(())
        });
        let result = session(input, tx);
        writer
            .join()
            .map_err(|_| io::Error::other("RPC writer stopped"))??;
        result
    })
}
fn session(mut input: impl Read, tx: mpsc::Sender<Response>) -> io::Result<()> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let mut files = Files::default();
    let mut ready = false;
    let mut proxy: Option<Proxy> = None;
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut project_scan: Option<tokio::task::JoinHandle<()>> = None;
    let result = (|| {
        while let Some(request) = read_frame(&mut input)? {
            let result = match request {
                Request::Handshake { protocol_version } => {
                    ready = protocol_version == VERSION;
                    Ok(if ready {
                        Response::HandshakeAck {
                            protocol_version: VERSION,
                            remote_os: std::env::consts::OS.into(),
                        }
                    } else {
                        Response::error(426, "unsupported protocol version")
                    })
                }
                _ if !ready => Ok(Response::error(400, "version handshake required")),
                Request::Ping => Ok(Response::Pong),
                Request::ListDirectory { path } => files::list_directory(&path),
                Request::ScanProject { root, query } => {
                    if project_scan.as_ref().is_some_and(|job| !job.is_finished()) {
                        Ok(Response::error(409, "project scan already running"))
                    } else {
                        let tx = tx.clone();
                        let cancelled = cancelled.clone();
                        project_scan = Some(runtime.spawn_blocking(move || {
                            let result = crate::project::scan(
                                std::path::Path::new(&root),
                                query.as_deref(),
                                |batch| {
                                    if cancelled.load(Ordering::Relaxed) {
                                        return Err(io::ErrorKind::Interrupted.into());
                                    }
                                    tx.blocking_send(Response::ProjectMatches(batch))
                                        .map_err(io::Error::other)
                                },
                            );
                            if !cancelled.load(Ordering::Relaxed) {
                                let _ = tx.blocking_send(match result {
                                    Ok(limited) => Response::ProjectDone { limited },
                                    Err(error) => Response::error(400, error),
                                });
                            }
                        }));
                        continue;
                    }
                }
                Request::OpenFile { path } => files.open(path, false),
                Request::OpenNew { path } => files.open(path, true),
                Request::SaveFile {
                    path,
                    expected_sha256,
                    force,
                    payload,
                } => files.save(&path, expected_sha256, force, payload),
                Request::StatFile { path } => files.stat(&path),
                Request::LspStart {
                    language_id,
                    root_uri,
                } => {
                    if let Some(p) = proxy.as_mut() {
                        if p.running()? {
                            tx.blocking_send(Response::error(
                                409,
                                "language server already running",
                            ))
                            .map_err(io::Error::other)?;
                            continue;
                        }
                    }
                    if let Some(old) = proxy.take() {
                        runtime.block_on(old.stop())
                    }
                    match runtime.block_on(Proxy::start(&language_id, &root_uri, tx.clone())) {
                        Ok(p) => {
                            proxy = Some(p);
                            continue;
                        }
                        Err(e) => Err(e),
                    }
                }
                Request::LspRawMessage { json_rpc } => {
                    match proxy
                        .as_ref()
                        .ok_or_else(|| io::Error::other("start a language server first"))
                        .and_then(|p| p.send(json_rpc))
                    {
                        Ok(()) => continue,
                        Err(e) => Ok(Response::LspError {
                            message: e.to_string(),
                        }),
                    }
                }
            };
            tx.blocking_send(result.unwrap_or_else(|e| Response::error(400, e)))
                .map_err(io::Error::other)?;
        }
        Ok(())
    })();
    cancelled.store(true, Ordering::Relaxed);
    if let Some(p) = proxy {
        runtime.block_on(p.stop())
    }
    result
}
