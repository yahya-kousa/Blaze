//! Version 1 uses little-endian fixed-width bincode integers. Times are Unix
//! nanoseconds. A zero hash and time identify a path that does not exist.
use bincode::Options;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 128 * 1024 * 1024;
// Room for FileOpened's enum tag, byte count, hash, timestamp and flag.
pub const MAX_FILE: usize = MAX_FRAME - 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ByteDelta {
    pub start_byte: u64,
    pub end_byte: u64,
    pub replacement: String,
}
impl From<&crate::buffer::ByteDelta> for ByteDelta {
    fn from(d: &crate::buffer::ByteDelta) -> Self {
        Self {
            start_byte: d.start_byte as u64,
            end_byte: d.end_byte as u64,
            replacement: d.replacement.to_string(),
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub enum SavePayload {
    Deltas(Vec<ByteDelta>),
    FullBytes(#[serde(with = "serde_bytes")] Vec<u8>),
}
#[derive(Debug, Serialize, Deserialize)]
pub enum DaemonRequest {
    Handshake {
        protocol_version: u32,
    },
    OpenFile {
        path: String,
    },
    SaveFile {
        path: String,
        expected_sha256: [u8; 32],
        force: bool,
        payload: SavePayload,
    },
    StatFile {
        path: String,
    },
    LspStart {
        language_id: String,
        root_uri: String,
    },
    LspRawMessage {
        #[serde(with = "serde_bytes")]
        json_rpc: Vec<u8>,
    },
    Ping,
    ListDirectory {
        path: String,
    },
    OpenNew {
        path: String,
    },
    ScanProject {
        root: String,
        query: Option<String>,
    },
}
#[derive(Debug, Serialize, Deserialize)]
pub enum DaemonResponse {
    HandshakeAck {
        protocol_version: u32,
        remote_os: String,
    },
    FileOpened {
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
        sha256: [u8; 32],
        mtime: u64,
        is_utf8: bool,
    },
    SaveOk {
        new_sha256: [u8; 32],
        new_mtime: u64,
    },
    Conflict {
        current_sha256: [u8; 32],
        current_mtime: u64,
    },
    LspRawMessage {
        #[serde(with = "serde_bytes")]
        json_rpc: Vec<u8>,
    },
    Pong,
    Error {
        code: u32,
        message: String,
    },
    Stat {
        sha256: [u8; 32],
        mtime: u64,
        exists: bool,
    },
    LspStarted,
    LspError {
        message: String,
    },
    Directory {
        path: String,
        entries: Vec<DirectoryEntry>,
    },
    ProjectMatches(Vec<crate::project::Match>),
    ProjectDone {
        limited: bool,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    pub directory: bool,
}
impl DaemonResponse {
    pub(super) fn error(code: u32, message: impl ToString) -> Self {
        Self::Error {
            code,
            message: message.to_string(),
        }
    }
}
fn codec() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_little_endian()
        .with_limit(MAX_FRAME as u64)
        .reject_trailing_bytes()
}
pub fn encode<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    codec().serialize(value).map_err(io::Error::other)
}
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    codec()
        .deserialize(bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
pub fn frame_size(header: [u8; 4]) -> io::Result<usize> {
    let n = u32::from_le_bytes(header) as usize;
    if !(1..=MAX_FRAME).contains(&n) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid RPC frame size",
        ));
    }
    Ok(n)
}
pub fn read_frame<T: DeserializeOwned>(mut r: impl Read) -> io::Result<Option<T>> {
    let mut header = [0; 4];
    loop {
        match r.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    r.read_exact(&mut header[1..])?;
    let n = frame_size(header)?;
    let mut bytes = Vec::new();
    r.take(n as u64).read_to_end(&mut bytes)?;
    if bytes.len() != n {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    decode(&bytes).map(Some)
}
pub fn write_frame<T: Serialize>(mut w: impl Write, value: &T) -> io::Result<()> {
    let bytes = encode(value)?;
    w.write_all(&(bytes.len() as u32).to_le_bytes())?;
    w.write_all(&bytes)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framing_limits_and_partial_eof() {
        assert!(read_frame::<DaemonRequest>(&[][..]).unwrap().is_none());
        for data in [
            vec![4, 0],
            vec![4, 0, 0, 0, 1],
            vec![0; 4],
            u32::MAX.to_le_bytes().to_vec(),
            vec![5, 0, 0, 0, 6, 0, 0, 0, 0],
        ] {
            assert!(read_frame::<DaemonRequest>(&data[..]).is_err())
        }
        let mut wire = Vec::new();
        write_frame(&mut wire, &DaemonRequest::Ping).unwrap();
        assert_eq!(wire, [4, 0, 0, 0, 6, 0, 0, 0]);
    }
    #[test]
    fn repeated_frames_preserve_boundaries() {
        let mut wire = Vec::new();
        for _ in 0..10_000 {
            write_frame(&mut wire, &DaemonRequest::Ping).unwrap();
        }
        let mut input = wire.as_slice();
        for _ in 0..10_000 {
            assert!(matches!(
                read_frame(&mut input).unwrap(),
                Some(DaemonRequest::Ping)
            ))
        }
        assert!(input.is_empty());
    }
}
