use std::io;

pub(crate) fn parse_file_uri(uri: &str) -> io::Result<std::path::PathBuf> {
    let path = uri
        .strip_prefix("file://")
        .map(|path| path.strip_prefix("localhost").unwrap_or(path))
        .filter(|path| path.starts_with('/'))
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "expected an absolute file URI")
        })?;
    let decoded = decode_path(path)?;
    if decoded.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file URI",
        ));
    }
    Ok(decoded.into())
}

pub(crate) fn decode_path(path: &str) -> io::Result<String> {
    let mut bytes = Vec::with_capacity(path.len());
    let mut input = path.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let mut digit = || {
                input
                    .next()
                    .and_then(|c| char::from(c).to_digit(16))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "invalid percent escape in URI")
                    })
            };
            bytes.push((digit()? * 16 + digit()?) as u8);
        } else {
            bytes.push(byte)
        }
    }
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

pub(crate) fn file_uri(path: &std::path::Path) -> String {
    use std::fmt::Write;
    let mut uri = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:".contains(&b) {
            uri.push(char::from(b));
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri
}
