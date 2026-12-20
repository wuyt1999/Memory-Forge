//! Same synthetic bytes and expected projection for local and remote adapter tests.
use memory_forge_session_core::{SessionDetail, SessionListItem};

pub const RECORD: &str = include_str!("rollout-synthetic.jsonl");

pub fn assert_projection(item: &SessionListItem, detail: &SessionDetail) {
    assert_eq!(item.session_key, detail.session_key);
    assert_eq!(item.session_id, "synthetic-thread");
    assert_eq!(detail.session_id, item.session_id);
    assert_eq!(item.preview, "薄荷需要浇水吗？🌱");
    assert_eq!(item.cwd, "/甲/团队/花园");
    assert_eq!(detail.cwd, item.cwd);
    let agent = item.agent_group.as_ref().unwrap();
    assert_eq!(agent.parent_session_id.as_deref(), Some("parent"));
    assert_eq!(agent.nickname.as_deref(), Some("Mint"));
    let blocks = &detail.blocks;
    let messages: Vec<_> = blocks
        .iter()
        .map(|b| (b.role.as_str(), b.content.as_str()))
        .collect();
    assert_eq!(
        messages,
        [
            ("user", "薄荷需要浇水吗？🌱"),
            ("thinking", "检查盆土"),
            ("assistant", "先检查表土。"),
        ]
    );
    assert_eq!(blocks[0].source_meta["createdAt"], "2026-01-01T00:00:00Z");
    assert_eq!(blocks[2].tool_calls.len(), 1);
    let call = &blocks[2].tool_calls[0];
    assert_eq!(call.id, "fixture-1");
    assert_eq!(call.name, "moisture");
    assert_eq!(call.output.as_deref(), Some("dry"));
}
