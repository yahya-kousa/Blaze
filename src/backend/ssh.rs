mod host;
use super::{
    local::{Loaded, SaveResult, Stamp},
    DirectoryListing, Reply,
};
use crate::{
    buffer::{ByteDelta, Snapshot},
    daemon::protocol::{self, DaemonRequest as Req, DaemonResponse as Res, SavePayload, VERSION},
};
use host::Verifier;
use ropey::Rope;
use russh::{client, ChannelStream};
use ssh2_config::{ParseRule, SshConfig};
use std::{
    env, fs,
    io::{self, BufReader},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}
struct Settings {
    host: String,
    user: String,
    port: u16,
    path: String,
    known_hosts: PathBuf,
    identities: Vec<PathBuf>,
}
impl Settings {
    fn resolve(uri: &str) -> io::Result<Self> {
        let (authority, path) = uri
            .strip_prefix("ssh://")
            .map(|s| s.split_once('/').unwrap_or((s, "")))
            .ok_or_else(|| invalid("expected ssh://[user@]host[:port]/path"))?;

        let (user, addr) = authority
            .rsplit_once('@')
            .map_or((None, authority), |(u, h)| (Some(u.to_owned()), h));
        let (alias, port) = if let Some(v6) = addr.strip_prefix('[') {
            let (host, tail) = v6
                .split_once(']')
                .ok_or_else(|| invalid("invalid IPv6 host"))?;
            host.parse::<std::net::Ipv6Addr>()
                .map_err(io::Error::other)?;
            (
                host,
                if tail.is_empty() {
                    None
                } else {
                    Some(
                        tail.strip_prefix(':')
                            .ok_or_else(|| invalid("invalid SSH port"))?,
                    )
                },
            )
        } else {
            addr.split_once(':')
                .map_or((addr, None), |(h, p)| (h, Some(p)))
        };
        check_host(alias)?;
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| invalid("missing home directory"))?;
        let dir = env::var_os("BLAZE_SSH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".ssh"));
        let config = match fs::File::open(dir.join("config")) {
            Ok(f) => SshConfig::default()
                .parse(
                    &mut BufReader::new(f),
                    ParseRule::ALLOW_UNKNOWN_FIELDS | ParseRule::ALLOW_UNSUPPORTED_FIELDS,
                )
                .map_err(io::Error::other)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => SshConfig::default(),
            Err(e) => return Err(e),
        }
        .query(alias);
        let host = config.host_name.unwrap_or_else(|| alias.into());
        check_host(&host)?;
        let user = user
            .or(config.user)
            .or_else(|| env::var("USER").ok())
            .filter(|u| !u.is_empty())
            .ok_or_else(|| invalid("missing SSH username"))?;
        let port = port
            .map(str::parse::<u16>)
            .transpose()
            .map_err(io::Error::other)?
            .or(config.port)
            .unwrap_or(22);
        let identities = config
            .identity_file
            .unwrap_or_else(|| vec![dir.join("id_ed25519"), dir.join("id_rsa")])
            .into_iter()
            .map(|p| p.strip_prefix("~").map(|s| home.join(s)).unwrap_or(p))
            .collect();
        Ok(Self {
            host,
            user,
            port,
            path: crate::uri::decode_path(&format!("/{path}"))?,
            identities,
            known_hosts: dir.join("known_hosts"),
        })
    }
    fn trust_name(&self) -> String {
        if self.port == 22 {
            self.host.clone()
        } else {
            format!("[{}]:{}", self.host, self.port)
        }
    }
}
fn check_host(host: &str) -> io::Result<()> {
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_:".contains(&c))
    {
        return Err(invalid("invalid SSH hostname"));
    }
    Ok(())
}
async fn daemon_stream(
    session: &client::Handle<Verifier>,
) -> io::Result<ChannelStream<client::Msg>> {
    let channel = session
        .channel_open_session()
        .await
        .map_err(io::Error::other)?;
    // The temporary executable is read before RPC begins. The shell removes it
    // when the daemon exits, including after a disconnected SSH session.
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let command = format!(
        r#"if command -v blaze >/dev/null 2>&1; then printf I; exec blaze --daemon; fi
case "$(uname -s):$(uname -m):{os}:{arch}" in Linux:x86_64:linux:x86_64|Linux:aarch64:linux:aarch64|Darwin:arm64:macos:aarch64|Darwin:x86_64:macos:x86_64) ;; *) printf U; exit 1;; esac
t=$(mktemp "${{TMPDIR:-/tmp}}/blaze.XXXXXXXXXX") || exit 1
trap 'rm -f "$t"' EXIT HUP INT TERM
printf R
IFS= read -r length || exit 1
case "$length" in ''|*[!0-9]*) exit 1;; esac
head -c "$length" > "$t" || exit 1
chmod 700 "$t" || exit 1
"$t" --daemon"#
    );
    channel
        .exec(true, command)
        .await
        .map_err(io::Error::other)?;
    let mut stream = channel.into_stream();
    let mut mode = [0; 1];
    timeout(Duration::from_secs(30), stream.read_exact(&mut mode)).await??;
    match mode[0] {
        b'I' => {}
        b'R' => {
            #[cfg(target_os = "linux")]
            let executable = tokio::fs::File::open("/proc/self/exe").await?;
            #[cfg(not(target_os = "linux"))]
            let executable = tokio::fs::File::open(std::env::current_exe()?).await?;
            let length = executable.metadata().await?.len();
            stream.write_all(format!("{length}\n").as_bytes()).await?;
            let sent = timeout(
                Duration::from_secs(120),
                tokio::io::copy(&mut executable.take(length), &mut stream),
            )
            .await??;
            if sent != length {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "local Blaze executable changed during upload",
                ));
            }
            stream.flush().await?;
        }
        _ => {
            return Err(io::Error::other(
                "Remote system is incompatible with this Blaze build",
            ))
        }
    }
    Ok(stream)
}

async fn send_frame(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    request: Req,
) -> io::Result<()> {
    let bytes = protocol::encode(&request)?;
    stream
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}
async fn read_frame(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> io::Result<Res> {
    let mut header = [0; 4];
    stream.read_exact(&mut header).await?;
    let mut frame = vec![0; protocol::frame_size(header)?];
    stream.read_exact(&mut frame).await?;
    protocol::decode(&frame)
}

pub(crate) struct LspReader(tokio::io::ReadHalf<ChannelStream<client::Msg>>);
pub(crate) struct LspWriter {
    session: Arc<client::Handle<Verifier>>,
    stream: Option<tokio::io::WriteHalf<ChannelStream<client::Msg>>>,
}
impl LspWriter {
    pub async fn send(&mut self, json_rpc: Vec<u8>) -> io::Result<()> {
        let stream = self.stream.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        send_frame(stream, Req::LspRawMessage { json_rpc }).await
    }
}
impl LspReader {
    pub async fn receive(&mut self) -> io::Result<Vec<u8>> {
        match read_frame(&mut self.0).await? {
            Res::LspRawMessage { json_rpc } => Ok(json_rpc),
            response => Err(io::Error::other(format!(
                "language server proxy: {response:?}"
            ))),
        }
    }
}

impl Drop for LspWriter {
    fn drop(&mut self) {
        if let (Some(mut stream), Ok(runtime)) =
            (self.stream.take(), tokio::runtime::Handle::try_current())
        {
            let session = self.session.clone();
            runtime.spawn(async move {
                let _ = timeout(Duration::from_secs(1), stream.shutdown()).await;
                drop(session);
            });
        }
    }
}

struct Connection {
    session: Arc<client::Handle<Verifier>>,
    stream: ChannelStream<client::Msg>,
}
async fn authenticate_keys(
    session: &mut client::Handle<Verifier>,
    cfg: &Settings,
) -> io::Result<bool> {
    #[cfg(unix)]
    if let Ok(mut agent) = russh_keys::agent::client::AgentClient::connect_env().await {
        for key in agent.request_identities().await.unwrap_or_default() {
            let (next, result) = session.authenticate_future(&cfg.user, key, agent).await;
            agent = next;
            if result.unwrap_or(false) {
                return Ok(true);
            }
        }
    }
    for file in &cfg.identities {
        if let Ok(key) = russh_keys::load_secret_key(file, None) {
            if session
                .authenticate_publickey(&cfg.user, Arc::new(key))
                .await
                .map_err(io::Error::other)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

async fn authenticate(
    session: &mut client::Handle<Verifier>,
    cfg: &Settings,
    ui: mpsc::Sender<Reply>,
) -> io::Result<()> {
    if timeout(Duration::from_secs(30), authenticate_keys(session, cfg)).await?? {
        return Ok(());
    }
    let (answer, response) = oneshot::channel();
    ui.send(Reply::SshPassword {
        account: format!("{}@{}", cfg.user, cfg.trust_name()),
        answer,
    })
    .await
    .map_err(io::Error::other)?;
    let password = response.await.map_err(|_| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "SSH authentication cancelled",
        )
    })?;
    let accepted = timeout(
        Duration::from_secs(30),
        session.authenticate_password(&cfg.user, password),
    )
    .await?
    .map_err(io::Error::other)?;
    if accepted {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "SSH password rejected or password authentication disabled",
        ))
    }
}
impl Connection {
    async fn connect(
        cfg: Arc<Settings>,
        ui: mpsc::Sender<Reply>,
        pinned: Option<String>,
    ) -> io::Result<(Self, String)> {
        let (verified, rx) = oneshot::channel();
        let verifier = Verifier {
            settings: cfg.clone(),
            ui: ui.clone(),
            pinned,
            verified: Some(verified),
        };
        let options = client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            ..Default::default()
        };
        let socket = timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect((cfg.host.as_str(), cfg.port)),
        )
        .await??;
        let mut session = client::connect_stream(Arc::new(options), socket, verifier)
            .await
            .map_err(|e| match e {
                russh::Error::IO(e) => e,
                other => io::Error::other(other),
            })?;
        let pin = rx.await.map_err(io::Error::other)?;
        authenticate(&mut session, &cfg, ui).await?;
        let stream = daemon_stream(&session).await?;
        let mut conn = Self {
            session: Arc::new(session),
            stream,
        };
        match conn
            .rpc(Req::Handshake {
                protocol_version: VERSION,
            })
            .await?
        {
            Res::HandshakeAck {
                protocol_version: VERSION,
                ..
            } => Ok((conn, pin)),
            _ => Err(invalid("incompatible remote Blaze daemon")),
        }
    }
    async fn rpc(&mut self, req: Req) -> io::Result<Res> {
        timeout(Duration::from_secs(60), async {
            send_frame(&mut self.stream, req).await?;
            read_frame(&mut self.stream).await
        })
        .await?
    }
    async fn save(
        &mut self,
        path: &str,
        doc: &Snapshot,
        deltas: Option<Vec<ByteDelta>>,
        expected: Option<Stamp>,
        force: bool,
        full: bool,
    ) -> io::Result<SaveResult> {
        let payload = if full
            || deltas.is_none()
            || deltas
                .iter()
                .flatten()
                .map(|d| 24 + d.replacement.len_bytes())
                .sum::<usize>()
                > doc
                    .rope
                    .len_bytes()
                    .saturating_add(65536)
                    .min(protocol::MAX_FILE - path.len().min(protocol::MAX_FILE))
        {
            SavePayload::FullBytes(doc.rope.to_string().into_bytes())
        } else {
            SavePayload::Deltas(deltas.iter().flatten().map(Into::into).collect())
        };
        let req = Req::SaveFile {
            path: path.to_owned(),
            expected_sha256: expected.map_or([0; 32], |s| s.sha256),
            force,
            payload,
        };
        match self.rpc(req).await {
            Ok(Res::SaveOk {
                new_sha256,
                new_mtime,
            }) => {
                let s = stamp(new_sha256, new_mtime);
                Ok(SaveResult::Saved(s))
            }
            Ok(Res::Conflict { .. }) => Ok(SaveResult::Conflict),
            Ok(Res::Error { message, .. }) => {
                Err(io::Error::new(io::ErrorKind::InvalidInput, message))
            }
            Ok(_) => Err(io::Error::other("unexpected remote save response")),
            Err(e) => Err(e),
        }
    }
    async fn open(&mut self, path: &str, new_only: bool) -> io::Result<Loaded> {
        let request = if new_only {
            Req::OpenNew { path: path.into() }
        } else {
            Req::OpenFile { path: path.into() }
        };
        match self.rpc(request).await? {
            Res::FileOpened {
                bytes,
                sha256,
                mtime,
                is_utf8,
            } => {
                let read_only = !is_utf8 || bytes.contains(&0);
                Ok(Loaded {
                    rope: Rope::from_str(&String::from_utf8_lossy(&bytes)),
                    stamp: if sha256 == [0; 32] {
                        None
                    } else {
                        Some(stamp(sha256, mtime))
                    },
                    read_only,
                    path: PathBuf::from(path),
                })
            }
            Res::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(invalid("unexpected remote open response")),
        }
    }
}
fn stamp(sha256: [u8; 32], mtime: u64) -> Stamp {
    Stamp {
        sha256,
        modified: UNIX_EPOCH + Duration::from_nanos(mtime),
    }
}

pub(super) enum Command {
    Reload(String),
    Browse {
        path: String,
        completion: Option<u64>,
    },
    OpenPath(String),
    Open {
        path: String,
        new_only: bool,
    },
    Save {
        path: String,
        doc: Snapshot,
        deltas: Option<Vec<ByteDelta>>,
        expected: Option<Stamp>,
        force: bool,
    },
}
pub(super) async fn run(uri: String, ui: mpsc::Sender<Reply>) {
    let cfg = match Settings::resolve(&uri) {
        Ok(cfg) => Arc::new(cfg),
        Err(e) => {
            let _ = ui.send(Reply::Loaded(Err(e))).await;
            return;
        }
    };
    let mut pinned = None;
    let mut selected_path = cfg.path.clone();
    loop {
        let reconnect = pinned.is_some();
        let connected = async {
            let (mut conn, pin) =
                Connection::connect(cfg.clone(), ui.clone(), pinned.clone()).await?;
            let start = Instant::now();
            if !matches!(conn.rpc(Req::Ping).await?, Res::Pong) {
                return Err(invalid("unexpected daemon ping response"));
            }
            let latency = start.elapsed().as_millis();
            let initial = match conn
                .rpc(Req::ListDirectory {
                    path: selected_path.clone(),
                })
                .await?
            {
                Res::Directory { path, entries } => Some((path, entries)),
                Res::Error { .. } => None,
                _ => return Err(invalid("unexpected directory response")),
            };
            let loaded = if initial.is_none() {
                Some(conn.open(&selected_path, false).await?)
            } else {
                None
            };
            Ok::<_, io::Error>((conn, pin, loaded, initial, latency))
        }
        .await;
        let (mut conn, pin, loaded, initial, latency) = match connected {
            Ok(tuple) => tuple,
            Err(e) if !reconnect => {
                let _ = ui.send(Reply::Loaded(Err(e))).await;
                return;
            }
            Err(e) => {
                let permanent = e.kind() == io::ErrorKind::PermissionDenied;
                let _ = ui
                    .send(Reply::Disconnected(format!("SSH: {e} | Ctrl+R local copy")))
                    .await;
                if permanent {
                    return;
                }
                sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        pinned = Some(pin);
        let mut mirrors = std::collections::HashMap::new();
        if let Some(file) = &loaded {
            mirrors.insert(selected_path.clone(), (file.stamp.clone(), reconnect));
        }
        if !reconnect {
            if let Some(file) = loaded {
                if ui.send(Reply::Loaded(Ok(file))).await.is_err() {
                    return;
                }
            }
            if let Some(dir) = initial {
                if ui
                    .send(Reply::Directory(Ok(listing(dir.0, dir.1))))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        let (sender, mut commands) = mpsc::channel(2);
        if ui
            .send(Reply::Connected(
                format!("SSH: {} ({latency} ms)", cfg.host),
                Remote {
                    commands: sender,
                    session: conn.session.clone(),
                },
            ))
            .await
            .is_err()
        {
            return;
        }
        let failure = loop {
            let cmd = tokio::select! {
                cmd=commands.recv()=>match cmd{Some(c)=>c,None=>return},
                _=sleep(Duration::from_secs(3))=>{
                    match conn.rpc(Req::Ping).await{Ok(Res::Pong)=>continue,Err(e)=>break e.to_string(),other=>break format!("unexpected heartbeat response: {other:?}")}
                }
            };
            match cmd {
                Command::Browse { path, completion } => {
                    let result = match conn.rpc(Req::ListDirectory { path }).await {
                        Ok(Res::Directory { path, entries }) => Ok(listing(path, entries)),
                        Ok(Res::Error { message, .. }) => Err(io::Error::other(message)),
                        Ok(_) => Err(invalid("unexpected directory response")),
                        Err(e) => Err(e),
                    };
                    let reply = match completion {
                        Some(id) => Reply::PathDirectory(id, result),
                        None => Reply::Directory(result),
                    };
                    if ui.send(reply).await.is_err() {
                        return;
                    }
                }
                cmd @ (Command::Open { .. } | Command::OpenPath(_)) => {
                    let (path, new_only, inspect) = match cmd {
                        Command::Open { path, new_only } => (path, new_only, false),
                        Command::OpenPath(path) => (path, false, true),
                        _ => unreachable!(),
                    };
                    if inspect {
                        match conn.rpc(Req::ListDirectory { path: path.clone() }).await {
                            Ok(Res::Directory { path, entries }) => {
                                if ui
                                    .send(Reply::Directory(Ok(listing(path, entries))))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                                continue;
                            }
                            Ok(Res::Error { .. }) => {}
                            Ok(_) | Err(_) => {
                                if ui
                                    .send(Reply::Loaded(Err(io::Error::other(
                                        "Unable to inspect the remote path",
                                    ))))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                                break "path request failed".into();
                            }
                        }
                    }
                    let result = conn.open(&path, new_only).await;
                    if let Ok(file) = &result {
                        selected_path = path.clone();
                        mirrors.insert(path, (file.stamp.clone(), false));
                    }
                    if ui.send(Reply::Loaded(result)).await.is_err() {
                        return;
                    }
                }
                Command::Reload(path) => {
                    let res = conn.open(&path, false).await;
                    if let Ok(f) = &res {
                        mirrors.insert(path, (f.stamp.clone(), false));
                    }
                    let failed = res.is_err();
                    if ui.send(Reply::Loaded(res)).await.is_err() {
                        return;
                    }
                    if failed {
                        break "reload failed".into();
                    }
                }
                Command::Save {
                    path,
                    doc,
                    deltas,
                    expected,
                    force,
                } => {
                    let result = async {
                        let (mirror_stamp, full) = match mirrors.get(&path) {
                            Some((stamp, full)) => (stamp.clone(), *full),
                            None => {
                                let stamp = conn.open(&path, false).await?.stamp;
                                mirrors.insert(path.clone(), (stamp.clone(), true));
                                (stamp, true)
                            }
                        };
                        // Compare the full stamp even if a restarted daemon found identical bytes.
                        if !force && expected != mirror_stamp {
                            return Ok(SaveResult::Conflict);
                        }
                        conn.save(&path, &doc, deltas, expected, force, full).await
                    }
                    .await;
                    if let Ok(SaveResult::Saved(stamp)) = &result {
                        mirrors.insert(path, (Some(stamp.clone()), false));
                    }
                    let failed = result
                        .as_ref()
                        .err()
                        .filter(|e| e.kind() != io::ErrorKind::InvalidInput)
                        .map(ToString::to_string);
                    if ui
                        .send(Reply::Saved {
                            result,
                            state: doc.state,
                            delta_count: 0,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                    if let Some(e) = failed {
                        break e;
                    }
                }
            }
        };
        if ui
            .send(Reply::Disconnected(format!(
                "SSH: reconnecting ({failure}) | Ctrl+R local copy"
            )))
            .await
            .is_err()
        {
            return;
        }
        sleep(Duration::from_secs(1)).await;
    }
}

fn listing(path: String, entries: Vec<protocol::DirectoryEntry>) -> DirectoryListing {
    DirectoryListing {
        path: PathBuf::from(path),
        entries: entries
            .into_iter()
            .map(|entry| (entry.name.into(), entry.directory))
            .collect(),
    }
}

#[derive(Clone)]
pub struct Remote {
    commands: mpsc::Sender<Command>,
    session: Arc<client::Handle<Verifier>>,
}
impl Remote {
    pub(super) async fn scan_project(
        &self,
        root: String,
        query: Option<String>,
        output: &mpsc::Sender<crate::project::Event>,
    ) -> io::Result<bool> {
        let mut stream = daemon_stream(&self.session).await?;
        let scan = async {
            send_frame(
                &mut stream,
                Req::Handshake {
                    protocol_version: VERSION,
                },
            )
            .await?;
            if !matches!(
                timeout(Duration::from_secs(30), read_frame(&mut stream)).await??,
                Res::HandshakeAck {
                    protocol_version: VERSION,
                    ..
                }
            ) {
                return Err(invalid("incompatible remote Blaze daemon"));
            }
            send_frame(&mut stream, Req::ScanProject { root, query }).await?;
            loop {
                match timeout(Duration::from_secs(60), read_frame(&mut stream)).await? {
                    Ok(Res::ProjectMatches(batch)) => {
                        output
                            .send(crate::project::Event::Batch(batch))
                            .await
                            .map_err(io::Error::other)?;
                    }
                    Ok(Res::ProjectDone { limited }) => return Ok(limited),
                    Ok(Res::Error { message, .. }) => return Err(io::Error::other(message)),
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        return Err(io::Error::other("Project search channel closed. Check the connection or update remote Blaze."));
                    }
                    Ok(_) => return Err(invalid("unexpected project scan response")),
                    Err(error) => return Err(error),
                }
            }
        };
        let result = tokio::select! {
            biased;
            _ = output.closed() => Ok(false),
            result = scan => result,
        };
        let _ = timeout(Duration::from_secs(1), stream.shutdown()).await;
        result
    }

    pub(crate) async fn start_lsp(
        &self,
        language_id: String,
        root_uri: String,
    ) -> io::Result<(LspReader, LspWriter)> {
        let mut stream = daemon_stream(&self.session).await?;
        send_frame(
            &mut stream,
            Req::Handshake {
                protocol_version: VERSION,
            },
        )
        .await?;
        if !matches!(
            read_frame(&mut stream).await?,
            Res::HandshakeAck {
                protocol_version: VERSION,
                ..
            }
        ) {
            return Err(invalid("incompatible language server proxy"));
        }
        send_frame(
            &mut stream,
            Req::LspStart {
                language_id,
                root_uri,
            },
        )
        .await?;
        match read_frame(&mut stream).await? {
            Res::LspStarted => {
                let (reader, writer) = tokio::io::split(stream);
                Ok((
                    LspReader(reader),
                    LspWriter {
                        session: self.session.clone(),
                        stream: Some(writer),
                    },
                ))
            }
            Res::Error { message, .. } | Res::LspError { message } => {
                Err(io::Error::other(message))
            }
            response => Err(io::Error::other(format!(
                "language server proxy: {response:?}"
            ))),
        }
    }
    pub fn browse(&self, path: String) -> io::Result<()> {
        self.send(Command::Browse {
            path,
            completion: None,
        })
    }
    pub fn path_directory(&self, id: u64, path: String) -> io::Result<()> {
        self.send(Command::Browse {
            path,
            completion: Some(id),
        })
    }
    pub fn open(&self, path: String, new_only: bool) -> io::Result<()> {
        self.send(Command::Open { path, new_only })
    }
    pub fn open_path(&self, path: String) -> io::Result<()> {
        self.send(Command::OpenPath(path))
    }
    pub fn reload(&self, path: String) -> io::Result<()> {
        self.send(Command::Reload(path))
    }
    pub fn save(
        &self,
        path: String,
        doc: Snapshot,
        deltas: Option<Vec<ByteDelta>>,
        expected: Option<Stamp>,
        force: bool,
    ) -> io::Result<()> {
        self.send(Command::Save {
            path,
            doc,
            deltas,
            expected,
            force,
        })
    }
    fn send(&self, cmd: Command) -> io::Result<()> {
        self.commands
            .try_send(cmd)
            .map_err(|_| io::Error::other("SSH unavailable; Ctrl+R saves a local copy"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::server::{self, Auth};

    struct PasswordServer;

    #[async_trait::async_trait]
    impl server::Handler for PasswordServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            Ok(if user == "test" && password == "fixture-password" {
                Auth::Accept
            } else {
                Auth::Reject {
                    proceed_with_methods: None,
                }
            })
        }
    }

    #[tokio::test]
    async fn password_authentication_follows_host_verification() {
        let temp = tempfile::tempdir().unwrap();
        let key = russh_keys::key::KeyPair::generate_ed25519();
        let (client_stream, server_stream) = tokio::io::duplex(65536);
        tokio::spawn(async move {
            let options = server::Config {
                keys: vec![key],
                ..Default::default()
            };
            let running = server::run_stream(Arc::new(options), server_stream, PasswordServer)
                .await
                .unwrap();
            let _ = running.await;
        });
        let cfg = Arc::new(Settings {
            host: "loopback".into(),
            user: "test".into(),
            port: 22,
            path: "/".into(),
            known_hosts: temp.path().join("known_hosts"),
            identities: vec![],
        });
        let (ui, mut events) = mpsc::channel(4);
        let verifier = Verifier {
            settings: cfg.clone(),
            ui: ui.clone(),
            pinned: None,
            verified: None,
        };
        let client = async {
            let mut session = client::connect_stream(
                Arc::new(client::Config::default()),
                client_stream,
                verifier,
            )
            .await
            .unwrap();
            authenticate(&mut session, &cfg, ui).await.unwrap();
        };
        let prompts = async {
            let Some(Reply::HostKey { answer, .. }) = events.recv().await else {
                panic!("expected host verification")
            };
            answer.send(true).unwrap();
            let Some(Reply::SshPassword { answer, .. }) = events.recv().await else {
                panic!("expected password prompt")
            };
            answer.send("fixture-password".into()).unwrap();
        };
        timeout(Duration::from_secs(10), async {
            tokio::join!(client, prompts)
        })
        .await
        .unwrap();
    }
}
