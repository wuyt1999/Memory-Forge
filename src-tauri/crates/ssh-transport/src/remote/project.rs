//! Background grouping never creates a cursor, editable target or message preview.
use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Row<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    #[serde(borrow)]
    payload: Payload<'a>,
}

#[derive(Deserialize)]
struct Payload<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    id: Option<String>,
    cwd: Option<String>,
}

// Do not use unrelated turn IDs or working directories mentioned in messages.
fn header(bytes: &[u8]) -> Option<codex::SummaryData> {
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(row) = serde_json::from_slice::<Row>(line) else {
            continue;
        };
        let payload = row.payload;
        if row.kind != Some("session_meta") && payload.kind != Some("session_meta") {
            continue;
        }
        return Some(codex::SummaryData {
            session_id: payload.id?,
            cwd: payload.cwd.unwrap_or_default(),
            preview: String::new(),
            agent: None,
        });
    }
    None
}

fn complete(raw: &[u8]) -> bool {
    header(raw).is_some()
}

fn packed_complete(raw: &[u8]) -> bool {
    stream::preview(raw, false).is_ok_and(|out| complete(&out))
}

impl Inventory {
    pub async fn project_header(&mut self, key: &str) -> Result<codex::SummaryData> {
        let index = *self.by_key.get(key).ok_or(Error::UnknownSession)?;
        let file = &self.files[index];
        if !self.lazy || file.denied {
            return Err(Error::Denied);
        }
        if file.changed {
            return Err(Error::Changed);
        }
        let packed = file.path.ends_with(".zst");
        // This hint must not pin the revision used by a later foreground open.
        // The foreground still obtains its own verified prefix and fingerprint.
        let bytes = self
            .connection
            .snapshot(
                &file.path,
                ReadPlan::Prefix {
                    revision: file.version,
                    limit: MAX_SUMMARY,
                    initial: 4096,
                    complete: if packed { packed_complete } else { complete },
                },
            )
            .await?;
        let data = if packed {
            header(&stream::preview(
                &bytes,
                bytes.len() as u64 == file.version.size,
            )?)
        } else {
            header(&bytes)
        }
        .ok_or(Error::InvalidRecording)?;
        if data.session_id.is_empty()
            || listing::thread_hint(file.fallback()).is_some_and(|id| id != data.session_id)
        {
            return Err(Error::Changed);
        }
        if !file.revised && !data.cwd.is_empty() {
            self.cache.record(index, file, &bytes, &data);
            self.cache.flush().await;
        }
        Ok(data)
    }
}
