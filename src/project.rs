use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    time::{Duration, Instant},
};

const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const SEARCH_LIMIT: usize = 1_000;
const FILE_LIMIT: usize = 100_000;

#[derive(Debug, Serialize, Deserialize)]
pub struct Match {
    pub path: String,
    pub location: Option<(usize, usize)>,
    pub preview: String,
}

pub enum Event {
    Batch(Vec<Match>),
    Done { limited: bool },
    Error(String),
}

pub fn scan(
    root: &Path,
    query: Option<&str>,
    mut send: impl FnMut(Vec<Match>) -> io::Result<()>,
) -> io::Result<bool> {
    let root = root.canonicalize()?;
    let mut stack = vec![fs::read_dir(&root)?];
    let mut contents = Vec::new();
    let mut batch = Vec::new();
    let mut total = 0;
    let mut last_batch = Instant::now();
    let limit = if query.is_some() {
        SEARCH_LIMIT
    } else {
        FILE_LIMIT
    };
    let finder = query
        .filter(|query| !query.is_empty())
        .map(memchr::memmem::Finder::new);
    if query.is_some() && finder.is_none() {
        return Ok(false);
    }
    while let Some(entries) = stack.last_mut() {
        if batch.len() >= 128 || last_batch.elapsed() >= Duration::from_millis(60) {
            send(std::mem::take(&mut batch))?;
            last_batch = Instant::now();
        }
        let entry = match entries.next() {
            Some(Ok(entry)) => entry,
            Some(Err(_)) => continue,
            None => {
                stack.pop();
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| !name.starts_with('.')) else {
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if !matches!(name, "target" | "node_modules") {
                if let Ok(entries) = fs::read_dir(path) {
                    stack.push(entries);
                }
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let Some(relative) = path.strip_prefix(&root).ok().and_then(Path::to_str) else {
            continue;
        };
        if let Some(finder) = &finder {
            let Ok(file) = File::open(&path) else {
                continue;
            };
            if file
                .metadata()
                .is_ok_and(|meta| meta.len() > MAX_FILE_BYTES as u64)
            {
                continue;
            }
            contents.clear();
            if file
                .take((MAX_FILE_BYTES + 1) as u64)
                .read_to_end(&mut contents)
                .is_err()
                || contents.len() > MAX_FILE_BYTES
                || memchr::memchr(0, &contents).is_some()
            {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&contents) else {
                continue;
            };
            for (line_number, line) in text.lines().enumerate() {
                if let Some(byte) = finder.find(line.as_bytes()) {
                    let column = line[..byte].chars().count();
                    let start = line[..byte]
                        .char_indices()
                        .rev()
                        .nth(30)
                        .map_or(0, |(i, _)| i);
                    batch.push(Match {
                        path: relative.into(),
                        location: Some((line_number, column)),
                        preview: line[start..].chars().take(160).collect(),
                    });
                    total += 1;
                    if total == limit {
                        break;
                    }
                    if batch.len() >= 128 {
                        send(std::mem::take(&mut batch))?;
                        last_batch = Instant::now();
                    }
                }
            }
        } else {
            batch.push(Match {
                path: relative.into(),
                location: None,
                preview: String::new(),
            });
            total += 1;
        }
        if total == limit {
            break;
        }
    }
    if !batch.is_empty() {
        send(batch)?;
    }
    Ok(total == limit)
}
