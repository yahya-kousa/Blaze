use super::protocol::{ByteDelta, DaemonResponse as Response, SavePayload, MAX_FILE};
use crate::backend::local::{self, SaveResult, Stamp};
use ropey::Rope;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

fn identity(stamp: Option<&Stamp>) -> ([u8; 32], u64) {
    stamp
        .map(|s| {
            (
                s.sha256,
                s.modified
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
                    .min(u64::MAX as u128) as u64,
            )
        })
        .unwrap_or(([0; 32], 0))
}
fn conflict(stamp: Option<&Stamp>) -> Response {
    let (current_sha256, current_mtime) = identity(stamp);
    Response::Conflict {
        current_sha256,
        current_mtime,
    }
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

pub fn apply_deltas(base: &Rope, deltas: &[ByteDelta]) -> io::Result<Rope> {
    if base.len_bytes() > MAX_FILE {
        return Err(invalid("base exceeds RPC size limit"));
    }
    let mut next = base.clone();
    for d in deltas {
        let start = usize::try_from(d.start_byte).map_err(io::Error::other)?;
        let end = usize::try_from(d.end_byte).map_err(io::Error::other)?;
        if end < start || end > next.len_bytes() {
            return Err(invalid("delta outside document"));
        }
        let a = next.byte_to_char(start);
        let b = next.byte_to_char(end);
        if next.char_to_byte(a) != start || next.char_to_byte(b) != end {
            return Err(invalid("delta splits a UTF-8 scalar"));
        }
        if d.replacement.contains('\0')
            || d.replacement.len() > MAX_FILE.saturating_sub(next.len_bytes() - (end - start))
        {
            return Err(invalid("binary or oversized edit"));
        }
        next.remove(a..b);
        next.insert(a, &d.replacement);
    }
    Ok(next)
}
struct Mirror {
    path: PathBuf,
    rope: Rope,
    stamp: Option<Stamp>,
    read_only: bool,
}
#[derive(Default)]
pub(super) struct Files {
    open: HashMap<String, Mirror>,
}
impl Files {
    pub fn open(&mut self, path: String, new_only: bool) -> io::Result<Response> {
        let p = Path::new(&path);
        let mut bytes = Vec::new();
        let mut stamp = None;
        let resolved = match fs::canonicalize(p) {
            Ok(_) if new_only => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "File already exists",
                ))
            }
            Ok(target) => {
                let meta = fs::metadata(&target)?;
                if !meta.is_file() || meta.len() > MAX_FILE as u64 {
                    return Err(invalid("expected a regular file within the RPC size limit"));
                }
                let file = File::open(&target)?;
                let modified = file.metadata()?.modified()?;
                file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
                if bytes.len() > MAX_FILE {
                    return Err(invalid("file exceeds RPC size limit"));
                }
                stamp = Some(Stamp {
                    sha256: Sha256::digest(&bytes).into(),
                    modified,
                });
                target
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && matches!(fs::symlink_metadata(p), Err(e) if e.kind() == io::ErrorKind::NotFound) =>
            {
                p.to_owned()
            }
            Err(e) => return Err(e),
        };
        let text = std::str::from_utf8(&bytes).ok();
        let is_utf8 = text.is_some();
        let read_only = text.is_none() || bytes.contains(&0);
        let rope = if read_only {
            Rope::new()
        } else {
            Rope::from_str(text.unwrap_or_default())
        };
        let (sha256, mtime) = identity(stamp.as_ref());
        self.open.insert(
            path,
            Mirror {
                path: resolved,
                rope,
                stamp,
                read_only,
            },
        );
        Ok(Response::FileOpened {
            bytes,
            sha256,
            mtime,
            is_utf8,
        })
    }
    pub fn stat(&self, path: &str) -> io::Result<Response> {
        let p = self
            .open
            .get(path)
            .map(|m| m.path.as_path())
            .unwrap_or(Path::new(path));
        let stamp = local::stamp(p)?;
        let (sha256, mtime) = identity(stamp.as_ref());
        Ok(Response::Stat {
            sha256,
            mtime,
            exists: stamp.is_some(),
        })
    }
    pub fn save(
        &mut self,
        path: &str,
        expected: [u8; 32],
        force: bool,
        payload: SavePayload,
    ) -> io::Result<Response> {
        let m = self
            .open
            .get_mut(path)
            .ok_or_else(|| invalid("open the file before saving"))?;
        if m.read_only {
            return Err(invalid("binary file is read-only"));
        }
        // A delta always references this exact mirror, even for an explicit overwrite.
        if expected != identity(m.stamp.as_ref()).0
            && (!force || matches!(payload, SavePayload::Deltas(_)))
        {
            return Ok(conflict(local::stamp(&m.path)?.as_ref()));
        }
        let next = match payload {
            SavePayload::Deltas(ds) => apply_deltas(&m.rope, &ds)?,
            SavePayload::FullBytes(bytes) => {
                if bytes.len() > MAX_FILE || bytes.contains(&0) {
                    return Err(invalid("binary or oversized save"));
                }
                Rope::from_str(std::str::from_utf8(&bytes).map_err(io::Error::other)?)
            }
        };
        match local::save(&m.path, &next, m.stamp.as_ref(), force)? {
            SaveResult::Conflict => Ok(conflict(local::stamp(&m.path)?.as_ref())),
            SaveResult::Saved(stamp) => {
                let (new_sha256, new_mtime) = identity(Some(&stamp));
                m.rope = next;
                m.stamp = Some(stamp);
                Ok(Response::SaveOk {
                    new_sha256,
                    new_mtime,
                })
            }
        }
    }
}

pub(super) fn list_directory(path: &str) -> io::Result<Response> {
    use super::protocol::DirectoryEntry;
    let canonical = fs::canonicalize(path)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(&canonical)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid("directory contains a non-UTF-8 filename"))?;
        let directory = entry.metadata().map(|m| m.is_dir()).unwrap_or(false);
        entries.push(DirectoryEntry { name, directory });
        if entries.len() > 100_000 {
            return Err(invalid("directory has too many entries"));
        }
    }
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(Response::Directory {
        path: canonical.to_string_lossy().into_owned(),
        entries,
    })
}
