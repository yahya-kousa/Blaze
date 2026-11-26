use blaze::daemon::protocol::{
    read_frame, write_frame, ByteDelta, DaemonRequest as Req, DaemonResponse as Res, SavePayload,
    VERSION,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};
use tempfile::tempdir;

struct Client {
    child: Child,
    input: Option<ChildStdin>,
    out: Receiver<Res>,
}
impl Client {
    fn spawn(cmd: &mut Command) -> Self {
        let mut child = cmd
            .arg("--daemon")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let (tx, out) = mpsc::channel();
        thread::spawn(move || {
            while let Some(reply) = read_frame(&mut output).unwrap() {
                if tx.send(reply).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input: Some(input),
            out,
        }
    }
    fn recv(&self) -> Res {
        self.out.recv_timeout(Duration::from_secs(5)).unwrap()
    }
    fn call(&mut self, req: Req) -> Res {
        write_frame(self.input.as_mut().unwrap(), &req).unwrap();
        self.recv()
    }
    fn finish(mut self) {
        drop(self.input.take());
        assert!(matches!(
            self.out.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert!(self.child.wait().unwrap().success());
    }
    fn handshake(&mut self) {
        assert!(matches!(
            self.call(Req::Handshake {
                protocol_version: VERSION
            }),
            Res::HandshakeAck {
                protocol_version: VERSION,
                ..
            }
        ))
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
fn save(path: &str, expected_sha256: [u8; 32], force: bool, payload: SavePayload) -> Req {
    Req::SaveFile {
        path: path.into(),
        expected_sha256,
        force,
        payload,
    }
}
fn delta(start_byte: u64, end_byte: u64, text: &str) -> ByteDelta {
    ByteDelta {
        start_byte,
        end_byte,
        replacement: text.into(),
    }
}

#[test]
fn project_search_streams_bounded_batches() {
    let dir = tempdir().unwrap();
    let lines = "π KEYWORD\n".repeat(260);
    fs::write(dir.path().join("source.txt"), lines).unwrap();
    fs::write(dir.path().join(".hidden"), "KEYWORD").unwrap();
    fs::write(dir.path().join("binary"), b"\0KEYWORD").unwrap();
    let mut client = Client::spawn(&mut Command::new(env!("CARGO_BIN_EXE_blaze")));
    client.handshake();
    let mut reply = client.call(Req::ScanProject {
        root: dir.path().to_string_lossy().into_owned(),
        query: Some("KEYWORD".into()),
    });
    let (mut total, mut nonempty) = (0, 0);
    while let Res::ProjectMatches(batch) = reply {
        assert!(batch.len() <= 128);
        nonempty += usize::from(!batch.is_empty());
        for hit in batch {
            assert_eq!(hit.path, "source.txt");
            assert_eq!(hit.location, Some((total, 2)));
            total += 1;
        }
        reply = client.recv();
    }
    assert!(matches!(reply, Res::ProjectDone { limited: false }));
    assert_eq!(total, 260);
    assert!(nonempty >= 3);
    assert!(matches!(client.call(Req::Ping), Res::Pong));
    client.finish();
}

#[test]
fn executable_delta_full_and_conflicts() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("file").to_str().unwrap().to_owned();
    fs::write(&path, "a🔥z").unwrap();
    let mut c = Client::spawn(&mut Command::new(env!("CARGO_BIN_EXE_blaze")));
    assert!(matches!(c.call(Req::Ping), Res::Error { .. }));
    assert!(matches!(
        c.call(Req::Handshake {
            protocol_version: 99
        }),
        Res::Error { .. }
    ));
    c.handshake();
    let original = hash("a🔥z".as_bytes());
    assert!(
        matches!(c.call(Req::OpenFile{path:path.clone()}),Res::FileOpened{is_utf8:true,sha256,..} if sha256==original)
    );
    // The second invalid edit rolls back the entire batch, including its mirror.
    let bad = SavePayload::Deltas(vec![delta(0, 1, "A"), delta(2, 3, "B")]);
    assert!(matches!(
        c.call(save(&path, original, false, bad)),
        Res::Error { .. }
    ));
    let good = SavePayload::Deltas(vec![delta(1, 5, "水"), delta(4, 5, "!")]);
    let saved = hash("a水!".as_bytes());
    assert!(
        matches!(c.call(save(&path,original,false,good)),Res::SaveOk{new_sha256,..} if new_sha256==saved)
    );
    fs::write(&path, b"external").unwrap();
    let full = || SavePayload::FullBytes(b"snapshot".to_vec());
    assert!(
        matches!(c.call(save(&path,saved,false,full())),Res::Conflict{current_sha256,..} if current_sha256==hash(b"external"))
    );
    assert_eq!(fs::read(&path).unwrap(), b"external");
    assert!(
        matches!(c.call(save(&path,saved,true,full())),Res::SaveOk{new_sha256,..} if new_sha256==hash(b"snapshot"))
    );
    assert!(
        matches!(c.call(Req::StatFile{path:path.clone()}),Res::Stat{exists:true,sha256,..} if sha256==hash(b"snapshot"))
    );
    assert_eq!(fs::read(&path).unwrap(), b"snapshot");
    fs::write(&path, [0xff, 0]).unwrap();
    assert!(
        matches!(c.call(Req::OpenFile{path:path.clone()}),Res::FileOpened{is_utf8:false,bytes,..} if bytes==[0xff,0])
    );
    assert!(matches!(
        c.call(save(&path, hash(&[0xff, 0]), true, full())),
        Res::Error { .. }
    ));
    fs::remove_file(&path).unwrap();
    assert!(
        matches!(c.call(Req::OpenFile{path:path.clone()}),Res::FileOpened{sha256,..} if sha256==[0;32])
    );
    assert!(matches!(
        c.call(save(&path, [0; 32], false, full())),
        Res::SaveOk { .. }
    ));
    c.finish();
}
#[test]
#[cfg(unix)]
fn asynchronous_lsp_and_file_rpc_share_stdout() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let server = dir.path().join("clangd");
    fs::write(
        &server,
        r#"#!/usr/bin/env python3
import sys
stream = sys.stdin.buffer
def send(body):
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
send(b'{"jsonrpc":"2.0","method":"ready"}')
while line := stream.readline():
    size = int(line.split(b':')[1])
    assert stream.readline() == b'\r\n'
    send(stream.read(size))
"#,
    )
    .unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![dir.path().to_owned()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_blaze"));
    cmd.env("PATH", std::env::join_paths(paths).unwrap());
    let mut c = Client::spawn(&mut cmd);
    c.handshake();
    assert!(matches!(
        c.call(Req::LspStart {
            language_id: "cpp".into(),
            root_uri: format!("file://{}", dir.path().display())
        }),
        Res::LspStarted
    ));
    assert!(matches!(c.recv(),Res::LspRawMessage{json_rpc} if json_rpc.ends_with(b"\"ready\"}")));
    let body = br#"{"jsonrpc":"2.0","id":7,"method":"initialize"}"#;
    write_frame(
        c.input.as_mut().unwrap(),
        &Req::LspRawMessage {
            json_rpc: body.to_vec(),
        },
    )
    .unwrap();
    write_frame(c.input.as_mut().unwrap(), &Req::Ping).unwrap();
    let replies = [c.recv(), c.recv()];
    assert!(replies
        .iter()
        .any(|r| matches!(r,Res::LspRawMessage{json_rpc} if json_rpc==body)));
    assert!(replies.iter().any(|r| matches!(r, Res::Pong)));
    c.finish();
}

#[test]
fn delta_batch_stress_leaves_base_snapshot_intact() {
    let base = ropey::Rope::from_str("🔥");
    let deltas: Vec<_> = (0..10_000).map(|i| delta(i, i, "a")).collect();
    let result = blaze::daemon::apply_deltas(&base, &deltas).unwrap();
    assert_eq!(result.len_chars(), 10_001);
    assert_eq!(result.char(10_000), '🔥');
    assert_eq!(base, "🔥");
}
