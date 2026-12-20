//! One bounded sequential decoder for inspection, another for search.
//! No continuation can seek into a frame or reuse another session's state.
use super::*;
use zstd::stream::raw::{Decoder, Operation};
const INPUT: u64 = 512 * 1024;
const OUTPUT: usize = 2 * 1024 * 1024;
const MAX_ROW: usize = 16 * 1024 * 1024;
const MAX_EXPANDED: u64 = 4 * 1024 * 1024 * 1024;

fn decoder() -> Result<Decoder<'static>> {
    let mut d = Decoder::new().map_err(|_| Error::InvalidRecording)?;
    d.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(26))
        .map_err(|_| Error::Limit)?;
    Ok(d)
}
pub(super) fn preview(raw: &[u8], eof: bool) -> Result<Vec<u8>> {
    let mut d = decoder()?;
    let mut out = vec![0; MAX_SUMMARY as usize];
    let (mut i, mut j) = (0, 0);
    while i < raw.len() && j < out.len() {
        let s = d
            .run_on_buffers(&raw[i..], &mut out[j..])
            .map_err(|_| Error::InvalidRecording)?;
        i += s.bytes_read;
        j += s.bytes_written;
        if s.bytes_read + s.bytes_written == 0
            || (eof && i == raw.len() && j < out.len() && s.remaining != 0)
        {
            return Err(Error::InvalidRecording);
        }
    }
    out.truncate(j);
    Ok(out)
}
pub(super) fn compressed_complete(raw: &[u8]) -> bool {
    preview(raw, false).is_ok_and(|out| summary_complete(&out))
}
pub(super) struct Cursor {
    item: SessionListItem,
    page: u32,
    offset: u64,
    expanded: u64,
    reverse: bool,
    decoder: Option<Decoder<'static>>,
    input: Vec<u8>,
    carry: Vec<u8>,
    complete: bool,
    valid: bool,
}
impl Cursor {
    #[cfg(windows)]
    pub(super) fn belongs_to(&self, key: &str) -> bool {
        self.item.session_key == key
    }

    fn new(item: SessionListItem, packed: bool) -> Result<Self> {
        Ok(Self {
            item,
            page: 0,
            offset: 0,
            expanded: 0,
            reverse: false,
            decoder: packed.then(decoder).transpose()?,
            input: vec![],
            carry: vec![],
            complete: false,
            valid: false,
        })
    }
    fn consume(&mut self, raw: Vec<u8>, size: u64) -> Result<(SessionDetail, bool)> {
        self.offset += raw.len() as u64;
        let mut bytes = std::mem::take(&mut self.carry);
        let start = bytes.len();
        if let Some(d) = self.decoder.as_mut() {
            self.input.extend(raw);
            bytes.resize(start + OUTPUT, 0);
            let (mut i, mut j) = (0, start);
            while i < self.input.len() && j < bytes.len() {
                let s = d
                    .run_on_buffers(&self.input[i..], &mut bytes[j..])
                    .map_err(|_| Error::InvalidRecording)?;
                if s.bytes_read + s.bytes_written == 0 {
                    return Err(Error::InvalidRecording);
                }
                i += s.bytes_read;
                j += s.bytes_written;
                self.complete = s.remaining == 0;
            }
            self.input.drain(..i);
            bytes.truncate(j);
        } else {
            bytes.extend(raw);
            self.complete = true
        }
        self.expanded += (bytes.len() - start) as u64;
        if self.expanded > MAX_EXPANDED {
            return Err(Error::Limit);
        }
        let more = self.offset < size || !self.input.is_empty();
        if !more && !self.complete {
            return Err(Error::InvalidRecording);
        }
        if more {
            self.carry = bytes.split_off(complete_lines(&bytes).len());
        }
        if self.carry.len() > MAX_ROW || bytes.len() > MAX_ROW + OUTPUT {
            return Err(Error::Limit);
        }
        self.project(bytes, more)
    }

    // A record belongs to the window containing its opening byte. Carry
    // the incomplete first line back to the previous range, even across UTF-8.
    fn prepend(&mut self, mut bytes: Vec<u8>) -> Result<(SessionDetail, bool)> {
        self.offset = self
            .offset
            .checked_sub(bytes.len() as u64)
            .ok_or(Error::Changed)?;
        let more = self.offset != 0;
        bytes.append(&mut self.carry);
        if more {
            let split = bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |i| i + 1);
            let rows = bytes.split_off(split);
            self.carry = bytes;
            bytes = rows;
        }
        if self.carry.len() > MAX_ROW || bytes.len() > MAX_ROW + INPUT as usize {
            return Err(Error::Limit);
        }
        self.project(bytes, more)
    }
    fn project(&mut self, bytes: Vec<u8>, more: bool) -> Result<(SessionDetail, bool)> {
        let raw = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidRecording)?;
        let mut rows = Vec::new();
        for row in codex::rows(raw) {
            if rows.len() >= 100000 {
                return Err(Error::Limit);
            }
            let row = row.map_err(|_| Error::InvalidRecording)?;
            if (row["type"] == "session_meta" || row["payload"]["type"] == "session_meta")
                && row["payload"]["id"]
                    .as_str()
                    .is_some_and(|id| id != self.item.session_id)
            {
                return Err(Error::Changed);
            }
            self.valid |= row["payload"].is_object();
            rows.push(row);
        }
        if !more && !self.valid {
            return Err(Error::InvalidRecording);
        }
        // A window may start with a turn or tool ID. Only the verified
        // session header identifies the thread, never the first ID on a page.
        let mut detail = SessionDetail {
            platform: self.item.platform.clone(),
            session_key: self.item.session_key.clone(),
            session_id: self.item.session_id.clone(),
            title: self.item.display_title.clone(),
            alias_title: self.item.alias_title.clone(),
            cwd: self.item.cwd.clone(),
            commands: Default::default(),
            blocks: codex::blocks(&rows, &self.item.session_key),
        };
        for block in &mut detail.blocks {
            block.editable = false;
            block.edit_target.clear();
            block.id = format!("{}:{}", self.page, block.id);
        }
        self.page += 1;
        Ok((detail, more))
    }
}
impl Inventory {
    pub async fn window(
        &mut self,
        key: &str,
        page: u32,
        search: bool,
    ) -> Result<(SessionDetail, bool)> {
        self.read_window(key, page, search, false).await
    }
    pub async fn read_window(
        &mut self,
        key: &str,
        page: u32,
        search: bool,
        reverse: bool,
    ) -> Result<(SessionDetail, bool)> {
        let index = *self.by_key.get(key).ok_or(Error::UnknownSession)?;
        if reverse && (search || self.files[index].path.ends_with(".zst")) {
            return Err(Error::InvalidBinding);
        }
        let slot = usize::from(search);
        #[cfg(windows)]
        if !search {
            if page == 0 {
                self.displayed = None;
            }
            self.checked = None;
        }
        let mut cursor = if page == 0 {
            self.cursors[slot] = None;
            // The following window opens and verifies the same revision and
            // compares its raw prefix, so no separate verify request is needed.
            let item = match self.summaries.get(&index) {
                Some(item) => item.clone(),
                None if self.lazy => self.opened_summary(key).await?,
                None => self.summary(index).await?,
            };
            let mut cursor = Cursor::new(item, self.files[index].path.ends_with(".zst"))?;
            if reverse {
                cursor.reverse = true;
                cursor.offset = self.files[index].version.size;
                if cursor.offset > INPUT {
                    let (len, _) = self.files[index].prefix.ok_or(Error::Changed)?;
                    self.fetch(
                        index,
                        ReadPlan::Window(self.files[index].version, 0, len as u64),
                    )
                    .await?;
                }
            }
            cursor
        } else {
            self.cursors[slot]
                .take()
                .filter(|c| c.item.session_key == key && c.page == page && c.reverse == reverse)
                .ok_or(Error::Changed)?
        };
        let version = self.files[index].version;
        let plan = if reverse {
            // Always read a full prefix at offset zero for fingerprint checks.
            ReadPlan::Window(version, cursor.offset.saturating_sub(INPUT), INPUT)
        } else if cursor.input.is_empty() {
            ReadPlan::Window(version, cursor.offset, INPUT)
        } else {
            ReadPlan::Verify(version)
        };
        let mut bytes = self.fetch(index, plan).await?;
        let result = if reverse {
            bytes.truncate(cursor.offset.min(INPUT) as usize);
            cursor.prepend(bytes)?
        } else {
            cursor.consume(bytes, version.size)?
        };
        if result.1 {
            self.cursors[slot] = Some(cursor);
        }
        #[cfg(windows)]
        if !search && !self.files[index].path.ends_with(".zst") {
            let ids = result
                .0
                .blocks
                .iter()
                .filter(|b| {
                    matches!(b.role.as_str(), "user" | "assistant") && b.content.len() <= 16384
                })
                .map(|b| inspection::signature(&b.role, &b.content));
            let (shown, signatures) = self
                .displayed
                .get_or_insert_with(|| (key.to_owned(), HashSet::new()));
            if shown != key {
                return Err(Error::Changed);
            }
            signatures.extend(ids.take(100_000usize.saturating_sub(signatures.len())));
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn cursor(packed: bool) -> Cursor {
        Cursor::new(
            codex::list_item(
                codex::scan_summary(&b""[..], "a"),
                "key".into(),
                String::new(),
                String::new(),
                false,
            ),
            packed,
        )
        .unwrap()
    }
    const ROW: &str = "{\"payload\":{\"type\":\"user_message\",\"message\":\"测试\"}}\n";
    #[test]
    fn agents_context_is_hidden_in_plain_and_zstd_windows() {
        let injected = serde_json::json!({"payload":{"type":"message","role":"user",
            "content":[{"text":"# AGENTS.md instructions\n\n<INSTRUCTIONS>\nsettings\n</INSTRUCTIONS>"}]}});
        let raw = format!("{injected}\n{ROW}");
        for packed in [false, true] {
            let bytes = if packed {
                zstd::encode_all(raw.as_bytes(), 1).unwrap()
            } else {
                raw.as_bytes().to_vec()
            };
            let size = bytes.len() as u64;
            let (detail, _) = cursor(packed).consume(bytes, size).unwrap();
            assert_eq!(detail.blocks.len(), 1);
            assert_eq!(detail.blocks[0].content, "测试");
        }
    }

    #[test]
    fn only_session_headers_can_change_window_identity() {
        for packed in [false, true] {
            let encode = |line: &str| {
                if packed {
                    zstd::encode_all(line.as_bytes(), 1).unwrap()
                } else {
                    line.as_bytes().to_vec()
                }
            };
            let first = encode(ROW);
            let next = encode(r#"{"type":"turn_context","payload":{"id":"turn-b"}}"#);
            let size = (first.len() + next.len()) as u64;
            let mut c = cursor(packed);
            assert!(c.consume(first, size).unwrap().1);
            assert_eq!(c.consume(next, size).unwrap().0.session_id, "a");
            for header in [
                r#"{"type":"session_meta","payload":{"id":"other"}}"#,
                r#"{"payload":{"type":"session_meta","id":"other"}}"#,
            ] {
                let raw = encode(header);
                let len = raw.len() as u64;
                assert!(matches!(
                    cursor(packed).consume(raw, len),
                    Err(Error::Changed)
                ));
            }
        }
    }

    #[test]
    fn reverse_windows_preserve_every_row_at_every_byte_boundary() {
        let raw = format!("{ROW}{}\r\n{}", ROW.trim_end(), ROW.trim_end());
        for step in 1..=raw.len() {
            let mut c = cursor(false);
            c.offset = raw.len() as u64;
            let mut count = 0;
            for part in raw.as_bytes().rchunks(step) {
                let (detail, more) = c.prepend(part.to_vec()).unwrap();
                assert_eq!(more, c.offset != 0);
                count += detail.blocks.len();
            }
            assert_eq!(count, 3);
        }
    }
    #[test]
    fn split_utf8_and_concatenated_frames() {
        for packed in [false, true] {
            let frame = if packed {
                zstd::encode_all(ROW.as_bytes(), 1).unwrap()
            } else {
                ROW.as_bytes().to_vec()
            };
            let raw = frame.repeat(2);
            let mut c = cursor(packed);
            let mut count = 0;
            for b in &raw {
                let (d, _) = c.consume(vec![*b], raw.len() as u64).unwrap();
                count += d.blocks.len();
            }
            assert_eq!(count, 2);
            if packed {
                assert!(preview(&frame[..frame.len() - 1], true).is_err());
                assert_eq!(preview(&raw, true).unwrap(), ROW.repeat(2).as_bytes());
            }
        }
    }
    #[test]
    fn bounded_expansion_and_truncation() {
        let raw = zstd::encode_all(ROW.repeat(100000).as_bytes(), 1).unwrap();
        let mut c = cursor(true);
        let n = raw.len() as u64;
        let short = zstd::encode_all(ROW.as_bytes(), 1).unwrap();
        assert!(cursor(true)
            .consume(short[..short.len() - 1].to_vec(), short.len() as u64 - 1)
            .is_err());
        let (d, mut more) = c.consume(raw, n).unwrap();
        let mut count = d.blocks.len();
        while more {
            let (d, m) = c.consume(vec![], n).unwrap();
            count += d.blocks.len();
            more = m;
        }
        assert_eq!(count, 100000);
    }

    #[test]
    #[ignore = "explicit 350 MiB synthetic stress test"]
    fn large_plain_and_packed() {
        let row = format!(
            "{{\"payload\":{{\"type\":\"test\",\"padding\":\"{}\"}}}}\n",
            "x".repeat(128 * 1024)
        );
        let raw = row.repeat(4);
        let frame = zstd::encode_all(raw.as_bytes(), 1).unwrap();
        for packed in [false, true] {
            let mut c = cursor(packed);
            let data = if packed { &frame[..] } else { raw.as_bytes() };
            let size = 700 * data.len() as u64;
            for i in 1..=700 {
                assert_eq!(c.consume(data.to_vec(), size).unwrap().1, i != 700);
            }
            assert!(c.expanded >= 350 * 1024 * 1024);
        }
    }
}
