use ropey::{Rope, RopeBuilder};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub sha256: [u8; 32],
    pub modified: SystemTime,
}
pub struct Loaded {
    pub rope: Rope,
    pub stamp: Option<Stamp>,
    pub read_only: bool,
    pub path: PathBuf,
}
const THRESHOLD: u64 = 64 * 1024 * 1024;

pub fn load(path: &Path) -> io::Result<Loaded> {
    let path = match path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound && fs::symlink_metadata(path).is_err() => {
            return Ok(Loaded {
                rope: Rope::new(),
                read_only: false,
                stamp: None,
                path: path.to_owned(),
            })
        }
        Err(e) => return Err(e),
    };
    if !fs::metadata(&path)?.is_file() {
        return Err(io::Error::other("Expected a regular file"));
    }
    let mut file = File::open(&path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("Expected a regular file"));
    }
    let mut hash = Sha256::new();
    let mut binary = false;
    let rope = if meta.len() < THRESHOLD {
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.read_to_end(&mut bytes)?;
        hash.update(&bytes);
        let s = String::from_utf8_lossy(&bytes);
        binary = matches!(s, std::borrow::Cow::Owned(_)) || bytes.contains(&0);
        Rope::from_str(&s)
    } else {
        let mut builder = RopeBuilder::new();
        let mut buf = [0u8; 65536 + 3];
        let mut carry = 0;
        loop {
            let n = file.read(&mut buf[carry..])?;
            hash.update(&buf[carry..carry + n]);
            binary |= buf[carry..carry + n].contains(&0);
            let len = n + carry;
            let mut rest = &buf[..len];
            carry = 0;
            while !rest.is_empty() {
                match std::str::from_utf8(rest) {
                    Ok(s) => {
                        builder.append(s);
                        break;
                    }
                    Err(e) => {
                        let (prefix, tail) = rest.split_at(e.valid_up_to());
                        builder.append(std::str::from_utf8(prefix).map_err(io::Error::other)?);
                        if e.error_len().is_none() && n > 0 {
                            carry = tail.len();
                            break;
                        }
                        binary = true;
                        builder.append("�");
                        rest = &tail[e.error_len().unwrap_or(tail.len())..];
                    }
                }
            }
            buf.copy_within(len - carry..len, 0);
            if n == 0 {
                break;
            }
        }
        builder.finish()
    };
    Ok(Loaded {
        rope,
        read_only: binary,
        path,
        stamp: Some(Stamp {
            sha256: hash.finalize().into(),
            modified: meta.modified()?,
        }),
    })
}

pub fn stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match fs::metadata(path) {
        Ok(meta) if !meta.is_file() => return Err(io::Error::other("Expected a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut hash = Sha256::new();
    io::copy(&mut f, &mut hash)?;
    Ok(Some(Stamp {
        sha256: hash.finalize().into(),
        modified: f.metadata()?.modified()?,
    }))
}
pub enum SaveResult {
    Saved(Stamp),
    Conflict,
}
pub fn save(
    path: &Path,
    rope: &Rope,
    expected: Option<&Stamp>,
    force: bool,
) -> io::Result<SaveResult> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    let mut hash = Sha256::new();
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        for chunk in rope.chunks() {
            writer.write_all(chunk.as_bytes())?;
            hash.update(chunk.as_bytes());
        }
        writer.flush()?;
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.is_file() {
            return Err(io::Error::other("Save target is no longer a regular file"));
        }
        temp.as_file().set_permissions(meta.permissions())?;
    }
    temp.as_file().sync_all()?;
    // Serialize the final compare-and-rename across cooperating Blaze processes.
    #[cfg(unix)]
    let directory = File::open(parent)?;
    #[cfg(unix)]
    directory.lock()?;
    if !force && stamp(path)?.as_ref() != expected {
        return Ok(SaveResult::Conflict);
    }
    let modified = temp.as_file().metadata()?.modified()?;
    if expected.is_none() && !force {
        match temp.persist_noclobber(path) {
            Ok(_) => {}
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                return Ok(SaveResult::Conflict)
            }
            Err(e) => return Err(e.error),
        }
    } else {
        temp.persist(path)?;
    }
    Ok(SaveResult::Saved(Stamp {
        sha256: hash.finalize().into(),
        modified,
    }))
}
