use super::*;
use crate::model::CacheContext;
use crate::test_support::{
    ClaudeUsage, claude_usage, make_event, make_profile, make_request, make_ttl_check, prices,
};

const HOUR: Millis = 60 * MINUTE;

fn scan(profile: Profile, requests: Vec<Request>) -> Scan {
    let cache_context = requests
        .iter()
        .find(|r| message(r).next().is_some())
        .map(|source| {
            let mut before = source.clone();
            before.id = "ping-size-before".into();
            before.session = "ping-size".into();
            before.time = -2 * MINUTE;
            before.end_time = before.time;
            let cache = match source.harness {
                Harness::Claude => Cache::Claude(Ttl::OneHour),
                Harness::Codex => Cache::Codex,
                Harness::OpenCode | Harness::Antigravity => {
                    unreachable!("tests replay no OpenCode or Antigravity request")
                }
            };
            before.parts = vec![BillingPart {
                usage: cache.usage(19_000, 1000, 0, 500),
                ..source.parts[0].clone()
            }];
            let mut after = before.clone();
            after.id = "ping-size-after".into();
            after.time = -MINUTE;
            after.end_time = after.time;
            after.parts[0].usage = cache.usage(20_000, 1500, 0, 500);
            CacheContext {
                requests: vec![before, after],
                ..CacheContext::default()
            }
        })
        .unwrap_or_default();
    Scan {
        since: Some(0),
        profiles: vec![profile],
        requests,
        cache_context,
        ..Default::default()
    }
}

fn one_hour() -> Profile {
    let mut profile = make_profile("profile", "root");
    profile.ttl.main.value = Some(Ttl::OneHour);
    profile
}

/// A main request with a large cold prefix; replay may warm it with an earlier turn.
fn turn(session: &str, time: Millis) -> Request {
    let mut r = make_request();
    r.id = format!("{session}:{time}").into();
    r.session = session.into();
    r.time = time;
    r.end_time = time;
    r.parts[0].usage = claude_usage(ClaudeUsage {
        read: 0,
        write: 101_000,
        output: 500,
        ttl: Ttl::OneHour,
        input: 0,
    });
    r
}

fn warm_turn(session: &str, time: Millis) -> Request {
    let mut r = turn(session, time);
    r.parts[0].usage = Cache::Claude(Ttl::OneHour).usage(100_000, 1000, 0, 500);
    r
}

fn run(scan: &Scan, now: Millis) -> KeepaliveCheck {
    run_with(scan, &[], now)
}

/// The only check, with `idle` as the idle-compaction alternative.
fn run_with(scan: &Scan, idle: &[IdleCheck], now: Millis) -> KeepaliveCheck {
    let idle: Vec<_> = idle.iter().collect();
    let mut checks = keepalive_checks(&KeepaliveOptions {
        scan,
        catalog: &prices(),
        ttls: &[],
        idle: &idle,
        windows: &[],
        summaries: &[],
        estimates: &IndexMap::default(),
        since: scan.since,
        now,
    });
    assert_eq!(checks.len(), 1);
    checks.remove(0)
}

/// `scan`'s idle-compaction checks until `now`, with no other recommendation applied.
fn idle_for(scan: &Scan, now: Millis) -> Vec<IdleCheck> {
    crate::idle::idle_checks(&crate::idle::IdleOptions {
        scan,
        catalog: &prices(),
        summaries: &[],
        estimates: &IndexMap::default(),
        ttls: &[],
        windows: &[],
        since: scan.since,
        now,
    })
}

#[test]
fn a_rescued_return_beats_leaving_the_session_idle() {
    let scan = scan(one_hour(), vec![turn("a", 0), turn("a", 2 * HOUR)]);
    let check = run(&scan, 3 * HOUR);
    assert_eq!(check.interval_ms, Some(50 * MINUTE));
    assert_eq!((check.returns, check.finals, check.unpriced), (1, 1, 0));
    // Two pings at 50m and 1h40m keep the cache warm until 2h40m.
    assert_eq!(check.scenarios.len(), 2);
    let s = &check.scenarios[1];
    assert_eq!(
        (s.cap_ms, s.pings, s.final_pings, s.rescued),
        (100 * MINUTE, 2, 2, 1)
    );
    assert!(s.savings_usd > 0.0 && s.closed_savings_usd > s.savings_usd);
    assert_eq!(check.base.action, Action::Advisory);
    assert_eq!(
        check.base.recommended.as_deref(),
        Some("every 50m for up to 1h 40m")
    );
    assert_eq!(check.base.savings_usd, Some(s.savings_usd));
}

#[test]
fn sessions_that_never_return_make_pings_lose() {
    let mut requests = vec![turn("a", 0), turn("a", 2 * HOUR)];
    requests.extend((0..20).map(|i| turn(&format!("gone{i}"), i * MINUTE)));
    let check = run(&scan(one_hour(), requests), 3 * HOUR);
    assert_eq!(check.finals, 21);
    assert!(check.margin_usd.unwrap() < 0.0);
    assert_eq!(check.base.action, Action::Advisory);
    assert_eq!(check.base.current, None);
    assert_eq!(check.base.recommended.as_deref(), Some("off"));
    assert!(check.base.break_even.unwrap().contains("close within"));
}

#[test]
fn gaps_inside_the_lifetime_have_nothing_to_rescue() {
    let requests = vec![turn("a", 0), turn("a", 55 * MINUTE), turn("a", 70 * MINUTE)];
    let check = run(&scan(one_hour(), requests), 2 * HOUR);
    // The 55m gap still pays one unneeded ping; no cap rescues anything.
    assert_eq!((check.returns, check.finals), (1, 1));
    assert_eq!(check.scenarios.len(), 1);
    assert!(check.margin_usd.unwrap() < 0.0);
    assert_eq!(check.scenarios[0].rescued, 0);
    assert_eq!(check.base.action, Action::Advisory);
    assert_eq!(check.base.current, None);
}

#[test]
fn an_unknown_lifetime_is_not_priced() {
    let mut profile = one_hour();
    profile.ttl.main.value = None;
    let mut request = turn("a", 0);
    request.parts[0].usage.write1h = None;
    let check = run(&scan(profile, vec![request]), HOUR);
    assert_eq!(check.lifetime_ms, None);
    assert_eq!(check.base.action, Action::Advisory);
    assert_eq!(check.base.recommended, None);
}

#[test]
fn an_unknown_lifetime_applies_only_a_change_recommendation() {
    let mut profile = one_hour();
    profile.ttl.main.value = None;
    let request = turn("a", 0);
    let lifetime = |action| {
        let check = make_ttl_check(&profile.id, Bucket::Main, action, Ttl::FiveMinutes);
        claude_lifetime(&profile, &[&check], &[&request]).unwrap()
    };
    assert_eq!(
        lifetime(Action::Change).ms,
        ttl_milliseconds(Ttl::FiveMinutes)
    );
    // An unsupported client's Advisory recommendation falls back to the recorded 1h write.
    let advisory = lifetime(Action::Advisory);
    assert_eq!(advisory.ms, ttl_milliseconds(Ttl::OneHour));
    assert!(advisory.reason.contains("latest recorded cache write"));
}

#[test]
fn codex_tiers_price_only_documented_lifetimes() {
    let mut profile = make_profile("profile", "root");
    profile.harness = Harness::Codex;
    let codex = |model: &str, session: &str, time: Millis| {
        let mut r = turn(session, time);
        r.harness = Harness::Codex;
        r.api = crate::model::Api::Responses;
        r.provider = Some("openai".into());
        r.model = Some(model.into());
        let part = &mut r.parts[0];
        part.model = Some(model.into());
        part.speed = None;
        part.geo = None;
        part.usage.write5m = None;
        part.usage.write1h = None;
        part.usage.write30m = part.usage.write;
        part.usage.write12h = Some(0);
        r
    };
    let requests = vec![
        codex("gpt-6.1-sol", "a", 0),
        codex("gpt-6.1-sol", "a", HOUR),
        codex("gpt-5.4", "b", 0),
    ];
    let mut conditional = requests[..2].to_vec();
    conditional[0].parts[0].tier = None;
    conditional[1].parts[0].tier = Some("priority".into());
    let conditional = run(&scan(profile.clone(), conditional), 2 * HOUR);
    assert_eq!(conditional.unpriced, 0);
    assert!(!conditional.scenarios.is_empty());
    assert_eq!(conditional.base.recommended, None);
    assert_eq!(conditional.base.savings_usd, None);
    assert_eq!(conditional.margin_usd, None);
    assert_eq!(conditional.base.break_even, None);
    assert!(
        conditional
            .base
            .uncertainty
            .iter()
            .any(|s| s == crate::prices::TIER_SENSITIVITY)
    );
    // A Claude session that records no tier is priced at standard and says so.
    let mut tierless = vec![turn("d", 0), turn("d", HOUR)];
    for r in &mut tierless {
        r.parts[0].tier = None;
    }
    let tierless = run(&scan(make_profile("profile", "root"), tierless), 2 * HOUR);
    assert!(tierless.base.recommended.is_some());
    assert!(
        tierless
            .base
            .assumptions
            .iter()
            .any(|s| s == STANDARD_ASSUMED)
    );
    assert!(
        tierless
            .base
            .uncertainty
            .iter()
            .any(|s| s == crate::prices::STANDARD_ASSUMED)
    );
    assert!(
        !conditional
            .base
            .uncertainty
            .iter()
            .any(|s| s == crate::prices::STANDARD_ASSUMED)
    );
    // A session that never comes back only pays for its pings, at any tier.
    let mut lone = codex("gpt-6.1-sol", "c", 0);
    lone.parts[0].tier = None;
    let lone = run(&scan(profile.clone(), vec![lone]), 2 * HOUR);
    assert_eq!(lone.base.recommended.as_deref(), Some("off"));
    assert!(
        lone.base
            .assumptions
            .iter()
            .any(|s| s == crate::prices::TIER_SIGNS)
    );
    let check = run(&scan(profile, requests), 2 * HOUR);
    assert_eq!(check.lifetime_ms, Some(30 * MINUTE));
    assert_eq!(check.interval_ms, Some(25 * MINUTE));
    assert_eq!((check.returns, check.finals, check.unpriced), (1, 2, 1));
    assert_eq!(check.idle_compaction_savings, None);
    // Pings at 25m and 50m keep the cache warm past the 1h return.
    assert_eq!(check.scenarios[1].cap_ms, 50 * MINUTE);

    // A measured 12h write remains warm for a two-hour return. Pings use 30m,
    // preserve that long coverage, and cannot claim a rewrite rescue.
    let long = |time| {
        let mut r = codex("gpt-6.1-sol", "long", time);
        r.parts[0].usage.write30m = Some(0);
        r.parts[0].usage.write12h = r.parts[0].usage.write;
        r
    };
    let mut profile = make_profile("profile", "root");
    profile.harness = Harness::Codex;
    let long = run(&scan(profile, vec![long(0), long(2 * HOUR)]), 3 * HOUR);
    assert_eq!(long.unpriced, 0);
    assert!(
        long.scenarios
            .iter()
            .all(|s| s.rescued == 0 && s.avoided_usd < 0.0)
    );
}

/// The keepalive line and its evidence, which only details show.
fn line(scan: Scan, now: Millis) -> String {
    let report = crate::replay::analyze(crate::replay::AnalyzeOptions {
        scan,
        catalog: &prices(),
        since: None,
        now,
        max_cost_per_use_usd: 1.0,
        reading: None,
    })
    .unwrap();
    let text = crate::report::rendered(
        &report,
        crate::report::ReportOptions {
            width: None,
            color: false,
            unicode: false,
            details: true,
            host: None,
        },
    );
    let line = crate::test_support::report_line(&text, "Keepalive pings");
    format!("{}: {}", line.head, line.evidence)
}

#[test]
fn the_report_prices_each_verdict_in_one_line() {
    // A return after 30m makes the TTL check keep 1h, which the pings then follow.
    let session = || {
        vec![
            warm_turn("a", 0),
            warm_turn("a", 30 * MINUTE),
            turn("a", 150 * MINUTE),
        ]
    };
    let win = line(scan(one_hour(), session()), 30 * DAY);
    assert!(
        win.starts_with(
            "Keepalive pings unknown: Pinging idle sessions every 50m for up to 1h 40m would save $"
        ),
        "{win}"
    );
    assert!(win.ends_with("but a /loop task pings on a fixed schedule with no idle cap, and stops only when cancelled or after seven days."), "{win}");
    let mut requests = session();
    requests.extend((0..20).map(|i| warm_turn(&format!("gone{i}"), i * MINUTE)));
    let lose = line(scan(one_hour(), requests), 30 * DAY);
    assert!(
        lose.starts_with("Keepalive pings unknown: Pinging idle sessions every 50m would cost $"),
        "{lose}"
    );
    assert!(lose.ends_with("more than leaving them idle."), "{lose}");
    // With 5m recommended, pings must come every 4m 10s.
    let short = line(
        scan(one_hour(), vec![turn("a", 0), turn("a", 2 * HOUR)]),
        30 * DAY,
    );
    assert!(short.contains("every 4m 10s"), "{short}");
}

#[test]
fn no_ping_rescues_a_return_after_a_model_switch() {
    let mut switched = turn("a", 2 * HOUR);
    switched.parts[0].model = Some("claude-haiku-5-5".into());
    let check = run(&scan(one_hour(), vec![turn("a", 0), switched]), 3 * HOUR);
    assert_eq!((check.returns, check.unpriced), (1, 0));
    assert!(check.scenarios.iter().all(|s| s.rescued == 0));
}

#[test]
fn ping_turns_cost_every_later_read_and_unrescued_returns() {
    let rescued = |extra: Vec<Request>| {
        let mut requests = vec![turn("a", 0), turn("a", 2 * HOUR)];
        requests.extend(extra);
        run(&scan(one_hour(), requests), 3 * HOUR).scenarios[1].avoided_usd
    };
    let alone = rescued(vec![]);
    // Two later requests read the two pings' turns again.
    let later = rescued(vec![
        turn("a", 2 * HOUR + MINUTE),
        turn("a", 2 * HOUR + 2 * MINUTE),
    ]);
    // A 55m gap sends one ping but was warm anyway, so it only reads that ping's turn.
    let warm = rescued(vec![turn("b", 0), turn("b", 55 * MINUTE)]);
    assert!(later < alone && warm < alone, "{alone} {later} {warm}");
}

#[test]
fn an_unpriced_return_past_the_cache_keeps_the_verdict_open() {
    let mut unpriced = turn("a", 2 * HOUR);
    unpriced.parts[0].usage.input = None;
    let check = run(&scan(one_hour(), vec![turn("a", 0), unpriced]), 3 * HOUR);
    // Its own final period cannot be priced either.
    assert_eq!(check.unpriced, 2);
    assert!(check.scenarios.is_empty());
    assert_eq!(check.base.action, Action::Advisory);
    assert_eq!(check.base.recommended, None);
}

fn boundary(session: &str, time: Millis, post: Option<i64>) -> StructuralEvent {
    let id = format!("boundary:{session}:{time}");
    let mut e = make_event(&id, session, time, EventKind::Compaction);
    e.session = "other-alias".into();
    e.post_tokens = post;
    e
}

/// Run a complete session with an explicit window and cap, using public fixture prices.
fn replay(requests: Vec<Request>, events: Vec<StructuralEvent>, cap: u64) -> (Run, Run) {
    let profile = one_hour();
    let scan = scan(profile.clone(), requests);
    let catalog = prices();
    let estimates = IndexMap::default();
    let options = KeepaliveOptions {
        scan: &scan,
        catalog: &catalog,
        ttls: &[],
        windows: &[],
        summaries: &[],
        estimates: &estimates,
        idle: &[],
        since: None,
        now: 30 * DAY,
    };
    let requests: Vec<_> = scan.requests.iter().collect();
    let events: Vec<_> = events.iter().collect();
    let samples = compaction_samples(&catalog, &requests, &events, &[], &[]);
    let mut window_events = WindowEvents::new(events.iter().copied());
    window_events.suppress_idle(0);
    let lifetime = Lifetime {
        ms: HOUR,
        cache: Cache::Claude(Ttl::OneHour),
        reason: "test".into(),
    };
    let replayer = Replayer {
        options: &options,
        samples: &samples,
        events: &window_events,
        lifetime: &lifetime,
        interval: 50 * MINUTE,
        new: 1000,
        output: 500,
        since: 0,
    };
    let session = Session {
        main: requests
            .iter()
            .copied()
            .filter(|r| message(r).next().is_some())
            .collect(),
        requests,
        events,
        windows: vec![],
        ttls: PerBucket {
            main: Some(Ttl::OneHour),
            subagent: Some(Ttl::FiveMinutes),
        },
    };
    let timeline = replayer.prepare(&session, &HashMap::default()).unwrap();
    (
        replayer.run(&session, &timeline, &[0]).unwrap(),
        replayer.run(&session, &timeline, &[cap]).unwrap(),
    )
}

fn near(actual: Usd, expected: f64) {
    let actual = actual.to_f64();
    assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
}

#[test]
fn observed_cache_hits_do_not_become_hypothetical_ping_rescues() {
    let requests = vec![turn("a", 0), warm_turn("a", 2 * HOUR)];
    let (baseline, _) = replay(requests.clone(), vec![], 2);
    assert_eq!(baseline.reads["a:7200000"], 100_000);
    let expected: f64 = requests
        .iter()
        .flat_map(|r| {
            r.parts
                .iter()
                .map(|p| price_part(&prices(), r, p).total_usd.unwrap().to_f64())
        })
        .sum();
    near(baseline.recorded, expected);
    let check = run(&scan(one_hour(), requests), 3 * HOUR);
    assert_eq!(check.unpriced, 0);
    assert!(check.scenarios.iter().all(|s| s.rescued == 0));
}

#[test]
fn all_read_returns_do_not_inherit_long_warmth_under_a_short_policy() {
    let mut profile = one_hour();
    profile.ttl.main.value = Some(Ttl::FiveMinutes);
    let mut returned = warm_turn("a", 30 * MINUTE);
    returned.parts[0].usage = Cache::Claude(Ttl::OneHour).usage(101_000, 0, 0, 500);
    let check = run(&scan(profile, vec![turn("a", 0), returned]), HOUR);
    assert_eq!(check.lifetime_ms, Some(5 * MINUTE));
    assert_eq!(check.unpriced, 0);
    assert!(check.scenarios.iter().any(|s| s.rescued == 1));
}

#[test]
fn removing_an_idle_summary_keeps_its_message_and_advisor_work() {
    let mut mixed = turn("a", 55 * MINUTE);
    let mut summary = mixed.parts[0].clone();
    summary.kind = PartKind::Compaction;
    let mut advisor = mixed.parts[0].clone();
    advisor.kind = PartKind::Advisor;
    mixed.parts.extend([summary, advisor.clone()]);
    let mut idle = boundary("a", HOUR, Some(20_000));
    idle.idle_attribution = IdleAttribution::Notice;
    idle.pre_tokens = Some(101_000);
    idle.request = Some(mixed.id.clone());
    let mut returned = turn("a", 2 * HOUR);
    returned.parts[0].usage = Cache::Claude(Ttl::OneHour).usage(0, 21_000, 0, 500);
    let (base, pinged) = replay(
        vec![turn("a", 0), mixed.clone(), returned.clone()],
        vec![idle.clone()],
        2,
    );
    assert!(base.reads.contains_key(&mixed.id));
    assert!(pinged.reads.contains_key(&mixed.id));
    mixed.parts.pop();
    let advisor_cost = price_part(&prices(), &mixed, &advisor)
        .total_usd
        .unwrap()
        .to_f64();
    let (without_base, without_pinged) = replay(vec![turn("a", 0), mixed, returned], vec![idle], 2);
    near(base.recorded - without_base.recorded, advisor_cost);
    near(pinged.recorded - without_pinged.recorded, advisor_cost);
}

#[test]
fn later_periods_read_the_accumulated_ping_context() {
    let (_, run) = replay(
        vec![turn("a", 0), turn("a", 2 * HOUR), turn("a", 4 * HOUR)],
        vec![],
        2,
    );
    assert_eq!(run.pings.len(), 4);
    // The second gap's two pings read the preceding gap's 2,000 added tokens.
    near(run.pings[2] - run.pings[0], 3000.0 * 0.2 / 1e6);
    near(run.pings[3] - run.pings[1], 3000.0 * 0.2 / 1e6);
    assert_eq!(run.reads["a:14400000"], 107_000);
}

#[test]
fn each_later_request_uses_its_actual_model_speed_geography_and_tier() {
    for (model, speed) in [
        ("claude-haiku-5-5", "standard"),
        ("claude-opus-5-5", "fast"),
    ] {
        let mut later = turn("a", 2 * HOUR + MINUTE);
        later.parts[0].model = Some(model.into());
        later.parts[0].speed = Some(speed.into());
        later.parts[0].geo = Some("us".into());
        let original = later.clone();
        let (base, pinged) = replay(vec![turn("a", 0), turn("a", 2 * HOUR), later], vec![], 2);
        let (short_base, short_pinged) = replay(vec![turn("a", 0), turn("a", 2 * HOUR)], vec![], 2);
        let mut expected = original.parts[0].clone();
        expected.usage = Cache::Claude(Ttl::OneHour).usage(0, 104_000, 0, 500);
        let mut before = original.parts[0].clone();
        before.usage = Cache::Claude(Ttl::OneHour).usage(0, 101_000, 0, 500);
        let cost = |p: &BillingPart| {
            price_part(&prices(), &original, p)
                .total_usd
                .unwrap()
                .to_f64()
        };
        near(
            (pinged.recorded - base.recorded) - (short_pinged.recorded - short_base.recorded),
            cost(&expected) - cost(&before),
        );
        assert_eq!(pinged.reads[&original.id], 0);
    }
}

#[test]
fn only_pre_boundary_pings_are_replaced_and_post_boundary_pings_warm_the_return() {
    let mut returned = turn("a", 2 * HOUR);
    returned.parts[0].usage = claude_usage(ClaudeUsage {
        read: 20_000,
        ..ClaudeUsage::default()
    });
    let (baseline, pinged) = replay(
        vec![turn("a", 0), returned],
        vec![boundary("a", HOUR, Some(20_000))],
        2,
    );
    // The 50m ping is replaced at 1h. The 1h40m ping writes the new 20k prefix,
    // and its 1k turn remains present at 2h and in the final period.
    assert_eq!(baseline.reads["a:7200000"], 20_000);
    assert_eq!(pinged.reads["a:7200000"], 21_000);
    let mut r = turn("a", 100 * MINUTE);
    r.parts[0].usage = Cache::Claude(Ttl::OneHour).usage(0, 21_000, 0, 500);
    near(
        pinged.pings[1],
        price_part(&prices(), &r, &r.parts[0])
            .total_usd
            .unwrap()
            .to_f64(),
    );
    let mut compacted = scan(one_hour(), vec![turn("a", 0), turn("a", 2 * HOUR)]);
    compacted.events = vec![boundary("a", HOUR, None)];
    let check = run(&compacted, 3 * HOUR);
    assert_eq!(check.unpriced, 2);
    assert!(check.scenarios.is_empty());
}

#[test]
fn added_context_reprices_the_whole_later_request_at_its_context_tier() {
    let mut a = turn("a", 0);
    a.parts[0].model = Some("claude-haiku-5-5".into());
    a.parts[0].usage = claude_usage(ClaudeUsage {
        read: 98_000,
        write: 1000,
        output: 500,
        ttl: Ttl::OneHour,
        input: 0,
    });
    let mut b = a.clone();
    b.id = "return".into();
    b.time = 2 * HOUR;
    b.end_time = b.time;
    b.parts[0].usage = Cache::Claude(Ttl::OneHour).usage(0, 99_000, 0, 500);
    let (base, pinged) = replay(vec![a, b.clone()], vec![], 2);
    let mut expected = b.parts[0].clone();
    expected.usage = Cache::Claude(Ttl::OneHour).usage(102_000, 0, 0, 500);
    let mut before = b.parts[0].clone();
    before.usage = Cache::Claude(Ttl::OneHour).usage(0, 99_000, 0, 500);
    near(
        pinged.recorded - base.recorded,
        price_part(&prices(), &b, &expected)
            .total_usd
            .unwrap()
            .to_f64()
            - price_part(&prices(), &b, &before)
                .total_usd
                .unwrap()
                .to_f64(),
    );
}

#[test]
fn recorded_idle_compaction_is_removed_from_both_no_ping_and_ping_paths() {
    let mut returned = turn("a", 2 * HOUR);
    returned.parts[0].usage = claude_usage(ClaudeUsage {
        read: 20_000,
        write: 1000,
        ttl: Ttl::OneHour,
        output: 500,
        input: 0,
    });
    let mut idle = boundary("a", HOUR, Some(20_000));
    idle.idle_attribution = IdleAttribution::Notice;
    idle.pre_tokens = Some(101_000);
    let (base, pinged) = replay(vec![turn("a", 0), returned], vec![idle], 2);
    assert_eq!(base.reads["a:7200000"], 0);
    assert_eq!(pinged.reads["a:7200000"], 103_500);
    assert!(base.recorded > pinged.recorded);
}

#[test]
fn ping_and_idle_alternatives_apply_the_same_recommended_window_and_samples() {
    let mut profile = one_hour();
    profile.compaction =
        crate::controls::compaction_controls(&crate::controls::CompactionSources {
            harness: Harness::Claude,
            user: &serde_json::from_value(serde_json::json!({"autoCompactWindow": 400_000}))
                .unwrap(),
            managed: &serde_json::Map::new(),
            env: &crate::controls::Env::default(),
            file: "settings.json",
            managed_file: "managed.json",
            scopes: None,
        })
        .unwrap();
    let mut summary = turn("sample", MINUTE);
    summary.id = "summary".into();
    summary.agent = Agent::Subagent;
    summary.parts[0].kind = PartKind::Compaction;
    summary.parts[0].usage = claude_usage(ClaudeUsage {
        read: 300_000,
        write: 0,
        output: 2000,
        ttl: Ttl::FiveMinutes,
        input: 0,
    });
    let mut sample = turn("sample", 3 * MINUTE);
    sample.parts[0].usage = claude_usage(ClaudeUsage {
        read: 0,
        write: 20_000,
        output: 500,
        ttl: Ttl::OneHour,
        input: 0,
    });
    let mut event = boundary("sample", 2 * MINUTE, Some(2000));
    event.model = Some("claude-opus-5-5".into());
    event.request = Some("summary".into());
    event.pre_tokens = Some(300_000);
    let target = |time: Millis, prefix: i64| {
        let mut r = turn("target", time);
        r.parts[0].usage = claude_usage(ClaudeUsage {
            read: if time == 220 * MINUTE {
                0
            } else {
                prefix - 1000
            },
            write: if time == 220 * MINUTE { prefix } else { 1000 },
            output: 500,
            ttl: Ttl::OneHour,
            input: 0,
        });
        r
    };
    let mut scan = scan(
        profile,
        vec![
            summary,
            sample,
            target(100 * MINUTE, 150_000),
            target(220 * MINUTE, 151_000),
            target(221 * MINUTE, 152_000),
        ],
    );
    scan.events = vec![event];
    let catalog = prices();
    let summaries = crate::replay::compaction_charges(&mut scan, &catalog);
    let estimates = IndexMap::default();
    let since = Some(100 * MINUTE);
    let windows = crate::compaction::compaction_checks(&crate::compaction::CompactionOptions {
        scan: &scan,
        catalog: &catalog,
        summaries: &summaries,
        estimates: &estimates,
        ttls: &[],
        since,
        now: 30 * DAY,
    });
    let recommended = windows[0].base.recommended.unwrap();
    assert!(recommended < 400_000);
    assert_eq!(windows[0].base.action, Action::Change);
    let refs: Vec<_> = windows.iter().collect();
    let idle = crate::idle::idle_checks(&crate::idle::IdleOptions {
        scan: &scan,
        catalog: &catalog,
        summaries: &summaries,
        estimates: &estimates,
        ttls: &[],
        windows: &refs,
        since,
        now: 30 * DAY,
    });
    let idle_refs: Vec<_> = idle.iter().collect();
    assert!(idle.iter().all(|c| {
        c.after_recommendations
            .windows
            .iter()
            .all(|w| w.value == Some(recommended))
    }));
    let options = KeepaliveOptions {
        scan: &scan,
        catalog: &catalog,
        ttls: &[],
        windows: &refs,
        summaries: &summaries,
        estimates: &estimates,
        idle: &idle_refs,
        since,
        now: 30 * DAY,
    };
    let smaller = keepalive_checks(&options).remove(0);
    assert_eq!(smaller.unpriced, 0);
    let original = keepalive_checks(&KeepaliveOptions {
        windows: &[],
        ..options
    })
    .remove(0);
    assert_eq!(original.unpriced, 0);
    assert!(smaller.scenarios[1].avoided_usd < original.scenarios[1].avoided_usd);
}

#[test]
fn a_temporary_model_switch_preserves_the_earlier_cohorts_warm_cache() {
    let mut other = turn("a", 110 * MINUTE);
    other.parts[0].model = Some("claude-haiku-5-5".into());
    let (base, pinged) = replay(
        vec![turn("a", 0), other, turn("a", 159 * MINUTE)],
        vec![],
        2,
    );
    assert_eq!(base.reads["a:9540000"], 0);
    assert_eq!(pinged.reads["a:9540000"], 104_000);
}

#[test]
fn cold_cache_rewrites_are_not_new_ping_input() {
    let requests = (0..4)
        .map(|i| {
            let mut r = turn("a", i * 2 * HOUR);
            r.parts[0].usage = claude_usage(ClaudeUsage {
                read: 0,
                write: 100_000 + i * 1500,
                output: 500,
                ttl: Ttl::OneHour,
                input: 0,
            });
            r
        })
        .collect();
    let mut scan = scan(one_hour(), requests);
    scan.cache_context.requests.clear();
    assert_eq!(run(&scan, 8 * HOUR).ping_input_tokens, Some(1000));
    scan.requests.truncate(1);
    let check = run(&scan, 8 * HOUR);
    assert_eq!(check.ping_input_tokens, None);
    assert_eq!(check.base.recommended, None);
}

#[test]
fn a_main_ttl_projects_set_differently_leaves_the_lifetime_unknown() {
    let mut profile = one_hour();
    profile.ttl.main.varies = true;
    // The latest write is 1h, but it is one project's TTL, not the profile's.
    let check = run(&scan(profile, vec![turn("a", 0)]), HOUR);
    assert_eq!(check.lifetime_ms, None);
    assert_eq!(check.base.recommended, None);
    assert!(check.base.assumptions[0].contains("projects set the main TTL differently"));
}

#[test]
fn an_idle_saving_priced_at_an_assumed_standard_tier_says_so() {
    let scan = scan(one_hour(), vec![turn("a", 0), turn("a", 2 * HOUR)]);
    let mut idle = idle_for(&scan, 3 * HOUR);
    let scenario = &mut idle[0].after_recommendations;
    scenario.applicable = true;
    scenario.coverage.left_out = 0;
    scenario.delta = Some(Estimate {
        usd: -1.0,
        margin: None,
    });
    let assumed = |idle: &[IdleCheck]| {
        run_with(&scan, idle, 3 * HOUR)
            .base
            .uncertainty
            .iter()
            .any(|s| s == crate::prices::STANDARD_ASSUMED)
    };
    assert!(!assumed(&idle));
    idle[0]
        .after_recommendations
        .adjustment
        .on
        .assumptions
        .push(crate::prices::STANDARD_ITERATION.into());
    assert!(assumed(&idle));
    // A saving that does not count toward the verdict brings no assumption.
    idle[0].after_recommendations.delta = Some(Estimate {
        usd: 1.0,
        margin: None,
    });
    assert!(!assumed(&idle));
}

#[test]
fn an_idle_alternative_with_left_out_sessions_leaves_the_winner_open() {
    let scan = scan(one_hour(), vec![turn("a", 0), turn("a", 2 * HOUR)]);
    let mut idle = idle_for(&scan, 3 * HOUR);
    idle[0].after_recommendations.coverage.left_out = 1;
    let check = run_with(&scan, &idle, 3 * HOUR);
    assert_eq!(check.idle_compaction_savings, None);
    assert_eq!(check.base.recommended, None);
    assert!(check.base.uncertainty.iter().any(|s| s == KEEPALIVE_SPLIT));
    // An idle policy that does not apply offers no alternative to split.
    idle[0].after_recommendations.applicable = false;
    let check = run_with(&scan, &idle, 3 * HOUR);
    assert!(check.base.uncertainty.iter().all(|s| s != KEEPALIVE_SPLIT));
    assert_eq!(check.idle_compaction_savings.map(|e| e.usd), Some(0.0));
}

#[test]
fn an_unpriced_applicable_idle_policy_remains_an_unknown_alternative() {
    let mut scan = scan(one_hour(), vec![turn("a", 0), turn("a", 2 * HOUR)]);
    for r in &mut scan.requests {
        r.client = Some("cli".into());
        r.source = Some("repl_main_thread".into());
        r.parts[0].usage.read = Some(300_000);
        r.parts[0].usage.input = Some(301_000);
        r.parts[0].usage.write = Some(1000);
        r.parts[0].usage.write1h = Some(1000);
    }
    let idle = idle_for(&scan, 3 * HOUR);
    assert!(idle[0].after_recommendations.applicable);
    assert_eq!(idle[0].after_recommendations.delta, None);
    let check = run_with(&scan, &idle, 3 * HOUR);
    assert_eq!(check.unpriced, 0);
    assert!(!check.scenarios.is_empty());
    assert_eq!(check.idle_compaction_savings, None);
    assert_eq!(check.margin_usd, None);
    assert_eq!(check.base.recommended, None);
    assert!(
        check
            .base
            .uncertainty
            .iter()
            .any(|s| s.contains("idle-compaction alternative is unpriced"))
    );
}

#[test]
fn carried_context_uses_the_recorded_compactions_ordinary_input_rate() {
    let first = turn("a", 0);
    let mut summary = turn("a", 80 * MINUTE);
    summary.agent = Agent::Subagent;
    summary.parts[0].kind = PartKind::Compaction;
    summary.parts[0].usage = claude_usage(ClaudeUsage {
        read: 0,
        write: 0,
        input: 101_500,
        output: 500,
        ttl: Ttl::FiveMinutes,
    });
    let mut returned = turn("a", 2 * HOUR);
    returned.parts[0].usage = claude_usage(ClaudeUsage {
        read: 20_000,
        write: 1000,
        input: 0,
        output: 500,
        ttl: Ttl::OneHour,
    });
    let (_, pinged) = replay(
        vec![first.clone(), summary.clone(), returned.clone()],
        vec![boundary("a", 81 * MINUTE, Some(20_000))],
        2,
    );
    summary.parts[0].usage.input = Some(103_000);
    returned.parts[0].usage = Cache::Claude(Ttl::OneHour).usage(21_000, 1500, 0, 500);
    let expected: f64 = [&first, &summary, &returned]
        .into_iter()
        .map(|r| {
            price_part(&prices(), r, &r.parts[0])
                .total_usd
                .unwrap()
                .to_f64()
        })
        .sum();
    near(pinged.recorded, expected);
}

#[test]
fn durations_read_plainly() {
    assert_eq!(duration(50 * MINUTE), "50m");
    assert_eq!(duration(4 * MINUTE + 10_000), "4m 10s");
    assert_eq!(duration(2 * DAY + 3 * HOUR), "2d 3h");
}

#[test]
fn late_failure_drops_every_cap_before_ordered_extrapolation() {
    let mut requests = vec![turn("bad", 0), turn("bad", 2 * HOUR)];
    let missing = boundary("bad", 2 * HOUR + 75 * MINUTE, None);
    // One final ping precedes the unknown replacement. Two need its geometry.
    let (_, first) = replay(requests.clone(), vec![missing.clone()], 1);
    assert_eq!(first.finals.len(), 1);
    for i in 1..=9 {
        let name = format!("good{i}");
        requests.push(turn(&name, i * MINUTE));
        requests.push(turn(&name, (i + 1) * HOUR));
    }
    let mut scan = scan(one_hour(), requests);
    scan.events.push(missing);
    let options = KeepaliveOptions {
        scan: &scan,
        catalog: &prices(),
        ttls: &[],
        windows: &[],
        summaries: &[],
        estimates: &IndexMap::default(),
        idle: &[],
        since: scan.since,
        now: DAY,
    };
    let serial = checks(&options, 1);
    let check = &serial[0];
    assert_eq!(check.unpriced, 2);
    assert_eq!(check.scenarios[0].final_pings, 9);
    assert!(check.scenarios[0].margins.ping_cost.is_some());
    for workers in [2, 3, 7, 16] {
        assert_eq!(checks(&options, workers), serial);
    }
}

#[test]
fn long_session_shared_caps_match_independent_window_replays() {
    use crate::compaction::CompactionSample;
    let mut requests: Vec<_> = (0..512).map(|i| turn("long", i * MINUTE)).collect();
    // The trailing summary falls after the first ping. Its tier evidence
    // belongs to every cap, even the ones that stop before the summary.
    let end = requests.last().unwrap().time;
    let mut trailing = turn("long", end + 75 * MINUTE);
    trailing.parts[0].kind = PartKind::Compaction;
    trailing.parts[0].tier = None;
    requests.push(trailing);
    let scan = scan(one_hour(), requests);
    let catalog = prices();
    let options = KeepaliveOptions {
        scan: &scan,
        catalog: &catalog,
        ttls: &[],
        windows: &[],
        summaries: &[],
        estimates: &IndexMap::default(),
        idle: &[],
        since: scan.since,
        now: 30 * DAY,
    };
    let event = boundary("sample", 0, Some(2000));
    let mut summary = turn("sample", 0);
    summary.parts[0].kind = PartKind::Compaction;
    let resumed = turn("sample", MINUTE);
    let sample = CompactionSample {
        event: &event,
        request: &resumed,
        p: &resumed.parts[0],
        output: 2000,
        prefix: 20_000,
        summary_request: &summary,
        summary: &summary.parts[0],
    };
    let samples = CompactionSamples::new(&catalog, vec![sample; 32], &[]);
    let lifetime = Lifetime {
        ms: HOUR,
        cache: Cache::Claude(Ttl::OneHour),
        reason: String::new(),
    };
    let replayer = Replayer {
        options: &options,
        samples: &samples,
        events: &WindowEvents::new([]),
        lifetime: &lifetime,
        interval: 50 * MINUTE,
        new: 1000,
        output: 500,
        since: 0,
    };
    let models = [resumed.model.clone()];
    let after = boundary("long", end + 80 * MINUTE, Some(101_000));
    let session = Session {
        requests: scan.requests.iter().collect(),
        main: scan.requests[..512].iter().collect(),
        events: vec![&after],
        windows: vec![WindowSetting {
            value: Some(120_000),
            models: &models,
        }],
        ttls: PerBucket {
            main: Some(Ttl::OneHour),
            subagent: Some(Ttl::FiveMinutes),
        },
    };
    let caps = [1, 2, 3, 12, 13, 14, 20, 100, 200];
    let summaries = HashMap::default();
    let shared = replayer.compare(&session, &summaries, &caps).unwrap();
    assert_eq!(shared.len(), caps.len());
    for (c, cap) in shared.iter().zip(caps) {
        let single = replayer
            .compare(&session, &summaries, &[cap])
            .unwrap()
            .remove(0);
        assert_eq!(c.ping, single.ping);
        assert_eq!(c.avoided, single.avoided);
        assert_eq!(&c.finals[..cap as usize], &*single.finals);
        assert_eq!(c.charges.tiers, single.charges.tiers);
        assert_eq!(c.charges.assumed, single.charges.assumed);
    }
}
