use serde_json::json;

use crate::sessions::Session;
use crate::wire::{Error, Limit, Outcome, Stream};

fn limit(bytes: u64) -> Limit {
    Limit {
        bytes,
        what: "for it",
    }
}

/// One session as a destination sends it, with typical values.
fn session(files: serde_json::Value) -> serde_json::Value {
    json!({
        "host": null,
        "harness": "claude",
        "session": "0b6c6f1e-8f0e-4a4e-9a51-3c2b9d7f4e21",
        "parent": null,
        "review": false,
        "cwd": "/home/me/work/project",
        "repositories": ["https://github.com/owner/project"],
        "repositoriesSource": "checkout",
        "branches": [{"name": "main", "first": "2026-12-01T10:00:00Z", "last": "2026-12-01T11:00:00Z"}],
        "start": "2026-12-01T10:00:00Z",
        "end": "2026-12-01T11:00:00Z",
        "models": [{
            "model": "claude-opus-5-5",
            "effort": "high",
            "requests": 12,
            "inputTokens": 100,
            "cacheWriteTokens": 2000,
            "cacheReadTokens": 30000,
            "outputTokens": 400,
            "costUsd": 0.25,
            "complete": true,
        }],
        "costUsd": 0.25,
        "complete": true,
        "skippedLines": 0,
        "deferredBytes": 0,
        "files": files,
    })
}

fn sessions(sessions: Vec<serde_json::Value>) -> Vec<u8> {
    let outcome = json!({"sessions": {"since": null, "sessions": sessions}});
    [serde_json::to_vec(&outcome).unwrap(), b"\n".to_vec()].concat()
}

fn read(bytes: &[u8], within: u64) -> Result<Outcome, Error> {
    Stream::new(bytes, Limit::NONE).value(limit(within))
}

#[test]
fn typical_sessions_decode_within_what_they_send() {
    let file = json!(["/home/me/.claude/projects/-home-me-work-project/0b6c6f1e.jsonl"]);
    let bytes = sessions(vec![session(file); 1000]);
    // A limit of exactly the bytes sent is enough to decode them too.
    let Outcome::Sessions { sessions, .. } = read(&bytes, bytes.len() as u64).unwrap() else {
        panic!("not sessions")
    };
    assert_eq!(sessions.len(), 1000);
    assert!(
        size_of::<Session>() > 200,
        "the hostile test assumes a large row"
    );
}

#[test]
fn tiny_entries_fail_before_they_decode_past_the_limit() {
    // Three bytes on the wire, a whole `String` in memory: eight times larger.
    let within = 64 << 10;
    let files = vec![""; within / 4];
    let bytes = sessions(vec![session(json!(files))]);
    assert!(bytes.len() < within);
    assert!(matches!(
        read(&bytes, within as u64),
        Err(Error::Exceeded(l)) if l == limit(within as u64)
    ));
    // Empty lists, each a whole `Vec`, and empty maps through an `Option` and an enum.
    let bytes = format!("[{}[]]", "[],".repeat(within / 4));
    assert!(matches!(
        Stream::new(bytes.as_bytes(), Limit::NONE).value::<Vec<Vec<u8>>>(limit(within as u64)),
        Err(Error::Exceeded(_))
    ));
    let bytes = format!(r#"{{"Ok":[{}{{}}]}}"#, "{},".repeat(within / 4));
    assert!(matches!(
        Stream::new(bytes.as_bytes(), Limit::NONE)
            .value::<Result<Vec<Option<std::collections::BTreeMap<u8, u8>>>, ()>>(limit(
                within as u64
            )),
        Err(Error::Exceeded(_))
    ));
}

#[test]
fn a_wrong_value_within_the_limit_stays_a_json_error() {
    let bytes = sessions(vec![json!({})]);
    assert!(matches!(read(&bytes, 1 << 20), Err(Error::Json(_))));
}
