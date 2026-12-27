use super::*;

#[test]
fn snapshot_errors_keep_the_category_without_sqlite_text() {
    for (code, category) in [
        (rusqlite::ffi::SQLITE_BUSY, "access failed"),
        (rusqlite::ffi::SQLITE_TOOBIG, "resource bound"),
        (rusqlite::ffi::SQLITE_SCHEMA, "malformed schema"),
    ] {
        let error = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            Some("PRIVATE_DETAIL".into()),
        );
        let message = Unavailable::from(error).to_string();
        assert!(message.contains(category));
        assert!(!message.contains("PRIVATE_DETAIL"));
    }
}
