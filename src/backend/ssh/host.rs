use super::Settings;
use crate::backend::Reply;
use russh::client;
use russh_keys::{key::PublicKey, PublicKeyBase64};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
    sync::Arc,
};
use tokio::sync::{mpsc, oneshot};

fn denied(msg: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg.to_string())
}

/// Delegate hashed names, negated patterns and wildcard matching to OpenSSH.
/// A matching host with an unfamiliar key type is still a changed host.
fn known(path: &Path, host: &str, key: &str) -> io::Result<bool> {
    match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => {
            other?;
        }
    }
    let result = Command::new("ssh-keygen")
        .arg("-F")
        .arg(host)
        .arg("-f")
        .arg(path)
        .output()?;
    if result.status.code() == Some(1) && result.stderr.is_empty() && result.stdout.is_empty() {
        return Ok(false);
    }
    if !result.status.success() || !result.stderr.is_empty() {
        return Err(denied("unable to verify SSH known_hosts"));
    }
    let text = std::str::from_utf8(&result.stdout).map_err(io::Error::other)?;
    let mut matched = false;
    for line in text
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
    {
        let mut fields = line.split_whitespace();
        let first = fields.next().unwrap_or_default();
        if first.starts_with('@') {
            fields.next();
        }
        fields.next(); // algorithm name; the encoded blob includes the algorithm
        if fields.next() == Some(key) {
            if first == "@revoked" {
                return Err(denied(format!("REVOKED SSH host key for {host}")));
            }
            matched |= !first.starts_with('@');
        }
    }
    if matched {
        Ok(true)
    } else {
        Err(denied(format!(
            "SSH HOST KEY CHANGED for {host}. Check known_hosts before reconnecting."
        )))
    }
}
fn record(path: &Path, host: &str, algorithm: &str, key: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?
    }
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.lock()?;
    if !known(path, host, key)? {
        writeln!(file, "\n{host} {algorithm} {key}")?;
        file.sync_all()?;
    }
    Ok(())
}
pub(super) struct Verifier {
    pub settings: Arc<Settings>,
    pub ui: mpsc::Sender<Reply>,
    pub pinned: Option<String>,
    pub verified: Option<oneshot::Sender<String>>,
}
#[async_trait::async_trait]
impl client::Handler for Verifier {
    type Error = russh::Error;
    async fn check_server_key(&mut self, key: &PublicKey) -> Result<bool, Self::Error> {
        let host = self.settings.trust_name();
        let path = &self.settings.known_hosts;
        let blob = key.public_key_base64();
        if self.pinned.as_ref().is_some_and(|pin| pin != &blob) {
            return Err(denied(format!("SSH HOST KEY CHANGED for {host}")).into());
        }
        if !known(path, &host, &blob)? {
            if self.pinned.is_some() {
                return Err(denied(format!("SSH trust entry removed for {host}")).into());
            }
            let (answer, rx) = oneshot::channel();
            self.ui
                .send(Reply::HostKey {
                    host: host.clone(),
                    algorithm: key.name().into(),
                    fingerprint: format!("SHA256:{}", key.fingerprint()),
                    answer,
                })
                .await
                .map_err(|_| russh::Error::Disconnect)?;
            if !rx.await.unwrap_or(false) {
                return Err(denied("SSH host key declined").into());
            }
            let algorithm = if matches!(key, PublicKey::RSA { .. }) {
                "ssh-rsa"
            } else {
                key.name()
            };
            record(path, &host, algorithm, &blob)?;
        }
        self.pinned = Some(blob.clone());
        if let Some(tx) = self.verified.take() {
            let _ = tx.send(blob);
        }
        Ok(true)
    }
}
