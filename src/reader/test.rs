use super::cache_tests::{lines, put, timeless};
use super::*;
use crate::replay::{AnalyzeOptions, analyze};
use crate::report::{ReportOptions, format_report};
use crate::test_support::Workspace;

fn worker(discovery: &Discovery) -> Normalizer {
    Normalizer::new(
        &evidence::Reading {
            since: None,
            replay: false,
            t3: false,
            roots: Default::default(),
        },
        &discovery.profiles,
    )
}

fn report(scan: Scan) -> (String, bool) {
    let report = analyze(AnalyzeOptions {
        scan,
        catalog: &crate::test_support::prices(),
        since: None,
        now: timestamp(&serde_json::json!("2026-11-02T00:00:00Z")).unwrap(),
        max_cost_per_use_usd: 1.0,
        reading: None,
    })
    .unwrap();
    let listing = format_report(
        &report,
        &crate::doctor::fixes(&report, false),
        ReportOptions {
            details: true,
            ..Default::default()
        },
    );
    (listing.text(), listing.change())
}

#[test]
fn overlapping_views_and_unreadable_names_have_identical_cache_bytes() {
    let w = Workspace::new();
    let fixture = lines("codex.jsonl");
    for i in 0..4 {
        let mut data = fixture
            .replace("thread-a", &format!("thread-{i}"))
            .replace("response-a", &format!("response-{i}"));
        let mut tools = serde_json::json!({"mcp__shared":"first"});
        if i != 0 {
            tools["mcp__extra"] = "extra".into();
        }
        let world = serde_json::json!({
            "type":"world_state", "timestamp":"2026-11-01T00:00:01Z",
            "payload":{"full":true,"state":{"tools":tools}}
        });
        let at = data.match_indices('\n').nth(3).unwrap().0;
        data.insert_str(at, &format!("\n{world}"));
        put(&w.codex.join(format!("sessions/{i}.jsonl")), &data, 0);
    }
    let project = w.claude.join("projects/project");
    put(
        &project.join("a.jsonl"),
        &format!(
            "{}broken mcp__foo__call Bash Read Write test more ABC DEF\npartial",
            lines("claude.jsonl")
        ),
        0,
    );
    let read = |dir: &str, limit| {
        let mut options = w.scan_options();
        let cache = w.home.join(dir);
        options.cache = Some(cache.clone());
        let data = timeless(scan_with_limit(&options, limit).unwrap());
        let entries = std::fs::read_dir(cache)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.file_name(), std::fs::read(e.path()).unwrap())
            })
            .collect::<HashMap<_, _>>();
        assert_eq!(entries.len(), 5);
        (data, entries)
    };
    let (serial, expected) = read("serial", 0);
    let (parallel, actual) = read("parallel", SPECULATE_BYTES);
    assert!(serial == parallel);
    assert!(report(serial) == report(parallel));
    assert!(expected == actual, "cache entries differ");
}

#[test]
fn uncached_reply_inherits_the_earlier_transcripts_tier() {
    let w = Workspace::new();
    let project = w.claude.join("projects/project");
    let fixture = lines("claude.jsonl");
    let reply = fixture.lines().nth(3).unwrap();
    let boundary = fixture.lines().nth(4).unwrap();
    put(
        &project.join("a.jsonl"),
        &format!("{}\n", reply.replace("standard", "priority")),
        0,
    );
    let copy = reply.replace("\"service_tier\":\"standard\",", "");
    put(
        &project.join("b.jsonl"),
        &format!("{copy}\n{boundary}\n"),
        0,
    );
    let options = w.scan_options();
    let result = timeless(scan(&options).unwrap());
    let event = result
        .events
        .iter()
        .find(|e| e.kind == EventKind::Compaction)
        .unwrap();
    assert_eq!(
        event.pricing.as_ref().unwrap().tier.as_deref(),
        Some("priority")
    );
    assert!(result == timeless(scan_with_limit(&options, 0).unwrap()));
}

#[test]
fn dense_transcripts_stream_without_double_counting() {
    let w = Workspace::new();
    let n = EFFECT_LIMIT + 1;
    put(
        &w.claude.join("projects/project/dense.jsonl"),
        &"{}\n".repeat(n),
        0,
    );
    let options = w.scan_options();
    let discovery = discover(&options.discovery).unwrap();
    let mut worker = worker(&discovery);
    assert!(matches!(
        worker.speculate(discovery.snapshots[0].clone()),
        Source::Stream
    ));
    let data = scan(&options).unwrap();
    assert_eq!(data.snapshots[0].lines, n as u64);
    assert!(timeless(data) == timeless(scan_with_limit(&options, 0).unwrap()));
}

#[test]
fn errors_follow_discovery_order_even_when_later_workers_finish_first() {
    let w = Workspace::new();
    let project = w.claude.join("projects/project");
    let invalid = "{\"type\":\"assistant\"}\n";
    for i in 0..16 {
        put(&project.join(format!("{i:02}.jsonl")), invalid, 0);
    }
    put(
        &project.join("00.jsonl"),
        &format!("{}{invalid}", "{}\n".repeat(1000)),
        0,
    );
    let options = w.scan_options();
    let err = scan(&options).unwrap_err();
    let expected = scan_with_limit(&options, 0).unwrap_err();
    assert_eq!(err.message, expected.message);
    assert_eq!(err.location, expected.location);
    assert_eq!(err.location.unwrap().line, 1001);
}

#[test]
fn a_shrunk_snapshot_fails_at_the_same_location_on_a_worker() {
    let w = Workspace::new();
    let path = w.claude.join("projects/project/shrunk.jsonl");
    put(&path, "{}\n{}\n", 0);
    let discovery = discover(&w.scan_options().discovery).unwrap();
    let mut snapshot = discovery.snapshots[0].clone();
    put(&path, "{}\n", 1);
    let expected = read_snapshot(&mut snapshot).err().unwrap();
    let mut ahead = evidence::Ahead::new(vec![snapshot], || {
        let mut worker = worker(&discovery);
        move |snapshot| worker.speculate(snapshot.clone())
    });
    let Some(Source::Failed(error, _)) = ahead.next() else {
        panic!("the worker accepted a short read")
    };
    assert_eq!(error.location, expected.location);
    assert_eq!(error.message, expected.message);
}

#[test]
fn a_later_reply_merges_into_an_invalid_pre_window_records_fallback() {
    let w = Workspace::new();
    let file = w.claude.join("projects/project/a.jsonl");
    put(&file, "", 0);
    let fixture = lines("claude.jsonl");
    let record = |n| serde_json::from_str::<serde_json::Value>(fixture.lines().nth(n).unwrap());
    // A reply naming the invalid line 2's location as its id shares that line's fallback id,
    // whose model is the one line 1 set. Resolved as discovery resolves the file.
    let line = format!(
        "{}:2",
        crate::discovery::realpath(&file.to_string_lossy()).unwrap()
    );
    let mut earlier = record(3).unwrap();
    earlier["timestamp"] = "2026-10-31T00:00:00Z".into();
    let invalid = serde_json::json!({
        "type": "assistant", "sessionId": "session-a", "timestamp": "2026-10-31T00:00:01Z",
        "message": {"model": "claude-opus-5-5"},
    });
    let mut reply = record(3).unwrap();
    reply["message"]["id"] = line.clone().into();
    reply["message"]["model"] = "claude-sonnet-5-5".into();
    let boundary = record(4).unwrap();
    put(
        &file,
        &format!("{earlier}\n{invalid}\n{reply}\n{boundary}\n"),
        0,
    );
    let mut options = w.scan_options();
    options.reach = Reach::Replay;
    options.since = timestamp(&serde_json::json!("2026-11-01T00:00:00Z"));
    let mut read = |dir: &str, limit| {
        options.cache = Some(w.home.join(dir));
        let data = timeless(scan_with_limit(&options, limit).unwrap());
        let entries = std::fs::read_dir(w.home.join(dir))
            .unwrap()
            .map(|e| std::fs::read(e.unwrap().path()).unwrap())
            .collect::<Vec<_>>();
        (data, entries)
    };
    let (streamed, expected) = read("serial", 0);
    let fallback = format!("claude:{}", crate::safe::identity(&line));
    let copies = streamed.requests.iter().filter(|r| *r.id == *fallback);
    assert_eq!(copies.count(), 1);
    let compaction = |scan: &Scan| {
        let event = scan.events.iter().find(|e| e.kind == EventKind::Compaction);
        event.unwrap().pricing.as_ref().unwrap().model.clone()
    };
    assert_eq!(compaction(&streamed).as_deref(), Some("claude-opus-5-5"));
    let (speculated, actual) = read("parallel", SPECULATE_BYTES);
    assert!(speculated == streamed);
    assert_eq!(expected.len(), 1);
    assert!(expected == actual, "cache entries differ");
    // The fallback is this transcript's own, so its entry holds on the next scan.
    evidence::HITS.with(|h| h.set(0));
    assert!(read("serial", 0).0 == streamed);
    assert_eq!(evidence::HITS.with(|h| h.get()), 1);
}
