use super::{Error, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, Read, Write};

fn read_error(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::UnexpectedEof {
        Error::Truncated
    } else {
        Error::Io
    }
}

/// Clean EOF is only legal between frames. Never scan for a magic prefix
/// after a banner, truncated frame or invalid length.
pub(super) fn read<T: DeserializeOwned>(mut input: impl Read, limit: usize) -> Result<Option<T>> {
    let mut head = [0; 4];
    match input.read_exact(&mut head[..1]) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result.map_err(read_error)?,
    }
    input.read_exact(&mut head[1..]).map_err(read_error)?;
    let size = u32::from_be_bytes(head) as usize;
    if size == 0 || size > limit {
        return Err(Error::Length);
    }
    let mut body = vec![0; size];
    input.read_exact(&mut body).map_err(read_error)?;
    if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(Error::Invalid);
    }
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| Error::Invalid)
}

// Serialize into a limited buffer before committing any bytes to the stream.
struct Bounded(Vec<u8>, usize);
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.1 - self.0.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode(value: &impl Serialize, limit: usize) -> Result<Vec<u8>> {
    let mut buf = Bounded(vec![0; 4], limit + 4);
    serde_json::to_writer(&mut buf, value).map_err(|_| Error::Length)?;
    let len = (buf.0.len() - 4) as u32;
    buf.0[..4].copy_from_slice(&len.to_be_bytes());
    Ok(buf.0)
}
