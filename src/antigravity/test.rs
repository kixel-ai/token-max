use super::*;

#[test]
fn snapshot_rejects_a_summaries_view() {
    let w = crate::test_support::Workspace::new();
    let db = rusqlite::Connection::open(w.home.join(SUMMARIES)).unwrap();
    let root = w.home.to_str().unwrap();
    assert_eq!(
        summaries(root).err().unwrap().message,
        "cannot read Antigravity conversation summaries"
    );
    db.execute_batch(
        "CREATE VIEW conversation_summaries AS SELECT 'id' AS conversation_id,
        NULL AS workspace_uris, NULL AS agent_name, NULL AS parent_conversation_id",
    )
    .unwrap();
    assert!(summaries(root).is_err());
}
