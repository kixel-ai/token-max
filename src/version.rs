//! Plain `major.minor.patch` versions, as Claude Code's and Codex's gates and token-max's releases compare them.

use std::fmt;

use crate::model::{Harness, Profile, Request, Scan};

/// A version's numbers, when it is plain `major.minor.patch` digits.
pub(crate) fn plain(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.').map(|part| {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse::<u64>().ok()
    });
    let (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    Some((major, minor, patch))
}

/// One install that reads a profile's settings, at the version its latest request recorded.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Install<'a> {
    pub profile: &'a Profile,
    /// Whether an upgrade of the profile's own install reaches it. An Agent SDK app, remote
    /// session or MCP client on the same settings file pins its own Claude Code.
    pub interactive: bool,
    /// Whether it is the profile's own install, rather than a client that pins its own
    /// Claude Code.
    pub own: bool,
    pub version: Option<&'a str>,
}

/// The installs that read `members`' settings, each as its own latest request in `requests`
/// shows it: a member's own install, and each client that pins its own Claude Code, by
/// client name. Every version gate reads this one rule, whichever project or session a
/// setting's owner covers, since an override there does not change which binary runs. A
/// member with no request shows none, so `requests` should reach back past `--since`, as
/// [`history`] does.
pub(crate) fn installs<'a>(
    members: &[&'a Profile],
    requests: impl IntoIterator<Item = &'a Request>,
    sessions: &crate::sessions::Sessions,
) -> Vec<Install<'a>> {
    // A request whose owner T3 could not settle may have run another install's binary.
    let settled = requests.into_iter().filter(|r| !crate::t3::unsettled(r));
    latest_runs(members, settled, sessions)
        .into_iter()
        .map(|run| Install {
            profile: run.profile,
            interactive: interactive(run.profile, run.client),
            own: run.own,
            version: run.request.version.as_deref(),
        })
        .collect()
}

/// The latest request and client label of a distinct install.
pub(crate) struct Run<'a> {
    pub profile: &'a Profile,
    pub request: &'a Request,
    pub client: Option<&'a str>,
    own: bool,
}

/// The latest request from each install sharing these settings.
pub(crate) fn latest_runs<'a>(
    members: &[&'a Profile],
    requests: impl IntoIterator<Item = &'a Request>,
    sessions: &crate::sessions::Sessions,
) -> Vec<Run<'a>> {
    // OpenCode records the version that created a session on each of its requests, so a
    // resumed older session is not the latest.
    let when = |r: &Request| match r.harness {
        Harness::OpenCode => (sessions.created(&r.session), r.time),
        _ => (None, r.time),
    };
    let requests: Vec<&Request> = requests
        .into_iter()
        .filter(|r| members.iter().any(|p| r.profiles.contains(&p.id)))
        .collect();
    // A request that recorded no client, such as one before Claude Code recorded it, takes
    // the one client the rest of its session recorded; None marks a session with several.
    let mut labels: std::collections::HashMap<&str, Option<&str>> = Default::default();
    for r in &requests {
        if let Some(client) = r.client.as_deref() {
            labels
                .entry(&r.session)
                .and_modify(|l| *l = l.filter(|l| *l == client))
                .or_insert(Some(client));
        }
    }
    let client = |r: &'a Request| {
        r.client
            .as_deref()
            .or_else(|| labels.get(&*r.session).copied().flatten())
    };
    // Each member's own install is keyed None, and each pinned client by its name. On a native
    // Claude profile, a request whose client stays unknown may be a pinned client's, so it
    // joins the install but any request that names its client outranks it there, and while
    // it is the latest it is not taken as one an upgrade reaches. Every Codex, OpenCode and
    // T3 request is the install's, so the latest wins whatever it recorded.
    type Key<'k> = (usize, Option<&'k str>);
    let rank = |p: &Profile, r: &'a Request| {
        let native = p.harness == Harness::Claude && p.t3.is_none();
        (native && client(r).is_some(), when(r))
    };
    let mut last: Vec<(Key<'a>, &'a Request)> = Vec::new();
    for &r in &requests {
        for (i, p) in members.iter().enumerate() {
            // A Codex session T3 started may run T3's own binary, whichever profile it names.
            if !r.profiles.contains(&p.id) || (p.t3.is_none() && crate::t3::started(r)) {
                continue;
            }
            let pinned = client(r).filter(|_| !interactive(p, client(r)));
            match last.iter_mut().find(|(k, _)| *k == (i, pinned)) {
                Some((_, l)) if rank(p, r) >= rank(p, l) => *l = r,
                Some(_) => {}
                None => last.push(((i, pinned), r)),
            }
        }
    }
    // By member, its own install first, as Upgrade::ran names the first one too old.
    last.sort_by_key(|&((i, pinned), _)| (i, pinned.is_some()));
    last.into_iter()
        .map(|((i, pinned), r)| Run {
            profile: members[i],
            request: r,
            client: client(r),
            own: pinned.is_none(),
        })
        .collect()
}

/// Every recorded request, from before the selected window too: the install a profile's
/// next session runs may last have run before `--since`. Codex's earlier records are left
/// out, since they are not attributed to the T3 instance that ran them.
pub(crate) fn history(scan: &Scan) -> impl Iterator<Item = &Request> + Clone {
    scan.cache_context.requests.iter().chain(&scan.requests)
}

/// Whether an upgrade of `profile`'s own install reaches `client`.
fn interactive(profile: &Profile, client: Option<&str>) -> bool {
    // T3 runs its own binary under each instance's profile, and Codex profiles count every request.
    // `claude -p` (`sdk-cli`) runs the installed binary too.
    profile.harness != Harness::Claude
        || profile.t3.is_some()
        || matches!(
            client,
            Some("cli" | "claude-vscode" | "ssh-remote" | "sdk-cli")
        )
}

/// The first version of a harness that a check needs, such as Claude Code 2.1.242.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Needs {
    pub harness: Harness,
    pub minor: u64,
    pub patch: u64,
}

impl Needs {
    /// Claude Code 2.`minor`.`patch`.
    pub const fn claude(minor: u64, patch: u64) -> Self {
        Needs {
            harness: Harness::Claude,
            minor,
            patch,
        }
    }

    /// Codex 0.`minor`.`patch`.
    pub const fn codex(minor: u64, patch: u64) -> Self {
        Needs {
            harness: Harness::Codex,
            minor,
            patch,
        }
    }

    /// OpenCode 2.`minor`.`patch`.
    pub const fn opencode(minor: u64, patch: u64) -> Self {
        Needs {
            harness: Harness::OpenCode,
            minor,
            patch,
        }
    }

    /// Antigravity's CLI 1.`minor`.`patch`.
    pub const fn antigravity(minor: u64, patch: u64) -> Self {
        Needs {
            harness: Harness::Antigravity,
            minor,
            patch,
        }
    }

    fn major(self) -> u64 {
        match self.harness {
            Harness::Claude => 2,
            Harness::Codex => 0,
            Harness::OpenCode => 2,
            Harness::Antigravity => 1,
        }
    }

    /// The version alone, such as "2.1.242".
    pub fn number(self) -> String {
        format!("{}.{}.{}", self.major(), self.minor, self.patch)
    }

    /// Whether `version` is a plain version at least this one; a missing or malformed one is not.
    pub fn met(self, version: Option<&str>) -> bool {
        version
            .and_then(plain)
            .is_some_and(|v| v >= (self.major(), self.minor, self.patch))
    }

    /// Whether `installs`, as [`installs`] lists them, meet this version, and what upgrade
    /// would let the setting apply.
    pub(crate) fn gate(self, installs: &[Install<'_>]) -> Gate {
        // An unrecorded or unreadable version counts as too old, since nothing shows the
        // setting applies, and so does a line no install has run yet.
        let mut old: Vec<&Install> = installs.iter().filter(|i| !self.met(i.version)).collect();
        // The profile's own install is named first.
        old.sort_by_key(|i| !i.own);
        let Some(first) = old.first() else {
            return Gate {
                held: installs.is_empty().then_some(Upgrade {
                    needs: self,
                    ran: None,
                    command: None,
                    several: false,
                    pinned: false,
                }),
                advice: None,
            };
        };
        // T3 runs its own binary path, which a native install's update may not reach, so a
        // command is named only when it reaches every install that is too old.
        let commands: Vec<Option<&'static str>> = old
            .iter()
            .map(|i| {
                let p = i.profile;
                p.t3.is_none().then_some(p.updater).flatten()
            })
            .collect();
        let command = commands[0].filter(|c| commands.iter().all(|o| *o == Some(*c)));
        // Native profiles that share a settings file share one install; each T3 instance
        // may run its own, and two T3 states can reuse an instance ID.
        let several: std::collections::BTreeSet<Option<(&str, &str)>> = old
            .iter()
            .map(|i| {
                i.profile
                    .t3
                    .as_ref()
                    .map(|t| (t.state.as_str(), t.instance.as_str()))
            })
            .collect();
        let held = Upgrade {
            needs: self,
            ran: first.version.map(str::to_string),
            command,
            several: several.len() > 1,
            pinned: !first.own,
        };
        // An upgrade reaches only the interactive installs, and an unrecorded or unreadable
        // version may already meet it, so either leaves no advice.
        let advice = old
            .iter()
            .all(|i| i.interactive && i.version.and_then(plain).is_some())
            .then(|| held.clone());
        Gate {
            held: Some(held),
            advice,
        }
    }
}

/// What a version gate says of the installs that read a setting.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Gate {
    /// Why the setting waits on a newer version; None when every install meets it.
    pub held: Option<Upgrade>,
    /// The upgrade that would let it apply, when upgrading the profiles' own installs is
    /// enough: never while a client that pins its own Claude Code is too old too.
    pub advice: Option<Upgrade>,
}

impl fmt::Display for Needs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.harness.product(), self.number())
    }
}

/// A setting the next session would read that its harness is too old for, and how to
/// upgrade it. Every line and card a version holds back words it through this.
#[derive(Clone, Debug, PartialEq)]
pub struct Upgrade {
    pub needs: Needs,
    /// The version the latest session recorded, or for Antigravity its newest run logged;
    /// None when it recorded none.
    pub ran: Option<String>,
    /// The command that upgrades every install that is too old, when one does.
    pub command: Option<&'static str>,
    /// Whether more than one install is too old, such as native Claude Code and a T3
    /// instance that share a settings file.
    pub several: bool,
    /// Whether `ran` is a client's that pins its own Claude Code, such as an Agent SDK app.
    pub pinned: bool,
}

impl Upgrade {
    /// Why `what` waits, such as "applying it needs Claude Code 2.1.242 or later, but its
    /// latest session ran 2.1.200".
    pub fn why(&self, what: &str) -> String {
        let ran = match self.ran.as_deref() {
            None => "an unrecorded version",
            // Only a plain version is shown, so a malformed one never reaches the terminal.
            Some(v) if plain(v).is_none() => "a version token-max cannot read",
            Some(v) => v,
        };
        // agy's version comes from its newest run log, which may have opened no session.
        let session = if self.pinned {
            "a client that pins its own Claude Code, such as an Agent SDK app, last ran"
        } else if self.needs.harness == Harness::Antigravity {
            "its newest run logged"
        } else {
            "its latest session ran"
        };
        format!("{what} needs {} or later, but {session} {ran}", self.needs)
    }

    /// The step, such as "upgrade Claude Code with `claude update`".
    pub fn step(&self) -> String {
        let product = self.needs.harness.product();
        let what = if self.several {
            format!("every {product} install that reads it")
        } else {
            product.to_string()
        };
        match self.command {
            Some(command) => format!("upgrade {what} with `{command}`"),
            None => format!("upgrade {what}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Gate, Install, Needs, Upgrade};
    use crate::model::Profile;

    #[test]
    fn only_plain_three_part_digit_versions_compare() {
        let needs = Needs::claude(1, 314);
        assert!(needs.met(Some("2.1.314")));
        assert!(needs.met(Some("3.0.0")));
        assert!(Needs::claude(1, 999).met(Some("2.2.0")));
        assert!(!needs.met(Some("2.1.313")));
        assert!(!Needs::claude(1, 0).met(Some("1.9.999")));
        // Codex's versions start at 0.
        assert!(Needs::codex(156, 0).met(Some("0.156.0")));
        assert!(!Needs::codex(156, 0).met(Some("0.155.9")));
        for malformed in [
            "2.1",
            "2.1.3.4",
            "2.1.314-beta",
            " 2.1.314",
            "2.1.0x200",
            "2.1.-0",
            "2.1.",
            "2..1",
            "2.1.+5",
            "2.1.1e3",
            "",
            "99999999999999999999.0.0",
        ] {
            assert!(!Needs::claude(0, 0).met(Some(malformed)), "{malformed:?}");
        }
        assert!(!Needs::claude(0, 0).met(None));
    }

    /// Each install as a profile ID, whether it is the profile's own and an upgrade reaches
    /// it, and its version.
    fn listed<'a>(installs: &[Install<'a>]) -> Vec<(&'a str, bool, bool, Option<&'a str>)> {
        installs
            .iter()
            .map(|i| (i.profile.id.as_str(), i.own, i.interactive, i.version))
            .collect()
    }

    /// An install an upgrade of `profile`'s own Claude Code reaches.
    fn own<'a>(profile: &'a Profile, version: Option<&'a str>) -> Install<'a> {
        Install {
            profile,
            interactive: true,
            own: true,
            version,
        }
    }

    #[test]
    fn each_install_is_shown_by_its_own_latest_request() {
        use crate::model::Harness;
        use crate::test_support::{make_profile, make_request, make_t3_profile};
        let native = make_profile("native", "/n");
        let t3 = make_t3_profile("t3", "/t");
        let mut codex = make_profile("codex", "/c");
        codex.harness = Harness::Codex;
        let quiet = make_profile("quiet", "/q");
        let legacy = make_profile("legacy", "/l");
        let request = |profile: &str, time, client: &str, version: &str| {
            let mut r = make_request();
            r.time = time;
            r.profiles = vec![profile.into()].into();
            r.client = (!client.is_empty()).then(|| client.into());
            r.version = Some(version.into());
            r
        };
        // Out of order, as a subagent's older request may follow a newer main one. A request
        // from before Claude Code recorded a client is the install's, until it records one.
        let requests = [
            request("native", 15, "", "2.1.20"),
            request("legacy", 15, "", "2.1.20"),
            request("native", 30, "sdk-ts", "2.1.100"),
            request("native", 20, "cli", "2.1.300"),
            request("native", 10, "claude-vscode", "2.1.200"),
            request("native", 5, "sdk-py", "2.1.50"),
            request("native", 1, "sdk-ts", "2.1.10"),
            request("t3", 20, "sdk-ts", "2.1.200"),
            request("codex", 20, "codex_exec", "0.150.0"),
            request("codex", 10, "codex_cli_rs", "0.140.0"),
        ];
        let members = [&quiet, &codex, &t3, &legacy, &native];
        let installs = super::installs(&members, &requests, &Default::default());
        // By member, its own install first, then each pinned client; a member with no
        // request shows none. T3 runs its own binary and Codex has no pinned client. An
        // upgrade is not taken to reach a request that recorded no client.
        assert_eq!(
            listed(&installs),
            [
                ("codex", true, true, Some("0.150.0")),
                ("t3", true, true, Some("2.1.200")),
                ("legacy", true, false, Some("2.1.20")),
                ("native", true, true, Some("2.1.300")),
                ("native", false, false, Some("2.1.100")),
                ("native", false, false, Some("2.1.50")),
            ]
        );
        // A later request T3 could not settle between native and an instance may have run
        // either binary, so it shows neither install.
        let mut unsettled = request("native", 40, "cli", "2.1.900");
        unsettled.profiles = vec!["native".into(), "t3".into()].into();
        unsettled.issues = vec![format!("{}: synthetic", crate::t3::UNSETTLED).into()];
        let with: Vec<_> = requests.iter().cloned().chain([unsettled]).collect();
        assert_eq!(
            listed(&super::installs(&members, &with, &Default::default())),
            listed(&installs)
        );
        // Nor does a later Codex session T3 started, as under `--codex-dir`, which reads no
        // T3 instance: its originator says it is no native install's. T3's own keeps it.
        let started = |profile: &str| {
            let mut r = request(profile, 40, crate::t3::CODEX_CLIENT, "0.171.0");
            r.harness = Harness::Codex;
            r
        };
        let mut t3_codex = make_t3_profile("t3-codex", "/tc");
        t3_codex.harness = Harness::Codex;
        let with: Vec<_> = requests
            .iter()
            .cloned()
            .chain([started("codex"), started("t3-codex")])
            .collect();
        let both = [&codex, &t3_codex];
        assert_eq!(
            listed(&super::installs(&both, &with, &Default::default())),
            [
                ("codex", true, true, Some("0.150.0")),
                ("t3-codex", true, true, Some("0.171.0")),
            ]
        );
        // Its own install too old, a request with no client names no pinned app.
        let held = Needs::claude(1, 242).gate(&installs[2..3]);
        assert_eq!(held.advice, None);
        assert_eq!(
            held.held.unwrap().why("this"),
            "this needs Claude Code 2.1.242 or later, but its latest session ran 2.1.20"
        );
    }

    #[test]
    fn a_request_with_no_client_takes_its_sessions_or_yields_to_one_that_names_it() {
        use crate::test_support::{make_profile, make_request};
        let native = make_profile("native", "/n");
        let request = |session: &str, time, client: Option<&str>, version: &str| {
            let mut r = make_request();
            r.time = time;
            r.session = session.into();
            r.profiles = vec!["native".into()].into();
            r.client = client.map(Into::into);
            r.version = Some(version.into());
            r
        };
        let listed = |requests: &[crate::model::Request]| {
            listed(&super::installs(&[&native], requests, &Default::default()))
                .into_iter()
                .map(|(_, own, interactive, v)| (own, interactive, v.map(String::from)))
                .collect::<Vec<_>>()
        };
        let v = |version: &str| Some(version.to_string());
        // An SDK session's older unlabeled request is the SDK app's, not the install's.
        assert_eq!(
            listed(&[
                request("app", 10, None, "2.1.308"),
                request("app", 20, Some("sdk-ts"), "2.1.316"),
            ]),
            [(false, false, v("2.1.316"))]
        );
        // A later unlabeled request, such as a subagent transcript's in a session of several
        // clients, does not displace the install's own.
        assert_eq!(
            listed(&[
                request("repl", 10, Some("cli"), "2.1.316"),
                request("repl", 15, Some("sdk-ts"), "2.1.316"),
                request("repl", 20, None, "2.1.300"),
            ]),
            [(true, true, v("2.1.316")), (false, false, v("2.1.316"))]
        );
        // A Codex profile's requests are all its install's, so the latest wins even when only
        // an older one recorded its originator.
        let mut codex = make_profile("codex", "/c");
        codex.harness = crate::model::Harness::Codex;
        let request = |time, client: Option<&str>, version: &str| {
            let mut r = make_request();
            r.harness = crate::model::Harness::Codex;
            r.time = time;
            r.session = format!("s{time}").into();
            r.profiles = vec!["codex".into()].into();
            r.client = client.map(Into::into);
            r.version = Some(version.into());
            r
        };
        for (old, new) in [(Some("codex_cli_rs"), None), (None, Some("codex_cli_rs"))] {
            let requests = [request(10, old, "0.155.0"), request(20, new, "0.171.0")];
            let installs = super::installs(&[&codex], &requests, &Default::default());
            assert_eq!(
                self::listed(&installs),
                [("codex", true, true, Some("0.171.0"))],
                "{old:?} {new:?}"
            );
        }
    }

    #[test]
    fn an_old_pinned_client_holds_a_setting_back_but_names_no_upgrade() {
        use crate::test_support::{make_profile, make_request};
        let mut native = make_profile("native", "/n");
        native.updater = Some("claude update");
        let needs = Needs::claude(1, 242);
        let request = |time, client: &str, version: &str| {
            let mut r = make_request();
            r.time = time;
            r.profiles = vec!["native".into()].into();
            r.client = Some(client.into());
            r.version = Some(version.into());
            r
        };
        let gate = |requests: &[crate::model::Request]| {
            needs.gate(&super::installs(&[&native], requests, &Default::default()))
        };
        // Whether the old SDK app ran before or after the install, the gate and its advice
        // agree: the setting waits on it, and upgrading the install alone would not help.
        for cli in ["2.1.300", "2.1.100"] {
            for sdk_time in [5, 15] {
                let g = gate(&[
                    request(10, "cli", cli),
                    request(sdk_time, "sdk-ts", "2.1.100"),
                ]);
                assert!(g.held.is_some(), "{cli} {sdk_time}");
                assert_eq!(g.advice, None, "{cli} {sdk_time}");
            }
        }
        // The pinned client is named when it alone is too old, and the install otherwise.
        let g = gate(&[
            request(10, "cli", "2.1.300"),
            request(5, "sdk-ts", "2.1.100"),
        ]);
        assert_eq!(
            g.held.unwrap().why("this"),
            "this needs Claude Code 2.1.242 or later, but a client that pins its own Claude Code, such as an Agent SDK app, last ran 2.1.100"
        );
        let g = gate(&[
            request(10, "cli", "2.1.200"),
            request(15, "sdk-ts", "2.1.100"),
        ]);
        assert_eq!(g.held.unwrap().ran.as_deref(), Some("2.1.200"));
        // A pinned client new enough leaves the install's upgrade, wherever it ran.
        for sdk_time in [5, 15] {
            let g = gate(&[
                request(10, "cli", "2.1.200"),
                request(sdk_time, "sdk-ts", "2.1.300"),
            ]);
            assert_eq!(g.held, g.advice);
            assert_eq!(
                g.advice.unwrap().step(),
                "upgrade Claude Code with `claude update`"
            );
        }
        // `claude -p` runs the installed binary, so a later upgrade reaches it.
        let g = gate(&[
            request(10, "cli", "2.1.300"),
            request(5, "sdk-cli", "2.1.100"),
        ]);
        assert_eq!(g, Gate::default());
        // Every install new enough meets it.
        let g = gate(&[
            request(10, "cli", "2.1.300"),
            request(15, "sdk-ts", "2.1.300"),
        ]);
        assert_eq!(g, Gate::default());
        // With no install recorded, nothing shows the setting applies.
        let g = gate(&[]);
        assert_eq!(g.held.unwrap().ran, None);
        assert_eq!(g.advice, None);
    }

    #[test]
    fn an_unowned_t3_line_advises_no_upgrade() {
        use crate::model::{Action, Bucket, Ttl};
        use crate::test_support::{make_t3_profile, make_ttl_check};
        let mut t3 = make_t3_profile("t3", "/c");
        t3.t3.as_mut().unwrap().enabled = false;
        let mut check = make_ttl_check("t3", Bucket::Main, Action::Advisory, Ttl::OneHour);
        check.base.upgrade = Needs::claude(1, 242)
            .gate(&[own(&t3, Some("2.1.100"))])
            .advice;
        assert!(check.base.upgrade.is_some());
        crate::t3::constrain(&mut check.base, &[t3]);
        assert_eq!(check.base.upgrade, None);
    }

    #[test]
    fn upgrades_name_the_first_old_install_and_its_command_only_when_known() {
        use crate::test_support::{make_profile, make_t3_profile};
        let mut native = make_profile("native", "/c");
        native.updater = Some("claude update");
        let mut t3 = make_t3_profile("t3", "/c");
        t3.updater = Some("claude update");
        let plain = make_profile("plain", "/p");
        let needs = Needs::claude(1, 242);
        let advice = |installs: &[Install]| needs.gate(installs).advice;

        assert_eq!(
            needs.gate(&[own(&native, Some("2.1.242"))]),
            Gate::default()
        );
        let old = advice(&[own(&plain, Some("2.1.300")), own(&native, Some("2.1.200"))]).unwrap();
        assert_eq!(
            old,
            Upgrade {
                needs,
                ran: Some("2.1.200".into()),
                command: Some("claude update"),
                several: false,
                pinned: false,
            }
        );
        assert_eq!(
            old.why("applying it"),
            "applying it needs Claude Code 2.1.242 or later, but its latest session ran 2.1.200"
        );
        assert_eq!(old.step(), "upgrade Claude Code with `claude update`");
        // Native and T3 installs both too old: no one command reaches both.
        let both = advice(&[own(&native, Some("2.1.200")), own(&t3, Some("2.1.100"))]).unwrap();
        assert_eq!(
            (both.ran.as_deref(), both.step().as_str()),
            (
                Some("2.1.200"),
                "upgrade every Claude Code install that reads it"
            )
        );
        // Two T3 states may each run their own binary under the same instance ID.
        let mut prod = make_t3_profile("prod", "/c");
        let mut dev = make_t3_profile("dev", "/c");
        prod.t3.as_mut().unwrap().instance = "claudeAgent".into();
        dev.t3.as_mut().unwrap().instance = "claudeAgent".into();
        dev.t3.as_mut().unwrap().state = "/dev".into();
        let states = advice(&[own(&prod, Some("2.1.200")), own(&dev, Some("2.1.100"))]).unwrap();
        assert_eq!(
            states.step(),
            "upgrade every Claude Code install that reads it"
        );
        // A T3 instance runs its own binary, and an unknown install names no command.
        for profile in [&t3, &plain] {
            let u = advice(&[own(profile, Some("2.1.100"))]).unwrap();
            assert_eq!(u.step(), "upgrade Claude Code");
        }
        // An unrecorded or unreadable version holds the setting back, but may already meet
        // it, so no gate advises an upgrade, even beside a recorded old one.
        for ran in [None, Some("2.1.400-beta")] {
            for installs in [
                vec![own(&native, ran)],
                vec![own(&native, Some("2.1.100")), own(&plain, ran)],
            ] {
                let gate = needs.gate(&installs);
                assert!(gate.held.is_some(), "{ran:?}");
                assert_eq!(gate.advice, None, "{ran:?}");
            }
        }
        assert_eq!(
            needs.gate(&[own(&native, None)]).held.unwrap().why("this"),
            "this needs Claude Code 2.1.242 or later, but its latest session ran an unrecorded version"
        );
        // The install that holds it back is named, even beside a recorded one new enough.
        let held = needs.gate(&[own(&native, Some("2.1.300")), own(&plain, None)]);
        assert_eq!(held.held.unwrap().ran, None);
        let codex = Needs::codex(156, 0)
            .gate(&[own(&plain, Some("0.150.0-alpha"))])
            .held
            .unwrap();
        assert_eq!(
            codex.why("this"),
            "this needs Codex 0.156.0 or later, but its latest session ran a version token-max cannot read"
        );
    }
}
