use super::*;
use memory_forge_session_core::titles as index;

fn parse(bytes: &[u8]) -> HashMap<String, String> {
    index::parse(bytes)
        .into_iter()
        .filter_map(|(id, value)| Some((id, value?)))
        .collect()
}
impl Inventory {
    pub async fn load_titles(&mut self) -> Result<bool> {
        let bytes = match self.connection.titles().await {
            Ok(b) => b,
            Err(Error::NotFound | Error::Changed | Error::Denied | Error::UnsafePath) => {
                return Ok(false)
            }
            Err(e) => return Err(e),
        };
        self.titles = parse(&bytes);
        Ok(!self.titles.is_empty())
    }
}
#[test]
fn latest_noncorrupt_title_and_clear() {
    let map = parse(
        br#"{"id":"one","thread_name":"old"}
{"id":"one","thread_name":" new "}
{"id":"two","thread_name":"gone"}
{"id":"two","thread_name":""}
{"id":"one","thread_name":"x\nbad"}
{"id":"one""#,
    );
    assert_eq!(map.len(), 1);
    assert_eq!(map["one"], "new");
}
