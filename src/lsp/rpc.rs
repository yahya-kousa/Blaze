//! LSP stdio framing. RPC payloads carry the JSON body without these headers.
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_HEADER: u64 = 8192;
fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

pub async fn read_message<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut remaining = MAX_HEADER;
    let mut length = None;
    loop {
        line.clear();
        let n = (&mut *r)
            .take(remaining)
            .read_until(b'\n', &mut line)
            .await?;
        if n == 0 && remaining == MAX_HEADER {
            return Ok(None);
        }
        let header = line
            .strip_suffix(b"\r\n")
            .ok_or_else(|| invalid("truncated or oversized LSP headers"))?;
        remaining -= n as u64;
        if header.is_empty() {
            break;
        }
        let (name, value) = std::str::from_utf8(header)
            .ok()
            .and_then(|s| s.split_once(':'))
            .ok_or_else(|| invalid("invalid LSP header"))?;
        if name.eq_ignore_ascii_case("Content-Length") {
            let size = value
                .trim()
                .parse::<usize>()
                .map_err(|_| invalid("invalid LSP length"))?;
            if length.replace(size).is_some() || !(1..=MAX_BODY).contains(&size) {
                return Err(invalid("duplicate or invalid LSP length"));
            }
        }
    }
    let mut bytes = vec![0; length.ok_or_else(|| invalid("missing LSP length"))?];
    r.read_exact(&mut bytes).await?;
    Ok(Some(bytes))
}
pub async fn write_message<W: AsyncWrite + Unpin>(w: &mut W, body: &[u8]) -> io::Result<()> {
    if !(1..=MAX_BODY).contains(&body.len()) {
        return Err(invalid("invalid LSP body length"));
    }
    w.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await?;
    w.write_all(body).await?;
    w.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn bounded_headers_and_consecutive_bodies() {
        let mut wire = Vec::new();
        for _ in 0..1000 {
            write_message(&mut wire, "🔥".as_bytes()).await.unwrap();
        }
        let mut input = wire.as_slice();
        for _ in 0..1000 {
            assert_eq!(
                read_message(&mut input).await.unwrap().unwrap(),
                "🔥".as_bytes()
            )
        }
        assert!(read_message(&mut input).await.unwrap().is_none());
        for bad in [
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\nx",
            "Content-Length: 999999999\r\n\r\n",
            "Content-Length: 9\r\n\r\nx",
            "Invalid\r\n",
            "\r\n",
        ] {
            assert!(read_message(&mut bad.as_bytes()).await.is_err())
        }
        assert!(read_message(&mut vec![b'x'; 9000].as_slice())
            .await
            .is_err());
    }
}
