//! The built `token-max` binary against synthetic homes under Cargo's target scratch directory.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use support::{fixture, native_path, run};

use serde_json::{Value, json};
use token_max::{Action, BackgroundFeature, CheckResult, Usd, Verdict};

const BIN: &str = env!("CARGO_BIN_EXE_token-max");

/// An isolated home with empty Claude and Codex profiles, removed on drop.
///
/// It lives under the target directory, which `cargo package` skips: on Windows, walking a home
/// another test is deleting fails the package listing.
struct Workspace {
    home: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&home).unwrap();
        let home = support::realpath(&home);
        let claude = home.join(".claude");
        let codex = home.join(".codex");
        std::fs::create_dir_all(claude.join("projects/project")).unwrap();
        std::fs::create_dir_all(codex.join("sessions")).unwrap();
        Self {
            home,
            claude,
            codex,
        }
    }

    fn transcript(&self) -> PathBuf {
        self.claude.join("projects/project/main.jsonl")
    }

    fn fixture(&self) {
        std::fs::copy(fixture("claude.jsonl"), self.transcript()).unwrap();
    }

    /// The fixture moved so its history starts `days` before now. A report's window ends
    /// now, so a monthly figure from the fixture as written shrinks as the days pass.
    #[cfg(unix)]
    fn recent_fixture(&self, days: i64) {
        let text = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let at = |v: &Value| v["timestamp"].as_str()?.parse::<jiff::Timestamp>().ok();
        let first = lines.iter().filter_map(at).min().unwrap();
        let start = jiff::Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(24 * days))
            .unwrap();
        let shift = start.duration_since(first);
        let moved: Vec<String> = lines
            .into_iter()
            .map(|mut line| {
                if let Some(t) = at(&line) {
                    let t = t.checked_add(shift).unwrap();
                    line["timestamp"] = json!(t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
                }
                line.to_string()
            })
            .collect();
        std::fs::write(self.transcript(), moved.join("\n") + "\n").unwrap();
    }

    fn settings(&self, text: &str) {
        std::fs::write(self.claude.join("settings.json"), text).unwrap();
    }

    /// The token-audit skill in `dir`'s skills, so its `vibes` card is quiet.
    fn skill(&self, dir: &Path) {
        let skill = dir.join("skills/token-audit");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "synthetic\n").unwrap();
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// The binary with only this workspace's environment and no inherited settings controls.
fn command(w: &Workspace, args: &[&str]) -> Command {
    command_at(Path::new(BIN), w, args)
}

/// The binary at `bin`, as [`command`] runs the built one.
fn command_at(bin: &Path, w: &Workspace, args: &[&str]) -> Command {
    let mut command = Command::new(bin);
    support::isolated(&mut command)
        .args(args)
        .env("HOME", &w.home)
        // Windows resolves the home from USERPROFILE and ignores HOME.
        .env("USERPROFILE", &w.home)
        .env("TERM", "xterm-256color")
        .stdin(Stdio::null());
    command
}

/// Where a plain report line's profile tag and setting start, after the columns two or
/// more spaces separate; None when the last column is a figure or percent.
fn setting_start(text: &str) -> Option<usize> {
    let mut columns: Vec<(usize, &str)> = vec![];
    let mut start = None;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == ' ' && chars.peek().is_some_and(|(_, next)| *next == ' ') {
            if let Some(s) = start.take() {
                columns.push((s, &text[s..i]));
            }
            while chars.peek().is_some_and(|(_, next)| *next == ' ') {
                chars.next();
            }
        } else if start.is_none() && c != ' ' {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        columns.push((s, &text[s..]));
    }
    let (at, last) = *columns.last().filter(|_| columns.len() > 1)?;
    let figure = last.ends_with('%')
        || last.ends_with("/mo")
        || last.starts_with('$')
        || last.starts_with("~$")
        || last.starts_with("at least ")
        || matches!(last, "unknown" | "not measured" | "saving not measured");
    if figure {
        return None;
    }
    match columns.iter().rev().nth(1) {
        Some((tag, text)) if text.starts_with('[') && columns.len() > 2 => Some(*tag),
        _ => Some(at),
    }
}

/// A plain report's line whose heading starts with `head`, a section's member included: its
/// verdict word, heading (name, value, figure and percent) with padding collapsed, and the
/// evidence under it, which only details show. The evidence cards after the lines are not searched.
fn report_line(text: &str, head: &str) -> (String, String, String) {
    // Every line but the header sits inside the report's two-cell margin.
    let lines: Vec<&str> = text
        .lines()
        .map(|l| l.strip_prefix("  ").unwrap_or(l))
        .take_while(|l| *l != "EVIDENCE")
        .collect();
    lines
        .iter()
        .enumerate()
        .find_map(|(i, line)| {
            // A section's members sit two cells in under its row.
            let (line, margin) = match line.strip_prefix("  ") {
                Some(member) => (member, "           "),
                None => (*line, "         "),
            };
            let (word, _) = line.split_once(' ')?;
            if !["change", "consider", "keep", "unknown", "info"].contains(&word) {
                return None;
            }
            let rest = line.get(9..)?;
            // The heading ends where the setting starts.
            let end = setting_start(rest).unwrap_or(rest.len());
            let heading = rest[..end].split_whitespace().collect::<Vec<_>>().join(" ");
            let under = |n: usize| {
                lines
                    .get(i + n)
                    .and_then(|l| l.strip_prefix(margin))
                    .unwrap_or_default()
            };
            // Details open each line with what it does, then its evidence.
            let evidence = match under(1).starts_with("What: ") {
                true => under(2),
                false => under(1),
            };
            heading
                .starts_with(head)
                .then(|| (word.to_string(), heading, evidence.to_string()))
        })
        .unwrap_or_else(|| panic!("no line starts with {head:?} in {text}"))
}

fn prices_args(w: &Workspace) -> Vec<String> {
    vec![
        "--claude-dir".into(),
        native_path(&w.claude),
        "--prices-file".into(),
        native_path(fixture("prices.json")),
    ]
}

/// An instant after every fixture request, so analyses don't depend on the wall clock.
const NOW: i64 = 1_796_083_200_000;

/// The analysis the binary runs on this workspace, through the library, with `select`
/// choosing the profiles as the binary's directory flags would.
fn analysis(
    w: &Workspace,
    select: impl FnOnce(&mut token_max::DiscoveryOptions),
    max_cost_per_use_usd: f64,
) -> token_max::Report {
    use token_max::DiscoveryOptions;
    use token_max::Env;
    use token_max::load_prices;
    use token_max::{AnalyzeOptions, analyze};
    use token_max::{Reach, ScanOptions, scan};

    let mut discovery = DiscoveryOptions {
        home: native_path(&w.home),
        env: Env::default(),
        claude_dirs: vec![],
        codex_dirs: vec![],
        opencode_dirs: vec![],
        antigravity_dirs: vec![],
        unreplayed: true,
        harnesses: Default::default(),
        t3_dirs: vec![],
        managed_settings_file: native_path(w.home.join("managed-settings.json")),
        managed_preferences: vec![],
        opencode_system_dir: native_path(w.home.join("opencode-system")),
        opencode_managed_preferences: vec![],
        codex_system_config_file: native_path(w.home.join("system.toml")),
        codex_requirements_file: native_path(w.home.join("requirements.toml")),
        skills: true,
        defaults: false,
        billing: Default::default(),
    };
    select(&mut discovery);
    let catalog = load_prices(Some(&fixture("prices.json"))).unwrap();
    analyze(AnalyzeOptions {
        scan: scan(&ScanOptions {
            cache: None,
            summaries: None,
            sessions: None,
            descendants: false,
            discovery,
            since: None,
            reach: Reach::History,
            reading: None,
        })
        .unwrap(),
        catalog: &catalog,
        since: None,
        now: NOW,
        max_cost_per_use_usd,
        reading: None,
    })
    .unwrap()
}

/// The first check `find` matches, which the test expects to exist.
fn check(report: &token_max::Report, find: impl Fn(&CheckResult) -> bool) -> &CheckResult {
    report.checks.iter().find(|c| find(c)).expect("the check")
}

/// `token-max doctor` with `base` and `extra` options.
fn args<'a>(base: &'a [String], extra: &[&'a str]) -> Vec<&'a str> {
    ["doctor"]
        .into_iter()
        .chain(base.iter().map(String::as_str))
        .chain(extra.iter().copied())
        .collect()
}

#[test]
fn conditional_codex_prices_keep_assumptions_in_the_analysis_and_text() {
    let w = Workspace::new();
    // Today's premium setting must not price a past request with no selection.
    std::fs::write(w.codex.join("config.toml"), "service_tier = 'ultrafast'\n").unwrap();
    let path = w.codex.join("sessions/rollout.jsonl");
    let mut context = json!({"type": "turn_context", "timestamp": "2026-11-01T00:00:00Z",
        "payload": {"turn_id": "turn-a", "model": "gpt-6.1-sol"}});
    let meta = json!({"type": "session_meta", "timestamp": "2026-11-01T00:00:00Z",
        "payload": {"id": "thread-a", "model_provider": "openai"}});
    let usage = json!({"type": "token_usage_record", "timestamp": "2026-11-01T00:00:01Z",
        "payload": {"response_id": "response-a", "turn_id": "turn-a", "usage": {
            "input_tokens": 1000, "output_tokens": 100, "cached_input_tokens": 0,
            "cache_write_input_tokens": 0}}});
    for (tier, expected) in [
        (None, Some(0.003)),
        (Some("auto"), Some(0.003)),
        (Some("fast"), Some(0.006)),
        (Some("flex"), None),
    ] {
        context["payload"]["service_tier"] = json!(tier);
        std::fs::write(&path, format!("{meta}\n{context}\n{usage}\n")).unwrap();
        let base = vec![
            "--codex-dir".into(),
            native_path(&w.codex),
            "--prices-file".into(),
            native_path(fixture("prices.json")),
        ];
        let report = analysis(&w, |d| d.codex_dirs = vec![native_path(&w.codex)], 1.0);
        let row = &report.historical[0];
        assert_eq!(row.cost.total_usd.map(Usd::to_f64), expected, "{tier:?}");
        assert_eq!(row.conditional_requests, u64::from(expected.is_some()));
        assert_eq!(report.scan.coverage.tier_known, 0);
        if expected.is_some() {
            assert!(
                row.cost
                    .assumptions
                    .iter()
                    .any(|a| a.contains("conditional"))
            );
            assert!(
                row.tier_sensitivity
                    .iter()
                    .any(|s| s.tier == "flex" && s.cost.total_usd.is_none())
            );
        }
        // The default report counts the assumption and points to details, which show it.
        let (status, stdout, stderr) = run(&mut command(&w, &args(&base, &[])));
        assert!((0..=1).contains(&status), "{stderr}");
        if expected.is_some() {
            assert!(
                stdout.contains(" 1 request at an assumed service tier. --details says why."),
                "{stdout}"
            );
        }
        let (status, stdout, stderr) = run(&mut command(&w, &args(&base, &["--details"])));
        assert!((0..=1).contains(&status), "{stderr}");
        assert!(
            stdout.contains("Served-tier scenario: flex: unknown"),
            "{stdout}"
        );
        assert!(stdout.contains("tier sensitivity"), "{stdout}");
    }
}

#[test]
fn exit_codes_and_no_partial_findings_or_transcript_content() {
    let w = Workspace::new();
    w.fixture();
    w.settings(r#"{"promptCacheTtl":"5m"}"#);
    let before = std::fs::read(w.transcript()).unwrap();
    let base = prices_args(&w);
    let invoke = || {
        let mut c = command(&w, &args(&base, &[]));
        c.env("CLAUDE_CONFIG_DIR", &w.claude)
            .env("CODEX_HOME", &w.codex);
        run(&mut c)
    };
    let (status, stdout, stderr) = invoke();
    assert_eq!(status, 1, "{stderr}");
    assert_eq!(stderr, "");
    assert!(
        stdout.starts_with("token-max  2 requests in 1 session from "),
        "{stdout}"
    );
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"));
    assert_eq!(std::fs::read(w.transcript()).unwrap(), before);
    w.settings(r#"{"promptCacheTtl":"1h"}"#);
    assert_eq!(invoke().0, 0);
    std::fs::write(
        w.transcript(),
        r#"{"timestamp":"2020-01-01T00:00:00Z","type":"assistant","private":"SYNTHETIC_PRIVATE_REPLY","message":{"usage":{"input_tokens":"bad"}}}
"#,
    )
    .unwrap();
    let (status, stdout, stderr) = invoke();
    assert_eq!(status, 2);
    assert_eq!(stdout, "");
    assert!(!stderr.contains("SYNTHETIC_PRIVATE") && !stderr.contains("recommended"));
    assert!(
        stderr.starts_with("token-max: ") && stderr.ends_with(":1\n"),
        "{stderr}"
    );
}

#[test]
fn vibes_prints_advice_with_no_verdict_or_exit_code_and_only_takes_its_options() {
    let w = Workspace::new();
    w.fixture();
    // A TTL doctor recommends raising, and a cap past the margin under the one set now.
    const SETTINGS: &str = r#"{"promptCacheTtl":"5m","cleanupPeriodDays":365,"env":{"BASH_MAX_TIMEOUT_MS":"7200000"}}"#;
    w.settings(SETTINGS);
    let base = prices_args(&w);
    let invoke = |name: &str, extra: &[&str]| {
        let mut all = vec![name];
        all.extend(base.iter().map(String::as_str));
        all.extend(extra);
        run(&mut command(&w, &all))
    };
    // Doctor's measured change sets its exit code; the cap is no line of its report, which
    // only names the command that has it.
    let (status, report, stderr) = invoke("doctor", &["--details"]);
    assert_eq!((status, stderr.as_str()), (1, ""), "{report}");
    assert!(!report.contains("Bash timeout cap") && !report.contains("BASH_MAX_TIMEOUT_MS"));
    assert!(!report.contains("WARNINGS"), "{report}");
    assert!(
        report.ends_with(
            "\n\n  token-max vibes has 5 pieces of advice the transcripts can't price. Run token-max vibes with the same profile, host, --since and price options to see them.\n"
        ),
        "{report}"
    );
    // The same scan's advice: cited cards, each change named and not made, exit 0.
    let (status, stdout, stderr) = invoke("vibes", &[]);
    assert_eq!((status, stderr.as_str()), (0, ""), "{stdout}");
    let (cards, advisor) = stdout.split_at(
        stdout
            .find("\n  [5/6] Advisor model  not measured\n")
            .unwrap_or_else(|| panic!("{stdout}")),
    );
    let (advisor, skill) = advisor.split_at(
        advisor
            .find("\n  [6/6] Token audit skill  not measured\n")
            .unwrap_or_else(|| panic!("{stdout}")),
    );
    assert_eq!(
        cards,
        format!(
            "token-max vibes: 5 pieces of advice the transcripts can't price.\n  None of it is measured, so none of it is a verdict. Each card names whose advice it is.\n\n  [1/6] Bash timeout cap  not measured\n        2h -> 4m\n        What    The longest Claude waits on a foreground Bash command before Claude Code moves it to the background.\n        Advice  A foreground wait at or past the 5m cache TTL, the current main-agent cache TTL setting, lets the cache expire before Claude replies, and a 4m cap leaves room under it. No foreground Bash wait outlasted the cache. What a lower cap saves is not measured, and the 4m margin is a guess. A command past the cap is not killed: it keeps running in the background, where Claude checks on it in later turns. Some commands need longer in the foreground; keep the cap if yours do. Project and local settings, which override it, are not read.\n        Source  Kixel's pick of a margin under the cache TTL. Claude Code's docs: https://code.claude.com/docs/en/env-vars https://code.claude.com/docs/en/tools-reference https://code.claude.com/docs/en/prompt-caching\n        Change  \"env\": {{\"BASH_MAX_TIMEOUT_MS\": \"240000\"}} in ~{0}.claude{0}settings.json\n\n  [2/6] Auto memory  not measured\n        What    Auto memory lets Claude write notes for itself and loads them into every session.\n        Advice  0 of 1 main session (0%) in the window ran in a repository with a CLAUDE.md or AGENTS.md, counting as without 1 session whose transcript recorded loading none and whose directory is gone or unrecorded. Outside a repository, memory may be the only place a fact is kept, so turning it off is not advised. doctor's line could not price it over the window (never read back or written).\n        Source  Kixel's pick: a lasting fact about a project belongs in its repository. How memory works: https://code.claude.com/docs/en/memory#auto-memory (2026-11-11)\n\n  [3/6] Auto-compact window (claude-opus-5-5)  not measured\n        967k -> 400k\n        What    How large a conversation grows before it is automatically summarized and continued from the summary.\n        Advice  No setting names it, so Claude Code compacts this model near 967k, its window for the model. Kixel would cap it at 400k for better output, not a smaller bill: a smaller window compacts sooner, so the model works from a shorter context. Anthropic's docs say accuracy and recall degrade as a context grows. doctor's auto-compact window line keeps it on cost. Against the 967k window, its replay of a 400k window changes no recorded request, so it costs the same at API prices. The cap is advice beside that line, not its verdict.\n        Source  Kixel's pick, for output quality rather than cost. Anthropic's docs on context rot: https://platform.claude.com/docs/en/build-with-claude/context-windows\n        Change  \"modelSettings\": {{\"claude-opus-5-5\": {{\"autoCompactWindow\": 400000}}}} in ~{0}.claude{0}settings.json\n\n  [4/6] Main-session default  not measured\n        claude-opus-5-5 at medium -> claude-opus-5-6 at medium\n        What    The model and reasoning effort a main session starts with.\n        Advice  Defaults to claude-opus-5-5 at medium. Kixel's pick is claude-opus-5-6 at medium, and claude-opus-5-6 at high is fine too. Opus 5.6 needs Claude Code 2.1.354 or later, but a client that pins its own Claude Code, such as an Agent SDK app, last ran 2.1.314. Ran claude-opus-5-5 at an unrecorded effort 2 times, $0.01. A different model or effort changes the output tokens, so what the pick would cost is not measured.\n        Source  Kixel's pick of a default. Anthropic's guidance: https://claude.dev/blog/which-claude-model-should-you-build-with/ https://code.claude.com/docs/en/model-config#choose-an-effort-level https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md\n        Change  by hand, since the model change must wait for a compatible client: check that every client runs Claude Code 2.1.354 or later, then in ~{0}.claude{0}settings.json, set \"model\": \"claude-opus-5-6\"\n",
            std::path::MAIN_SEPARATOR
        )
    );
    // The fixture's Opus main gets a Fable advisor, one rank up. No setting names that main
    // model, which a session ran on, so the card says another session may run another.
    assert!(
        advisor.starts_with("\n  [5/6] Advisor model  not measured\n        none -> fable\n")
            && advisor.contains("Fable ranks one above claude-opus-5-5, the main-session default (the latest recorded main-session model).")
            && advisor.contains("No setting names the main model")
            && advisor.ends_with(&format!(
                "        Change  \"advisorModel\": \"fable\" in ~{0}.claude{0}settings.json\n",
                std::path::MAIN_SEPARATOR
            )),
        "{advisor}"
    );
    // The token-audit skill isn't installed, so its card names the step by hand.
    assert_eq!(
        skill,
        format!(
            "\n  [6/6] Token audit skill  not measured\n        What    An agent skill for Claude Code, Codex, OpenCode and Antigravity that audits Claude Code's and Codex's transcripts for token waste beyond settings.\n        Advice  Missing or out of date for Claude Code in {}. /token-audit has an agent run token-max audit and rank by dollars the waste no setting changes: commands that bust the prompt cache, bloated or repeated tool calls, always-loaded context the sessions never needed, and context they kept rediscovering. It offers each fix and makes it only after a yes. What it saves is not measured.\n        Source  Kixel's pick, token-max's own skill: https://github.com/kixel-ai/token-max/blob/main/docs/reference.md#token-audit-skill\n        Change  by hand, since doctor and vibes write only settings files, not skills: run `token-max skill install --claude-dir {}`, then start a new session. Where token-max isn't on the PATH, such as on a host reached with --ssh, run it as `npx @kixel/crabx token-max`.\n",
            support::native_path("~/.claude"),
            support::native_path("~/.claude")
        )
    );
    assert_eq!(
        std::fs::read_to_string(w.claude.join("settings.json")).unwrap(),
        SETTINGS
    );
    // Settings pretended away are not the ones vibes reads, so --defaults names no count.
    let (_, report, _) = invoke("doctor", &["--defaults"]);
    assert!(!report.contains("token-max vibes"), "{report}");
    // A cap already at the margin, a window at Kixel's and an advisor already set
    // keep their cards, and doctor has nothing to name.
    w.settings(
        r#"{"model":"claude-opus-5-6","promptCacheTtl":"1h","autoCompactWindow":400000,"advisorModel":"fable","cleanupPeriodDays":365,"env":{"BASH_MAX_TIMEOUT_MS":"3300000"}}"#,
    );
    // The missing skill is advice doctor names but no verdict: it leaves the exit code at 0.
    let (status, report, _) = invoke("doctor", &[]);
    assert_eq!(status, 0, "{report}");
    assert!(
        report.contains("token-max vibes has 1 piece of advice"),
        "{report}"
    );
    // Installed, its card is quiet too, so doctor has nothing to name.
    w.skill(&w.claude);
    let (status, report, _) = invoke("doctor", &[]);
    assert_eq!(status, 0, "{report}");
    assert!(!report.contains("token-max vibes"), "{report}");
    let (status, stdout, _) = invoke("vibes", &[]);
    assert_eq!(status, 0);
    // The heading counts advice as doctor does, so the card that advises nothing is not in it.
    assert!(
        stdout.starts_with("token-max vibes: no advice for these settings.\n\n  [1/6] "),
        "{stdout}"
    );
    assert!(
        stdout.contains("\n  [1/6] Bash timeout cap  not measured\n        What    ")
            && stdout.contains("\n  [3/6] Auto-compact window (claude-opus-5-5)  not measured\n        What    ")
            && stdout.contains("\n  [5/6] Advisor model  not measured\n        What    ")
            && stdout.contains("\n  [6/6] Token audit skill  not measured\n        What    ")
            && stdout.contains("Installed for every Claude Code and Codex profile here")
            && stdout.contains("Set to 400k. That is at or under the 400k window Kixel caps it at, so there is nothing to change.")
            && stdout.contains("Capped at 55m, the margin suggested under the 1h cache, the current main-agent cache TTL setting.")
            && !stdout.contains("Change"),
        "{stdout}"
    );
    // Advice has no verdict to tune, evidence to expand or defaults to pretend.
    for extra in [
        &["--details"][..],
        &["--defaults"],
        &["--max-cost-per-use", "2"],
        &["--ssh-scan"],
        &["--bogus"],
    ] {
        let (status, stdout, stderr) = invoke("vibes", extra);
        assert_eq!((status, stdout.as_str()), (2, ""), "{extra:?}");
        assert!(
            stderr.contains(extra[0]) && stderr.contains("token-max vibes --help"),
            "{extra:?}: {stderr}"
        );
    }
    let (status, help, _) = invoke("vibes", &["--help"]);
    assert_eq!(status, 0);
    assert!(help.starts_with("token-max vibes: advice the transcripts can't price"));
    let (_, top, _) = run(&mut command(&w, &["--help"]));
    assert!(
        top.contains("\n  vibes     Advice the transcripts can't price"),
        "{top}"
    );
    // A failed scan is the one way it exits nonzero.
    std::fs::write(w.transcript(), "{\"type\":\"assistant\",\"timestamp\":\"2020-01-01T00:00:00Z\",\"message\":{\"usage\":{\"input_tokens\":\"bad\"}}}\n").unwrap();
    let (status, stdout, stderr) = invoke("vibes", &[]);
    assert_eq!((status, stdout.as_str()), (2, ""), "{stderr}");
}

#[test]
fn vibes_advises_memory_off_when_most_sessions_ran_in_a_repository() {
    let w = Workspace::new();
    // A checkout whose root holds an AGENTS.md, and the fixture's session in a directory
    // under it. Its own .git ends the walk up before this repository's.
    let repo = w.home.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("AGENTS.md"), "synthetic\n").unwrap();
    w.skill(&w.claude);
    // The fixture's session in `cwd`, after an attachment recording the files it loaded.
    let session = |cwd: &Path, loaded: &[&Path]| {
        let files: Vec<Value> = loaded
            .iter()
            .map(|p| {
                // Claude Code types the user's own file apart from the project's.
                let kind = if p.starts_with(&w.claude) {
                    "User"
                } else {
                    "Project"
                };
                json!({"path": p.to_string_lossy(), "content": "synthetic", "type": kind})
            })
            .collect();
        let attachment = json!({
            "type": "attachment", "sessionId": "session-a", "uuid": "attachment-a",
            "timestamp": "2026-11-01T00:00:00Z", "cwd": cwd.to_string_lossy(),
            "attachment": {"type": "instructions", "files": files},
        });
        let mut text = format!("{attachment}\n");
        for line in std::fs::read_to_string(fixture("claude.jsonl"))
            .unwrap()
            .lines()
        {
            let mut record: Value = serde_json::from_str(line).unwrap();
            record["cwd"] = json!(cwd.to_string_lossy());
            text += &format!("{record}\n");
        }
        std::fs::write(w.transcript(), text).unwrap();
    };
    session(&repo.join("src"), &[]);
    // Memory is on by default; a 55m cap under a 1h cache, a window at Kixel's cap,
    // a year of transcripts and an advisor already set leave the other cards quiet.
    w.settings(
        r#"{"model":"claude-opus-5-6","promptCacheTtl":"1h","autoCompactWindow":400000,"advisorModel":"fable","cleanupPeriodDays":365,"env":{"BASH_MAX_TIMEOUT_MS":"3300000"}}"#,
    );
    let base = prices_args(&w);
    let invoke = |name: &str| {
        let mut all = vec![name];
        all.extend(base.iter().map(String::as_str));
        run(&mut command(&w, &all))
    };
    // doctor's measured line gives no verdict here, so vibes has the one piece of advice.
    let (_, report, _) = invoke("doctor");
    assert!(
        report.contains("token-max vibes has 1 piece of advice"),
        "{report}"
    );
    let (status, stdout, stderr) = invoke("vibes");
    assert_eq!((status, stderr.as_str()), (0, ""), "{stdout}");
    let card = &stdout[stdout.find("Auto memory").expect(&stdout)..];
    assert!(
        card.starts_with("Auto memory  not measured\n        on -> off\n"),
        "{stdout}"
    );
    assert!(
        card.contains("Advice  1 of 1 main session (100%) in the window ran in a repository with a CLAUDE.md or AGENTS.md. A lasting fact about a project belongs in that file"),
        "{stdout}"
    );
    let sep = std::path::MAIN_SEPARATOR;
    assert!(
        card.contains(&format!(
            "        Change  \"autoMemoryEnabled\": false in ~{sep}.claude{sep}settings.json\n"
        )),
        "{stdout}"
    );
    // Without the file, the session ran where memory may be the only place for a fact.
    std::fs::remove_file(repo.join("AGENTS.md")).unwrap();
    let (status, stdout, _) = invoke("vibes");
    assert_eq!(status, 0);
    assert!(
        stdout.starts_with("token-max vibes: no advice for these settings."),
        "{stdout}"
    );
    assert!(
        stdout.contains("0 of 1 main session (0%)") && !stdout.contains("on -> off"),
        "{stdout}"
    );
    // A session whose directory is gone counts where its transcript recorded loading a
    // project file from it, and not where it recorded only the user's own, though that sits
    // above every directory in the home.
    let gone = w.home.join("gone");
    let user = w.claude.join("CLAUDE.md");
    session(&gone.join("src"), &[&user, &gone.join("AGENTS.md")]);
    let (_, stdout, _) = invoke("vibes");
    assert!(
        stdout.contains("1 of 1 main session (100%)") && stdout.contains("on -> off"),
        "{stdout}"
    );
    session(&gone.join("src"), &[&user]);
    let (_, stdout, _) = invoke("vibes");
    assert!(
        stdout.contains("0 of 1 main session (0%) in the window ran in a repository with a CLAUDE.md or AGENTS.md, counting as without 1 session whose transcript recorded loading none"),
        "{stdout}"
    );
}

#[test]
fn vibes_suggests_a_year_of_transcripts_unless_claude_already_keeps_one() {
    let w = Workspace::new();
    w.fixture();
    // The transcript's size, as the card rounds it.
    assert_eq!(std::fs::metadata(w.transcript()).unwrap().len(), 2252);
    let base = prices_args(&w);
    let cards = |settings: &str| {
        w.settings(settings);
        let mut all = vec!["vibes"];
        all.extend(base.iter().map(String::as_str));
        let (status, stdout, stderr) = run(&mut command(&w, &all));
        assert_eq!((status, stderr.as_str()), (0, ""), "{stdout}");
        stdout
    };
    let file = format!("~{0}.claude{0}settings.json", std::path::MAIN_SEPARATOR);
    // Unset is Claude Code's 30 days; the card counts the disk the transcripts read take.
    let unset = cards("{}");
    assert!(
        unset.contains("  [2/7] Transcript retention  not measured\n        30 days -> 365 days\n        What    How long Claude Code keeps session transcripts before its startup sweep deletes them.\n        Advice  Claude Code deletes eligible transcripts after 30 days, so token-max has less history to replay. The transcripts token-max read take "),
        "{unset}"
    );
    assert!(
        unset.contains(&format!("The setting only stops future deletion: history already deleted is gone. Not set; it would go in {file}:cleanupPeriodDays.")),
        "{unset}"
    );
    assert!(
        unset.contains(&format!(
            "        Change  \"cleanupPeriodDays\": 365 in {file}\n"
        )),
        "{unset}"
    );
    assert!(unset.contains("take 2.3 kB today."), "{unset}");
    // A shorter period set in the file is edited where it is.
    let short = cards(r#"{"cleanupPeriodDays":90}"#);
    assert!(short.contains("        90 days -> 365 days\n"), "{short}");
    assert!(
        short.contains(&format!("Set in {file}:cleanupPeriodDays.")),
        "{short}"
    );
    // A year or more, or a value Claude Code rejects, advises nothing.
    for settings in [
        r#"{"cleanupPeriodDays":365}"#,
        r#"{"cleanupPeriodDays":3650}"#,
        r#"{"cleanupPeriodDays":0}"#,
        r#"{"cleanupPeriodDays":"90"}"#,
    ] {
        assert!(
            !cards(settings).contains("Transcript retention"),
            "{settings}"
        );
    }
}

#[test]
fn claude_ttl_sensitivity() {
    for sidechain in [false, true] {
        let w = Workspace::new();
        w.settings(r#"{"promptCacheTtl":"1h","subagentPromptCacheTtl":"1h"}"#);
        let record = |minute, session: &str, source: &str, ttl: &str, write, read| {
            let mut r = support::cache_request(minute, ttl, write, read);
            r["isSidechain"] = json!(sidechain);
            r["sessionId"] = json!(session);
            r["querySource"] = json!(source);
            r
        };
        let first = record(10, "controlled", "sdk", "1h", 100_000, 0);
        let next = record(20, "controlled", "sdk", "1h", 0, 100_000);
        let old = record(0, "other", "other", "5m", 100_000, 0);
        std::fs::write(w.transcript(), format!("{old}\n{first}\n{next}\n")).unwrap();
        let report = analysis(&w, |d| d.claude_dirs.push(native_path(&w.claude)), 1.0);
        assert_eq!(
            report.scan.requests[0].requested_ttl.map(|t| t.as_str()),
            Some("5m")
        );
        let CheckResult::Ttl(t) = check(
            &report,
            |c| matches!(c, CheckResult::Ttl(t) if t.sensitivity.mismatched_parts > 0),
        ) else {
            unreachable!()
        };
        assert_eq!(t.base.action, Action::Advisory);
        assert!(t.base.recommended.is_none());
        assert!(t.base.savings_usd.is_none());
        let fixed = t
            .sensitivity
            .mismatch_fixed_comparison_cost
            .as_ref()
            .unwrap();
        for (cost, five, hour) in [(&t.comparison_cost, 1.50, 1.62), (fixed, 1.50, 1.32)] {
            assert_eq!(cost.five_minutes.total_usd.map(Usd::to_f64), Some(five));
            assert_eq!(cost.one_hour.total_usd.map(Usd::to_f64), Some(hour));
        }
        let doctor = |extra: &[&str], expected| {
            let (status, out, err) = run(&mut command(&w, &args(&prices_args(&w), extra)));
            assert_eq!(status, expected, "{err}\n{out}");
            out
        };
        let heading = if sidechain {
            "Subagent prompt cache TTL"
        } else {
            "Main-agent prompt cache TTL"
        };
        let out = doctor(&["--details", "--diff"], 0);
        assert_eq!(report_line(&out, heading).0, "unknown");
        assert!(out.contains("no settings edit is offered"), "{out}");
        assert!(out.contains("Mismatch-fixed 1h cache comparison"));
        assert!(out.contains("No changes recommended"), "{out}");
        assert!(!out.contains("@@"));

        // In a single cohort the default window starts at the switch to 1h.
        let since = ["--details", "--since", "2026-10-31"];
        for (write, reverses) in [(100_000, true), (1_000, false)] {
            let old = record(0, "other", "sdk", "5m", write, 0);
            std::fs::write(w.transcript(), format!("{old}\n{first}\n{next}\n")).unwrap();
            let out = doctor(&["--details"], 0);
            assert_eq!(report_line(&out, heading).0, "keep");
            assert!(!out.contains("TTL-mismatch sensitivity"));
            let out = doctor(&since, 0);
            assert_eq!(
                report_line(&out, heading).0,
                if reverses { "unknown" } else { "keep" }
            );
            assert!(out.contains("TTL-mismatch sensitivity"), "{out}");
            assert_eq!(
                out.contains("no settings edit is offered"),
                reverses,
                "{out}"
            );
        }
        std::fs::write(w.transcript(), format!("{first}\n{next}\n")).unwrap();
        let out = doctor(&["--defaults", "--details"], 1);
        assert!(!out.contains("TTL-mismatch sensitivity"));
        assert_eq!(report_line(&out, heading).0, "change");
        assert!(out.contains("1h cache comparison: $0.82"), "{out}");
    }
}

#[test]
fn a_tool_only_recommendation_sets_exit_one() {
    let w = Workspace::new();
    w.settings(r#"{"promptCacheTtl":"1h","subagentPromptCacheTtl":"1h"}"#);
    let tools: Vec<Value> = ["read", "write"]
        .map(|tool| {
            json!({
                "name": format!("mcp__docs__{tool}"),
                "description": "synthetic schema ".repeat(50),
                "input_schema": {"type": "object"}
            })
        })
        .into();
    let calls: Vec<Value> = (0..20).map(|i| json!({"type": "tool_use", "id": format!("call-{i}"), "name": "mcp__docs__read", "input": {}})).collect();
    let records = [
        json!({"type": "api-request", "id": "api", "sessionId": "session", "timestamp": "2026-11-01T00:00:00Z", "params": {
            "model": "claude-opus-5-5", "system": "synthetic system", "messages": [], "tools": tools
        }}),
        json!({"type": "assistant", "uuid": "block", "sessionId": "session", "timestamp": "2026-11-01T00:00:01Z", "entrypoint": "sdk-ts", "requestRef": "api", "message": {
            "id": "message", "model": "claude-opus-5-5", "content": calls, "usage": {
                "input_tokens": 1000, "output_tokens": 100, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}, "service_tier": "standard", "speed": "standard", "inference_geo": "global"
            }
        }}),
    ];
    let lines = records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(w.transcript(), lines).unwrap();
    let base = prices_args(&w);
    let (status, stdout, stderr) = run(&mut command(
        &w,
        &args(&base, &["--max-cost-per-use", "0.001"]),
    ));
    assert_eq!(status, 1, "{stderr}\n{stdout}");
    assert!(stdout.contains("mcp__docs__write"), "{stdout}");
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let closed = command(&w, &args(&base, &["--max-cost-per-use", "0.001"]))
        .stdout(Stdio::from(writer))
        .output()
        .unwrap();
    assert_eq!(closed.status.code(), Some(1), "{closed:?}");
    assert!(closed.stderr.is_empty(), "{closed:?}");
    let report = analysis(&w, |d| d.claude_dirs = vec![native_path(&w.claude)], 0.001);
    assert!(report.checks.iter().all(|c| c.action() != Action::Change));
    let server = report.context.iter().find(|c| c.name == "docs").unwrap();
    assert_eq!(server.verdict, Some(Verdict::Keep));
    let write = server
        .details
        .iter()
        .find(|c| c.name == "mcp__docs__write")
        .unwrap();
    assert_eq!(write.verdict, Some(Verdict::Off));
}

#[test]
fn doctor_keeps_scan_entries_unless_since_is_relative() {
    let w = Workspace::new();
    w.fixture();
    // A transcript written in the 2 s before a scan is read but not kept.
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let file = std::fs::File::options()
        .write(true)
        .open(w.transcript())
        .unwrap();
    file.set_modified(past).unwrap();
    let scan = w.home.join(".cache/token-max/scan");
    let entries = || std::fs::read_dir(&scan).map_or(0, |dir| dir.count());
    let doctor = |extra: &[&str]| {
        let args = [&["doctor", "--plain", "--no-interactive"], extra].concat();
        let (status, _, stderr) = run(&mut command(&w, &args));
        assert!(status < 2, "{stderr}");
    };
    doctor(&["--since", "7d"]);
    assert_eq!(entries(), 0, "a relative window's bound moves every run");
    doctor(&["--since", "2026-10-01"]);
    assert_eq!(entries(), 1);
}

/// The synthetic fixture rewritten so one recorded summary precedes four large writes.
fn compaction_transcript() -> String {
    let records: Vec<Value> = std::fs::read_to_string(fixture("claude.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut api = records[0].clone();
    api["id"] = json!("sample-api");
    let mut message = records[1].clone();
    message["requestRef"] = json!("sample-api");
    message["timestamp"] = json!("2026-11-01T00:00:01Z");
    let base = message["message"]["usage"].clone();
    let usage = |write: i64, input: i64, output: i64| {
        let mut u = base.clone();
        u["input_tokens"] = json!(input);
        u["output_tokens"] = json!(output);
        u["cache_creation_input_tokens"] = json!(write);
        u["cache_creation"] =
            json!({"ephemeral_5m_input_tokens": write, "ephemeral_1h_input_tokens": 0});
        u
    };
    let initial = usage(20000, 0, 10);
    let mut first = initial.clone();
    first["type"] = json!("message");
    let mut summary = usage(0, 300_000, 2000);
    summary["type"] = json!("compaction");
    message["message"]["usage"] = initial.clone();
    message["message"]["usage"]["iterations"] = json!([first, summary]);
    let mut boundary = records.last().unwrap().clone();
    boundary["timestamp"] = json!("2026-11-01T00:00:02Z");
    boundary["requestRef"] = json!("sample-api");
    boundary["compactMetadata"] =
        json!({"trigger": "auto", "preTokens": 300_000, "postTokens": 2000});
    let mut resume = message.clone();
    resume.as_object_mut().unwrap().remove("requestRef");
    resume["uuid"] = json!("sample-resumed-block");
    resume["message"]["id"] = json!("sample-resume");
    resume["timestamp"] = json!("2026-11-01T00:00:03Z");
    resume["message"]["usage"] = initial.clone();
    let mut lines = vec![api, message.clone(), boundary, resume];
    for i in 0..4 {
        let mut r = message.clone();
        r.as_object_mut().unwrap().remove("requestRef");
        r["uuid"] = json!(format!("large-block-{i}"));
        r["message"]["id"] = json!(format!("large-{i}"));
        r["timestamp"] = json!(format!("2026-11-01T0{}:00:00Z", i + 1));
        let mut large = initial.clone();
        large["type"] = json!("message");
        large["cache_creation_input_tokens"] = json!(150_000);
        large["cache_creation"] =
            json!({"ephemeral_5m_input_tokens": 150_000, "ephemeral_1h_input_tokens": 0});
        r["message"]["usage"] = initial.clone();
        r["message"]["usage"]["iterations"] = json!([large]);
        lines.push(r);
    }
    lines.iter().map(|r| format!("{r}\n")).collect()
}

#[test]
fn renders_priced_compaction_windows_alongside_ttl_checks() {
    let w = Workspace::new();
    std::fs::write(w.transcript(), compaction_transcript()).unwrap();
    w.settings(r#"{"promptCacheTtl":"5m","autoCompactWindow":400000}"#);
    let base = prices_args(&w);
    let report = analysis(&w, |d| d.claude_dirs = vec![native_path(&w.claude)], 1.0);
    let CheckResult::Compaction(result) =
        check(&report, |c| matches!(c, CheckResult::Compaction(_)))
    else {
        unreachable!()
    };
    assert_eq!(result.base.action, Action::Change);
    assert_eq!(result.base.current, Some(400_000));
    assert_eq!(result.base.recommended, Some(100_000));
    let (status, stdout, stderr) = run(&mut command(&w, &args(&base, &["--details", "--plain"])));
    assert_eq!(status, 1, "{stderr}");
    assert_eq!(stderr, "");
    for value in [
        "claude-cache-ttl",
        "CHANGE  compaction-window",
        "Current: 400000 tokens",
        "Suggested: 100000 tokens",
        "Conditional TTL baseline",
        "Added compaction",
        "Geometry basis",
        "compaction loses detail",
        &result.base.owner.to_string(),
    ] {
        assert!(stdout.contains(value), "{value}");
    }
    let lower = stdout.to_lowercase();
    for forbidden in ["synthetic_private", "\x1b", "total sav"] {
        assert!(!lower.contains(forbidden), "{forbidden}");
    }
}

/// The offset of an option row's description, as `/^ {2}-.*? {2,}(?=\S)/` matches it.
fn description_column(row: &str) -> Option<usize> {
    let rest = row.strip_prefix("  -")?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let run = bytes[i..].iter().take_while(|&&b| b == b' ').count();
        if run >= 2 && i + run < bytes.len() {
            return Some(3 + i + run);
        }
        i += run.max(1);
    }
    None
}

#[test]
fn text_handles_all_clear_empty_windows_missing_histories_bundled_and_file_prices_and_help() {
    let w = Workspace::new();
    let base = prices_args(&w);
    let invoke = |extra: &[&str]| run(&mut command(&w, &args(&base, extra)));
    let (status, stdout, stderr) = invoke(&[]);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(stderr, "");
    assert!(stdout.contains("No transcript histories found"));
    assert!(stdout.contains("--claude-dir"));
    w.fixture();
    w.settings(r#"{"promptCacheTtl":"1h"}"#);
    let (status, stdout, stderr) = invoke(&["--plain"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(stdout.contains("\n  No changes recommended"));
    assert!(stdout.lines().any(|l| l.starts_with("  keep     ")));
    assert!(!stdout.contains('\x1b') && !stdout.contains('→'));
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"));
    assert_eq!(stderr, "");
    let (status, stdout, stderr) = invoke(&["--since", "2027-01-01"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(stdout.contains("No requests found"));
    assert!(stdout.contains("earlier --since"));
    let claude = native_path(&w.claude);
    let (status, stdout, stderr) = run(&mut command(&w, &["doctor", "--claude-dir", &claude]));
    assert!(status < 2, "{stderr}");
    assert!(stdout.contains("Prices: bundled from https://models.dev/api.json ("));
    assert!(invoke(&[]).1.contains("Prices: read from "));
    let absent = native_path(w.home.join("absent-prices"));
    let (status, stdout, stderr) = run(&mut command(
        &w,
        &["doctor", "--claude-dir", &claude, "--prices-file", &absent],
    ));
    assert_eq!(status, 2);
    assert_eq!(stdout, "");
    assert!(stderr.contains("cannot read price file"));
    // The price cache and the release check are gone, and so are the flags that skipped them.
    for gone in [&["--offline"][..], &["--price-cache", &absent]] {
        let (status, _, stderr) = invoke(gone);
        assert_eq!(status, 2);
        assert!(stderr.contains("unknown option"), "{stderr}");
    }
    let (status, help, stderr) = invoke(&["--help"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(help.lines().any(|l| l.starts_with("  --since ")));
    assert!(
        help.lines()
            .any(|l| l.starts_with("  token-max doctor --since "))
    );
    for row in help.lines().filter(|l| l.starts_with("  -")) {
        assert_eq!(description_column(row), Some(26), "{row}");
    }
    let (status, stdout, stderr) = invoke(&["--bogus"]);
    assert_eq!(status, 2);
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "token-max: unknown option \"--bogus\"; use token-max doctor --help\n"
    );
    let (status, _, stderr) = invoke(&["--max-cost-per-use", "lots"]);
    assert_eq!(status, 2);
    assert!(stderr.contains("--max-cost-per-use requires a dollar amount"));
    for flag in [
        "--since",
        "--max-cost-per-use",
        "--claude-dir",
        "--codex-dir",
        "--details",
        "--plain",
        "NO_COLOR",
        "on a terminal: exit 0",
        "Otherwise: exit 0",
        "--version",
    ] {
        assert!(help.contains(flag), "{flag}");
    }
    assert!(!help.contains("--json"));
}

#[test]
fn arguments_follow_strict_parse_args() {
    let w = Workspace::new();
    let base = prices_args(&w);
    let invoke = |extra: &[&str]| run(&mut command(&w, &args(&base, extra)));
    for (extra, message) in [
        (
            &["positional"][..],
            "unexpected positional argument at position 5",
        ),
        (
            &["--json"],
            "--json is unavailable. Use token-max sessions or token-max audit for JSON",
        ),
        (&["--plain=1"], "--plain does not take a value"),
        (&["--since"], "--since requires a value"),
        (&["--since", "-x"], "--since requires a value"),
        (&["-x"], "unknown option \"-x\""),
        (&["-vx"], "unknown option \"-x\""),
        (
            &["--", "positional"],
            "unexpected positional argument at position 6",
        ),
        (&["--no-json"], "unknown option \"--no-json\""),
        (
            &["--harness", "codex"],
            "--harness goes after token-max sessions",
        ),
        (&["--ssh-scan"], "--ssh-scan conflicts with --claude-dir"),
        (&["--diff=1"], "--diff does not take a value"),
        (
            &["--diff", "--defaults"],
            "--diff conflicts with --defaults",
        ),
        (&["--check="], "--check requires a name"),
        (&["--check"], "--check requires a value"),
        (
            &["--billing", "monthly"],
            "--billing takes plan, api, PROFILE=plan or PROFILE=api, not \"monthly\"",
        ),
        (
            &["--billing", "plan", "--billing", "api"],
            "--billing answers for every profile more than once",
        ),
        (
            &["--billing", "~/.claude=plan", "--billing", "~/.claude/=api"],
            "--billing answers for \"~/.claude\" more than once",
        ),
        (
            &["--billing", "=plan"],
            "--billing requires a profile before =",
        ),
        (&["--billing"], "--billing requires a value"),
    ] {
        let (status, stdout, stderr) = invoke(extra);
        assert_eq!((status, stdout.as_str()), (2, ""), "{extra:?}");
        assert_eq!(
            stderr,
            format!("token-max: {message}; use token-max doctor --help\n")
        );
    }
    // Help wins over version at the top level, including in a short group.
    let top = |args: &[&str]| run(&mut command(&w, args));
    let opaque = "https://user:SYNTHETIC_PRIVATE_TOKEN@host/o/r";
    assert_eq!(
        top(&["audit", "--all", "--", opaque]),
        (2, String::new(), "{\"error\":\"unexpected positional argument at position 3; use token-max audit --help\"}\n".into())
    );
    let (status, stdout, _) = top(&["-hv"]);
    assert_eq!(
        (status, stdout.starts_with("token-max: agent settings")),
        (0, true)
    );
    let (status, stdout, _) = top(&["-v", "--"]);
    assert_eq!(
        (status, stdout),
        (0, format!("{}\n", env!("CARGO_PKG_VERSION")))
    );
    for prefix in [
        &[][..],
        &["doctor"],
        &["vibes"],
        &["sessions"],
        &["audit"],
        &["skill"],
        &["skill", "audit"],
        &["skill", "install"],
        &["audit", "slice"],
    ] {
        for flag in ["-v", "--version"] {
            let args = [prefix, &[flag]].concat();
            assert_eq!(
                top(&args),
                (0, format!("{}\n", env!("CARGO_PKG_VERSION")), String::new()),
                "{args:?}"
            );
        }
    }
    // `vibes` takes the questions' flags, and none of the report's.
    for flag in ["--diff", "--changes-only"] {
        assert_eq!(
            top(&["vibes", flag]),
            (
                2,
                String::new(),
                format!(
                    "token-max: {flag} goes after token-max doctor; use token-max vibes --help\n"
                )
            )
        );
    }
    for args in [
        &["sessions", "--no-interactive"][..],
        &["audit", "--billing", "plan"],
    ] {
        let (status, _, stderr) = top(args);
        assert_eq!(status, 2, "{args:?}");
        assert!(
            stderr.contains("goes after token-max doctor or vibes"),
            "{stderr}"
        );
    }
    let (status, stdout, stderr) = top(&[]);
    assert_eq!((status, &*stdout), (2, ""));
    assert!(stderr.starts_with("token-max: agent settings") && stderr.contains("\n  doctor "));
    let (status, _, stderr) = top(&["--since", "2026-11-01"]);
    assert_eq!(status, 2);
    assert_eq!(
        stderr,
        "token-max: --since goes after token-max doctor, vibes, sessions or audit; use --help\n"
    );
    for (arg, message) in [
        ("report", "unknown command at position 1"),
        ("--bogus", "unknown option \"--bogus\""),
        ("-x", "unknown option \"-x\""),
    ] {
        let (status, _, stderr) = top(&[arg]);
        assert_eq!(status, 2, "{arg}");
        assert_eq!(
            stderr,
            format!("token-max: {message}; use --help\n"),
            "{arg}"
        );
    }
    for (value, message) in [
        ("2026-11", "--since requires YYYY-MM-DD"),
        ("2026-11-01T00:00:00", "--since requires YYYY-MM-DD"),
        ("2026-02-30", "invalid --since date"),
        ("2026-11-01Tnoon Z", "invalid --since date"),
    ] {
        let (status, _, stderr) = invoke(&["--since", value]);
        assert_eq!(status, 2, "{value}");
        assert!(stderr.contains(message), "{value}: {stderr}");
    }
    for value in ["$0.50", "2", "0.5"] {
        assert_ne!(invoke(&["--max-cost-per-use", value]).0, 2, "{value}");
    }
    for value in ["", "1.", ".5", "1e3", "-1"] {
        let (status, _, stderr) = invoke(&[&format!("--max-cost-per-use={value}")]);
        assert_eq!(status, 2, "{value}");
        assert!(stderr.contains("requires a dollar amount"), "{value}");
    }
}

#[test]
fn doctor_selects_lines_shows_masked_diffs_and_takes_billing_answers() {
    // One line, so the diff's context holds the variable beside the edited TTL.
    const SETTINGS: &str =
        r#"{"promptCacheTtl":"5m","env":{"SYNTHETIC_TOKEN":"SYNTHETIC_SECRET_VALUE"}}"#;
    let w = Workspace::new();
    w.fixture();
    w.settings(SETTINGS);
    let base = prices_args(&w);
    let invoke = |extra: &[&str]| run(&mut command(&w, &args(&base, extra)));
    let (status, whole, stderr) = invoke(&[]);
    assert_eq!(status, 1, "{stderr}");
    assert!(!whole.contains("DIFF") && !whole.contains("Showing only"));

    let (status, stdout, stderr) = invoke(&["--diff"]);
    assert_eq!(status, 1, "{stderr}");
    // The report is the same, ending with the diff.
    let (report, diff) = stdout
        .split_once(&format!(
            "\n  DIFF  {}\n",
            native_path("~/.claude/settings.json")
        ))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert_eq!(whole.split_once("\n  token-max vibes").unwrap().0, report);
    assert!(
        diff.contains(r#"  - {"promptCacheTtl":"5m","env":{"SYNTHETIC_TOKEN":"****"}}"#),
        "{diff}"
    );
    assert!(diff.contains(r#"  +   "promptCacheTtl": "1h","#), "{diff}");
    assert!(
        diff.contains(r#"  +     "SYNTHETIC_TOKEN": "****""#),
        "{diff}"
    );
    assert!(!format!("{stdout}{stderr}").contains("SYNTHETIC_SECRET_VALUE"));
    let settings = std::fs::read_to_string(w.claude.join("settings.json")).unwrap();
    assert_eq!(settings, SETTINGS);

    // A check keeps the lines it names and their edits, under the whole report's headline,
    // and the exit code follows them.
    let (status, stdout, stderr) = invoke(&["--check", "PROMPT CACHE"]);
    assert_eq!(status, 1, "{stderr}");
    assert!(stdout.contains("\n  1 change recommended.\n"), "{stdout}");
    assert!(
        stdout.contains("Showing only the lines matching --check PROMPT CACHE;"),
        "{stdout}"
    );
    assert!(
        stdout.contains("  change   Main-agent prompt cache TTL "),
        "{stdout}"
    );
    assert!(
        stdout.contains("  unknown  Subagent prompt cache TTL "),
        "{stdout}"
    );
    assert!(!stdout.contains("Fast mode") && !stdout.contains("Auto memory"));
    let edits = format!(
        "  EDITS  {}\n    promptCacheTtl = \"1h\"\n",
        native_path("~/.claude/settings.json")
    );
    assert!(stdout.contains(&edits), "{stdout}");
    let (status, stdout, stderr) = invoke(&["--check", "fast mode", "--check", "auto memory"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(stdout.contains("  keep     Fast mode "), "{stdout}");
    assert!(
        !stdout.contains("CHANGES") && !stdout.contains("EDITS"),
        "{stdout}"
    );
    let (status, stdout, stderr) = invoke(&["--changes-only", "--diff"]);
    assert_eq!(status, 1, "{stderr}");
    assert!(stdout.contains("Showing only the changes;") && stdout.contains("  DIFF  "));
    assert!(!stdout.contains("EVERYTHING ELSE") && !stdout.contains("Fast mode"));
    // A check whose line has no change shows no diff.
    let (_, stdout, _) = invoke(&["--diff", "--check", "fast mode"]);
    assert!(!stdout.contains("DIFF"), "{stdout}");
    let (status, stdout, stderr) = invoke(&["--check", "nope"]);
    assert_eq!((status, stdout.as_str()), (2, ""));
    assert_eq!(
        stderr,
        "token-max: --check \"nope\" matches no line of the report; use token-max doctor --help\n"
    );

    // How the profile pays picks its main TTL's default; the profile is named as the
    // question names it, or by its path.
    let unknown = "default 1h on a Claude plan, 5m on usage credits or an API key";
    assert!(whole.contains(unknown), "{whole}");
    let claude = native_path(&w.claude);
    for (answer, default) in [
        ("plan", "default 1h, "),
        // On the API, 5m is the main TTL's default, so the setting differs from none.
        ("~/.claude=api", "No setting was found to differ"),
        (&format!("{claude}=plan"), "default 1h, "),
    ] {
        let (status, stdout, stderr) = invoke(&["--billing", answer]);
        assert!(status < 2, "{answer}: {stderr}");
        assert!(
            stdout.contains(default) && !stdout.contains(unknown),
            "{answer}: {stdout}"
        );
    }
    let (status, stdout, stderr) = invoke(&["--billing", "~/.claude-work=plan"]);
    assert_eq!((status, stdout.as_str()), (2, ""));
    assert_eq!(
        stderr,
        "token-max: --billing names \"~/.claude-work\", which is not a Claude profile on the Anthropic API with transcripts on any host read; no report produced\n"
    );
}

#[test]
fn sessions_prints_one_json_line_per_session_and_only_takes_its_options() {
    let w = Workspace::new();
    w.fixture();
    let before = std::fs::read(w.transcript()).unwrap();
    let base = prices_args(&w);
    let invoke = |extra: &[&str]| {
        let mut all = vec!["sessions"];
        all.extend(base.iter().map(String::as_str).chain(extra.iter().copied()));
        run(&mut command(&w, &all))
    };
    let (status, stdout, stderr) = invoke(&[]);
    assert_eq!((status, &*stderr), (0, ""));
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"));
    assert_eq!(std::fs::read(w.transcript()).unwrap(), before);
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["harness"], "claude");
    assert_eq!(lines[0]["session"], "session-a");
    assert_eq!(lines[0]["files"], json!([native_path(w.transcript())]));
    assert!(lines[0]["costUsd"].as_f64().unwrap() > 0.0);
    // This host, and no directory to find a checkout in.
    for field in ["host", "cwd", "repositories", "repositoriesSource"] {
        assert_eq!(lines[0].get(field), Some(&Value::Null), "{field}");
    }
    // After the fixture's requests, nothing is selected.
    assert_eq!(
        invoke(&["--since", "2030-01-01"]),
        (0, String::new(), String::new())
    );
    for (extra, message) in [
        (
            &["--json"][..],
            "--json is unnecessary here because this command already writes JSON",
        ),
        (&["--details"], "--details goes after token-max doctor"),
        (
            &["--max-cost-per-use", "1"],
            "--max-cost-per-use goes after token-max doctor",
        ),
        (
            &["--harness", "t3"],
            "--harness requires claude, codex, opencode or antigravity",
        ),
        (
            &["--limit", "0"],
            "--limit requires a whole number above zero",
        ),
        (&["--descendants"], "--descendants requires --session"),
        (&["--session="], "--session requires a native session ID"),
        (
            &["--session", "session a"],
            "--session requires a native session ID",
        ),
    ] {
        let (status, stdout, stderr) = invoke(extra);
        assert_eq!((status, &*stdout), (2, ""), "{extra:?}");
        let error: Value = serde_json::from_str(&stderr).unwrap();
        assert!(
            error["error"].as_str().unwrap().starts_with(message),
            "{stderr}"
        );
    }
    assert_eq!(invoke(&["--harness", "claude", "--limit", "1"]).1, stdout);
    // Only the sessions asked for, exactly; an ID no session has prints nothing.
    assert_eq!(
        invoke(&["--session", "missing", "--session=session-a"]),
        (0, stdout.clone(), String::new())
    );
    for extra in [
        &["--session", "missing"][..],
        &["--session", "session"],
        &["--session", "session-a", "--since", "2030-01-01"],
        &["--session", "session-a", "--harness", "codex"],
    ] {
        assert_eq!(
            invoke(extra),
            (0, String::new(), String::new()),
            "{extra:?}"
        );
    }
    let (status, _, stderr) = run(&mut command(&w, &["doctor", "--session", "session-a"]));
    assert_eq!(status, 2);
    assert!(
        stderr.contains("--session goes after token-max sessions"),
        "{stderr}"
    );
    assert_eq!(
        invoke(&["--harness", "codex"]),
        (0, String::new(), String::new())
    );
    let (status, help, _) = invoke(&["--help"]);
    assert!(status == 0 && help.starts_with("token-max sessions:"));
    let (_, help, _) = run(&mut command(&w, &["--help"]));
    assert!(help.contains("\n  sessions "), "{help}");
}

#[test]
fn closing_stdout_exits_cleanly_for_reports_and_machine_output() {
    let w = Workspace::new();
    w.fixture();
    w.settings(r#"{"promptCacheTtl":"1h"}"#);
    let base = prices_args(&w);
    for name in ["doctor", "sessions"] {
        let mut args = vec![name];
        args.extend(base.iter().map(String::as_str));
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = command(&w, &args)
            .stdout(Stdio::from(writer))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
        assert!(output.stderr.is_empty(), "{name}: {output:?}");
    }
}

#[test]
fn relative_since_reaches_all_scan_commands() {
    let w = Workspace::new();
    w.fixture();
    let base = prices_args(&w);
    for name in ["doctor", "vibes", "sessions", "audit"] {
        let mut args = vec![name, "--since", "24h"];
        args.extend(base.iter().map(String::as_str));
        if name == "audit" {
            args.push("--all");
        }
        let (status, _, stderr) = run(&mut command(&w, &args));
        assert!(
            status < 2 && stderr.is_empty(),
            "{name}: {status}: {stderr}"
        );
    }
}

/// `--opencode-dir` selects an OpenCode data directory alone, whose database it reads
/// without writing, and exports each session once.
#[test]
fn sessions_exports_an_opencode_database_the_directory_flag_selects() {
    let w = Workspace::new();
    let dir = w.home.join("opencode-data");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("opencode.db");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("PRAGMA synchronous=OFF;").unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
           version TEXT NOT NULL, time_created INTEGER NOT NULL);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
           type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL,
           data TEXT NOT NULL);
         INSERT INTO session_v2 VALUES ('ses_one', NULL, '/work', '2.2.0', 1767225600000);",
    )
    .unwrap();
    let step = json!({
        "model": {"id": "zen-flash", "providerID": "opencode"},
        "time": {"created": 1767225601000_i64, "completed": 1767225602000_i64},
        "tokens": {"input": 1000, "output": 10, "reasoning": 0, "cache": {"read": 0, "write": 0}},
        "content": [{"type": "text", "text": "SYNTHETIC_PRIVATE"}],
    });
    db.execute(
        "INSERT INTO session_message VALUES ('msg_one', 'ses_one', 'assistant', 1, 1, ?1)",
        [step.to_string()],
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&file).unwrap();
    // The Claude fixture is left out: a directory flag limits the run to what it selects.
    w.fixture();
    let prices = native_path(fixture("prices.json"));
    let dir = native_path(&dir);
    let args = ["sessions", "--opencode-dir", &dir, "--prices-file", &prices];
    let (status, stdout, stderr) = run(&mut command(&w, &args));
    assert_eq!((status, &*stderr), (0, ""));
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"));
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{stdout}");
    assert_eq!(lines[0]["harness"], "opencode");
    assert_eq!(lines[0]["session"], "ses_one");
    assert_eq!(lines[0]["files"], json!([native_path(&file)]));
    assert_eq!(lines[0]["complete"], true);
    // 1,000 input and 10 output tokens at the fixture's $1 and $4 per million.
    assert!((lines[0]["costUsd"].as_f64().unwrap() - 0.00104).abs() < 1e-12);
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

/// A step OpenCode 2.4.4 or later may have recorded at its context size rather than as billed
/// prices only its output, and leaves its session incomplete, even in a session an earlier
/// version created and priced in full.
#[test]
fn sessions_prices_only_the_output_of_a_step_recorded_at_its_context_size() {
    let w = Workspace::new();
    let dir = w.home.join("opencode-data");
    std::fs::create_dir_all(&dir).unwrap();
    let db = rusqlite::Connection::open(dir.join("opencode.db")).unwrap();
    db.execute_batch("PRAGMA synchronous=OFF;").unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
           version TEXT NOT NULL, time_created INTEGER NOT NULL);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
           type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL,
           data TEXT NOT NULL);
         INSERT INTO session_v2 VALUES ('ses_one', NULL, '/work', '2.4.3', 1796000000000);",
    )
    .unwrap();
    // One step before OpenCode began storing context sizes on 2026-12-02 at 19:49:12 UTC,
    // and one after.
    for (seq, created) in [(1, 1_796_240_951_999_i64), (2, 1_796_240_952_000)] {
        let step = json!({
            "model": {"id": "claude-opus-5-5", "providerID": "anthropic"},
            "time": {"created": created, "completed": created + 1000},
            "tokens": {"input": 1000, "output": 10, "reasoning": 0,
                "cache": {"read": 0, "write": 0}},
        });
        db.execute(
            "INSERT INTO session_message VALUES (?1, 'ses_one', 'assistant', ?2, ?3, ?4)",
            rusqlite::params![format!("msg_{seq}"), seq, created, step.to_string()],
        )
        .unwrap();
    }
    drop(db);
    w.fixture();
    let prices = native_path(fixture("prices.json"));
    let dir = native_path(&dir);
    let args = ["sessions", "--opencode-dir", &dir, "--prices-file", &prices];
    let (status, stdout, stderr) = run(&mut command(&w, &args));
    assert_eq!((status, &*stderr), (0, ""));
    let line: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(line["complete"], false);
    let model = &line["models"][0];
    assert_eq!(model["requests"], 2);
    // Only the earlier step's input is known as billed.
    assert_eq!(model["inputTokens"], 1000);
    assert_eq!(model["outputTokens"], 20);
    // 1,000 input at $4 per million, and each step's 10 output at $20 per million.
    assert!((line["costUsd"].as_f64().unwrap() - 0.0044).abs() < 1e-12);
}

/// `--antigravity-dir` selects an Antigravity directory alone and exports each conversation
/// with a recorded request, its effort split from the recorded model, and no text.
#[test]
fn sessions_exports_antigravity_conversations_the_directory_flag_selects() {
    let w = Workspace::new();
    let root = w.home.join("agy");
    let logs = root.join("brain/conv-1/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let steps = [
        json!({"step_index": 0, "type": "USER_INPUT", "created_at": "2026-01-01T00:00:00Z",
               "content": "SYNTHETIC_PRIVATE"}),
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "created_at": "2026-01-01T00:00:01Z",
               "model": "gemini-4-neon-high", "input_tokens": 1000, "cache_read_tokens": 0,
               "output_tokens": 10, "thinking": "SYNTHETIC_PRIVATE"}),
    ];
    let file = logs.join("transcript.jsonl");
    let text: String = steps.iter().map(|s| format!("{s}\n")).collect();
    std::fs::write(&file, &text).unwrap();
    w.fixture();
    let prices = native_path(fixture("prices.json"));
    let dir = native_path(&root);
    let args = [
        "sessions",
        "--antigravity-dir",
        &dir,
        "--prices-file",
        &prices,
    ];
    let (status, stdout, stderr) = run(&mut command(&w, &args));
    assert_eq!((status, &*stderr), (0, ""));
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"));
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{stdout}");
    assert_eq!(lines[0]["harness"], "antigravity");
    assert_eq!(lines[0]["session"], "conv-1");
    assert_eq!(lines[0]["files"], json!([native_path(&file)]));
    assert_eq!(lines[0]["models"][0]["model"], "gemini-4-neon");
    assert_eq!(lines[0]["models"][0]["effort"], "high");
    assert_eq!(lines[0]["complete"], true);
    // 1,000 input and 10 output tokens at the fixture's $3 and $15 per million.
    assert!((lines[0]["costUsd"].as_f64().unwrap() - 0.00315).abs() < 1e-12);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    // A step Antigravity is still writing leaves the cost a lower bound.
    std::fs::write(&file, format!("{text}{{\"step_index\": 2")).unwrap();
    let (status, stdout, stderr) = run(&mut command(&w, &args));
    assert_eq!((status, &*stderr), (0, ""));
    let line: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(line["complete"], false);
}

#[test]
fn doctor_replays_the_installs_claude_auto_compaction_default() {
    let w = Workspace::new();
    let opus = "claude-opus-5-5";
    let custom = "claude-sonnet-latest";
    let render =
        |model: &str, version: &str, input: i64, env: Value, older: Option<(&str, i64, bool)>| {
            let reply = |session: &str, version: &str, day: u32, input: i64| {
                json!({"type": "assistant", "uuid": session, "sessionId": session,
                "timestamp": format!("2026-11-{day:02}T00:00:00Z"), "version": version,
                "entrypoint": "cli", "message": {"id": session, "model": model,
                    "usage": {"input_tokens": input, "output_tokens": 10,
                        "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}})
            };
            let mut records = vec![];
            if let Some((old_version, trigger, _)) = older {
                records.push(reply("earlier", old_version, 1, 1_000));
                records.push(json!({"type": "system", "subtype": "compact_boundary",
                "uuid": "boundary", "sessionId": "earlier", "version": old_version,
                "entrypoint": "cli", "timestamp": "2026-11-01T00:01:00Z",
                "compactMetadata": {"trigger": "auto", "preTokens": trigger}}));
            }
            let mut latest = reply("latest", version, 2, input);
            if input > 400_000 && older.is_some() {
                latest["sessionId"] = json!("earlier");
            }
            records.push(latest);
            let jsonl = records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(w.transcript(), format!("{jsonl}\n")).unwrap();
            w.settings(&json!({"env": env}).to_string());
            let written = if older.is_some_and(|(_, _, stale)| stale) {
                // Midday between the two session starts.
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_793_534_400)
            } else {
                std::time::UNIX_EPOCH
            };
            std::fs::File::options()
                .write(true)
                .open(w.claude.join("settings.json"))
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(written))
                .unwrap();
            let args = prices_args(&w);
            let (status, report, stderr) =
                run(command(&w, &["doctor", "--plain", "--details"]).args(args));
            assert!(
                status <= 1 && stderr.is_empty(),
                "{status} {stderr}\n{report}"
            );
            report
        };
    let telemetry_off = json!({"DISABLE_TELEMETRY": "1"});
    for (model, version, input, env, older, expected) in [
        (opus, "2.1.333", 1_000, json!({}), None, "967k"),
        (opus, "2.1.334", 1_000, json!({}), None, "staged rollout"),
        (opus, "2.1.334", 1_000, telemetry_off.clone(), None, "367k"),
        (
            opus,
            "2.1.334",
            410_000,
            telemetry_off.clone(),
            Some(("2.1.333", 967_000, false)),
            "400k at session start",
        ),
        (
            opus,
            "2.1.334",
            410_000,
            telemetry_off.clone(),
            None,
            "400k at session start",
        ),
        (
            opus,
            "2.1.334",
            190_000,
            telemetry_off.clone(),
            None,
            "fixed prefix",
        ),
        (
            opus,
            "2.1.334",
            1_000,
            json!({}),
            Some(("2.1.333", 967_000, false)),
            "staged rollout",
        ),
        (
            opus,
            "2.1.334",
            1_000,
            json!({}),
            Some(("2.1.334", 410_000, false)),
            "410k",
        ),
        (
            opus,
            "2.1.334",
            1_000,
            json!({}),
            Some(("2.1.334", 410_000, true)),
            "staged rollout",
        ),
        (
            opus,
            "2.1.334",
            1_000,
            json!({"ANTHROPIC_BASE_URL": "https://proxy.invalid"}),
            None,
            "custom ANTHROPIC_BASE_URL",
        ),
        (custom, "2.1.322", 1_000, json!({}), None, "200k"),
        (custom, "2.1.323", 1_000, json!({}), None, "1M"),
        (
            custom,
            "2.1.324",
            1_000,
            json!({"ANTHROPIC_DEFAULT_SONNET_MODEL": custom}),
            None,
            "alias or gateway mapping is unresolved",
        ),
        (
            custom,
            "2.1.323",
            1_000,
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS": "300000"}),
            None,
            "1M",
        ),
        (
            custom,
            "2.1.324",
            1_000,
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS": "300000"}),
            None,
            "300k",
        ),
        (
            custom,
            "2.1.324",
            1_000,
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS": "300000", "ANTHROPIC_MODEL": format!("{custom}-20261101[1M]")}),
            None,
            "1M",
        ),
        (
            custom,
            "2.1.324",
            1_000,
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS": "300000", "CLAUDE_CODE_DISABLE_1M_CONTEXT": "1",
                   "ANTHROPIC_MODEL": format!("{custom}[1M]")}),
            None,
            "300k",
        ),
    ] {
        let report = render(model, version, input, env, older);
        let (_, heading, evidence) = report_line(&report, "Auto-compact window");
        assert!(
            heading.contains(expected) || evidence.contains(expected),
            "{model} {version} (input {input}, earlier {older:?}) expected {expected}: {heading} {evidence}\n{report}"
        );
    }
}

/// An Antigravity profile's `Main-session effort` line reads the label `/model` saved in
/// its `settings.json`, byte order mark and all, with no verdict, and `vibes` has no pick
/// for it.
#[test]
fn doctor_names_the_antigravity_model_setting_without_a_verdict() {
    let w = Workspace::new();
    let root = w.home.join("agy");
    let logs = root.join("brain/conv-1/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let step = json!({"step_index": 1, "type": "PLANNER_RESPONSE",
        "created_at": "2026-01-01T00:00:01Z", "model": "gemini-4-neon-medium",
        "input_tokens": 1000, "cache_read_tokens": 0, "output_tokens": 10});
    std::fs::write(logs.join("transcript.jsonl"), format!("{step}\n")).unwrap();
    std::fs::write(
        root.join("settings.json"),
        "\u{feff}{\"model\": \"Gemini 4 Neon (High)\"}",
    )
    .unwrap();
    w.fixture();
    let prices = native_path(fixture("prices.json"));
    let dir = native_path(&root);
    let invoke = |extra: &[&str]| {
        let mut args = extra.to_vec();
        args.extend(["--antigravity-dir", &dir, "--prices-file", &prices]);
        run(&mut command(&w, &args))
    };
    let (status, report, stderr) = invoke(&["doctor", "--details"]);
    assert_eq!((status, &*stderr), (0, ""), "{report}");
    let line = report
        .lines()
        .find(|l| l.contains("The default is set to"))
        .expect(&report);
    assert!(
        line.contains(
            "The default is set to high on gemini-4-neon. Ran gemini-4-neon at medium 1 time"
        ),
        "{line}"
    );
    assert!(line.contains("settings.json:model."), "{line}");
    let (status, vibes, stderr) = invoke(&["vibes"]);
    assert_eq!((status, &*stderr), (0, ""), "{vibes}");
    assert!(!vibes.contains("Main-session default"), "{vibes}");
}

/// `vibes` advises an OpenCode upgrade only when a plain version before 2.3.2 created the
/// profile's latest session, which sent a request to GPT-6.2 or later, citing the docs and
/// issue and pricing nothing.
#[test]
fn vibes_advises_an_opencode_upgrade_when_its_latest_session_ran_gpt_6_2_or_later_before_2_3_2() {
    // Each request: its session's ID, the version that created the session and when, the
    // request's own time and model; the session created last decides.
    type Step = (&'static str, &'static str, i64, i64, &'static str);
    let cases: [(&[Step], bool); 9] = [
        (&[("ses_old", "2.3.1", 0, 1_000, "gpt-6.2-sol")], true),
        (&[("ses_old", "2.3.1", 0, 1_000, "gpt-6.3-astra")], true),
        // An older session on GPT-6.2 is not the latest, which ran another model.
        (
            &[
                ("ses_a", "2.2.0", 0, 1_000, "gpt-6.2-astra-2026-10-01"),
                ("ses_b", "2.2.0", 10_000, 11_000, "zen-flash"),
            ],
            false,
        ),
        // The latest session ran 2.3.2, though an earlier one ran 2.2.0.
        (
            &[
                ("ses_a", "2.2.0", 0, 1_000, "gpt-6.2-sol"),
                ("ses_b", "2.3.2", 10_000, 11_000, "gpt-6.2-sol"),
            ],
            false,
        ),
        // Resuming a session 2.2.0 created doesn't make it the latest.
        (
            &[
                ("ses_a", "2.2.0", 0, 1_000, "gpt-6.2-sol"),
                ("ses_b", "2.3.2", 10_000, 11_000, "gpt-6.2-sol"),
                ("ses_a", "2.2.0", 0, 20_000, "gpt-6.2-sol"),
            ],
            false,
        ),
        // Nor does a session 2.2.0 created whose first request came after the 2.3.2 one's.
        (
            &[
                ("ses_b", "2.3.2", 10_000, 11_000, "gpt-6.2-sol"),
                ("ses_a", "2.2.0", 0, 20_000, "gpt-6.2-sol"),
            ],
            false,
        ),
        (&[("ses_new", "3.0.0", 0, 1_000, "gpt-6.2-sol")], false),
        // A version that isn't plain digits may already send the prompt where it caches.
        (&[("ses_dev", "0.0.0-dev", 0, 1_000, "gpt-6.2-sol")], false),
        (&[("ses_other", "2.2.0", 0, 1_000, "gpt-6.1-sol")], false),
    ];
    for (sessions, advised) in cases {
        let w = Workspace::new();
        let dir = w.home.join("opencode-data");
        std::fs::create_dir_all(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("opencode.db")).unwrap();
        db.execute_batch("PRAGMA synchronous=OFF;").unwrap();
        db.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
               version TEXT NOT NULL, time_created INTEGER NOT NULL);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
               type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL,
               data TEXT NOT NULL);",
        )
        .unwrap();
        for (seq, &(id, version, created, sent, model)) in sessions.iter().enumerate() {
            const START: i64 = 1767225600000;
            db.execute(
                "INSERT OR IGNORE INTO session_v2 VALUES (?1, NULL, '/work', ?2, ?3)",
                rusqlite::params![id, version, START + created],
            )
            .unwrap();
            let step = json!({
                "model": {"id": model, "providerID": "openai"},
                "time": {"created": START + sent, "completed": START + sent + 1000},
                "tokens": {"input": 1000, "output": 10, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            });
            db.execute(
                "INSERT INTO session_message VALUES (?1, ?2, 'assistant', ?3, ?3, ?4)",
                rusqlite::params![format!("msg_{seq}"), id, seq as i64, step.to_string()],
            )
            .unwrap();
        }
        drop(db);
        let prices = native_path(fixture("prices.json"));
        let dir = native_path(&dir);
        let args = ["vibes", "--opencode-dir", &dir, "--prices-file", &prices];
        let (status, stdout, stderr) = run(&mut command(&w, &args));
        assert_eq!((status, &*stderr), (0, ""), "{stdout}");
        assert_eq!(
            stdout.contains("OpenCode upgrade"),
            advised,
            "{sessions:?}\n{stdout}"
        );
        if advised {
            let model = sessions[0].4;
            assert!(
                stdout.contains(
                    "        2.3.1 -> 2.3.2\n        Advice  GPT-6.2 and later models never cache"
                ),
                "{stdout}"
            );
            assert!(
                stdout.contains(&format!(
                    "Caching it on {model} needs OpenCode 2.3.2 or later, but OpenCode 2.3.1 created the latest session: upgrade OpenCode. What the uncached prompt cost is not measured"
                )),
                "{stdout}"
            );
            assert!(
                stdout.contains(
                    "Source  OpenAI's prompt caching guide: https://developers.openai.com/api/docs/guides/prompt-caching OpenAI's open issue: https://github.com/openai/codex/issues/62312 The user's report: https://x.com/TekonBurns/status/2123525121168314876\n"
                ),
                "{stdout}"
            );
        }
    }
}

/// Floats print in shortest form: integers without a fraction, no `1.0`.
#[test]
fn session_numbers_print_like_javascript() {
    let w = Workspace::new();
    // An unpriced model costs a whole 0 dollars.
    let lines = std::fs::read_to_string(fixture("claude.jsonl"))
        .unwrap()
        .replace("claude-opus-5-5", "synthetic-unpriced-model");
    std::fs::write(w.transcript(), lines).unwrap();
    let base = prices_args(&w);
    let mut all = vec!["sessions"];
    all.extend(base.iter().map(String::as_str));
    let (status, stdout, stderr) = run(&mut command(&w, &all));
    assert_eq!(status, 0, "{stderr}");
    assert!(stdout.contains(r#""costUsd":0,"#), "{stdout}");
    assert!(
        !stdout.contains(".0,") && !stdout.contains(".0}"),
        "{stdout}"
    );
    assert!(stdout.ends_with("}\n") && stdout.matches('\n').count() == 1);
}

/// Windows from `--since` replay the same cache comparison as the library.
#[test]
fn explicit_windows_match_the_library_replay() {
    use token_max::DiscoveryOptions;
    use token_max::Env;
    use token_max::load_prices;
    use token_max::{Action, CheckResult};
    use token_max::{AnalyzeOptions, analyze};
    use token_max::{Reach, ScanOptions, scan};
    use token_max::{ReportOptions, format_report};

    const MIN: i64 = 60_000;
    let iso = |minute: i64| {
        jiff::Timestamp::from_millisecond(minute * MIN)
            .unwrap()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string()
    };
    let common = |kind: &str, minute: i64| {
        json!({
            "version": "2.1.314",
            "entrypoint": "sdk-ts",
            "sessionId": "synthetic",
            "querySource": "sdk",
            "type": kind,
            "timestamp": iso(minute),
        })
    };
    let assistant = |minute: i64, id: &str, read: i64, write: i64| {
        let mut r = common("assistant", minute);
        r["message"] = json!({
            "id": id,
            "content": [{"type": "text", "text": "SYNTHETIC_PRIVATE_WINDOW"}],
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": 0,
                "output_tokens": 10,
                "cache_read_input_tokens": read,
                "cache_creation_input_tokens": write,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": write},
                "service_tier": "standard",
                "speed": "standard",
                "inference_geo": "global",
            },
        });
        r
    };
    let attempt = |minute: i64| {
        let mut r = common("api-request", minute);
        r["id"] = json!("attempt");
        r["params"] = json!({"model": "claude-opus-5-5"});
        r
    };
    let catalog = load_prices(Some(&fixture("prices.json"))).unwrap();
    for mode in ["known", "unsupported", "estimated"] {
        let w = Workspace::new();
        w.settings(r#"{"promptCacheTtl":"5m"}"#);
        let mut records = vec![assistant(0, "first", 0, 100_000)];
        if mode != "known" {
            records.push(attempt(if mode == "estimated" { 10 } else { 17 }));
        }
        records.push(if mode == "estimated" {
            assistant(20, "last", 0, 100_000)
        } else {
            assistant(20, "last", 100_000, 2000)
        });
        let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(w.transcript(), lines).unwrap();
        let since = 18 * MIN;
        let selected = scan(&ScanOptions {
            cache: None,
            summaries: None,
            sessions: None,
            descendants: false,
            discovery: DiscoveryOptions {
                home: native_path(&w.home),
                env: Env::default(),
                claude_dirs: vec![],
                codex_dirs: vec![],
                opencode_dirs: vec![],
                antigravity_dirs: vec![],
                unreplayed: true,
                harnesses: Default::default(),
                t3_dirs: vec![],
                managed_settings_file: native_path(w.home.join("managed-settings.json")),
                managed_preferences: vec![],
                opencode_system_dir: native_path(w.home.join("opencode-system")),
                opencode_managed_preferences: vec![],
                codex_system_config_file: native_path(w.home.join("system.toml")),
                codex_requirements_file: native_path(w.home.join("requirements.toml")),
                skills: true,
                defaults: false,
                billing: Default::default(),
            },
            since: Some(since),
            reach: Reach::History,
            reading: None,
        })
        .unwrap();
        let report = analyze(AnalyzeOptions {
            scan: selected,
            catalog: &catalog,
            since: Some(since),
            now: 21 * MIN,
            max_cost_per_use_usd: 1.0,
            reading: None,
        })
        .unwrap();
        assert!(
            matches!(report.checks.first(), Some(CheckResult::Ttl(_))),
            "{mode}: no TTL check"
        );
        let claude = native_path(&w.claude);
        let prices = native_path(fixture("prices.json"));
        let window = iso(18);
        let mut c = command(
            &w,
            &[
                "doctor",
                "--claude-dir",
                &claude,
                "--since",
                &window,
                "--prices-file",
                &prices,
                "--details",
            ],
        );
        c.env("CLAUDE_CONFIG_DIR", &w.claude);
        let (status, stdout, stderr) = run(&mut c);
        let expected = i32::from(report.checks.iter().any(|c| c.action() == Action::Change));
        assert_eq!(status, expected, "{mode}: {stderr}");
        // The binary prints the library's window-total comparison for this check.
        let line = |text: &str| {
            text.lines()
                .find(|l| l.contains("Cache comparison"))
                .map(str::to_owned)
        };
        let library = format_report(
            &report,
            &token_max::fixes(&report, false),
            ReportOptions {
                details: true,
                ..ReportOptions::default()
            },
        )
        .text();
        assert!(line(&library).is_some(), "{mode}: {library}");
        assert_eq!(line(&stdout), line(&library), "{mode}");
        assert!(!stdout.contains("SYNTHETIC_PRIVATE"));
    }
}

/// The published crate carries the license and the semantics document the README links to.
#[test]
fn the_crate_package_ships_its_license_and_docs() {
    let output = Command::new(env!("CARGO"))
        .args(["package", "--list", "--allow-dirty", "--offline"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let list = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for file in ["LICENSE", "README.md", "docs/semantics.md"] {
        // Windows lists packaged paths with backslashes.
        assert!(list.lines().any(|l| l.replace('\\', "/") == file), "{file}");
    }
}

/// A relocated binary needs no checkout, resolves relative paths from its working directory and
/// leaves transcripts and settings untouched.
#[test]
fn a_relocated_binary_runs_from_any_directory_with_relative_paths() {
    let w = Workspace::new();
    let consumer = w.home.join("consumer with spaces");
    std::fs::create_dir_all(consumer.join("profile/projects/project")).unwrap();
    // A copy, not a hard link: macOS Gatekeeper assesses execs per inode, and deleting a
    // link to the built binary mid-assessment SIGKILLs other tests' children of it.
    // `cp`, not `fs::copy`: no write descriptor to the copy is ever open in this process for a
    // concurrently forked test child to inherit, which fails its exec with ETXTBSY on Linux.
    let bin = consumer.join("token-max");
    #[cfg(unix)]
    assert!(
        Command::new("cp")
            .arg(BIN)
            .arg(&bin)
            .status()
            .unwrap()
            .success()
    );
    #[cfg(windows)]
    std::fs::copy(BIN, &bin).unwrap();
    let transcript = consumer.join("profile/projects/project/main.jsonl");
    let settings = consumer.join("profile/settings.json");
    std::fs::copy(fixture("claude.jsonl"), &transcript).unwrap();
    std::fs::copy(fixture("prices.json"), consumer.join("prices.json")).unwrap();
    let original = std::fs::read(&transcript).unwrap();
    let invoke = |extra: &[&str]| {
        let mut c = Command::new(&bin);
        support::isolated(&mut c)
            .args(extra)
            .current_dir(&consumer)
            .env("HOME", &w.home)
            // Windows resolves the home from USERPROFILE and ignores HOME.
            .env("USERPROFILE", &w.home)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        run(&mut c)
    };
    std::fs::write(&settings, r#"{"promptCacheTtl":"5m"}"#).unwrap();
    let (status, text, stderr) = invoke(&[
        "doctor",
        "--claude-dir",
        "profile",
        "--prices-file",
        "prices.json",
        "--plain",
    ]);
    assert_eq!(status, 1, "{stderr}");
    let (mark, _, _) = report_line(&text, "Main-agent prompt cache TTL 5m -> 1h");
    assert_eq!(mark, "change");
    assert!(
        text.starts_with("token-max  2 requests in 1 session from "),
        "{text}"
    );
    assert_eq!(std::fs::read(&transcript).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        r#"{"promptCacheTtl":"5m"}"#
    );
}

// Built CLI warns from current settings alone, remains read-only and skips unreadable lines.
#[test]
fn a_fast_setting_with_no_recorded_usage_has_no_verdict_and_skips_unreadable_lines() {
    let w = Workspace::new();
    let settings = w.codex.join("config.toml");
    let config = "model=\"gpt-6.1-sol\"\nservice_tier=\"ultrafast\"";
    std::fs::write(&settings, config).unwrap();
    let base = [
        "--codex-dir".to_string(),
        native_path(&w.codex),
        "--prices-file".into(),
        native_path(fixture("prices.json")),
    ];
    let invoke = || {
        let mut c = command(&w, &args(&base, &[]));
        c.env("CODEX_HOME", &w.codex);
        run(&mut c)
    };
    // No recorded usage measures a premium, so the setting alone is no change.
    let (status, stdout, stderr) = invoke();
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(report_line(&stdout, "Fast mode").0, "unknown", "{stdout}");
    let report = analysis(&w, |d| d.codex_dirs = vec![native_path(&w.codex)], 1.0);
    let fast = check(&report, |c| matches!(c, CheckResult::Speed(_)));
    let CheckResult::Speed(fast) = fast else {
        unreachable!()
    };
    assert_eq!(fast.base.savings_usd, None);
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), config);
    std::fs::write(
        &settings,
        format!("{config}\n[features]\nultrafast_mode=false"),
    )
    .unwrap();
    let (status, stdout, _) = invoke();
    assert_eq!(status, 0);
    assert_eq!(report_line(&stdout, "Fast mode").0, "keep", "{stdout}");
    std::fs::write(
        w.codex.join("sessions/broken.jsonl"),
        "{\"private\":\"SYNTHETIC_PRIVATE\",BROKEN}\n",
    )
    .unwrap();
    let (status, stdout, stderr) = invoke();
    assert_eq!(status, 0, "{stderr}");
    assert!(!format!("{stdout}{stderr}").contains("SYNTHETIC_PRIVATE"));
}

#[cfg(unix)]
mod unix {
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use super::support::exit_code;
    use super::*;

    /// A pseudo-terminal of `columns` cells, passing output bytes through unchanged.
    struct Pty {
        master: OwnedFd,
        slave: OwnedFd,
    }

    impl Pty {
        fn new(columns: u16) -> Self {
            let (mut master, mut slave) = (-1, -1);
            let mut size = libc::winsize {
                ws_row: 24,
                ws_col: columns,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: the out-pointers are valid and openpty initializes both descriptors.
            let (master, slave) = unsafe {
                assert_eq!(
                    libc::openpty(
                        &mut master,
                        &mut slave,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        // Linux takes a const pointer and macOS a mutable one.
                        &raw mut size,
                    ),
                    0
                );
                (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
            };
            use std::os::fd::AsRawFd;
            // SAFETY: the termios is fully written by tcgetattr before use.
            unsafe {
                // Children of parallel tests must not inherit these and hold them open.
                for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
                    assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
                }
                let mut termios: libc::termios = std::mem::zeroed();
                assert_eq!(libc::tcgetattr(slave.as_raw_fd(), &mut termios), 0);
                libc::cfmakeraw(&mut termios);
                assert_eq!(
                    libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &termios),
                    0
                );
            }
            Self { master, slave }
        }

        /// Read everything written until every slave descriptor closes.
        fn drain(self) -> (Stdio, JoinHandle<String>) {
            let Pty { master, slave } = self;
            let reader = std::thread::spawn(move || {
                let mut file = std::fs::File::from(master);
                let mut out = vec![];
                let mut buf = [0; 4096];
                // Linux reports EIO once the last slave descriptor closes.
                while let Ok(n @ 1..) = file.read(&mut buf) {
                    out.extend_from_slice(&buf[..n]);
                }
                String::from_utf8(out).unwrap()
            });
            (Stdio::from(slave), reader)
        }
    }

    /// Run with stdout and stderr on separate terminals of `columns` cells.
    fn tty(command: &mut Command, columns: u16) -> (i32, String, String) {
        tty_with(command, Some(columns), columns)
    }

    fn tty_with(
        command: &mut Command,
        stdout_cols: Option<u16>,
        stderr_cols: u16,
    ) -> (i32, String, String) {
        let (stdout, out) = match stdout_cols {
            Some(cols) => {
                let (stdout, reader) = Pty::new(cols).drain();
                (stdout, Some(reader))
            }
            None => (Stdio::piped(), None),
        };
        let (stderr, err) = Pty::new(stderr_cols).drain();
        command.stdout(stdout).stderr(stderr);
        let child = command.spawn().unwrap();
        // Close this process's copies of the slaves, so readers end when the child exits.
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let output = child.wait_with_output().unwrap();
        let stdout = out.map_or_else(
            || String::from_utf8(output.stdout).unwrap(),
            |reader| reader.join().unwrap(),
        );
        let stderr = err.join().unwrap();
        (exit_code(output.status, command, &stderr), stdout, stderr)
    }

    #[test]
    fn progress_stays_on_interactive_stderr_and_color_width_and_locale_follow_the_terminal() {
        let w = Workspace::new();
        w.fixture();
        w.settings(r#"{"promptCacheTtl":"5m"}"#);
        let base = prices_args(&w);
        let invoke = |extra: &[&str], env: &[(&str, &str)]| {
            let mut c = command(&w, &args(&base, extra));
            c.envs(env.iter().copied());
            tty(&mut c, 40)
        };
        let (status, stdout, stderr) = invoke(&[], &[]);
        assert_eq!(status, 1, "{stderr}");
        assert!(stdout.contains("\x1b["));
        for phase in [
            "Scanning local histories",
            "Loading public prices",
            "Checking settings",
        ] {
            assert!(stderr.contains(phase), "{phase}");
        }
        for leak in [
            "Scanning",
            "Loading public",
            "Checking settings",
            "SYNTHETIC_PRIVATE",
        ] {
            assert!(!stdout.contains(leak), "{leak}");
        }
        // On a row wide enough, the line counts the checks and ends on the report's total.
        let mut c = command(&w, &args(&base, &[]));
        let (status, stdout, stderr) = tty(&mut c, 200);
        assert_eq!(status, 1, "{stderr}");
        let (_, together) = stdout
            .split_once("Together, these changes save about ")
            .or_else(|| stdout.split_once("Together, these changes save "))
            .expect("a total under the headline");
        let amount = format!("{}/mo", together.split("/mo").next().unwrap());
        assert!(stderr.contains("checks  "), "{stderr}");
        assert!(
            stderr.contains(&format!("found {amount} more")),
            "{amount}: {stderr}"
        );
        let mut c = command(&w, &args(&base, &["--plain"]));
        let (status, _, narrow_stderr) = tty_with(&mut c, Some(200), 40);
        assert_eq!(status, 1);
        assert!(
            narrow_stderr.contains("Checking settings"),
            "{narrow_stderr}"
        );
        assert!(
            narrow_stderr
                .split(['\r', '\n'])
                .all(|line| line.len() < 40),
            "{narrow_stderr}"
        );
        let (status, stdout, stderr) = invoke(&[], &[("NO_COLOR", "1")]);
        assert_eq!(status, 1, "{stderr}");
        assert!(!stdout.contains('\x1b'));
        assert!(stdout.lines().all(|l| l.chars().count() <= 40), "{stdout}");
        let (_, stdout, _) = invoke(&[], &[("LC_ALL", "en_US.UTF-8")]);
        assert!(stdout.contains('→'));
        let (_, stdout, _) = invoke(&[], &[("LC_ALL", "C"), ("LC_CTYPE", "en_US.UTF-8")]);
        assert!(!stdout.contains('→'));
        let (_, help, _) = invoke(&["--help"], &[]);
        assert!(help.lines().any(|l| l.starts_with("  --since ")));
        assert!(
            help.lines()
                .any(|l| l.starts_with("  token-max doctor --since "))
        );
        assert!(help.lines().all(|l| l.chars().count() <= 40), "{help}");
        assert!(help.lines().any(|l| l.len() > 26
            && l[..26].bytes().all(|b| b == b' ')
            && l.as_bytes()[26] != b' '));
        let (status, stdout, stderr) = invoke(&["--plain", "--details"], &[]);
        assert_eq!(status, 1, "{stderr}");
        let both = format!("{stdout}{stderr}");
        assert!(!both.contains('\x1b') && !both.contains('→'));
        assert!(stdout.contains("Uncertainty:"));
        // Piped evidence is not wrapped, so the path in it stays whole.
        let (_, stdout, stderr) =
            tty_with(&mut command(&w, &args(&base, &["--details"])), None, 40);
        assert_eq!(stderr, "");
        assert!(!stdout.contains('\x1b') && !stdout.contains('→'));
        assert!(
            stdout
                .lines()
                .any(|l| l.ends_with(" Set in ~/.claude/settings.json:promptCacheTtl.")),
            "piped paths remain on one copyable line"
        );
        let (_, stdout, stderr) = invoke(&[], &[("TERM", "dumb")]);
        assert_eq!(stderr, "");
        assert!(!stdout.contains('\x1b') && !stdout.contains('→'));
        std::fs::write(
            w.transcript(),
            "{\"private\":\"SYNTHETIC_PRIVATE\",BROKEN}\n",
        )
        .unwrap();
        let (status, stdout, stderr) = invoke(&[], &[]);
        assert_ne!(status, 2);
        // Each wrapped row carries its own styles, so compare the words without them.
        let mut plain = String::new();
        for (i, part) in stdout.split('\x1b').enumerate() {
            let skip = if i == 0 {
                0
            } else {
                part.find('m').map_or(0, |m| m + 1)
            };
            plain.push_str(&part[skip..]);
        }
        let stdout = plain;
        let words = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains("1 unreadable line"), "{stdout}");
        assert!(!format!("{stdout}{stderr}").contains("SYNTHETIC_PRIVATE"));
    }

    /// Replaces each dollar figure followed by `/mo` with `$N/mo`.
    fn per_month_masked(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            let after = &rest[at + 1..];
            let digits = after.len()
                - after
                    .trim_start_matches(|c: char| c.is_ascii_digit() || c == ',' || c == '.')
                    .len();
            if digits > 0 && after[digits..].starts_with("/mo") {
                out.push_str("$N");
            } else {
                out.push_str(&rest[at..at + 1 + digits]);
            }
            rest = &after[digits..];
        }
        out.push_str(rest);
        out
    }

    #[test]
    fn doctor_on_a_terminal_writes_only_the_changes_answered_yes() {
        // A 5m TTL to raise, and a Bash cap that outlasts even 1h, which is `vibes`' to lower.
        const SETTINGS: &str = "{\n  \"promptCacheTtl\": \"5m\",\n  \"env\": {\n    \"BASH_MAX_TIMEOUT_MS\": \"7200000\"\n  },\n  \"cleanupPeriodDays\": 365\n}\n";
        let w = Workspace::new();
        // A fixed window keeps the walk's dollar figures the same on any day.
        w.recent_fixture(15);
        w.settings(SETTINGS);
        w.skill(&w.claude);
        // Prices ten thousand times the fixture's, so the TTL saves enough to be asked.
        let costly = support::costly_prices(&fixture("prices.json"), &w.home);
        let base = [
            "--claude-dir".to_string(),
            native_path(&w.claude),
            "--prices-file".into(),
            native_path(&costly),
        ];
        let mut c = command(&w, &args(&base, &["--plain"]));
        let input = Pty::new(80);
        let (stdout, out) = Pty::new(80).drain();
        let (stderr, err) = Pty::new(80).drain();
        let Pty { master, slave } = input;
        c.stdin(Stdio::from(slave)).stdout(stdout).stderr(stderr);
        let mut child = c.spawn().unwrap();
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Answers wait in the terminal until each prompt reads one; the terminal stays
        // open until the child exits, as a person's would.
        let mut keyboard = std::fs::File::from(master);
        // A plan pays, then yes to the TTL and to writing it; then yes to seeing `vibes`'
        // advice, whose Bash cap asks nothing once the TTL it compares with is written, yes
        // to its window, no to its advisor, and yes to writing the window.
        keyboard.write_all(b"p\ny\ny\ny\ny\nn\ny\n").unwrap();
        let status = child.wait().unwrap();
        let (stdout, stderr) = (out.join().unwrap(), err.join().unwrap());
        assert_eq!(exit_code(status, &c, &stderr), 0, "{stderr}");
        // The window ends now, so a per-month figure follows the clock; its percent of
        // the window's spend does not.
        let stdout = per_month_masked(&stdout);
        // The walk comes first: a measured saving before a change whose saving was not
        // measured.
        let at = |text: &str| {
            stdout
                .find(text)
                .unwrap_or_else(|| panic!("{text:?} in {stdout}"))
        };
        // The opening names what the scan will read and how to add a host, then how the
        // profile pays is asked before the scan, then the header names what was read, then
        // the walk asks its questions.
        assert!(stdout.starts_with("\n  token-max "), "{stdout}");
        let found = at("\n  Claude Code  ~/.claude  1 transcript  ");
        let hint = at("\n  + other machines: token-max doctor --ssh <host>\n\n  How is ");
        assert!(found < hint, "{stdout}");
        // The answer echoes on the input terminal, so a separate stdout shows only the
        // blank line that ends the questions.
        at(
            "\n  How is ~/.claude paid for? [p]lan, [a]PI key or usage credits, [s]kip: \ntoken-max  2 requests in 1 session from ",
        );
        let headline = at(
            "\n\n  1 question, biggest saving first.\n  Nothing is written until you confirm the list at the end.\n",
        );
        let ttl = at("\n  [1/1] Main-agent prompt cache TTL ");
        let report = at("\n  1 change recommended.\n");
        assert!(headline < ttl && ttl < report, "{stdout}");
        // Each card shows the saving, the change and its verdict, then what the setting does
        // and why; the window ends now, so its day count and the wrapping follow the clock.
        let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let entry = words(&stdout[ttl..report]);
        assert!(
            entry.starts_with("[1/1] Main-agent prompt cache TTL saves $N/mo 13% 5m -> 1h Recommended What How long the main conversation's prompt stays cached between requests: a 1h cache costs more to write than 5m but survives longer pauses. Why Measured on 2 requests over "),
            "{entry}"
        );
        assert!(
            entry.ends_with(" days. Replayed at 5m and 1h, assuming the same sessions; 1h costs less. While it is unset, Claude Code gives the main conversation 1h on a Claude plan, which you answered pays for this profile; requests past the plan's included usage are paid with usage credits and get 5m. Accept? [y]es, [n]o, [q]uit: Accepted so far: about $N/mo, 13% of this host's spend."),
            "{entry}"
        );
        // Then the report, its accepted change first, and one question to write it.
        let accepted =
            at("\n  ACCEPTED  biggest saving first\n  change   Main-agent prompt cache TTL");
        // The measured report has no line for the cap, whose saving is a guess.
        assert!(
            !stdout[..at("token-max vibes")].contains("Bash timeout cap"),
            "{stdout}"
        );
        // The confirm shows the file's diff before its one question.
        let diff = at(
            "\n  ~/.claude/settings.json\n  @@ -1,3 +1,3 @@\n    {\n  -   \"promptCacheTtl\": \"5m\",\n  +   \"promptCacheTtl\": \"1h\",\n      \"env\": {\n",
        );
        let backup = at(
            "\n  Backs up ~/.claude/settings.json to ~/.claude/settings.json.token-max.bak\n  first.\n",
        );
        let confirm =
            at("\n  Write the 1 accepted change to ~/.claude/settings.json? [y]es, [n]o: ");
        let wrote = at(
            "\n  Wrote 1 edit to ~/.claude/settings.json. Backed up the old file to\n  ~/.claude/settings.json.token-max.bak.\n",
        );
        assert!(
            report < accepted && accepted < diff && diff < backup && backup < confirm,
            "{stdout}"
        );
        // Once the walk ends, doctor offers the advice it can't measure, from the same scan:
        // nothing is asked or scanned again.
        let offer = at(
            "\n  token-max vibes has 4 pieces of advice the transcripts can't price. Show them?\n  [y]es, [n]o: ",
        );
        let advice = at("\ntoken-max vibes: 4 pieces of advice the transcripts can't price.\n");
        let card = at("\n  [1/6] Bash timeout cap ");
        let window = at("\n  [3/6] Auto-compact window (claude-opus-5-5) ");
        assert_eq!(
            words(&stdout[advice..card]),
            "token-max vibes: 4 pieces of advice the transcripts can't price. None of it is measured, so none of it is a verdict. Each card names whose advice it is. Nothing is written until you confirm the list at the end."
        );
        assert!(
            confirm < wrote && wrote < offer && offer < advice && advice < card && card < window
        );
        assert_eq!(stdout.matches("How is ~/.claude paid for?").count(), 1);
        // The card has no verdict: the change, what was measured, whose advice it is and
        // the one edit a yes makes.
        let again = stdout[card..]
            .find("\n  ~/.claude/settings.json\n  @@")
            .map(|at| card + at)
            .unwrap_or_else(|| panic!("{stdout}"));
        // The memory card that follows advises nothing here, so it asks nothing.
        let memory = at("\n  [2/6] Auto memory ");
        assert!(card < memory && memory < window, "{stdout}");
        let entry = words(&stdout[card..memory]);
        // The card's cap was compared with the 5m TTL doctor just replaced, which the scan
        // can't replay, so it asks for a fresh run rather than offering a cap under 5m.
        assert_eq!(
            entry,
            "[1/6] Bash timeout cap not measured What The longest Claude waits on a foreground Bash command before Claude Code moves it to the background. Advice doctor's walk just wrote a main-agent cache TTL change, which moves the TTL this cap is compared with. Run token-max vibes again to compare the cap with the settings as they are now. Source Kixel's pick of a margin under the cache TTL. Claude Code's docs: https://code.claude.com/docs/en/env-vars https://code.claude.com/docs/en/tools-reference https://code.claude.com/docs/en/prompt-caching"
        );
        assert!(!entry.contains("Recommended") && !entry.contains("Worth considering"));
        // The window card names doctor's verdict beside its own cap, which is declined.
        // The SDK pins an older Claude Code, so the default is a manual step.
        let next = at("\n  [4/6] Main-session default ");
        let advisor = at("\n  [5/6] Advisor model ");
        // The installed token-audit skill's card advises nothing either.
        let skill = at("\n  [6/6] Token audit skill ");
        assert!(
            window < next && next < advisor && advisor < skill && skill < again,
            "{stdout}"
        );
        let entry = words(&stdout[window..next]);
        assert!(
            entry.starts_with(
                "[3/6] Auto-compact window (claude-opus-5-5) not measured 967k -> 400k What "
            ),
            "{entry}"
        );
        assert!(
            entry.contains("doctor's auto-compact window line keeps it on cost.")
                && entry.ends_with(r#"Change "modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 400000}} in ~/.claude/settings.json Accept? [y]es, [n]o, [q]uit:"#),
            "{entry}"
        );
        let entry = words(&stdout[next..advisor]);
        assert!(
            entry.contains("Opus 5.6 needs Claude Code 2.1.354") && !entry.contains("Accept?"),
            "{entry}"
        );
        // The advisor card asks too, and its no writes nothing.
        assert!(
            words(&stdout[advisor..skill]).ends_with(r#"Change "advisorModel": "fable" in ~/.claude/settings.json Accept? [y]es, [n]o, [q]uit:"#),
            "{stdout}"
        );
        // The window's edit is checked against the file as doctor just wrote it, and
        // confirmed alone.
        let tail = &stdout[again..];
        assert!(
            tail.contains("  +   \"modelSettings\": {\n  +     \"claude-opus-5-5\": {\n  +       \"autoCompactWindow\": 400000\n"),
            "{tail}"
        );
        assert!(
            tail.contains(
                "\n  Write the 1 accepted change to ~/.claude/settings.json? [y]es, [n]o: "
            ),
            "{tail}"
        );
        assert!(
            tail.contains("\n  Wrote 1 edit to ~/.claude/settings.json."),
            "{tail}"
        );
        let raised = SETTINGS.replace("\"5m\"", "\"1h\"");
        assert!(
            stdout.ends_with("~/.claude/settings.json.token-max.bak.\n"),
            "{stdout}"
        );
        // Each write backs up the file as it was just before it.
        assert_eq!(
            std::fs::read_to_string(w.claude.join("settings.json.token-max.bak")).unwrap(),
            raised
        );
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(w.claude.join("settings.json")).unwrap())
                .unwrap();
        let mut expected: Value = serde_json::from_str(&raised).unwrap();
        expected["modelSettings"] = json!({ "claude-opus-5-5": { "autoCompactWindow": 400000 } });
        assert_eq!(written, expected);
        drop(keyboard);
    }

    #[test]
    fn doctor_rich_tui_applies_prechecked_wins_on_enter_then_y() {
        let w = Workspace::new();
        let prices = native_path(fixture("prices.json"));
        let settings = "{\n  \"promptCacheTtl\": \"5m\"\n}\n";
        std::fs::write(w.claude.join("settings.json"), settings).unwrap();
        let base = "2026-10-01T12:00:00.000Z";
        // Write a 2-request session with a 20m pause so 1h cache saves >$1/mo cleanly.
        let project = w.claude.join("projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let mut lines = String::new();
        for i in 0..8 {
            let minute = i * 20;
            let hour = 12 + minute / 60;
            let min = minute % 60;
            let rec = serde_json::json!({
                "type": "assistant",
                "uuid": format!("u-{i}"),
                "sessionId": "tui-session",
                "timestamp": format!("2026-10-01T{hour:02}:{min:02}:00.000Z"),
                "version": "2.1.314",
                "entrypoint": "cli",
                "cwd": w.home.to_string_lossy(),
                "message": {
                    "id": format!("m-{i}"),
                    "model": "claude-opus-5-5",
                    "content": [],
                    "usage": {
                        "input_tokens": 100,
                        "output_tokens": 100,
                        "cache_read_input_tokens": 0,
                        "cache_creation_input_tokens": 1_000_000,
                        "cache_creation": {
                            "ephemeral_5m_input_tokens": 1_000_000,
                            "ephemeral_1h_input_tokens": 0
                        },
                        "service_tier": "standard",
                        "speed": "standard",
                        "inference_geo": "global",
                        "server_tool_use": { "web_search_requests": 0, "web_fetch_requests": 0 }
                    }
                }
            });
            lines.push_str(&rec.to_string());
            lines.push('\n');
        }
        std::fs::write(project.join("tui-session.jsonl"), lines).unwrap();
        let args = ["doctor", "--since", base, "--prices-file", &prices];
        // The checklist follows the billing question, read a line at a time, so its keys wait
        // for its first frame. A doubled Enter opens the diff and writes nothing; `q` then
        // leaves, and `n` declines vibes' advice.
        let paid = ("How is ~/.claude paid for?", &b"a\n"[..]);
        let mut c = command(&w, &args);
        c.env("LANG", "C.UTF-8");
        let steps = [paid, ("Review diff", b"\r\rq"), ("Show them?", b"n")];
        let (status, stdout, stderr) = typed_after(&mut c, &steps);
        assert_eq!(status, 0, "stdout={stdout}\nstderr={stderr}");
        assert!(stdout.contains("no settings were changed"), "{stdout}");
        assert_eq!(
            std::fs::read_to_string(w.claude.join("settings.json")).unwrap(),
            settings
        );
        let mut c = command(&w, &args);
        c.env("LANG", "C.UTF-8");
        // Peek at Vibes (`v`), return to Measured (`v`), then Enter (diff) and `y` (write),
        // so peeking at Vibes never clobbers the Measured offers or the cards a write
        // rebuilds. Then open vibes' advice, the Bash cap's card first, and Ctrl-C.
        let steps = [
            paid,
            ("Review diff", b"vv\ry"),
            ("Show them?", b"y"),
            ("unmeasured tips", b"\x1b[C"),
            ("compare the cap with", b"\x03"),
        ];
        let (status, stdout, stderr) = typed_after(&mut c, &steps);
        assert_eq!(status, 2, "stdout={stdout}\nstderr={stderr}");
        assert!(stdout.contains("updated 1 file"), "{stdout}");
        // The cap compared with the 5m TTL it replaced is not offered after the 1h write.
        let after = &stdout[stdout.find("Show them?").unwrap()..];
        assert!(!after.contains("10m \u{2192} 4m"), "{after}");
        assert!(
            stderr.contains("cancelled; no further settings were changed"),
            "{stderr}"
        );
        let written = std::fs::read_to_string(w.claude.join("settings.json")).unwrap();
        assert!(written.contains("\"promptCacheTtl\": \"1h\""), "{written}");
        assert_eq!(
            std::fs::read_to_string(w.claude.join("settings.json.token-max.bak")).unwrap(),
            settings
        );

        // `--defaults` changes nothing, so on a terminal it prints the report and asks only
        // how the profile pays, exiting 1 for the change it recommends.
        let mut defaults_cmd = command(
            &w,
            &[
                "doctor",
                "--defaults",
                "--since",
                base,
                "--prices-file",
                &prices,
            ],
        );
        defaults_cmd.env("LANG", "C.UTF-8");
        let (status, stdout, stderr) = typed(&mut defaults_cmd, b"a\n");
        assert_eq!(status, 1, "stdout={stdout}\nstderr={stderr}");
        assert!(
            stdout.contains("as a default user (--defaults)"),
            "{stdout}"
        );
        assert_eq!(
            std::fs::read_to_string(w.claude.join("settings.json")).unwrap(),
            written
        );
    }

    /// Run `command` with stdin, stdout and stderr on terminals, typing each step's keys once
    /// stdout shows its text, so keys meant for the checklist never reach a line read first.
    fn typed_after(command: &mut Command, steps: &[(&str, &[u8])]) -> (i32, String, String) {
        let Pty { master, slave } = Pty::new(80);
        let Pty {
            master: screen,
            slave: shown,
        } = Pty::new(80);
        let (stderr, err) = Pty::new(80).drain();
        command
            .stdin(Stdio::from(slave))
            .stdout(Stdio::from(shown))
            .stderr(stderr);
        let mut child = command.spawn().unwrap();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut keyboard = std::fs::File::from(master);
        let mut screen = std::fs::File::from(screen);
        let (mut out, mut buf) = (vec![], [0; 4096]);
        for (text, keys) in steps {
            while !String::from_utf8_lossy(&out).contains(text) {
                match screen.read(&mut buf) {
                    Ok(n @ 1..) => out.extend_from_slice(&buf[..n]),
                    _ => {
                        // Closing the keyboard first ends any read the child is blocked on,
                        // so reaping it cannot hang; a signal then fails in `exit_code`.
                        drop(keyboard);
                        let status = child.wait().unwrap();
                        let stderr = err.join().unwrap();
                        let code = exit_code(status, command, &stderr);
                        panic!(
                            "stdout ended before {text:?} (exit {code}): {}\nstderr:\n{stderr}",
                            String::from_utf8_lossy(&out)
                        )
                    }
                }
            }
            keyboard.write_all(keys).unwrap();
        }
        // Linux reports EIO once the last slave descriptor closes.
        while let Ok(n @ 1..) = screen.read(&mut buf) {
            out.extend_from_slice(&buf[..n]);
        }
        let status = child.wait().unwrap();
        drop(keyboard);
        let out = String::from_utf8(out).unwrap();
        let stderr = err.join().unwrap();
        (exit_code(status, command, &stderr), out, stderr)
    }

    /// Run `command` with stdin, stdout and stderr on terminals, typing `keys`.
    fn typed(command: &mut Command, keys: &[u8]) -> (i32, String, String) {
        let Pty { master, slave } = Pty::new(80);
        let (stdout, out) = Pty::new(80).drain();
        let (stderr, err) = Pty::new(80).drain();
        command
            .stdin(Stdio::from(slave))
            .stdout(stdout)
            .stderr(stderr);
        let mut child = command.spawn().unwrap();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut keyboard = std::fs::File::from(master);
        keyboard.write_all(keys).unwrap();
        let status = child.wait().unwrap();
        drop(keyboard);
        let stderr = err.join().unwrap();
        (
            exit_code(status, command, &stderr),
            out.join().unwrap(),
            stderr,
        )
    }

    #[test]
    fn vibes_ranks_the_advisor_against_a_default_accepted_in_the_same_walk() {
        let w = Workspace::new();
        let compatible = std::fs::read_to_string(fixture("claude.jsonl"))
            .unwrap()
            .replace("2.1.314", "2.1.354");
        std::fs::write(w.transcript(), compatible).unwrap();
        w.settings(
            r#"{"model":"claude-sonnet-5-6","autoCompactWindow":400000,"cleanupPeriodDays":365}"#,
        );
        let mut base = vec!["vibes".to_string()];
        base.extend(prices_args(&w));
        let base: Vec<&str> = base.iter().map(String::as_str).collect();
        // Off a terminal, the advisor card ranks against Sonnet and names what the default's
        // change would do.
        let (_, stdout, _) = run(&mut command(&w, &base));
        let note = "Accepting the Main-session default card's change to claude-opus-5-6 suggests a Fable advisor instead.";
        assert!(
            stdout.contains("claude-sonnet-5-6 at medium -> claude-opus-5-6 at medium")
                && stdout.contains("none -> opus")
                && stdout.contains(note),
            "{stdout}"
        );
        // A plan pays, no to the Bash cap, yes to the Opus default, then the advisor card is rebuilt on it.
        let mut c = command(&w, &[&base[..], &["--plain"]].concat());
        let (status, stdout, stderr) = typed(&mut c, b"p\nn\ny\ny\ny\n");
        assert_eq!(status, 0, "{stderr}");
        let advisor = &stdout[stdout
            .find("Advisor model")
            .unwrap_or_else(|| panic!("{stdout}"))..];
        assert!(
            advisor.contains("none -> fable") && !advisor.contains(note),
            "{stdout}"
        );
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(w.claude.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings,
            json!({"model": "claude-opus-5-6", "autoCompactWindow": 400000, "cleanupPeriodDays": 365, "advisorModel": "fable"})
        );
    }

    #[test]
    fn vibes_offers_no_model_the_allowlist_blocks() {
        let w = Workspace::new();
        w.fixture();
        let mut base = vec!["vibes".to_string()];
        base.extend(prices_args(&w));
        let base: Vec<&str> = base.iter().map(String::as_str).collect();
        let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        // Sonnet only: no Opus default, and no Opus advisor.
        w.settings(r#"{"model":"claude-sonnet-5-5","availableModels":["sonnet"]}"#);
        let (_, stdout, _) = run(&mut command(&w, &base));
        let stdout = words(&stdout);
        assert!(
            stdout.contains("Kixel's pick, claude-opus-5-6 at medium, is not offered: ~/.claude/settings.json:availableModels excludes it.")
                && stdout.contains("No advisor is suggested: Opus ranks one above claude-sonnet-5-5")
                && !stdout.contains("-> opus")
                && !stdout.contains("-> claude-opus-5-6"),
            "{stdout}"
        );
        // A set advisor the list blocks is disabled.
        w.settings(
            r#"{"model":"claude-sonnet-5-5","availableModels":["sonnet"],"advisorModel":"opus"}"#,
        );
        let (_, stdout, _) = run(&mut command(&w, &base));
        assert!(
            words(&stdout).contains("Set to opus in ~/.claude/settings.json, but none would load from these settings: ~/.claude/settings.json:availableModels excludes it."),
            "{stdout}"
        );
    }

    /// On a terminal, `--no-interactive`, CI and a dumb terminal print the report as a pipe
    /// would get it, asking nothing and drawing no progress, and `--billing` answers the
    /// billing question a terminal would ask.
    #[test]
    fn a_terminal_run_can_ask_nothing() {
        let w = Workspace::new();
        w.fixture();
        w.settings(r#"{"promptCacheTtl":"5m"}"#);
        let base = prices_args(&w);
        for (extra, env) in [
            (&["--no-interactive"][..], None),
            (&[], Some(("CI", "true"))),
            (&["--plain"], Some(("TERM", "dumb"))),
        ] {
            let mut c = command(&w, &args(&base, extra));
            c.envs(env).env("NO_COLOR", "1");
            // No input arrives, so a question would wait until the test times out.
            let (status, stdout, stderr) = typed(&mut c, b"");
            assert_eq!(status, 1, "{extra:?} {env:?}: {stderr}");
            assert_eq!(stderr, "", "{extra:?} {env:?}");
            assert!(!stdout.contains("paid for?"), "{extra:?} {env:?}: {stdout}");
            assert!(stdout.contains("1 change recommended."), "{stdout}");
            assert!(stdout.contains("EDITS"), "{stdout}");
        }
        // CI set to false is no CI, so the terminal is asked how the profile pays; --diff
        // prints the report after it rather than walking.
        let mut c = command(&w, &args(&base, &["--diff"]));
        c.env("CI", "false").env("NO_COLOR", "1");
        let (status, stdout, stderr) = typed(&mut c, b"p\n");
        assert_eq!(status, 1, "{stderr}");
        assert!(
            stdout.contains("paid for?") && stdout.contains("  DIFF  "),
            "{stdout}"
        );
        assert!(stdout.contains("default 1h, "), "{stdout}");
        // --billing answers it instead.
        let mut c = command(&w, &args(&base, &["--diff", "--billing", "plan"]));
        c.env("NO_COLOR", "1");
        let (status, stdout, stderr) = typed(&mut c, b"");
        assert_eq!(status, 1, "{stderr}");
        assert!(
            !stdout.contains("paid for?") && stdout.contains("default 1h, "),
            "{stdout}"
        );
    }

    /// Progress redraws rows above the cursor, as the piggy-bank panel does, only while
    /// stdin is a terminal too, since a run whose input is piped is likely being captured.
    #[test]
    fn piped_stdin_keeps_progress_to_one_line() {
        let w = Workspace::new();
        w.fixture();
        let pipe = w.home.join("prices.json");
        let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo creates a named pipe at a path this test owns.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let prices = std::fs::read(fixture("prices.json")).unwrap();
        let claude = native_path(&w.claude);
        let pipe = native_path(&pipe);
        // The cursor moving up, which only the panel does.
        let up = |text: &str| {
            text.match_indices("\x1b[").any(|(at, _)| {
                text[at + 2..]
                    .trim_start_matches(|c: char| c.is_ascii_digit())
                    .starts_with('A')
            })
        };
        for terminal_stdin in [false, true] {
            let args = [
                "doctor",
                "--claude-dir",
                &claude,
                "--prices-file",
                &pipe,
                "--billing",
                "plan",
            ];
            let mut c = command(&w, &args);
            c.env("LANG", "C.UTF-8");
            let keyboard = Pty::new(100);
            let (shown, screen) = Pty::new(100).drain();
            let Pty {
                master: progress,
                slave: drawn,
            } = Pty::new(100);
            if terminal_stdin {
                c.stdin(Stdio::from(keyboard.slave.try_clone().unwrap()));
            }
            c.stdout(shown).stderr(Stdio::from(drawn));
            let mut child = c.spawn().unwrap();
            c.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // The prices wait until progress has drawn for a second, the panel's first
            // redraws included, then end the wait.
            let mut stderr = std::fs::File::from(progress);
            let (mut seen, mut buf) = (vec![], [0; 4096]);
            // A second of the line's spinner, or the panel, whichever comes first.
            while !String::from_utf8_lossy(&seen).contains(" 1s")
                && !up(&String::from_utf8_lossy(&seen))
            {
                match stderr.read(&mut buf) {
                    Ok(n @ 1..) => seen.extend_from_slice(&buf[..n]),
                    _ => panic!("stderr ended: {}", String::from_utf8_lossy(&seen)),
                }
            }
            let text = String::from_utf8_lossy(&seen).into_owned();
            // The rest is read too, so a full terminal never blocks the child's progress.
            let rest = std::thread::spawn(move || {
                let mut rest = vec![];
                let _ = stderr.read_to_end(&mut rest);
                rest
            });
            if terminal_stdin {
                // On a terminal, the panel draws; the walk that follows needs no test here.
                let _ = child.kill();
                let _ = child.wait();
                drop(keyboard);
                let _ = screen.join();
                let _ = rest.join();
                assert!(up(&text), "{text}");
                continue;
            }
            std::fs::write(&pipe, &prices).unwrap();
            // On a plan, the unset main TTL is the 1h it would recommend.
            assert_eq!(child.wait().unwrap().code(), Some(0));
            assert!(screen.join().unwrap().contains("EVERYTHING ELSE"));
            let text = text + &String::from_utf8_lossy(&rest.join().unwrap());
            assert!(!up(&text), "{text}");
            assert!(
                text.contains("token-max: Loading public prices..."),
                "{text}"
            );
        }
    }

    fn signal(pid: u32, signal: libc::c_int) {
        // SAFETY: kill only sends a signal to the child process this test spawned.
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, signal) }, 0);
    }

    /// A price read held pending by a pipe that never sends a catalog.
    #[test]
    fn sigint_and_sigterm_cancel_a_pending_price_read() {
        let w = Workspace::new();
        w.fixture();
        let claude = native_path(&w.claude);
        let pipe = w.home.join("prices.json");
        let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo creates a named pipe at a path this test owns.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let prices = native_path(&pipe);
        for sig in [libc::SIGINT, libc::SIGTERM] {
            let args = ["doctor", "--claude-dir", &claude, "--prices-file", &prices];
            let mut c = command(&w, &args);
            c.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = c.spawn().unwrap();
            // Each wait is bounded, so a child that exits before reading its prices, or
            // ignores the signal, fails the test instead of hanging it.
            let deadline = Instant::now() + Duration::from_secs(60);
            let past = |child: &mut std::process::Child, what: &str| {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{what}");
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            // The read is pending once a blocking open to write returns. Polling a
            // nonblocking open until it stops failing with ENXIO instead sometimes let the
            // child's read end on macOS with no catalog, before any writer opened.
            let (opened, open) = std::sync::mpsc::channel();
            let at = pipe.clone();
            std::thread::spawn(move || opened.send(std::fs::File::options().write(true).open(at)));
            let writer = loop {
                match open.try_recv() {
                    Ok(writer) => break writer.unwrap(),
                    Err(_) => {
                        if let Some(status) = child.try_wait().unwrap() {
                            let mut stderr = String::new();
                            child
                                .stderr
                                .take()
                                .unwrap()
                                .read_to_string(&mut stderr)
                                .unwrap();
                            panic!("exited {status} before reading its prices: {stderr}");
                        }
                        past(&mut child, "never read its prices");
                    }
                }
            };
            signal(child.id(), sig);
            // The writer stays open, so only cancellation can end the pending read.
            while child.try_wait().unwrap().is_none() {
                past(&mut child, "did not exit after the signal");
            }
            let output = child.wait_with_output().unwrap();
            drop(writer);
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(2), "{stderr}");
            assert_eq!(stdout, "");
            for leak in ["SYNTHETIC_PRIVATE", "recommended"] {
                assert!(!stderr.contains(leak), "{leak}");
            }
            assert_eq!(stderr, "token-max: cancelled; no report produced\n");
        }
    }
}

#[test]
fn background_reports_keep_project_overrides_and_unresolved_history_separate() {
    let w = Workspace::new();
    w.settings(r#"{"promptSuggestionEnabled":true,"awaySummaryEnabled":true}"#);
    let off = w.home.join("off");
    let on = w.home.join("on");
    for directory in [&off, &on] {
        std::fs::create_dir_all(directory.join(".claude")).unwrap();
        std::fs::create_dir_all(directory.join(".git")).unwrap();
    }
    std::fs::write(off.join(".claude/settings.local.json"), r#"{"promptSuggestionEnabled":false,"awaySummaryEnabled":false,"env":{"CLAUDE_CODE_GOAL_CHECKIN_MINUTES":"0","CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES":"0"}}"#).unwrap();
    std::fs::write(on.join(".claude/settings.local.json"), r#"{"env":{"CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION":"1","CLAUDE_CODE_ENABLE_AWAY_SUMMARY":"1","CLAUDE_CODE_GOAL_CHECKIN_MINUTES":"0","SECRET":"SYNTHETIC_PRIVATE_SETTINGS"}}"#).unwrap();
    let template = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
    for (index, cwd) in [
        Some(off.clone()),
        Some(on.clone()),
        None,
        Some(w.home.join("gone")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut lines = String::new();
        for line in template.lines() {
            let mut row: Value = serde_json::from_str(line).unwrap();
            row["sessionId"] = format!("session-{index}").into();
            row["cwd"] = cwd.as_ref().map(native_path).into();
            row["entrypoint"] = "cli".into();
            if row["type"] == "api-request" {
                row["querySource"] = "repl_main_thread".into();
            }
            for key in ["id", "uuid", "requestRef"] {
                if let Some(value) = row[key].as_str() {
                    row[key] = format!("{value}-{index}").into();
                }
            }
            if let Some(value) = row["message"]["id"].as_str() {
                row["message"]["id"] = format!("{value}-{index}").into();
            }
            lines += &format!("{row}\n");
            // A subagent's response in the project whose summaries are on by default.
            if index == 1 && row["message"]["id"] == "message-b-1" {
                row["isSidechain"] = true.into();
                row["uuid"] = "sidechain-1".into();
                row["message"]["id"] = "sidechain-message-1".into();
                lines += &format!("{row}\n");
            }
        }
        std::fs::write(
            w.claude
                .join(format!("projects/project/main-{index}.jsonl")),
            lines,
        )
        .unwrap();
    }
    let report = analysis(&w, |d| d.claude_dirs = vec![native_path(&w.claude)], 0.0);
    let feature = |directory: Option<&Path>, name: BackgroundFeature| {
        report
            .checks
            .iter()
            .find_map(|c| match c {
                CheckResult::Background(b)
                    if b.feature == name
                        && b.directories[0].as_deref() == directory.map(native_path).as_deref() =>
                {
                    Some(b)
                }
                _ => None,
            })
            .unwrap()
    };
    let disabled = feature(Some(&off), BackgroundFeature::PromptSuggestions);
    assert_eq!(disabled.base.current, Some(false));
    assert_eq!(disabled.base.action, Action::Keep);
    assert_eq!(disabled.base.requests, 2);
    assert_eq!(
        disabled.off_file.as_deref(),
        Some(&*native_path(off.join(".claude/settings.local.json")))
    );
    // Uses are not recorded, so a cost above the per-use limit is only advisory.
    let enabled = feature(Some(&on), BackgroundFeature::PromptSuggestions);
    assert_eq!(enabled.base.action, Action::Advisory);
    assert_eq!(enabled.base.recommended, None);
    assert_eq!(enabled.base.requests, 2);
    assert_eq!(enabled.generations, Some(1));
    let patch: Value = serde_json::from_str(&format!("{{{}}}", enabled.off)).unwrap();
    assert_eq!(
        patch["env"]["CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"],
        "false"
    );
    let gone = w.home.join("gone");
    for directory in [None, Some(gone.as_path())] {
        let unknown = feature(directory, BackgroundFeature::PromptSuggestions);
        assert_eq!(unknown.base.current, None);
        assert_eq!(unknown.base.action, Action::Advisory);
        assert_eq!(unknown.cost.total_usd, None);
        assert_eq!(unknown.base.coverage, None);
    }
    assert!(!format!("{report:?}").contains("SYNTHETIC_PRIVATE"));
    let mut args = vec!["doctor".to_string()];
    args.extend(prices_args(&w));
    args.extend(["--max-cost-per-use".into(), "0".into(), "--details".into()]);
    let (_, stdout, stderr) = run(&mut command(
        &w,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    ));
    assert_eq!(stderr, "");
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"));
    assert!(stdout.contains("scope or launch selection is unresolved"));
    assert!(stdout.contains("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"));
    assert!(stdout.contains("Background estimates apply current files to history"));
    let (mark, _, evidence) = report_line(&stdout, "Prompt suggestions");
    assert_eq!(mark, "consider");
    assert!(evidence.contains("its uses are not recorded"));
    // Summaries are never recorded: kept only where no subagent ran. Left on, they need
    // no upgrade even on 2.1.314, which predates the switch.
    let kept = format!(
        "No subagent ran, so no progress summaries did. Set \"env\": {{\"CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES\": \"1\"}} in {} to turn it off.",
        native_path("~/off/.claude/settings.local.json")
    );
    assert!(stdout.contains(&kept), "{stdout}");
    assert!(!stdout.contains("Turning it off needs"), "{stdout}");
    assert!(
        stdout.contains("Cost unknown: Claude Code does not record progress summary requests.")
    );
}

#[test]
fn t3_cli_keeps_native_usage_and_reports_optional_and_auxiliary_gaps() {
    let w = Workspace::new();
    w.fixture();
    let native = std::fs::read_to_string(w.transcript())
        .unwrap()
        .replace("sdk-ts", "t3-code");
    std::fs::write(w.transcript(), native).unwrap();
    let state = w.home.join("selected-t3");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("settings.json"),json!({"idleCompaction":"off","providerInstances":{"claudeAgent":{"driver":"claudeAgent","config":{"homePath":native_path(&w.claude),"autoCompactWindow":"300000"}},"other":{"driver":"unsupported","config":{"homePath":{"PRIVATE_CONFIG":"not-a-home"}}}}}).to_string()).unwrap();
    let state = native_path(&state);
    let prices = native_path(fixture("prices.json"));
    let invoke = |output| {
        run(&mut command(
            &w,
            &[
                "doctor",
                "--t3-dir",
                &state,
                "--prices-file",
                &prices,
                output,
            ],
        ))
    };
    let report = analysis(&w, |d| d.t3_dirs = vec![state.clone()], 1.0);
    assert_eq!(report.scan.requests.len(), 2);
    assert_eq!(report.scan.t3.len(), 1);
    let t3 = &report.scan.t3[0];
    assert!(t3.metadata.contains("unavailable"));
    assert!(t3.exclusions.iter().any(|e| e.contains("unsupported")));
    let selection = &t3.text_generation.as_ref().unwrap().selection;
    assert_eq!(
        (&*selection.instance, &*selection.model),
        ("codex", "gpt-6-luna")
    );
    assert!(report.checks.iter().any(|c| matches!(c,
        CheckResult::T3Idle(c) if c.current_settings.scenarios.len() == 3)));
    let (status, details, stderr) = invoke("--details");
    assert_ne!(status, 2, "{stderr}");
    assert!(stderr.is_empty());
    assert!(
        details.contains("t3-idle-compaction")
            && details
                .contains("T3 text generation: codex gpt-6-luna (T3 default). Cost unmeasured")
            && details.contains("unavailable")
    );
    let (_, summary, stderr) = run(&mut command(
        &w,
        &["doctor", "--t3-dir", &state, "--prices-file", &prices],
    ));
    assert!(stderr.is_empty());
    let (mark, head, _) = report_line(&summary, "T3 text generation");
    assert_eq!(
        (mark.as_str(), head.as_str()),
        ("unknown", "T3 text generation codex gpt-6-luna")
    );
    // Why it is unmeasured is evidence, which only details show.
    let (_, _, unmeasured) = report_line(&details, "T3 text generation");
    assert!(
        unmeasured.contains("ephemeral sessions that keep no native records (T3 default).")
            && unmeasured.contains(&format!(
                "Set in ~{0}selected-t3{0}settings.json:textGenerationModelSelection.",
                std::path::MAIN_SEPARATOR
            ))
    );
    for output in [format!("{report:?}"), details, summary] {
        assert!(!output.contains("SYNTHETIC_PRIVATE") && !output.contains("PRIVATE_CONFIG"));
    }
    assert!(!Path::new(&state).join("statev2.sqlite").exists());
}

#[test]
fn a_broken_project_settings_file_is_left_out_and_the_scan_carries_on() {
    let w = Workspace::new();
    w.settings(r#"{"promptCacheTtl":"1h"}"#);
    // A checkout left mid-merge, beside one whose settings read.
    let broken = w.home.join("broken");
    let fine = w.home.join("fine");
    std::fs::create_dir_all(broken.join(".claude")).unwrap();
    std::fs::create_dir_all(fine.join(".claude")).unwrap();
    let file = broken.join(".claude/settings.json");
    std::fs::write(
        &file,
        "<<<<<<< HEAD\n{\"promptCacheTtl\":\"5m\"}\n=======\n{}\n>>>>>>> branch\n",
    )
    .unwrap();
    std::fs::write(fine.join(".claude/settings.json"), "{}").unwrap();
    let tool = |name: &str| json!({"name": name, "description": "synthetic schema ".repeat(50), "input_schema": {"type": "object"}});
    // WebFetch is called only in the broken project, and Glob, carried only in the fine
    // one, is never called.
    let mut records = vec![];
    for (i, (cwd, extra, called)) in [
        (&fine, Some("Glob"), "Bash"),
        (&broken, None, "WebFetch"),
        (&fine, Some("Glob"), "Bash"),
    ]
    .into_iter()
    .enumerate()
    {
        let tools: Vec<Value> = ["Bash", "WebFetch"]
            .into_iter()
            .chain(extra)
            .map(tool)
            .collect();
        let input = 1000 * tools.len();
        records.push(json!({"type": "api-request", "id": format!("api-{i}"), "cwd": native_path(cwd), "sessionId": format!("session-{i}"), "timestamp": format!("2026-11-0{}T00:00:00Z", i + 1), "params": {
            "model": "claude-opus-5-5", "system": "synthetic system", "messages": [], "tools": tools
        }}));
        records.push(json!({"type": "assistant", "uuid": format!("block-{i}"), "cwd": native_path(cwd), "sessionId": format!("session-{i}"), "timestamp": format!("2026-11-0{}T00:00:01Z", i + 1), "entrypoint": "sdk-ts", "requestRef": format!("api-{i}"), "message": {
            "id": format!("message-{i}"), "model": "claude-opus-5-5", "content": [{"type": "tool_use", "id": format!("call-{i}"), "name": called, "input": {}}], "usage": {
                "input_tokens": input, "output_tokens": 100, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}, "service_tier": "standard", "speed": "standard", "inference_geo": "global"
            }
        }}));
    }
    let lines: Vec<String> = records.iter().map(Value::to_string).collect();
    std::fs::write(w.transcript(), lines.join("\n") + "\n").unwrap();
    let base = prices_args(&w);
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let left_out = "Left out or assumed: 1 unreadable project settings file.";
    let limit = format!(
        "Coverage limit: Claude Code project settings {} could not be read or parsed",
        native_path(&file)
    );

    let (status, stdout, stderr) = run(&mut command(&w, &args(&base, &[])));
    // 1 is the never-used Glob line's verdict; a scan that fails exits 2.
    assert_eq!(status, 1, "{stderr}{stdout}");
    assert!(words(&stdout).contains(left_out), "{stdout}");
    // The other project's switch is still offered.
    let (word, heading, _) = report_line(&stdout, "Glob tool");
    assert_eq!(word, "change", "{heading}");
    // WebFetch, called only where the settings can't be read, still counts as used.
    let (word, heading, _) = report_line(&stdout, "WebFetch tool");
    assert_eq!(word, "keep", "{heading}");

    let (status, details, stderr) = run(&mut command(&w, &args(&base, &["--details"])));
    assert_eq!(status, 1, "{stderr}{details}");
    assert!(words(&details).contains(&words(&limit)), "{details}");
    // Every request is priced, the broken project's two among them.
    let report = analysis(&w, |d| d.claude_dirs = vec![native_path(&w.claude)], 1.0);
    assert_eq!(report.scan.coverage.unreadable_project_files, 1);
    assert_eq!(report.scan.requests.len(), 3);
    // The broken project's cache lifetime is unknown, so the user file's 1h holds for no
    // one value across the profile.
    assert!(report.scan.profiles[0].ttl.main.varies);

    let (status, stdout, stderr) = run(&mut command(&w, &args(&base, &["--defaults"])));
    assert_eq!(status, 1, "{stderr}{stdout}");
    assert!(words(&stdout).contains(left_out), "{stdout}");

    // A broken user file still fails the scan.
    w.settings("<<<<<<< HEAD\n{}\n=======\n{}\n>>>>>>> branch\n");
    let (status, _, stderr) = run(&mut command(&w, &args(&base, &[])));
    assert_eq!(status, 2, "{stderr}");
}

#[test]
fn defaults_report_pretends_the_settings_files_away_and_writes_nothing() {
    let w = Workspace::new();
    // The user turned WebFetch off after its first request, Glob after its last, and
    // WebSearch before any; the project turned NotebookEdit off after its first.
    let settings =
        r#"{"promptCacheTtl":"1h","permissions":{"deny":["WebFetch","WebSearch","Glob"]}}"#;
    w.settings(settings);
    let repo = w.home.join("repo");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(
        repo.join(".claude/settings.local.json"),
        r#"{"permissions":{"deny":["NotebookEdit"]}}"#,
    )
    .unwrap();
    let tool = |name: &str| json!({"name": name, "description": "synthetic schema ".repeat(50), "input_schema": {"type": "object"}});
    let mut records = vec![];
    for i in 0..3 {
        let mut tools = vec![tool("Bash")];
        match i {
            0 => tools.extend([tool("WebFetch"), tool("NotebookEdit")]),
            2 => tools.push(tool("Glob")),
            _ => {}
        }
        let input = 1000 * tools.len();
        records.push(json!({"type": "api-request", "id": format!("api-{i}"), "cwd": native_path(&repo), "sessionId": format!("session-{i}"), "timestamp": format!("2026-11-0{}T00:00:00Z", i + 1), "params": {
            "model": "claude-opus-5-5", "system": "synthetic system", "messages": [], "tools": tools
        }}));
        records.push(json!({"type": "assistant", "uuid": format!("block-{i}"), "cwd": native_path(&repo), "sessionId": format!("session-{i}"), "timestamp": format!("2026-11-0{}T00:00:01Z", i + 1), "entrypoint": "sdk-ts", "requestRef": format!("api-{i}"), "message": {
            "id": format!("message-{i}"), "model": "claude-opus-5-5", "content": [{"type": "tool_use", "id": format!("call-{i}"), "name": "Bash", "input": {}}], "usage": {
                "input_tokens": input, "output_tokens": 100, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}, "service_tier": "standard", "speed": "standard", "inference_geo": "global"
            }
        }}));
    }
    let lines: Vec<String> = records.iter().map(Value::to_string).collect();
    std::fs::write(w.transcript(), lines.join("\n") + "\n").unwrap();
    let base = prices_args(&w);
    let report = |extra: &[&str]| {
        let mut c = command(&w, &args(&base, extra));
        // A setting variable in the shell is pretended away with the files.
        c.env("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h");
        run(&mut c)
    };

    let (_, normal, stderr) = report(&["--details"]);
    assert!(
        normal.contains("Compared with defaults"),
        "{stderr}{normal}"
    );
    let (word, heading, _) = report_line(&normal, "WebFetch tool");
    assert_eq!(
        (word.as_str(), heading.as_str()),
        ("info", "WebFetch tool off")
    );

    let (status, stdout, stderr) = report(&["--details", "--defaults"]);
    assert_eq!(status, 1, "{stderr}{stdout}");
    assert!(stdout.contains("(--defaults): every user, project and local settings file"));
    assert!(!stdout.contains("Compared with defaults"), "{stdout}");
    assert!(
        stdout.contains("From the defaults, these changes save"),
        "{stdout}"
    );
    // Carried by one of three requests and never used: on, priced over all three.
    let (word, heading, evidence) = report_line(&stdout, "WebFetch tool");
    assert_eq!(word, "change", "{heading}");
    assert!(
        heading.starts_with("WebFetch tool on -> off saves"),
        "{heading}"
    );
    assert!(
        evidence.contains("so 1 of this line's 3 requests carried it"),
        "{evidence}"
    );
    // Turned off in a project file, or after the latest request: scaled the same way.
    // Glob, first sent mid-window, can't be proven unused.
    for (name, verdict) in [("NotebookEdit tool", "change"), ("Glob tool", "consider")] {
        let (word, _, evidence) = report_line(&stdout, name);
        assert_eq!(word, verdict, "{name}");
        assert!(
            evidence.contains("so 1 of this line's 3 requests carried it"),
            "{evidence}"
        );
    }
    // Never carried in the window: on, at a cost no transcript shows.
    let (word, heading, evidence) = report_line(&stdout, "WebSearch tool");
    assert_eq!(
        (word.as_str(), heading.as_str()),
        ("unknown", "WebSearch tool on costs unknown")
    );
    assert!(
        evidence.contains("turns it off, so no request"),
        "{evidence}"
    );
    // The file's and the shell's 1h are both pretended away.
    let (_, heading, _) = report_line(&stdout, "Main-agent prompt cache TTL");
    assert!(!heading.contains(" 1h"), "{heading}");
    assert_eq!(
        std::fs::read_to_string(w.claude.join("settings.json")).unwrap(),
        settings
    );

    // The cost while it was sent, scaled from its one request to all three.
    let fetch = |defaults: bool| {
        let report = analysis(
            &w,
            |d| {
                d.claude_dirs = vec![native_path(&w.claude)];
                if defaults {
                    d.pretend_defaults();
                }
            },
            1.0,
        );
        let c = report
            .context
            .iter()
            .find(|c| c.name == "WebFetch")
            .unwrap();
        (
            c.requests,
            c.current,
            c.pretended_requests,
            c.estimated_usd.unwrap(),
            c.verdict,
        )
    };
    let (requests, current, pretended, sent, verdict) = fetch(false);
    assert_eq!(
        (requests, current, pretended, verdict),
        (1, false, None, None)
    );
    let (requests, current, pretended, on, verdict) = fetch(true);
    assert_eq!(
        (requests, current, pretended, verdict),
        (1, true, Some(3), Some(Verdict::Off))
    );
    assert!((on - 3.0 * sent).abs() < 1e-12, "{on} {sent}");

    // Policy keeps a feature off, though the latest request carried it.
    std::fs::write(
        w.home.join("managed-settings.json"),
        r#"{"permissions":{"deny":["Glob"]}}"#,
    )
    .unwrap();
    let report = analysis(
        &w,
        |d| {
            d.claude_dirs = vec![native_path(&w.claude)];
            d.pretend_defaults();
        },
        1.0,
    );
    let glob = report.context.iter().find(|c| c.name == "Glob").unwrap();
    assert_eq!(
        (glob.current, glob.verdict, glob.pretended_requests),
        (false, None, None)
    );

    // The flag only shapes doctor's report.
    let (status, _, stderr) = run(&mut command(&w, &["sessions", "--defaults"]));
    assert_eq!(status, 2, "{stderr}");
}

/// A Claude transcript in `cwd` with a tool call, every text field holding a sentinel.
fn audited_session(session: &str, cwd: &Path) -> String {
    let cwd = native_path(cwd);
    let usage = |read: i64, write: i64| json!({"input_tokens": 0, "output_tokens": 10, "cache_read_input_tokens": read, "cache_creation_input_tokens": write, "cache_creation": {"ephemeral_5m_input_tokens": write, "ephemeral_1h_input_tokens": 0}, "service_tier": "standard", "speed": "standard", "inference_geo": "global"});
    [
        json!({"type": "user", "sessionId": session, "cwd": cwd, "timestamp": "2026-11-02T00:00:00Z", "message": {"content": "SYNTHETIC_PRIVATE_PROMPT"}}),
        json!({"type": "assistant", "sessionId": session, "cwd": cwd, "timestamp": "2026-11-02T00:00:01Z", "message": {"id": format!("{session}-a"), "model": "claude-opus-5-5", "content": [{"type": "text", "text": "SYNTHETIC_PRIVATE_REPLY"}, {"type": "tool_use", "id": format!("{session}-call"), "name": "Bash", "input": {"command": "SYNTHETIC_PRIVATE_ARGS"}}], "usage": usage(0, 20_000)}}),
        json!({"type": "user", "sessionId": session, "cwd": cwd, "timestamp": "2026-11-02T00:00:02Z", "message": {"content": [{"type": "tool_result", "tool_use_id": format!("{session}-call"), "content": "SYNTHETIC_PRIVATE_OUTPUT"}]}, "toolUseResult": {"stdout": "SYNTHETIC_PRIVATE_OUTPUT"}}),
        // Nothing read within the cache's lifetime: a prefix bust.
        json!({"type": "assistant", "sessionId": session, "cwd": cwd, "timestamp": "2026-11-02T00:00:03Z", "message": {"id": format!("{session}-b"), "model": "claude-opus-5-5", "content": [{"type": "text", "text": "SYNTHETIC_PRIVATE_REPLY"}], "usage": usage(0, 20_100)}}),
    ]
    .iter()
    .map(|record| format!("{record}\n"))
    .collect()
}

#[test]
fn audit_covers_the_current_repository_and_prints_no_transcript_text() {
    let w = Workspace::new();
    let checkout = w.home.join("checkout");
    std::fs::create_dir_all(checkout.join(".git")).unwrap();
    std::fs::create_dir_all(checkout.join("sub")).unwrap();
    std::fs::write(
        checkout.join(".git/config"),
        "[remote \"origin\"]\n\turl = https://user:SYNTHETIC_PRIVATE_TOKEN@Host/o/r.git\n",
    )
    .unwrap();
    let elsewhere = w.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let project = w.claude.join("projects/project");
    std::fs::write(project.join("in.jsonl"), audited_session("in", &checkout)).unwrap();
    std::fs::write(
        project.join("out.jsonl"),
        audited_session("out", &elsewhere),
    )
    .unwrap();
    let base = prices_args(&w);
    let invoke = |dir: &Path, extra: &[&str]| {
        let mut all = vec!["audit", "--since", "2026-11-01"];
        all.extend(base.iter().map(String::as_str).chain(extra.iter().copied()));
        run(command(&w, &all).current_dir(dir))
    };
    let parse = |(status, stdout, stderr): (i32, String, String)| -> Value {
        assert_eq!((status, &*stderr), (0, ""), "{stdout}");
        assert!(!stdout.contains("SYNTHETIC_PRIVATE"), "{stdout}");
        assert!(stdout.ends_with("}\n") && stdout.matches('\n').count() == 1);
        serde_json::from_str(&stdout).unwrap()
    };
    // The current directory picks the repository, by its remote without the credential.
    let here = parse(invoke(&checkout.join("sub"), &[]));
    assert_eq!(here["scope"]["remotes"], json!(["host/o/r"]));
    assert_eq!(here["since"], "2026-11-01T00:00:00.000Z");
    assert_eq!(here["hosts"], json!([null]));
    assert_eq!(here["totals"]["sessions"], 1);
    let miss = &here["cacheMisses"]["hotspots"][0];
    assert_eq!(
        (&miss["cause"], &miss["tokens"]),
        (&json!("prefix_bust"), &json!(20_000))
    );
    assert_eq!(miss["at"]["file"], native_path(project.join("in.jsonl")));
    assert_eq!(miss["at"]["line"], 4);
    assert_eq!(miss["tools"], json!(["Bash"]));
    assert_eq!(here["toolOutputs"]["byTool"][0]["tool"], "Bash");
    assert!(
        here["assumptions"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    assert_eq!(
        parse(invoke(&elsewhere, &["--repo", &native_path(&checkout)])),
        here
    );
    let mut args = vec!["sessions", "--since", "2026-11-01", "--repo", ".."];
    args.extend(base.iter().map(String::as_str));
    let (status, stdout, stderr) = run(command(&w, &args).current_dir(checkout.join("sub")));
    let exported = parse((status, stdout, stderr));
    assert_eq!(exported["session"], "in");
    assert_eq!(exported["repositories"], json!(["https://Host/o/r.git"]));
    assert_eq!(exported["repositoriesSource"], "checkout");
    let all = parse(invoke(&elsewhere, &["--all", "--limit", "1"]));
    assert_eq!(all["totals"]["sessions"], 2);
    assert_eq!(all["scope"]["all"], true);
    assert_eq!(all["sessions"]["costliest"].as_array().unwrap().len(), 1);
    // OpenCode's and Antigravity's sessions are not audited, which it says when they have
    // profiles here, unless directory flags select the profiles, as `invoke`'s do.
    let skipped = |found: &Value| -> Vec<String> {
        found["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_string())
            .filter(|a| a.contains("not audited"))
            .collect()
    };
    std::fs::create_dir_all(w.home.join(".local/share/opencode")).unwrap();
    std::fs::create_dir_all(w.home.join(".gemini/antigravity-cli")).unwrap();
    assert!(skipped(&parse(invoke(&elsewhere, &["--all"]))).is_empty());
    let prices = native_path(fixture("prices.json"));
    let discovered = [
        "audit",
        "--since",
        "2026-11-01",
        "--all",
        "--prices-file",
        &prices,
    ];
    assert_eq!(
        skipped(&parse(
            run(command(&w, &discovered).current_dir(&elsewhere))
        )),
        [
            "OpenCode and Antigravity sessions on this host are not audited: the audit reads only Claude Code and Codex transcripts."
        ]
    );
    // So is a selected T3 state's enabled OpenCode instance, but not a disabled one's.
    let state = w.home.join("t3-state");
    std::fs::create_dir_all(&state).unwrap();
    let instances = |enabled: bool| {
        json!({"providerInstances": {"oc": {"driver": "opencode", "enabled": enabled}}}).to_string()
    };
    let t3 = native_path(&state);
    std::fs::write(state.join("settings.json"), instances(true)).unwrap();
    assert_eq!(
        skipped(&parse(invoke(&elsewhere, &["--all", "--t3-dir", &t3]))),
        [
            "OpenCode sessions on this host are not audited: the audit reads only Claude Code and Codex transcripts."
        ]
    );
    std::fs::write(state.join("settings.json"), instances(false)).unwrap();
    assert!(skipped(&parse(invoke(&elsewhere, &["--all", "--t3-dir", &t3]))).is_empty());

    // Outside any checkout, it says how to choose.
    let outside = std::env::temp_dir();
    let (status, stdout, stderr) = invoke(&outside, &[]);
    assert_eq!((status, &*stdout), (2, ""));
    assert_eq!(
        stderr,
        "{\"error\":\"the current directory is not in a Git checkout; use --all or --repo DIR\"}\n"
    );
    for extra in [
        &["--all", "--repo", "."][..],
        &["--limit", "0"],
        &["--details"],
        &["--max-cost-per-use", "1"],
    ] {
        let (status, stdout, stderr) = invoke(&checkout, extra);
        assert_eq!((status, &*stdout), (2, ""), "{extra:?}");
        assert!(stderr.starts_with("{\"error\":"), "{extra:?}: {stderr}");
    }
    // Only audit takes its options.
    for name in ["doctor", "vibes", "sessions"] {
        let (status, _, stderr) = run(&mut command(&w, &[name, "--all"]));
        assert_eq!(status, 2, "{name}: {stderr}");
    }
    let (status, help, _) = invoke(&checkout, &["--help"]);
    assert!(status == 0 && help.starts_with("token-max audit:"));
    let (_, help, _) = run(&mut command(&w, &["--help"]));
    assert!(help.contains("\n  audit "), "{help}");
}

#[test]
fn skill_audit_prints_the_instructions() {
    let w = Workspace::new();
    let (status, prompt, stderr) = run(&mut command(&w, &["skill", "audit"]));
    assert_eq!((status, &*stderr), (0, ""));
    assert!(prompt.starts_with("# Token audit\n"));
    assert!(prompt.contains("`previous.file != at.file`, slice a separate window"));
    assert!(prompt.contains("token-max audit slice 'FILE' --lines '120-140,300-310'"));
    for args in [
        &["skill", "audit", "--all"][..],
        &["skill", "filter"],
        &["skill", "audit", "extra"],
        &["skill"],
        &["skill", "install", "--codex-dir", "."],
    ] {
        let (status, stdout, _) = run(&mut command(&w, args));
        assert_eq!((status, &*stdout), (2, ""), "{args:?}");
    }
    let (_, help, _) = run(&mut command(&w, &["--help"]));
    assert!(help.contains("\n  skill "), "{help}");
}

/// `audit slice` in `w`, returning its exit code, its lines parsed, and stderr.
fn slice(w: &Workspace, args: &[&str]) -> (i32, Vec<Value>, String) {
    let (status, stdout, stderr) = run(&mut command(w, &[&["audit", "slice"], args].concat()));
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"), "{stdout}");
    let lines = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    (status, lines, stderr)
}

#[test]
fn audit_slice_prints_the_selected_lines_without_their_text() {
    let w = Workspace::new();
    let file = w.transcript();
    let torn = r#"{"type": "user", "message": {"content": "SYNTHETIC_PRIVATE"#;
    std::fs::write(&file, format!("{}{torn}\n", audited_session("s", &w.home))).unwrap();
    let path = native_path(&file);
    let path = path.as_str();
    let (status, lines, stderr) = slice(&w, &[path, "--lines", "4-5,1,2"]);
    assert_eq!((status, &*stderr), (0, ""));
    let numbers: Vec<u64> = lines.iter().map(|l| l["line"].as_u64().unwrap()).collect();
    assert_eq!(numbers, [1, 2, 4, 5]);
    // What the audit needs survives: models, tool names, sizes, the command's shape.
    let reply = &lines[1]["record"];
    assert_eq!(reply["message"]["model"], "claude-opus-5-5");
    assert_eq!(reply["message"]["content"][1]["name"], "Bash");
    assert_eq!(
        reply["message"]["content"][1]["input"]["command"],
        json!([["?"]])
    );
    assert_eq!(lines[0]["record"]["message"]["content"], "<24 chars>");
    assert_eq!(lines[3]["record"], json!({"unparsed": 58}));
    // `--` ends the options, so a file may follow it; `..` that resolves inside is the file.
    let parent = native_path(file.parent().unwrap().join("../project/main.jsonl"));
    let (status, lines, _) = slice(&w, &["--lines", "3", "--", &parent]);
    assert_eq!((status, lines.len()), (0, 1));
    // A range that runs past the end stops there; one that starts past it fails, naming the
    // length.
    let (status, lines, _) = slice(&w, &[path, "--lines", "4-9"]);
    assert_eq!((status, lines.len()), (0, 2));
    let (status, lines, stderr) = slice(&w, &[path, "--lines", "4-5,7-8"]);
    assert_eq!((status, lines.len()), (2, 0));
    assert!(
        stderr.contains("has 5 lines, so line 7 is past its end"),
        "{stderr}"
    );
    // Each line once, at most 1000 in all.
    let (status, _, stderr) = slice(&w, &[path, "--lines", "1-1001"]);
    assert_eq!(status, 2);
    assert!(stderr.contains("at most 1000"), "{stderr}");
    for args in [
        &[path][..],
        &["--lines", "1"],
        &[path, path, "--lines", "1"],
        &[path, "--lines", "0"],
        &[path, "--lines", "1", "--since", "7d"],
        &[path, "--lines", "1", "--all"],
        &[path, "--lines", "1", "--ssh", "a", "--ssh", "b"],
        &[path, "--lines", "1", "--ssh", "a", "--claude-dir", "."],
        &[path, "--lines", "1", "--ssh-scan"],
    ] {
        let (status, lines, stderr) = slice(&w, args);
        assert_eq!((status, lines.len()), (2, 0), "{args:?}");
        assert!(stderr.starts_with("{\"error\":"), "{args:?}: {stderr}");
    }
    // Run by hand as an SSH destination, which the skill's `token-max audit *` allows, it
    // prints only redacted lines too.
    let mut destination = command(&w, &["audit", "slice", "--ssh-scan"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"file": path, "lines": [{"first": 1, "last": 2}]});
    std::io::Write::write_all(
        &mut destination.stdin.take().unwrap(),
        format!("{request}\n").as_bytes(),
    )
    .unwrap();
    let out = destination.wait_with_output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{stdout}");
    assert!(!stdout.contains("SYNTHETIC_PRIVATE"), "{stdout}");
    assert!(stdout.contains("\"<24 chars>\""), "{stdout}");
    let (status, help, _) = run(&mut command(&w, &["audit", "slice", "--help"]));
    assert!(status == 0 && help.starts_with("token-max audit slice:"));
    // Only audit slice takes --lines.
    let (status, _, stderr) = run(&mut command(&w, &["audit", "--lines", "1"]));
    assert_eq!(status, 2);
    assert!(
        stderr.contains("--lines goes after token-max audit slice"),
        "{stderr}"
    );
}

#[test]
fn audit_slice_reads_only_transcripts_discovery_found() {
    let w = Workspace::new();
    std::fs::write(w.transcript(), audited_session("s", &w.home)).unwrap();
    let outside = w.home.join("SYNTHETIC_PRIVATE.jsonl");
    std::fs::write(&outside, audited_session("o", &w.home)).unwrap();
    let refused = |path: &Path, extra: &[&str]| {
        let path = native_path(path);
        let (status, lines, stderr) = slice(&w, &[&[&*path, "--lines", "1"], extra].concat());
        assert_eq!((status, lines.len()), (2, 0), "{path}");
        assert!(
            stderr
                .contains("is not a Claude Code or Codex transcript token-max found on this host"),
            "{path}: {stderr}"
        );
    };
    // A file outside every history, a settings file, one reached by `..` from inside, and
    // one that does not exist.
    refused(&outside, &[]);
    std::fs::write(w.claude.join("settings.json"), "{}").unwrap();
    refused(&w.claude.join("settings.json"), &[]);
    refused(&w.claude.join("projects/project/../../settings.json"), &[]);
    refused(
        &w.claude
            .join("projects/project/../../../SYNTHETIC_PRIVATE.jsonl"),
        &[],
    );
    refused(&w.claude.join("projects/project/gone.jsonl"), &[]);
    // Another profile's history counts only when it is selected.
    let other = w.home.join("other");
    std::fs::create_dir_all(other.join("projects/p")).unwrap();
    let theirs = other.join("projects/p/t.jsonl");
    std::fs::write(&theirs, audited_session("t", &w.home)).unwrap();
    refused(&theirs, &[]);
    let (status, lines, stderr) = slice(
        &w,
        &[
            &native_path(&theirs),
            "--lines",
            "1",
            "--claude-dir",
            &native_path(&other),
        ],
    );
    assert_eq!((status, lines.len(), &*stderr), (0, 1, ""));
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        // A link planted in a history, which discovery's walk follows, is read as its
        // target, which is outside; so is a linked directory's file.
        let planted = w.claude.join("projects/project/planted.jsonl");
        symlink(&outside, &planted).unwrap();
        refused(&planted, &[]);
        let dir = w.home.join("SYNTHETIC_PRIVATE_dir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.jsonl"), audited_session("d", &w.home)).unwrap();
        symlink(&dir, w.claude.join("projects/linked")).unwrap();
        refused(&w.claude.join("projects/linked/x.jsonl"), &[]);
        // A link from outside to a transcript reads the transcript.
        let alias = w.home.join("alias.jsonl");
        symlink(w.transcript(), &alias).unwrap();
        let (status, lines, stderr) = slice(&w, &[&native_path(&alias), "--lines", "1"]);
        assert_eq!((status, lines.len(), &*stderr), (0, 1, ""));
    }
}

#[test]
fn skill_install_writes_the_stub_once_per_directory_and_keeps_edits() {
    let w = Workspace::new();
    let stub = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/token-audit/SKILL.md"),
    )
    .unwrap();
    let skill = |root: &Path| root.join("skills/token-audit/SKILL.md");
    let install = |extra: &[&str]| {
        let mut args = vec!["skill", "install"];
        args.extend(extra);
        run(&mut command(&w, &args))
    };
    let shown = |root: &Path| format!("{:?}", native_path(skill(root)));
    let agents = w.home.join(".agents");

    // Claude Code's home, and ~/.agents for Codex, never Codex's deprecated home skills.
    let (status, stdout, stderr) = install(&[]);
    assert_eq!((status, &*stderr), (0, ""));
    assert_eq!(
        stdout,
        format!(
            "installed: {}\ninstalled: {}\n",
            shown(&w.claude),
            shown(&agents)
        )
    );
    assert_eq!(std::fs::read_to_string(skill(&w.claude)).unwrap(), stub);
    assert_eq!(std::fs::read_to_string(skill(&agents)).unwrap(), stub);
    assert!(!skill(&w.codex).exists());
    let (status, stdout, _) = install(&[]);
    assert_eq!(status, 0);
    assert_eq!(stdout.matches("up to date: ").count(), 2, "{stdout}");

    // The scoped command on the shared-skill card bypasses an edited Claude copy.
    std::fs::write(skill(&w.claude), "edited").unwrap();
    std::fs::remove_file(skill(&agents)).unwrap();
    let (status, _, stderr) = install(&["--claude-dir", agents.to_str().unwrap()]);
    assert_eq!((status, &*stderr), (0, ""));
    assert_eq!(std::fs::read_to_string(skill(&agents)).unwrap(), stub);
    assert_eq!(std::fs::read_to_string(skill(&w.claude)).unwrap(), "edited");

    // An edited copy is kept, and so is every other file, until --force.
    std::fs::write(skill(&agents), "edited").unwrap();
    std::fs::remove_file(skill(&w.claude)).unwrap();
    let (status, stdout, stderr) = install(&[]);
    assert_eq!((status, &*stdout), (2, ""));
    assert!(
        stderr.contains(&shown(&agents)) && stderr.contains("--force"),
        "{stderr}"
    );
    assert_eq!(std::fs::read_to_string(skill(&agents)).unwrap(), "edited");
    assert!(!skill(&w.claude).exists());
    let (status, _, stderr) = install(&["--force"]);
    assert_eq!((status, &*stderr), (0, ""));
    assert_eq!(std::fs::read_to_string(skill(&agents)).unwrap(), stub);
    assert_eq!(std::fs::read_to_string(skill(&w.claude)).unwrap(), stub);

    // Released stubs hold no edits, so they are replaced without --force.
    for version in ["0.1.0", "0.1.1", "0.1.2"] {
        let released = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("src/skill/released/{version}.md")),
        )
        .unwrap();
        assert_ne!(released, stub);
        std::fs::write(skill(&agents), &released).unwrap();
        let (status, stdout, stderr) = install(&[]);
        assert_eq!((status, &*stderr), (0, ""));
        assert!(
            stdout.contains(&format!("installed: {}\n", shown(&agents))),
            "{stdout}"
        );
        assert_eq!(std::fs::read_to_string(skill(&agents)).unwrap(), stub);
    }

    // A directory flag installs into the named homes only, which must exist.
    let other = w.home.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let (status, stdout, _) = install(&["--claude-dir", &native_path(&other)]);
    assert_eq!(
        (status, stdout),
        (0, format!("installed: {}\n", shown(&other)))
    );
    let (status, _, stderr) = install(&["--claude-dir", &native_path(w.home.join("gone"))]);
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("is not a directory"), "{stderr}");

    // OpenCode's or Antigravity's default directory has it write ~/.agents, which they read,
    // even with no Codex home.
    let bare = Workspace::new();
    std::fs::remove_dir_all(&bare.codex).unwrap();
    std::fs::remove_dir_all(&bare.claude).unwrap();
    let (status, _, stderr) = run(&mut command(&bare, &["skill", "install"]));
    assert_eq!(status, 2);
    assert!(
        stderr.contains("found no Claude Code, Codex, OpenCode"),
        "{stderr}"
    );
    std::fs::create_dir_all(bare.home.join(".gemini/antigravity-cli")).unwrap();
    let (status, stdout, stderr) = run(&mut command(&bare, &["skill", "install"]));
    assert_eq!((status, &*stderr), (0, ""));
    assert_eq!(
        stdout,
        format!("installed: {}\n", shown(&bare.home.join(".agents")))
    );

    // CLAUDE_CONFIG_DIR moves Claude Code's home.
    let moved = w.home.join("moved");
    std::fs::create_dir_all(&moved).unwrap();
    let (status, stdout, _) =
        run(command(&w, &["skill", "install"]).env("CLAUDE_CONFIG_DIR", &moved));
    assert_eq!(status, 0);
    assert!(
        stdout.starts_with(&format!("installed: {}\n", shown(&moved))),
        "{stdout}"
    );

    // --project writes the current directory's .agents, and .claude when it exists.
    let project = w.home.join("project");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    let (status, stdout, stderr) =
        run(command(&w, &["skill", "install", "--project"]).current_dir(&project));
    assert_eq!((status, &*stderr), (0, ""));
    assert_eq!(
        stdout,
        format!(
            "installed: {}\ninstalled: {}\n",
            shown(&project.join(".agents")),
            shown(&project.join(".claude"))
        )
    );
    let (status, _, _) = install(&["--project", "--claude-dir", &native_path(&other)]);
    assert_eq!(status, 2);
    let (status, _, _) = install(&["--all"]);
    assert_eq!(status, 2);
}

/// A symlinked skills directory, as dotfiles share one, gets the stub once.
#[cfg(unix)]
#[test]
fn skill_install_writes_a_shared_skills_directory_once() {
    let w = Workspace::new();
    let shared = w.home.join("dotfiles/skills");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(w.home.join(".agents")).unwrap();
    std::os::unix::fs::symlink(&shared, w.claude.join("skills")).unwrap();
    std::os::unix::fs::symlink(&shared, w.home.join(".agents/skills")).unwrap();
    let (status, stdout, stderr) = run(&mut command(&w, &["skill", "install"]));
    assert_eq!((status, &*stderr), (0, ""));
    assert_eq!(
        stdout,
        format!(
            "installed: {:?}\n",
            native_path(w.claude.join("skills/token-audit/SKILL.md"))
        )
    );
    assert!(shared.join("token-audit/SKILL.md").is_file());

    // A write through a linked SKILL.md would replace any file it names, so even --force refuses.
    let elsewhere = w.home.join("notes.md");
    std::fs::write(&elsewhere, "mine").unwrap();
    std::fs::remove_file(shared.join("token-audit/SKILL.md")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, shared.join("token-audit/SKILL.md")).unwrap();
    for args in [&["skill", "install"][..], &["skill", "install", "--force"]] {
        let (status, _, stderr) = run(&mut command(&w, args));
        assert_eq!(status, 2);
        assert!(stderr.contains("is a link to"), "{stderr}");
    }
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "mine");
    // A dangling link, such as one into a checkout that is away, stays a link.
    std::fs::remove_file(&elsewhere).unwrap();
    let (status, _, stderr) = run(&mut command(&w, &["skill", "install"]));
    assert_eq!(status, 2);
    assert!(stderr.contains("is a link to"), "{stderr}");
    assert!(
        std::fs::symlink_metadata(shared.join("token-audit/SKILL.md"))
            .unwrap()
            .is_symlink()
    );

    // A checkout's skills directory linked outside it gets nothing from --project.
    let project = w.home.join("project");
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    std::os::unix::fs::symlink(&shared, project.join(".agents/skills")).unwrap();
    std::fs::remove_file(shared.join("token-audit/SKILL.md")).unwrap();
    let (status, _, stderr) =
        run(command(&w, &["skill", "install", "--project"]).current_dir(&project));
    assert_eq!(status, 2);
    assert!(
        stderr.contains("links outside the current directory"),
        "{stderr}"
    );
    assert!(!shared.join("token-audit/SKILL.md").exists());
}

/// A Codex session through a provider models.dev doesn't list prices at the public OpenAI rate
/// of its model, with no `[model_providers.*]` entry left in `config.toml`; a provider
/// models.dev lists keeps its own catalog, even one the `--prices-file` leaves out.
#[test]
fn custom_codex_providers_price_as_openai_equivalents() {
    let w = Workspace::new();
    // Today's config names the proxy but no longer defines it.
    std::fs::write(
        w.codex.join("config.toml"),
        "model_provider = 'cliproxy'\nservice_tier = 'fast'\nmodel = 'gpt-6.1-sol'\n",
    )
    .unwrap();
    let thread = |id: &str, provider: &str, model: &str, source: Value| {
        let meta = json!({"type": "session_meta", "timestamp": "2026-11-01T00:00:00Z",
            "payload": {"id": id, "model_provider": provider, "source": source}});
        let context = json!({"type": "turn_context", "timestamp": "2026-11-01T00:00:00Z",
            "payload": {"turn_id": format!("turn-{id}"), "model": model}});
        let usage = json!({"type": "token_usage_record", "timestamp": "2026-11-01T00:00:01Z",
            "payload": {"response_id": format!("response-{id}"), "turn_id": format!("turn-{id}"),
                "usage": {"input_tokens": 1000, "output_tokens": 100, "cached_input_tokens": 0,
                "cache_write_input_tokens": 0}}});
        std::fs::write(
            w.codex.join(format!("sessions/rollout-{id}.jsonl")),
            format!("{meta}\n{context}\n{usage}\n"),
        )
        .unwrap();
    };
    let spawn = json!({"subagent": {"thread_spawn": {"parent_thread_id": "proxy", "depth": 1}}});
    thread("proxy", "cliproxy", "gpt-6.1-sol", json!("cli"));
    thread("child", "cliproxy", "gpt-6.1-sol", spawn);
    thread("unlisted", "cliproxy", "proxy-only-model", json!("cli"));
    thread("azure", "azure", "gpt-6.1-sol", json!("cli"));
    thread("router", "openrouter", "gpt-6.1-sol", json!("cli"));

    let report = analysis(&w, |d| d.codex_dirs = vec![native_path(&w.codex)], 1.0);
    let row = &report.historical[0];
    // 1,000 input and 100 output tokens at the fixture's OpenAI rates, twice; the rest unpriced.
    assert!(
        (row.cost.known_usd.to_f64() - 0.006).abs() < 1e-12,
        "{:?}",
        row.cost
    );
    let assumptions = row.cost.assumptions.join("\n");
    assert!(
        assumptions.contains("Codex provider cliproxy is not in the public catalog"),
        "{assumptions}"
    );
    // The tier stays a conditional estimate, as for `openai` itself.
    assert!(
        assumptions.contains("conditional default-rate"),
        "{assumptions}"
    );
    // The proxy need not serve OpenAI's cheapest model.
    let subagents: Vec<_> = report.subagents.iter().map(|s| &s.cheapest).collect();
    assert!(!subagents.is_empty() && subagents.iter().all(|c| c.is_none()));
    // Today's proxy still leaves the speed setting unresolved.
    let (status, stdout, stderr) = run(&mut command(
        &w,
        &[
            "doctor",
            "--details",
            "--codex-dir",
            &native_path(&w.codex),
            "--prices-file",
            &native_path(fixture("prices.json")),
        ],
    ));
    assert!((0..=1).contains(&status), "{stderr}");
    assert!(
        stdout.contains("custom provider speed support and ownership are unresolved"),
        "{stdout}"
    );

    let (status, stdout, stderr) = run(&mut command(
        &w,
        &[
            "sessions",
            "--codex-dir",
            &native_path(&w.codex),
            "--prices-file",
            &native_path(fixture("prices.json")),
        ],
    ));
    assert_eq!((status, &*stderr), (0, ""));
    let sessions: std::collections::HashMap<String, Value> = stdout
        .lines()
        .map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            (line["session"].as_str().unwrap().to_string(), line)
        })
        .collect();
    let model = |id: &str| sessions[id]["models"][0].clone();
    for id in ["proxy", "child"] {
        let m = model(id);
        assert_eq!(m["complete"], true, "{m}");
        assert!(
            (m["costUsd"].as_f64().unwrap() - 0.003).abs() < 1e-12,
            "{m}"
        );
        assert!(m.get("unpricedReasons").is_none(), "{m}");
    }
    let reasons = |id: &str| model(id)["unpricedReasons"].clone();
    assert_eq!(
        reasons("unlisted"),
        json!(["custom Codex provider's model has no public OpenAI catalog price"])
    );
    for id in ["azure", "router"] {
        assert_eq!(model(id)["complete"], false);
        assert_eq!(
            reasons(id),
            json!(["exact model/provider has no public catalog price"])
        );
    }
}

/// A model's entry codes why its requests went unpriced, apart from a transcript's unread
/// lines, and every line names the catalog revision that priced it.
#[test]
fn sessions_code_unpriced_requests_and_name_the_catalog_revision() {
    let w = Workspace::new();
    let reply = |session: &str, id: &str, second: u32, model: &str, usage: Value| {
        let mut usage = usage;
        usage["input_tokens"] = json!(0);
        usage["output_tokens"] = json!(10);
        usage["cache_read_input_tokens"] = json!(0);
        for (key, value) in [
            ("service_tier", "standard"),
            ("speed", "standard"),
            ("inference_geo", "global"),
        ] {
            usage[key] = json!(value);
        }
        json!({
            "type": "assistant",
            "uuid": format!("block-{id}"),
            "sessionId": session,
            "timestamp": format!("2026-11-01T00:00:{second:02}Z"),
            "version": "2.1.314",
            "message": {"id": format!("message-{id}"), "model": model, "usage": usage},
        })
    };
    let fees = json!({"web_search_requests": 0, "web_fetch_requests": 0});
    let written = |five: i64| {
        json!({
            "cache_creation_input_tokens": 1000,
            "cache_creation": {"ephemeral_5m_input_tokens": five, "ephemeral_1h_input_tokens": 0},
            "server_tool_use": fees,
        })
    };
    let mut uncovered = written(1000);
    uncovered.as_object_mut().unwrap().remove("server_tool_use");
    let lines = |records: &[Value], tail: &str| {
        let mut text: String = records.iter().map(|r| format!("{r}\n")).collect();
        text.push_str(tail);
        text
    };
    let projects = w.claude.join("projects/project");
    std::fs::create_dir_all(&projects).unwrap();
    // Priced in full, but with a line the reader cannot parse.
    std::fs::write(
        projects.join("priced.jsonl"),
        lines(
            &[reply("priced", "a", 1, "claude-opus-5-5", written(1000))],
            "not json\n",
        ),
    )
    .unwrap();
    std::fs::write(
        projects.join("gaps.jsonl"),
        lines(
            &[
                reply("gaps", "b", 2, "claude-unlisted", written(1000)),
                // Both lifetimes zeroed under a nonzero total.
                reply("gaps", "c", 3, "claude-opus-5-5", written(0)),
                reply("gaps", "d", 4, "claude-opus-5-5", uncovered),
            ],
            "",
        ),
    )
    .unwrap();
    let export = |prices: &Path| {
        let (status, stdout, stderr) = run(&mut command(
            &w,
            &[
                "sessions",
                "--claude-dir",
                &native_path(&w.claude),
                "--prices-file",
                &native_path(prices),
            ],
        ));
        assert_eq!((status, &*stderr), (0, ""));
        stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect::<Vec<Value>>()
    };
    let sessions = export(&fixture("prices.json"));
    let session = |id: &str| sessions.iter().find(|s| s["session"] == id).unwrap();
    let priced = session("priced");
    assert_eq!(
        (&priced["complete"], &priced["skippedLines"]),
        (&json!(false), &json!(1))
    );
    let model = &priced["models"][0];
    assert_eq!(model["complete"], true, "{model}");
    assert!(model.get("unpricedCodes").is_none(), "{model}");
    assert!(model.get("unpricedReasons").is_none(), "{model}");
    let codes: Vec<_> = session("gaps")["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["model"].clone(), m["unpricedCodes"].clone()))
        .collect();
    assert_eq!(
        codes,
        [
            (json!("claude-unlisted"), json!(["missing_catalog_rate"])),
            (
                json!("claude-opus-5-5"),
                json!(["unknown_cache_lifetime", "missing_server_tool_coverage"])
            ),
        ]
    );
    // One revision for one catalog, a 16-digit hex digest, and another for other rates.
    let revision = &priced["catalogRevision"];
    assert_eq!(&session("gaps")["catalogRevision"], revision);
    let digits = revision.as_str().unwrap();
    assert!(
        digits.len() == 16 && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        "{digits}"
    );
    assert_eq!(
        &export(&fixture("prices.json"))[0]["catalogRevision"],
        revision
    );
    let costly = support::costly_prices(&fixture("prices.json"), &w.home);
    assert_ne!(&export(&costly)[0]["catalogRevision"], revision);
}

/// `sessions` prints the same lines for every `--since` whether its window summaries come
/// from a cache an earlier window filled or are read fresh.
#[test]
fn sessions_print_the_same_from_cached_window_summaries() {
    let w = Workspace::new();
    let claude = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
    let later = claude
        .replace("session-a", "session-b")
        .replace("2026-11-01", "2026-11-02");
    let transcripts = [
        (w.transcript(), claude),
        (w.claude.join("projects/project/later.jsonl"), later),
        (
            w.codex.join("sessions/main.jsonl"),
            std::fs::read_to_string(fixture("codex.jsonl")).unwrap(),
        ),
    ];
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for (path, text) in &transcripts {
        std::fs::write(path, text).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(past).unwrap();
    }
    let shared = w.home.join("shared-cache");
    let sessions = |cache: &Path, since: &str| {
        let mut args = vec!["sessions", "--since", since, "--codex-dir"];
        let codex = native_path(&w.codex);
        args.push(&codex);
        let base = prices_args(&w);
        args.extend(base.iter().map(String::as_str));
        let (status, stdout, stderr) =
            run(command(&w, &args).env("XDG_CACHE_HOME", native_path(cache)));
        assert_eq!(status, 0, "{stderr}");
        stdout
    };
    let mut lines = vec![];
    for (i, since) in [
        "2026-12-01",
        "2026-11-02",
        "2026-11-01T00:05:00Z",
        "2026-10-01",
    ]
    .into_iter()
    .enumerate()
    {
        let fresh = sessions(&w.home.join(format!("fresh-{i}")), since);
        assert_eq!(sessions(&shared, since), fresh, "since {since}");
        lines.push(fresh);
    }
    // The windows print three different exports, so the comparison covers what each reads.
    lines.sort();
    lines.dedup();
    assert_eq!(lines.len(), 3);
    let files: Vec<_> = std::fs::read_dir(shared.join("token-max/window"))
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        files.len() == 1 && files[0].starts_with("summaries-"),
        "{files:?}"
    );
}

/// `sessions --harness`, repeated, discovers and reads only the harnesses it names: an
/// unselected backend that would fail the scan is never opened, and the selected harnesses'
/// lines are the ones an unfiltered export prints for them.
#[test]
fn sessions_read_only_the_selected_harnesses() {
    let w = Workspace::new();
    w.fixture();
    std::fs::copy(fixture("codex.jsonl"), w.codex.join("sessions/main.jsonl")).unwrap();
    let opencode = w.home.join("opencode");
    std::fs::create_dir_all(&opencode).unwrap();
    std::fs::write(opencode.join("opencode.db"), "not a database").unwrap();
    // An Antigravity root that is a file fails discovery.
    let antigravity = w.home.join("antigravity");
    std::fs::write(&antigravity, "").unwrap();
    let (claude, codex) = (native_path(&w.claude), native_path(&w.codex));
    let (opencode, antigravity) = (native_path(&opencode), native_path(&antigravity));
    let prices = native_path(fixture("prices.json"));
    let sessions = |extra: &[&str]| {
        let mut args = vec![
            "sessions",
            "--claude-dir",
            &claude,
            "--codex-dir",
            &codex,
            "--prices-file",
            &prices,
        ];
        args.extend(extra);
        run(&mut command(&w, &args))
    };
    let (status, all, stderr) = sessions(&[]);
    assert_eq!(status, 0, "{stderr}");
    let harnesses: Vec<String> = all
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["harness"].to_string())
        .collect();
    assert_eq!(harnesses, [r#""claude""#, r#""codex""#]);
    for broken in [
        ["--opencode-dir", &opencode],
        ["--antigravity-dir", &antigravity],
    ] {
        let (status, _, stderr) = sessions(&broken);
        assert_eq!(status, 2, "{broken:?} {stderr}");
        for selected in [
            &["claude", "codex"][..],
            &["codex"],
            &["claude"],
            &["codex", "claude", "codex"],
        ] {
            let mut args = broken.to_vec();
            for harness in selected {
                args.extend(["--harness", harness]);
            }
            let (status, stdout, stderr) = sessions(&args);
            assert_eq!((status, stderr.as_str()), (0, ""), "{args:?}");
            let expected: String = all
                .lines()
                .zip(&harnesses)
                .filter(|(_, h)| selected.iter().any(|s| h.trim_matches('"') == *s))
                .map(|(line, _)| format!("{line}\n"))
                .collect();
            assert_eq!(stdout, expected, "{args:?}");
        }
    }
    // Directory flags still bound the scan: a Claude directory with only Codex selected
    // reads nothing, not the default Codex home.
    let (status, stdout, stderr) = run(&mut command(
        &w,
        &[
            "sessions",
            "--claude-dir",
            &claude,
            "--harness",
            "codex",
            "--prices-file",
            &prices,
        ],
    ));
    assert_eq!((status, stdout.as_str(), stderr.as_str()), (0, "", ""));
    let (status, _, stderr) = sessions(&["--harness", "claude", "--harness", "t3"]);
    assert_eq!(status, 2);
    assert!(
        stderr.contains("--harness requires claude, codex, opencode or antigravity"),
        "{stderr}"
    );
}

/// Under `--defaults`, each OpenCode project file's switch is named where it applies: a skill
/// the sessions under it carried is a measured line naming that file, and a server two
/// projects turn off, which none of their requests carried, is an unmeasured line per file.
/// A project whose sessions all predate the window is not named, a project denial a global
/// rule allows again names nothing, a global switch beside a project's measured line adds
/// none, and an ordinary run names no project file.
#[test]
fn defaults_name_each_opencode_project_file_that_turns_a_feature_off() {
    let w = Workspace::new();
    let project = |name: &str, config: Value| {
        let dir = w.home.join(name);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("opencode.json"), config.to_string()).unwrap();
        native_path(&dir)
    };
    let docs_off = json!({"type": "remote", "url": "https://docs.invalid", "disabled": true});
    // `alpha` turned off a skill its session still listed, and both turned `docs` off.
    let alpha = project(
        "alpha",
        json!({"mcp": {"servers": {"docs": docs_off}},
            "permission": {"skill": {"listed-skill": "deny", "ruled-skill": "deny"}}}),
    );
    let beta = project("beta", json!({"mcp": {"servers": {"docs": docs_off}}}));
    // The global file also turns `listed-skill` off, and its rule, which OpenCode reads after
    // every `permission`, allows `ruled-skill` again wherever a project denies it.
    let global = w.home.join(".config").join("opencode");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(
        global.join("opencode.json"),
        json!({"permission": {"skill": {"listed-skill": "deny"}},
            "permissions": [{"action": "skill", "resource": "ruled-skill", "effect": "allow"}]})
        .to_string(),
    )
    .unwrap();
    // `old`'s only session ran before the window, so its file reaches no line.
    let old = project("old", json!({"mcp": {"servers": {"docs": docs_off}}}));
    let data = w.home.join("opencode-data");
    std::fs::create_dir_all(&data).unwrap();
    let db = rusqlite::Connection::open(data.join("opencode.db")).unwrap();
    db.execute_batch("PRAGMA synchronous=OFF;").unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
           version TEXT NOT NULL, time_created INTEGER NOT NULL);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
           type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL,
           data TEXT NOT NULL);
         CREATE TABLE instruction_state (session_id TEXT PRIMARY KEY, current_values TEXT NOT NULL);
         CREATE TABLE instruction_blob (hash TEXT PRIMARY KEY, value TEXT);",
    )
    .unwrap();
    let start = 1_793_491_200_000_i64;
    let sessions = [
        ("ses_alpha", &alpha, start),
        ("ses_beta", &beta, start + 60_000),
        ("ses_old", &old, 1_780_000_000_000),
    ];
    for (session, dir, time) in sessions {
        db.execute(
            "INSERT INTO session_v2 VALUES (?1, NULL, ?2, '2.2.0', ?3)",
            rusqlite::params![session, dir, time],
        )
        .unwrap();
        let step = json!({
            "model": {"id": "zen-flash", "providerID": "opencode"},
            "agent": "build",
            "time": {"created": time + 1_000, "completed": time + 2_000},
            "tokens": {"input": 5000, "output": 10, "reasoning": 0, "cache": {"read": 0, "write": 0}},
        });
        db.execute(
            "INSERT INTO session_message VALUES (?1, ?2, 'assistant', 1, ?3, ?4)",
            rusqlite::params![format!("msg_{session}"), session, time, step.to_string()],
        )
        .unwrap();
    }
    let listing = json!([{"id": "listed-skill", "name": "listed", "description": "Synthetic."}]);
    db.execute(
        "INSERT INTO instruction_blob VALUES ('skills', ?1)",
        [listing.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO instruction_state VALUES ('ses_alpha', ?1)",
        [json!({"core/skill-guidance": "skills"}).to_string()],
    )
    .unwrap();
    drop(db);
    let prices = native_path(fixture("prices.json"));
    let data = native_path(&data);
    let doctor = |extra: &[&str]| {
        let mut args = vec![
            "doctor",
            "--details",
            "--since",
            "2026-10-01",
            "--opencode-dir",
            &data,
            "--prices-file",
            &prices,
        ];
        args.extend(extra);
        run(&mut command(&w, &args))
    };
    // The report names a file under home with the platform's separator.
    let home = |rel: &str| {
        format!(
            "~{0}{1}",
            std::path::MAIN_SEPARATOR,
            rel.replace('/', std::path::MAIN_SEPARATOR_STR)
        )
    };
    let (status, stdout, stderr) = doctor(&["--defaults"]);
    assert_eq!(status, 1, "{stderr}{stdout}");
    // Listed by `alpha`'s session and never used: on, and off in `alpha`'s own file.
    let (word, heading, _) = report_line(&stdout, "Skill listed-skill");
    assert_eq!(word, "change", "{heading}");
    assert!(
        stdout.contains(&format!(
            "{}:permission.skill.listed-skill",
            home("alpha/opencode.json")
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("\n  EDITS  {}\n", home("alpha/opencode.json"))),
        "{stdout}"
    );
    // The global file's own switch for it adds no unmeasured line beside the measured one.
    assert!(
        !stdout.contains(&format!(
            "{}:permission.skill.listed-skill",
            home(".config/opencode/opencode.json")
        )),
        "{stdout}"
    );
    // The global rule allows `ruled-skill`, so `alpha`'s denial switches nothing.
    assert!(!stdout.contains("ruled-skill"), "{stdout}");
    // No request carried `docs`, so each file's switch is a line of its own.
    for file in ["alpha", "beta"] {
        let setting = format!(
            "{}:mcp.servers.docs.disabled",
            home(&format!("{file}/opencode.json"))
        );
        let line = stdout
            .lines()
            .find(|l| l.starts_with("    unknown  MCP server docs") && l.ends_with(&setting))
            .unwrap_or_else(|| panic!("no {setting} line in {stdout}"));
        assert!(line.contains(" on "), "{line}");
        assert!(
            stdout.contains(&format!(
                "{} turns it off for the sessions under it, and what it costs on there is unknown.",
                home(&format!("{file}/opencode.json"))
            )),
            "{stdout}"
        );
    }

    assert!(!stdout.contains(&home("old/")), "{stdout}");

    // An ordinary run reads each project file as it is and names neither.
    let (status, stdout, stderr) = doctor(&[]);
    assert_eq!(status, 1, "{stderr}{stdout}");
    assert!(
        stdout.contains(&format!(
            "{}:permission.skill.listed-skill",
            home(".config/opencode/opencode.json")
        )),
        "{stdout}"
    );
    assert!(!stdout.contains(&home("alpha/")), "{stdout}");
    assert!(!stdout.contains(&home("beta/")), "{stdout}");
}
