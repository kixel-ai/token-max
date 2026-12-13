use super::*;

#[test]
fn direct_summaries_follow_the_latest_install() {
    let mut scan = data(4);
    let latest = scan.requests.last_mut().unwrap();
    latest.version = Some("2.1.341".into());
    let replay = report(&scan);
    let fallback = compaction(&replay);
    assert!(text(&replay, None, true).contains("pre-2.1.341"));
    assert_eq!(window(fallback, 100000).added[0].summary_tokens, 2000);
    assert!(
        fallback
            .base
            .assumptions
            .iter()
            .any(|a| a.contains("pre-2.1.341"))
    );

    let mut recent = scan.requests[0].clone();
    recent.id = "direct".into();
    recent.session = "new".into();
    recent.version = Some("2.1.341".into());
    recent.parts[1].usage.output = Some(4000);
    scan.requests.insert(1, recent);
    let mut event =
        crate::test_support::make_event("new-boundary", "new", 0, EventKind::Compaction);
    event.request = Some("direct".into());
    event.model = scan.events[0].model.clone();
    event.version = Some("2.1.341".into());
    scan.events.push(event);
    let current = check(&scan);
    let added = &window(&current, 100000).added[0];
    assert_eq!(added.summary_tokens, 4000);
    assert_eq!(added.basis.len(), 1);
    near(added.summary_cost.total_usd.map(Usd::to_f64), 0.68);
    assert!(
        !current
            .base
            .assumptions
            .iter()
            .any(|a| a.contains("pre-2.1.341"))
    );

    // A historical idle gap still uses its exact client and version even though a
    // window change on that same request would use the new install's summaries.
    let requests: Vec<_> = scan.requests.iter().collect();
    let events: Vec<_> = scan.events.iter().collect();
    let installs = crate::version::installs(
        &[&scan.profiles[0]],
        requests.iter().copied(),
        &scan.sessions,
    );
    let samples =
        crate::compaction::compaction_samples(&prices(), &requests, &events, &[], &installs);
    let old = requests[0];
    assert_eq!(
        samples.idle(old, &old.parts[0]).unwrap().median.output,
        2000
    );
    assert_eq!(
        samples.cohort(old, &old.parts[0]).unwrap().median.output,
        4000
    );

    scan.requests.last_mut().unwrap().version = Some("2.1.340".into());
    let older = check(&scan);
    assert_eq!(window(&older, 100000).added[0].basis.len(), 2);
    assert!(
        !older
            .base
            .assumptions
            .iter()
            .any(|a| a.contains("pre-2.1.341"))
    );
}
