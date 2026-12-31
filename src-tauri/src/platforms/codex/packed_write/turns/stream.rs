//! Streaming whole-turn I/O. Stored bytes identify the backup and version.
//! Decoded byte offsets identify the cuts and SQLite history coordinates.
use super::*;
use std::io::{self, sink, BufReader};

pub(super) const MAX_ROLLOUT: u64 = 1024 * 1024 * 1024;
fn io_error(e: io::Error) -> String {
    format!("轮次文件读写失败：{e}")
}

pub(super) fn check_size(len: u64) -> Result<(), String> {
    if len > MAX_ROLLOUT {
        return Err(format!(
            "会话文件为 {len} 字节，超过整轮删除上限 1 GiB（{MAX_ROLLOUT} 字节）。"
        ));
    }
    Ok(())
}

struct Hashed<'a, R>(R, &'a mut Sha256);
impl<R: Read> Read for Hashed<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
}

fn reader<'a>(src: impl Read + 'a, packed: bool) -> Result<Box<dyn Read + 'a>, String> {
    if !packed {
        return Ok(Box::new(src));
    }
    let mut decoder = zstd::stream::read::Decoder::new(src).map_err(io_error)?;
    decoder.window_log_max(26).map_err(io_error)?;
    Ok(Box::new(decoder))
}

pub(super) fn scan(
    file: &mut File,
    packed: bool,
    selected: Option<&[usize]>,
) -> Result<(String, Vec<Turn>, usize, String), String> {
    let len = file.metadata().map_err(io_error)?.len();
    check_size(len)?;
    file.rewind().map_err(io_error)?;
    let mut hash = Sha256::new();
    let mut raw = Hashed(file.take(len + 1), &mut hash);
    let (id, turns, size) = parse(
        BufReader::with_capacity(256 * 1024, reader(&mut raw, packed)?),
        selected,
        packed,
    )?;
    if raw.0.limit() != 1 {
        return Err(LOCKED.into());
    }
    Ok((id, turns, size, format!("{:x}", hash.finalize())))
}

pub(super) fn stamp(file: &mut File) -> Result<String, String> {
    file.rewind().map_err(io_error)?;
    hash_stream(file)
}

fn hash_stream(src: impl Read) -> Result<String, String> {
    let mut hash = Sha256::new();
    check_size(io::copy(&mut src.take(MAX_ROLLOUT + 1), &mut hash).map_err(io_error)?)?;
    Ok(format!("{:x}", hash.finalize()))
}

// Rewrite only the top-level token. JSON whitespace preserves decoded byte
// offsets across a decimal width boundary. Never reserialize nested payloads.
fn shift_ordinal(line: &mut [u8], delta: usize) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Header<'a> {
        #[serde(borrow)]
        ordinal: Option<&'a serde_json::value::RawValue>,
    }
    let Header { ordinal } = serde_json::from_slice(line).map_err(|_| COORDINATES)?;
    if let Some(token) = ordinal {
        let digits = token.get();
        let old = digits.parse::<usize>().map_err(|_| COORDINATES)?;
        let new = old.checked_sub(delta).ok_or(COORDINATES)?;
        let start = digits.as_ptr() as usize - line.as_ptr() as usize;
        let width = digits.len();
        line[start..start + width].copy_from_slice(format!("{new:width$}").as_bytes());
    }
    Ok(())
}

fn filter(
    src: &mut File,
    packed: bool,
    removed: &[&Turn],
    dst: impl Write,
    legacy_restore: bool,
) -> Result<String, String> {
    src.rewind().map_err(io_error)?;
    let mut input =
        BufReader::with_capacity(256 * 1024, reader(src, packed)?.take(MAX_ROLLOUT + 1));
    let first = removed.first().ok_or(BOUNDARY)?;
    let mut dst = io::BufWriter::with_capacity(256 * 1024, dst);
    let mut hash = Sha256::new();
    let mut line = Vec::new();
    let (mut pos, mut delta) = (0, 0);
    for cut in removed
        .iter()
        .copied()
        .map(Some)
        .chain(std::iter::once(None))
    {
        let end = cut.map_or(MAX_ROLLOUT as usize + 1, |t| t.start);
        while pos < end {
            line.clear();
            let n = (&mut input)
                .take((LINE + 1) as u64)
                .read_until(b'\n', &mut line)
                .map_err(io_error)?;
            if n == 0 && cut.is_none() {
                break;
            }
            if n == 0 || n > LINE || pos + n > end {
                return Err(LOCKED.into());
            }
            if !legacy_restore && first.numbered && delta > 0 && first.malformed_at != Some(pos) {
                shift_ordinal(&mut line, delta)?;
            }
            hash.update(&line);
            dst.write_all(&line).map_err(io_error)?;
            pos += n;
        }
        if let Some(t) = cut {
            let skip = (t.end - t.start) as u64;
            if pos != t.start
                || io::copy(&mut (&mut input).take(skip), &mut sink()).map_err(io_error)? != skip
            {
                return Err(LOCKED.into());
            }
            delta += t.count;
            pos = t.end;
        }
    }
    check_size(pos as u64)?;
    dst.flush().map_err(io_error)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn compare_cut(
    full: &mut File,
    short: &mut File,
    packed: bool,
    removed: &[&Turn],
    length: usize,
    checkpoint: Option<&str>,
    legacy_restore: bool,
) -> Result<(), String> {
    let expected = filter(full, packed, removed, sink(), legacy_restore)?;
    if let Some(hash) = checkpoint {
        let keep = length - removed.iter().map(|t| t.end - t.start).sum::<usize>();
        short.rewind().map_err(io_error)?;
        let mut decoded = reader(short, packed)?;
        if hash_stream((&mut decoded).take(keep as u64))? != expected
            || hash_stream(decoded)? != hash
        {
            return Err(CONFLICT.into());
        }
        Ok(())
    } else {
        check_decoded(short, packed, &expected)
    }
}

pub(super) fn append_checkpoint(
    home: &Path,
    file: &mut File,
    packed: bool,
    start: usize,
    window: usize,
) -> Result<String, String> {
    file.rewind().map_err(io_error)?;
    let mut decoded = reader(&mut *file, packed)?;
    if io::copy(&mut (&mut decoded).take(start as u64), &mut sink()).map_err(io_error)?
        != start as u64
    {
        return Err(CONFLICT.into());
    }
    let data = replay::generate(home, decoded, window)?;
    file.seek(std::io::SeekFrom::End(0)).map_err(io_error)?;
    if packed {
        let frame = zstd::stream::encode_all(data.as_slice(), 3).map_err(io_error)?;
        file.write_all(&frame).map_err(io_error)?;
    } else {
        file.write_all(&data).map_err(io_error)?;
    }
    file.sync_all().map_err(io_error)?;
    Ok(digest(&data))
}

fn check_decoded(file: &mut File, packed: bool, expected: &str) -> Result<(), String> {
    file.rewind().map_err(io_error)?;
    if hash_stream(reader(file, packed)?)? != expected {
        return Err(CONFLICT.into());
    }
    Ok(())
}

pub(super) fn write_cut(
    full: &mut File,
    short: &mut File,
    packed: bool,
    removed: &[&Turn],
) -> Result<(), String> {
    let expected = if packed {
        let mut enc = zstd::stream::write::Encoder::new(&mut *short, 3).map_err(io_error)?;
        let hash = filter(full, true, removed, &mut enc, false)?;
        enc.finish().map_err(io_error)?;
        hash
    } else {
        filter(full, false, removed, &mut *short, false)?
    };
    short.sync_all().map_err(io_error)?;
    check_size(short.metadata().map_err(io_error)?.len())?;
    check_decoded(short, packed, &expected)
}

pub(super) struct Staged {
    file: File,
    // Struct fields drop in declaration order. Close the handle before
    // removing the private file on Windows, where delete sharing is denied.
    temporary: Temporary,
}

struct Temporary(Option<PathBuf>);
impl Drop for Temporary {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

impl Staged {
    pub(super) fn file(&mut self) -> &mut File {
        &mut self.file
    }
    fn create(path: PathBuf) -> Result<Self, String> {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(io_error)?;
        Ok(Self {
            file,
            temporary: Temporary(Some(path)),
        })
    }
    pub(super) fn new(root: &Path) -> Result<Self, String> {
        Self::create(root.join(format!("{}.turns.tmp", uuid::Uuid::new_v4())))
    }
    pub(super) fn restore(path: PathBuf, expected: &str) -> Result<Self, String> {
        checked_file(&path)?;
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        let mut file = options.open(path).map_err(io_error)?;
        if stamp(&mut file)? != expected {
            return Err(CONFLICT.into());
        }
        Ok(Self {
            file,
            temporary: Temporary(None),
        })
    }
    pub(super) fn backup(path: PathBuf, src: &mut File, expected: &str) -> Result<Self, String> {
        if path.try_exists().map_err(io_error)? {
            return Self::restore(path, expected);
        }
        let mut copy = Self::create(path.clone())?;
        copy_checked(src, copy.file(), expected)?;
        checked_file(&path)?;
        copy.temporary.0 = None;
        Ok(copy)
    }
}

fn copy_checked(src: &mut File, dst: &mut File, expected: &str) -> Result<(), String> {
    src.rewind().map_err(io_error)?;
    dst.rewind().map_err(io_error)?;
    let n = io::copy(&mut src.take(MAX_ROLLOUT + 1), dst).map_err(io_error)?;
    check_size(n)?;
    dst.set_len(n)
        .and_then(|_| dst.sync_all())
        .map_err(io_error)?;
    if stamp(dst)? != expected {
        return Err(CONFLICT.into());
    }
    Ok(())
}

pub(super) fn publish(dst: &mut File, src: &mut File, expected: &str) -> Result<(), String> {
    #[cfg(test)]
    if INTERRUPT.with(|v| v.replace(false)) {
        dst.rewind()
            .and_then(|_| dst.write_all(b"partial"))
            .map_err(io_error)?;
        return Err(LOCKED.into());
    }
    copy_checked(src, dst, expected)
}
