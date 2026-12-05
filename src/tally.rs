//! Count the requests a scan has read so far, for a progress line: kept beside the scan's
//! requests and brought up to date as they change, so the line counts without a pass over
//! everything read. The analysis then replaces them with the report header's own counts.

use crate::collections::{HashSet, IndexMap};
use crate::model::{Harness, Millis, Profile, Request, Subagent, Text, Usd};
use crate::prices::{Catalog, price_request};
use crate::reader::Reading;
use crate::totals::{Counts, Spent};

/// What one request adds to the counts.
struct Counted {
    tokens: u64,
    /// What it costs at API prices; None until prices load, or when only part of it is priced.
    usd: Option<Usd>,
}

/// The running counts over a scan's requests, by their position in its list.
#[derive(Default)]
pub(crate) struct Tally {
    /// What each request adds, None for one outside the window.
    counted: Vec<Option<Counted>>,
    /// Requests changed since the counts were last brought up to date, each once.
    changed: Vec<usize>,
    stale: Vec<bool>,
    requests: u64,
    tokens: u64,
    priced: Usd,
    /// Counted requests not priced in full.
    unpriced: u64,
    sessions: HashSet<Text>,
    sessions_changed: bool,
    subagents_seen: usize,
    roots: u64,
    /// Whether the counts hold prices.
    loaded: bool,
}

/// What a tally reads its requests with.
pub(crate) struct Basis<'a> {
    pub since: Option<Millis>,
    pub subagents: &'a IndexMap<Text, Subagent>,
    /// The profiles that fill in the provider of a request whose record named none; None once
    /// the scan has filled them in, or left them unknown.
    pub profiles: Option<&'a [Profile]>,
    /// Public prices, once loaded.
    pub catalog: Option<&'a Catalog>,
}

/// Count `requests`, which the scan has reconciled as the report will read them, all in the
/// window, into `reading`'s counts, priced if its prices have loaded.
pub(crate) fn recount(
    reading: &Reading,
    requests: &mut [Request],
    subagents: &IndexMap<Text, Subagent>,
) {
    let mut tally = Tally::default();
    for index in 0..requests.len() {
        tally.touch(index);
    }
    let counts = tally.count(
        requests,
        &Basis {
            since: None,
            subagents,
            profiles: None,
            catalog: reading.catalog.get(),
        },
    );
    *reading
        .counts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(counts);
}

impl Tally {
    /// Note that the request at `index` was added or changed.
    pub(crate) fn touch(&mut self, index: usize) {
        if index >= self.stale.len() {
            self.stale.resize(index + 1, false);
            self.counted.resize_with(index + 1, || None);
        }
        if !self.stale[index] {
            self.stale[index] = true;
            self.changed.push(index);
        }
    }

    /// Bring the counts up to date with `requests` and return them. Once prices load, every
    /// request read so far is priced, then each one as it changes.
    pub(crate) fn count(&mut self, requests: &mut [Request], basis: &Basis<'_>) -> Counts {
        if !self.loaded && basis.catalog.is_some() {
            self.loaded = true;
            for index in 0..requests.len() {
                self.touch(index);
            }
        }
        for index in std::mem::take(&mut self.changed) {
            self.stale[index] = false;
            if let Some(old) = self.counted[index].take() {
                self.requests -= 1;
                self.tokens -= old.tokens;
                match old.usd {
                    Some(usd) => self.priced -= usd,
                    None => self.unpriced -= 1,
                }
            }
            let r = &mut requests[index];
            if basis.since.is_some_and(|since| r.time < since) {
                continue;
            }
            let counted = Counted {
                tokens: crate::totals::tokens(r),
                usd: basis.catalog.and_then(|catalog| price(catalog, r, basis)),
            };
            self.requests += 1;
            self.tokens += counted.tokens;
            match counted.usd {
                Some(usd) => self.priced += usd,
                None => self.unpriced += 1,
            }
            self.sessions_changed |= self.sessions.insert(r.session.clone());
            self.counted[index] = Some(counted);
        }
        if self.sessions_changed || self.subagents_seen != basis.subagents.len() {
            let roots: HashSet<&Text> = self
                .sessions
                .iter()
                .map(|session| root(session, basis.subagents))
                .collect();
            self.roots = roots.len() as u64;
            self.sessions_changed = false;
            self.subagents_seen = basis.subagents.len();
        }
        Counts {
            requests: self.requests,
            tokens: self.tokens,
            sessions: self.roots,
            spend: self.loaded.then(|| Spent {
                usd: self.priced.to_f64(),
                margin: None,
                floor: 0.0,
                partial: self.unpriced > 0,
            }),
        }
    }
}

/// What `r` costs in full at `catalog`'s prices, None when only part of it is priced.
fn price(catalog: &Catalog, r: &mut Request, basis: &Basis<'_>) -> Option<Usd> {
    let cost = match basis.profiles.and_then(|profiles| provider(r, profiles)) {
        // Priced as the scan will fill it in once reading ends, then put back.
        Some(provider) => {
            let mut meta = (*r.meta).clone();
            meta.provider = Some(provider);
            let read = std::mem::replace(&mut r.meta, meta.into());
            let cost = price_request(catalog, r);
            r.meta = read;
            cost
        }
        None => price_request(catalog, r),
    };
    cost.total_usd
}

/// The provider the scan fills in for `r` once reading ends, when its record named none:
/// the one its profiles agree on, or Anthropic's public API for a Claude history whose
/// profiles name none.
fn provider(r: &Request, profiles: &[Profile]) -> Option<Text> {
    if r.provider.is_some() {
        return None;
    }
    let sharing: Vec<&Profile> = profiles
        .iter()
        .filter(|p| r.profiles.contains(&p.id))
        .collect();
    let Some(first) = sharing.first() else {
        return (r.harness == Harness::Claude).then(|| "anthropic".into());
    };
    sharing
        .iter()
        .all(|p| p.catalog() == first.catalog())
        .then(|| first.catalog().map(Into::into))
        .flatten()
}

/// The session `session` counts in: the one that spawned it, when it is a subagent's.
fn root<'a>(session: &'a Text, subagents: &'a IndexMap<Text, Subagent>) -> &'a Text {
    let mut root = session;
    // Bounded so a cycle in recorded lineage cannot loop.
    for _ in 0..subagents.len() {
        match subagents.get(root).and_then(|s| s.parent.as_ref()) {
            Some(parent) => root = parent,
            None => break,
        }
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{make_request, prices};

    /// A request that changes is counted once, as it is now: a later chunk's usage replaces
    /// its earlier price, and an earlier copy can move it out of the window.
    #[test]
    fn a_changed_request_counts_as_it_is_now() {
        let catalog = prices();
        let subagents = IndexMap::default();
        let basis = |catalog| Basis {
            since: Some(10),
            subagents: &subagents,
            profiles: None,
            catalog,
        };
        let mut requests = vec![Request {
            time: 20,
            ..make_request()
        }];
        let mut tally = Tally::default();
        tally.touch(0);
        let unpriced = tally.count(&mut requests, &basis(None));
        assert_eq!((unpriced.requests, unpriced.sessions), (1, 1));
        assert_eq!(unpriced.spend, None);
        // Prices arriving price what was read without a new touch.
        let once = tally.count(&mut requests, &basis(Some(&catalog)));
        let usd = |c: Counts| c.spend.unwrap().usd;
        assert!(usd(once) > 0.0);
        requests[0].parts[0].usage.output = Some(requests[0].parts[0].usage.output.unwrap() * 2);
        tally.touch(0);
        let twice = tally.count(&mut requests, &basis(Some(&catalog)));
        assert_eq!(twice.requests, 1);
        assert!(twice.tokens > once.tokens && usd(twice) > usd(once));
        requests[0].time = 5;
        tally.touch(0);
        let gone = tally.count(&mut requests, &basis(Some(&catalog)));
        assert_eq!((gone.requests, gone.tokens), (0, 0));
        assert_eq!(usd(gone), 0.0);
    }

    /// A subagent counts in the session at the root of its lineage, however much of that
    /// lineage had been read when its requests were.
    #[test]
    fn a_subagent_counts_in_its_root_session_once_its_lineage_is_read() {
        let mut subagents = IndexMap::default();
        let session = |id: &str| Request {
            id: id.into(),
            meta: std::sync::Arc::new(crate::model::RequestMeta {
                session: id.into(),
                ..(*make_request().meta).clone()
            }),
            ..make_request()
        };
        let mut requests = vec![session("root"), session("grandchild")];
        let mut tally = Tally::default();
        tally.touch(0);
        tally.touch(1);
        // Later counts change no request, only the lineage.
        let mut count = |tally: &mut Tally, subagents: &IndexMap<Text, Subagent>| {
            let basis = Basis {
                since: None,
                subagents,
                profiles: None,
                catalog: None,
            };
            tally.count(&mut requests, &basis).sessions
        };
        assert_eq!(count(&mut tally, &subagents), 2);
        let spawned = |session: &str, parent: &str| Subagent {
            harness: Harness::Codex,
            session: session.into(),
            parent: Some(parent.into()),
            kind: "default".into(),
            built_in: None,
            fork: false,
            native: false,
            model: None,
            effort: None,
        };
        subagents.insert("grandchild".into(), spawned("grandchild", "child"));
        assert_eq!(count(&mut tally, &subagents), 2);
        subagents.insert("child".into(), spawned("child", "root"));
        assert_eq!(count(&mut tally, &subagents), 1);
    }

    #[test]
    fn a_history_without_a_recorded_provider_is_priced_as_the_scan_fills_it() {
        let mut r = make_request();
        r.provider = None;
        let profile = |provider: Option<&str>| Profile {
            provider: provider.map(str::to_string),
            ..crate::test_support::make_profile("profile", "/synthetic")
        };
        assert_eq!(provider(&r, &[]).as_deref(), Some("anthropic"));
        assert_eq!(
            provider(&r, &[profile(Some("bedrock"))]).as_deref(),
            Some("bedrock")
        );
        // Anthropic's API and Claude Platform on AWS share a catalog, so a history both read
        // is still priced.
        assert_eq!(
            provider(&r, &[profile(None), profile(Some("anthropic"))]).as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            provider(&r, &[profile(None), profile(Some("bedrock"))]),
            None
        );
        r.harness = Harness::Codex;
        assert_eq!(provider(&r, &[]), None);
    }
}
