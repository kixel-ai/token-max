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

/// Codex rollouts archived while a scan runs, each moved at an exact point of it.
mod archived {
    use super::*;
    use crate::discovery::{ON_LISTED, discover};
    use crate::test_support::native_path;
    use std::path::{Path, PathBuf};

    const NAME: &str = "rollout-b.jsonl";

    /// Two rollouts of one day, the second of which Codex archives.
    struct Home {
        w: Workspace,
        rollout: PathBuf,
        archive: PathBuf,
    }

    fn archive(rollout: &Path, archive: &Path) {
        std::fs::create_dir_all(archive).unwrap();
        std::fs::rename(rollout, archive.join(NAME)).unwrap();
    }

    impl Home {
        fn new(archive_exists: bool) -> Self {
            let w = Workspace::new();
            let month = w.codex.join("sessions/2026/11");
            let rollout = month.join("01").join(NAME);
            std::fs::create_dir_all(month.join("01")).unwrap();
            // Listed once the first day's rollouts are inspected.
            std::fs::create_dir_all(month.join("02")).unwrap();
            w.fixture(&rollout, "codex.jsonl");
            let raw = std::fs::read_to_string(&rollout).unwrap();
            put(&month.join("01/rollout-a.jsonl"), &raw, 0);
            // Its own thread, turn and response, so neither rollout copies the other.
            let raw = ["thread", "turn", "response"].iter().fold(raw, |raw, id| {
                raw.replace(&format!("\"{id}-a\""), &format!("\"{id}-b\""))
            });
            put(&rollout, &raw, 1);
            let archive = w.codex.join("archived_sessions");
            if archive_exists {
                std::fs::create_dir(&archive).unwrap();
            }
            Self {
                w,
                rollout,
                archive,
            }
        }

        fn archive(&self) {
            archive(&self.rollout, &self.archive);
        }

        /// The snapshot of the rollout as discovery finds it now.
        fn snapshot(&self) -> (Discovery, Snapshot) {
            let discovery = discover(&self.w.scan_options().discovery).unwrap();
            let file = native_path(&self.rollout);
            let found = discovery.snapshots.iter().find(|s| s.file == file);
            let snapshot = found.unwrap().clone();
            (discovery, snapshot)
        }

        /// Run `scan`, doing `then` to the rollout and its archive once the walk has listed
        /// the directory named `listed`.
        fn during<T>(
            &self,
            listed: &'static str,
            then: fn(&Path, &Path),
            scan: impl FnOnce(&ScanOptions) -> T,
        ) -> T {
            /// Leaves no hook to a later test on this thread, even after a panic.
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    ON_LISTED.set(None);
                }
            }
            let _reset = Reset;
            let (rollout, archive) = (self.rollout.clone(), self.archive.clone());
            let fired = std::rc::Rc::new(std::cell::Cell::new(false));
            let hook = fired.clone();
            ON_LISTED.set(Some(Box::new(move |directory| {
                if !hook.get() && Path::new(directory).ends_with(listed) {
                    hook.set(true);
                    then(&rollout, &archive);
                }
            })));
            let result = scan(&self.w.scan_options());
            assert!(fired.get(), "the walk never listed {listed}");
            result
        }
    }

    fn records(snapshot: &Snapshot) -> Result<Vec<Map<String, Value>>, ScanError> {
        let mut snapshot = snapshot.clone();
        read_snapshot(&mut snapshot)?
            .map(|record| record.map(|(raw, _)| raw))
            .collect()
    }

    fn slice(discovery: &Discovery, file: &Path) -> Result<Vec<crate::slice::Line>, ScanError> {
        crate::slice::read(
            discovery,
            &crate::slice::Request {
                file: native_path(file),
                lines: crate::slice::ranges("1-3").unwrap(),
            },
        )
    }

    #[test]
    fn a_rollout_archived_before_it_is_inspected_is_read_from_the_archive_once() {
        for archive_exists in [false, true] {
            // Before and after its own directory is listed.
            for listed in ["11", "01"] {
                let home = Home::new(archive_exists);
                let before = scan(&home.w.scan_options()).unwrap();
                assert_eq!(before.requests.len(), 2);
                let moved = home.during(listed, archive, |o| scan(o).unwrap());
                // As a scan begun after the move finds it: every path, count and total.
                let settled = scan(&home.w.scan_options()).unwrap();
                assert!(timeless(moved) == timeless(settled.clone()), "{listed}");
                assert_eq!(settled.requests.len(), 2);
                assert_eq!(settled.snapshots.len(), 2);
                assert_eq!(settled.requests[1].parts, before.requests[1].parts);
            }
        }
    }

    #[test]
    fn a_rollout_archived_after_it_is_inspected_keeps_its_path_and_counts_once() {
        // Before the archive is walked, which then lists it again, and after.
        for (archive_exists, listed) in [(false, "02"), (true, "02"), (true, "archived_sessions")] {
            let home = Home::new(archive_exists);
            let before = scan(&home.w.scan_options()).unwrap();
            let cached = |options: &ScanOptions| ScanOptions {
                cache: Some(home.w.home.join("cache")),
                summaries: Some(home.w.home.join("cache")),
                since: Some(0),
                ..options.clone()
            };
            let windowed = scan(&ScanOptions {
                since: Some(0),
                ..home.w.scan_options()
            })
            .unwrap();
            let moved = home.during(listed, archive, |o| scan(&cached(o)).unwrap());
            assert!(!home.rollout.exists());
            assert!(moved.snapshots == before.snapshots, "{listed}");
            assert!(moved.requests == windowed.requests, "{listed}");
            assert!(moved.events == windowed.events, "{listed}");
            // What that scan cached serves no wrong path to the next.
            let next = scan(&cached(&home.w.scan_options())).unwrap();
            let fresh = scan(&ScanOptions {
                since: Some(0),
                ..home.w.scan_options()
            })
            .unwrap();
            assert!(timeless(next) == timeless(fresh), "{listed}");
        }
    }

    #[test]
    fn a_rollout_archived_after_discovery_reads_and_slices_the_same() {
        for archive_exists in [false, true] {
            let home = Home::new(archive_exists);
            let (discovery, snapshot) = home.snapshot();
            let read = records(&snapshot).unwrap();
            let sliced = slice(&discovery, &home.rollout).unwrap();
            assert_eq!((read.len(), sliced.len()), (8, 3));
            home.archive();
            assert_eq!(records(&snapshot).unwrap(), read);
            assert_eq!(slice(&discovery, &home.rollout).unwrap(), sliced);
            // Lines appended since are outside the snapshot, wherever the file is.
            let mut text = std::fs::read_to_string(home.archive.join(NAME)).unwrap();
            text.push_str("{\"type\":\"later\"}\n");
            std::fs::write(home.archive.join(NAME), text).unwrap();
            assert_eq!(records(&snapshot).unwrap(), read);
        }
    }

    // Linking the directory needs a privilege on Windows.
    #[cfg(unix)]
    #[test]
    fn homes_sharing_linked_sessions_each_follow_their_own_archive() {
        for second in [false, true] {
            let mut home = Home::new(false);
            let other = home.w.home.join(".codex-other");
            std::fs::create_dir_all(&other).unwrap();
            // The first home's sessions are themselves a link out of it.
            let store = home.w.home.join("store");
            std::fs::rename(home.w.codex.join("sessions"), &store).unwrap();
            for root in [&home.w.codex, &other] {
                std::os::unix::fs::symlink(&store, root.join("sessions")).unwrap();
            }
            home.rollout = store.join("2026/11/01").join(NAME);
            if second {
                home.archive = other.join("archived_sessions");
            }
            let (discovery, snapshot) = home.snapshot();
            assert_eq!((snapshot.profiles.len(), snapshot.archives.len()), (2, 2));
            let read = records(&snapshot).unwrap();
            let sliced = slice(&discovery, &home.rollout).unwrap();
            home.archive();
            assert_eq!(records(&snapshot).unwrap(), read);
            assert_eq!(slice(&discovery, &home.rollout).unwrap(), sliced);
        }
    }

    #[test]
    fn a_rollout_gone_replaced_or_truncated_after_discovery_fails() {
        const GONE: &str = "cannot open snapshotted transcript";
        const CHANGED: &str = "transcript changed identity or shrank after snapshot";
        type Change = fn(&Home, &mut Snapshot);
        let cases: [(&str, Change); 4] = [
            (GONE, |home, _| std::fs::remove_file(&home.rollout).unwrap()),
            (CHANGED, |home, _| {
                // Copied while the original exists, so the copy is another file.
                std::fs::copy(&home.rollout, home.archive.join(NAME)).unwrap();
                std::fs::remove_file(&home.rollout).unwrap();
            }),
            (CHANGED, |home, snapshot| {
                home.archive();
                let file = std::fs::File::options()
                    .write(true)
                    .open(home.archive.join(NAME))
                    .unwrap();
                file.set_len(snapshot.bytes - 1).unwrap();
            }),
            // An identity discovery couldn't record matches no archived file.
            (GONE, |home, snapshot| {
                home.archive();
                (snapshot.device, snapshot.inode) = (0, 0);
            }),
        ];
        for (index, (message, change)) in cases.into_iter().enumerate() {
            let home = Home::new(true);
            let (mut discovery, mut snapshot) = home.snapshot();
            change(&home, &mut snapshot);
            let error = records(&snapshot).unwrap_err();
            assert_eq!(error.message, message, "case {index}");
            assert_eq!(&*error.location.unwrap().file, snapshot.file);
            for s in &mut discovery.snapshots {
                if s.file == snapshot.file {
                    *s = snapshot.clone();
                }
            }
            let error = slice(&discovery, &home.rollout).unwrap_err().message;
            let sliced = if message == GONE {
                error.starts_with("cannot read ")
            } else {
                error.contains("changed while it was read")
            };
            assert!(sliced, "case {index}: {error}");
        }
    }

    #[test]
    fn a_listed_transcript_no_codex_archive_holds_fails_discovery() {
        const FAILED: &str = "cannot snapshot selected history";
        let home = Home::new(true);
        let deleted = home.during(
            "01",
            |rollout, _| std::fs::remove_file(rollout).unwrap(),
            |o| discover(&o.discovery).unwrap_err(),
        );
        assert_eq!(deleted.message, FAILED);
        assert_eq!(&*deleted.location.unwrap().file, native_path(&home.rollout));
        // Claude Code archives nothing, so a directory by that name there is not followed.
        let mut home = Home::new(true);
        home.rollout = home.w.claude.join("projects/project").join(NAME);
        put(&home.rollout, "{}\n", 0);
        home.archive = home.w.claude.join("archived_sessions");
        let claude = home.during("project", archive, |o| discover(&o.discovery).unwrap_err());
        assert_eq!(claude.message, FAILED);
    }
}
