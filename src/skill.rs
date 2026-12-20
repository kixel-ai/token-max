//! The `token-audit` agent skill: its prompt, installing its stub where harnesses look, and
//! `vibes`' card for the profiles that lack it.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::doctor::How;
use crate::model::{Harness, Profile};
use crate::safe::{ScanError, display};
use crate::vibes::Item;

/// The skill's `SKILL.md`, which checks for slice support and loads the binary's instructions.
pub const STUB: &str = include_str!("../skills/token-audit/SKILL.md");

/// The stub's published copy, for comparing with one that differs.
const SOURCE: &str = "https://github.com/kixel-ai/token-max/blob/main/skills/token-audit/SKILL.md";

/// Stubs earlier releases installed that pre-approve an `npx` a checkout can redirect or
/// need `jq`, so discovery counts them as missing.
const OUTDATED: &[&str] = &[
    include_str!("skill/released/0.1.0.md"),
    // What `npx skills add` installed from `main` after #329, which still named `jq`.
    include_str!("skill/released/main-329.md"),
];

/// Stubs earlier releases installed that still work, so discovery counts them as installed.
/// A change to `skills/token-audit/SKILL.md` adds the latest release's copy here, or to
/// `OUTDATED` if it no longer works, when it isn't yet.
const COMPATIBLE: &[&str] = &[
    include_str!("skill/released/0.1.1.md"),
    include_str!("skill/released/0.1.2.md"),
];

/// Every earlier release's stub, which holds no edits of the person's, so an install
/// replaces it without --force.
fn released(bytes: &[u8]) -> bool {
    OUTDATED
        .iter()
        .chain(COMPATIBLE)
        .any(|r| bytes == r.as_bytes())
}

/// What `token-max skill audit` prints: the audit's instructions.
pub const PROMPT: &str = include_str!("skill/audit.md");

/// Where to install the stub.
#[derive(Debug, Default)]
pub struct Install {
    /// Claude Code homes; when any is named, only the named ones.
    pub claude_dirs: Vec<PathBuf>,
    /// The current directory's `.agents` and `.claude` skills instead of the user's.
    pub project: Option<PathBuf>,
    /// Replace a `SKILL.md` that differs from this build's.
    pub force: bool,
    /// The user's home, holding the default `.claude`, `.codex` and `.agents`.
    pub home: Option<PathBuf>,
    /// `CLAUDE_CONFIG_DIR`, which moves Claude Code's home.
    pub claude_env: Option<PathBuf>,
    /// `CODEX_HOME`, which moves Codex's home.
    pub codex_env: Option<PathBuf>,
    /// Whether OpenCode or Antigravity has a profile in its default directory, which reads
    /// `~/.agents` as Codex does.
    pub others: bool,
}

/// One skills directory to hold `token-audit/SKILL.md`.
struct Target {
    /// The `SKILL.md` path as the person knows it.
    path: PathBuf,
    /// The same path with every existing ancestor's symlinks resolved, to write each file once.
    resolved: PathBuf,
}

/// What happened to one target.
enum State {
    Current,
    /// Absent, or an earlier release's stub.
    Missing,
    Different,
}

/// Write the stub into every selected skills directory, returning what each line did.
pub fn install(options: &Install) -> Result<String, ScanError> {
    // A checkout's own files can link a project's skills anywhere, so its install stays inside.
    let inside = match &options.project {
        Some(cwd) => Some(fs::canonicalize(cwd).map_err(|_| {
            ScanError::new(format!("cannot read {}", display(&cwd.to_string_lossy())))
        })?),
        None => None,
    };
    let mut targets: Vec<Target> = vec![];
    for root in roots(options)? {
        let path = root.join("skills").join("token-audit").join("SKILL.md");
        let shown = display(&path.to_string_lossy());
        let resolved =
            resolve(&path).map_err(|_| ScanError::new(format!("cannot read {shown}")))?;
        if inside
            .as_ref()
            .is_some_and(|dir| !resolved.starts_with(dir))
        {
            return Err(ScanError::new(format!(
                "{shown} links outside the current directory, so --project leaves it alone"
            )));
        }
        if !targets.iter().any(|t| t.resolved == resolved) {
            targets.push(Target { path, resolved });
        }
    }
    let mut states = vec![];
    for target in &targets {
        states.push(match fs::read(&target.resolved) {
            Ok(bytes) if bytes == STUB.as_bytes() => State::Current,
            Ok(bytes) if released(&bytes) => State::Missing,
            Ok(_) => State::Different,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::Missing,
            Err(_) => return Err(cannot("read", &target.path)),
        });
    }
    // Refuse before writing anything, so a refusal leaves every file as it was. A write
    // replaces a linked SKILL.md's target, which can be any file, or a dangling link itself,
    // so --force never does.
    for (target, state) in targets.iter().zip(&states) {
        let Ok(link) = fs::read_link(&target.path) else {
            continue;
        };
        if !matches!(state, State::Current) {
            return Err(ScanError::new(format!(
                "{} is a link to {}, which is not this token-max's token-audit skill; replace the link with a copy of {SOURCE} or remove it",
                display(&target.path.to_string_lossy()),
                display(&link.to_string_lossy())
            )));
        }
    }
    let refused: Vec<String> = targets
        .iter()
        .zip(&states)
        .filter(|(_, s)| matches!(s, State::Different) && !options.force)
        .map(|(t, _)| display(&t.path.to_string_lossy()))
        .collect();
    if !refused.is_empty() {
        return Err(ScanError::new(format!(
            "{} differs from this token-max's token-audit skill, so it may hold your edits; compare it with {SOURCE}, then rerun with --force to replace it",
            refused.join(", ")
        )));
    }
    let mut out = String::new();
    for (target, state) in targets.iter().zip(&states) {
        let shown = display(&target.path.to_string_lossy());
        if matches!(state, State::Current) {
            out.push_str(&format!("up to date: {shown}\n"));
            continue;
        }
        write(&target.resolved).map_err(|_| cannot("write", &target.path))?;
        out.push_str(&format!("installed: {shown}\n"));
    }
    Ok(out)
}

/// The directories whose `skills` directory gets the stub.
fn roots(options: &Install) -> Result<Vec<PathBuf>, ScanError> {
    if let Some(cwd) = &options.project {
        let mut roots = vec![cwd.join(".agents")];
        if cwd.join(".claude").is_dir() {
            roots.push(cwd.join(".claude"));
        }
        return Ok(roots);
    }
    if !options.claude_dirs.is_empty() {
        for dir in &options.claude_dirs {
            if !dir.is_dir() {
                return Err(ScanError::new(format!(
                    "{} is not a directory",
                    display(&dir.to_string_lossy())
                )));
            }
        }
        return Ok(options.claude_dirs.clone());
    }
    let home = options.home.as_ref();
    let claude = options
        .claude_env
        .clone()
        .or_else(|| home.map(|h| h.join(".claude")))
        .filter(|dir| dir.is_dir());
    let codex = options
        .codex_env
        .clone()
        .or_else(|| home.map(|h| h.join(".codex")))
        .filter(|dir| dir.is_dir());
    // Codex reads user skills from ~/.agents/skills for every home; its `$CODEX_HOME/skills`
    // is deprecated, and a copy in both would list the skill twice.
    let agents = home
        .map(|h| h.join(".agents"))
        .filter(|dir| codex.is_some() || options.others || dir.is_dir());
    let found: Vec<PathBuf> = [claude, agents].into_iter().flatten().collect();
    if found.is_empty() {
        return Err(ScanError::new(
            "found no Claude Code, Codex, OpenCode, Antigravity or ~/.agents directory; use --claude-dir or --project",
        ));
    }
    Ok(found)
}

/// `path` with its deepest existing ancestor's symlinks resolved and the rest appended.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut rest = vec![];
    let mut existing = path.as_path();
    loop {
        match fs::canonicalize(existing) {
            Ok(mut resolved) => {
                resolved.extend(rest.iter().rev());
                return Ok(resolved);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let Some(parent) = existing.parent() else {
                    return Err(e);
                };
                match existing.components().next_back() {
                    Some(Component::Normal(name)) => rest.push(name.to_owned()),
                    _ => return Err(e),
                }
                existing = parent;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Replace `path` with the stub atomically, creating its directories.
fn write(path: &Path) -> io::Result<()> {
    let dir = path.parent().expect("SKILL.md has a directory");
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".SKILL.md.token-max-{}", crate::safe::unique()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(STUB.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// A failed read or write of `path`.
fn cannot(verb: &str, path: &Path) -> ScanError {
    ScanError::new(format!(
        "cannot {verb} {}; nothing after it was installed",
        display(&path.to_string_lossy())
    ))
}

/// Whether a profile's harness finds the skill, read when its profile is discovered.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// A `token-audit/SKILL.md` is where the harness reads user skills, this build's or an
    /// edited one, but not an outdated one.
    pub installed: bool,
    /// `token-max skill install` without `--claude-dir` writes this profile's copy.
    pub default: bool,
    /// The copy a bare install writes to `~/.agents` is one this profile is missing.
    pub shared: bool,
    /// Directories whose outdated copy Antigravity loads in place of `~/.agents`',
    /// each replaced by `token-max skill install --claude-dir` with it.
    pub stale: Vec<String>,
    /// Links to an outdated copy Antigravity loads, which the install never writes
    /// through, so each is removed first.
    pub links: Vec<String>,
    /// Outdated copies Antigravity loads from where a manifest names them, outside
    /// any `skills/token-audit` directory the install writes, each to update in place.
    pub update: Vec<String>,
}

/// The homes a profile's skill lookup reads.
pub struct Homes<'a> {
    /// The user's home, holding `~/.agents`.
    pub user: &'a str,
    /// The harness's home the shell selects, by its variable or the default, for a T3
    /// instance too, since a bare install never reads the home T3 injects. For OpenCode and
    /// Antigravity, which read `~/.agents` as Codex does, the shell's Codex home, whose
    /// presence has a bare install write `~/.agents`.
    pub active: &'a str,
    /// For Antigravity, each `GEMINI_HOME` its profile was selected under, before any link
    /// is resolved; empty for the other harnesses.
    pub gemini: &'a [String],
}

/// Whether the profile rooted at `root` finds the skill: Claude Code in its home's `skills`,
/// Codex in `~/.agents/skills` or its deprecated `$CODEX_HOME/skills`, OpenCode in
/// `~/.agents/skills` or `~/.claude/skills`, and Antigravity where its inventory resolves
/// user skills for each `GEMINI_HOME`, through any link. An outdated stub, one that
/// pre-approves an `npx` a checkout can redirect or needs `jq`, doesn't count; nothing else
/// is read past its metadata. None when that can't be told, as when an Antigravity config
/// doesn't parse.
pub fn found(harness: Harness, root: &str, homes: &Homes<'_>) -> Option<Found> {
    let agents = Path::new(homes.user).join(".agents");
    // Read no more than the longest outdated stub, so a huge file can't exhaust memory.
    let longest = OUTDATED.iter().map(|r| r.len()).max().unwrap_or(0) as u64;
    let outdated = |path: &Path| {
        let mut bytes = Vec::new();
        fs::File::open(path)
            .and_then(|f| f.take(longest + 1).read_to_end(&mut bytes))
            .is_ok()
            && OUTDATED.iter().any(|r| bytes == r.as_bytes())
    };
    let at = |dir: &Path| {
        let path = dir.join("skills").join("token-audit").join("SKILL.md");
        path.is_file() && !outdated(&path)
    };
    // A bare install writes the Claude Code home the shell selects, and ~/.agents when it or
    // the shell's Codex home exists.
    Some(match harness {
        Harness::Claude => Found {
            installed: at(Path::new(root)),
            default: homes.active == root,
            ..Found::default()
        },
        Harness::Codex => {
            let installed = at(&agents) || at(Path::new(root));
            Found {
                installed,
                default: agents.is_dir() || Path::new(homes.active).is_dir(),
                shared: !installed,
                ..Found::default()
            }
        }
        // Antigravity loads a copy its `GEMINI_HOME`, a plugin or its root offers in place of
        // `~/.agents`', so each home is resolved as its inventory does.
        Harness::Antigravity => {
            if homes.gemini.is_empty() {
                return None;
            }
            let target = agents.join("skills").join("token-audit").join("SKILL.md");
            let mut found = Found {
                default: agents.is_dir() || Path::new(homes.active).is_dir(),
                ..Found::default()
            };
            for home in homes.gemini {
                let inventory = crate::antigravity::Inventory {
                    root,
                    homes: std::slice::from_ref(home),
                    user_home: homes.user,
                    profiles: &[],
                    since: None,
                    defaults: false,
                };
                let loaded = crate::antigravity::user_skill(&inventory, "token-audit").ok()?;
                // A home that loads none falls back to the copy a bare install writes.
                found.shared |= loaded.is_empty();
                for file in loaded.iter().filter(|f| outdated(Path::new(f))) {
                    let path = Path::new(file);
                    let linked = path.is_symlink();
                    if linked {
                        found.links.push(file.clone());
                    }
                    // The directory `--claude-dir` names to write this file.
                    let dir = path.ancestors().nth(3).filter(|dir| {
                        dir.join("skills").join("token-audit").join("SKILL.md") == path
                    });
                    match dir {
                        // A bare install writes ~/.agents' own copy.
                        _ if path == target => found.shared = true,
                        Some(dir) => found.stale.push(dir.to_string_lossy().into_owned()),
                        // A removed link leaves the home to the shared copy.
                        None if linked => found.shared = true,
                        None => found.update.push(file.clone()),
                    }
                }
            }
            for list in [&mut found.stale, &mut found.links, &mut found.update] {
                list.sort();
                list.dedup();
            }
            found.installed = !found.shared
                && found.stale.is_empty()
                && found.links.is_empty()
                && found.update.is_empty();
            found
        }
        // OpenCode reads Claude Code's user skills from `~/.claude` whatever Claude Code's home.
        Harness::OpenCode => {
            let installed = at(&agents) || at(&Path::new(homes.user).join(".claude"));
            Found {
                installed,
                default: agents.is_dir() || Path::new(homes.active).is_dir(),
                shared: !installed,
                ..Found::default()
            }
        }
    })
}

const WHAT: &str = "An agent skill for Claude Code, Codex, OpenCode and Antigravity that audits Claude Code's and Codex's transcripts for token waste beyond settings.";

/// A harness's name, and how a person asks it for the skill.
fn asked(harness: Harness) -> (&'static str, &'static str) {
    match harness {
        Harness::Claude => ("Claude Code", "/token-audit in Claude Code"),
        Harness::Codex => ("Codex", "$token-audit in Codex"),
        Harness::OpenCode => ("OpenCode", "a token audit in OpenCode"),
        Harness::Antigravity => ("Antigravity", "a token audit in Antigravity"),
    }
}

const PICK: &str = "Kixel's pick, token-max's own skill: https://github.com/kixel-ai/token-max/blob/main/docs/reference.md#token-audit-skill";

/// `vibes`' card for the skill on one host: quiet when every profile finds it, else the
/// install step for those that don't. None when no profile was looked at. A host with only
/// OpenCode or Antigravity gets one too, since its skill can audit other hosts over `--ssh`.
pub fn item(profiles: &[Profile], home: Option<&str>) -> Option<Item> {
    let shown = |path: &str| crate::report::home_path(home, path);
    let mut seen: Vec<(&Profile, &Found)> = vec![];
    for p in profiles {
        // A disabled T3 instance starts no session to use it.
        let Some(found) = p
            .skill
            .as_ref()
            .filter(|_| p.t3.as_ref().is_none_or(|t| t.enabled))
        else {
            continue;
        };
        // Aliases share a line, but T3 instances sharing a root can each load their own copy.
        if !seen
            .iter()
            .any(|(s, f)| s.harness == p.harness && s.root == p.root && *f == found)
        {
            seen.push((p, found));
        }
    }
    if seen.is_empty() {
        return None;
    }
    let missing: Vec<&(&Profile, &Found)> = seen.iter().filter(|(_, f)| !f.installed).collect();
    let card = |text: String, how: Option<How>| Item {
        name: "Token audit skill".into(),
        value: String::new(),
        target: String::new(),
        what: WHAT.into(),
        text,
        sources: vec![PICK.into()],
        quiet: how.is_none(),
        how,
        after: vec![],
        defers: None,
    };
    if missing.is_empty() {
        // Claude Code and Codex together, since one install serves both; the rest if seen.
        let has = |h: Harness| seen.iter().any(|(p, _)| p.harness == h);
        let both = has(Harness::Claude) || has(Harness::Codex);
        let harnesses: Vec<Harness> = [
            Harness::Claude,
            Harness::Codex,
            Harness::OpenCode,
            Harness::Antigravity,
        ]
        .into_iter()
        .filter(|&h| match h {
            Harness::Claude | Harness::Codex => both,
            _ => has(h),
        })
        .collect();
        let names: Vec<String> = harnesses.iter().map(|&h| asked(h).0.into()).collect();
        let asks: Vec<&str> = harnesses.iter().map(|&h| asked(h).1).collect();
        let asks = match asks.split_last() {
            Some((last, [])) => last.to_string(),
            Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
            None => unreachable!("a profile was seen"),
        };
        return Some(card(
            format!(
                "Installed for every {} profile here: ask for {asks}.",
                crate::report::list(&names)
            ),
            None,
        ));
    }
    let mut names: Vec<String> = vec![];
    for (p, _) in &missing {
        let name = format!("{} in {}", asked(p.harness).0, shown(&p.root));
        if !names.contains(&name) {
            names.push(name);
        }
    }
    // A bare install refuses every target if the shell's Claude copy is edited.
    // Include it only when that home also needs the skill.
    let shared = missing.iter().any(|(_, f)| f.shared);
    let bare = shared
        && missing
            .iter()
            .any(|(p, f)| p.harness == Harness::Claude && f.default && p.t3.is_none());
    let mut dirs: Vec<&String> = vec![];
    for (p, f) in &missing {
        let own = p.harness == Harness::Claude && !(bare && f.default && p.t3.is_none());
        for dir in own.then_some(&p.root).into_iter().chain(&f.stale) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    let mut named: String = dirs
        .iter()
        .map(|dir| format!(" --claude-dir {}", arg(dir, shown(dir), home)))
        .collect();
    if shared && !bare {
        named.push_str(if home.is_some_and(|h| h.contains('\\')) {
            r#" --claude-dir "$HOME\.agents""#
        } else {
            " --claude-dir ~/.agents"
        });
    }
    let mut steps = vec![];
    if !named.is_empty() {
        steps.push(format!("`token-max skill install{named}`"));
    }
    if bare {
        steps.push("`token-max skill install`".to_string());
    }
    // Named directories must already exist. A bare install can create ~/.agents.
    let agents = shared && (!bare || missing.iter().any(|(_, f)| f.shared && !f.default));
    // Each file once, however many profiles load it.
    let files = |pick: fn(&Found) -> &Vec<String>| {
        let mut files: Vec<String> = vec![];
        for (_, f) in &missing {
            for file in pick(f) {
                let file = shown(file);
                if !files.contains(&file) {
                    files.push(file);
                }
            }
        }
        files
    };
    let mut parts: Vec<String> = vec![];
    // The install never writes through a link, so one goes first.
    match files(|f| &f.links).as_slice() {
        [] => {}
        [link] => parts.push(format!(
            "remove {link}, a link to an earlier release's copy"
        )),
        links => parts.push(format!(
            "remove {}, links to an earlier release's copy",
            crate::report::list(links)
        )),
    }
    // A file a manifest names may serve others, so it is updated where it is.
    let update = files(|f| &f.update);
    if !update.is_empty() {
        parts.push(format!(
            "replace {} with {SOURCE} or change the manifest that names it",
            crate::report::list(&update)
        ));
    }
    match (agents, home) {
        (false, _) => {}
        (true, Some(dir)) => parts.push(format!(
            "create {} if absent, where {} skills",
            shown(&Path::new(dir).join(".agents").to_string_lossy()),
            readers(&missing)
        )),
        (true, None) => parts.push(format!(
            "create .agents in your home if absent, where {} skills",
            readers(&missing)
        )),
    }
    let text = format!(
        "Missing or out of date for {}. /token-audit has an agent run token-max audit and rank by dollars the waste no setting changes: commands that bust the prompt cache, bloated or repeated tool calls, always-loaded context the sessions never needed, and context they kept rediscovering. It offers each fix and makes it only after a yes. What it saves is not measured.",
        crate::report::list(&names)
    );
    // An --ssh destination runs a cached token-max that need not be on its PATH.
    const CRABX: &str = "Where token-max isn't on the PATH, such as on a host reached with --ssh, run it as `npx @kixel/crabx token-max`.";
    // npx's global install reaches only the default homes, not a named Claude Code one.
    let npx = if named.is_empty() {
        ", or `npx skills add kixel-ai/token-max --skill token-audit -g`"
    } else {
        ""
    };
    if !steps.is_empty() {
        parts.push(format!("run {}{npx}", steps.join(" and ")));
    }
    Some(card(
        text,
        Some(How::Manual {
            step: format!(
                "{}, then start a new session. {CRABX}",
                parts.join(", then ")
            ),
            reason: "doctor and vibes write only settings files, not skills".into(),
        }),
    ))
}

/// The harnesses missing the copy a bare install writes to `~/.agents`, with the verb, such as "Codex reads"
/// or "OpenCode and Antigravity read".
fn readers(missing: &[&(&Profile, &Found)]) -> String {
    let mut names: Vec<String> = vec![];
    for (p, f) in missing {
        let name = asked(p.harness).0;
        if f.shared && !names.iter().any(|n| n == name) {
            names.push(name.into());
        }
    }
    let verb = if names.len() == 1 { "reads" } else { "read" };
    format!("{} {verb}", crate::report::list(&names))
}

/// `path` as one argument for its host's shell, by its separator: `shown` when it needs no
/// quoting. Otherwise quoted, with a path under `home` kept from it outside the quotes, since a
/// quoted `~` doesn't expand and the card's printer would turn the home inside them into one.
fn arg(path: &str, shown: String, home: Option<&str>) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/\\._-:@+,=".contains(c);
    let windows = path.contains('\\');
    let rest = home.and_then(|h| {
        path.strip_prefix(h)
            .and_then(|r| r.strip_prefix(if windows { '\\' } else { '/' }))
    });
    // Under a home that needs quoting, sh expands the printed `~`; PowerShell may not, so it
    // keeps `$HOME`.
    if path.chars().all(plain) || (!windows && rest.is_some_and(|r| r.chars().all(plain))) {
        return shown;
    }
    if windows {
        // PowerShell: single quotes double an apostrophe; in double quotes a backtick escapes.
        match rest {
            Some(rest) => {
                let escaped: String = rest
                    .chars()
                    .flat_map(|c| match c {
                        '`' | '"' | '$' => vec!['`', c],
                        c => vec![c],
                    })
                    .collect();
                format!("\"$HOME\\{escaped}\"")
            }
            None => format!("'{}'", path.replace('\'', "''")),
        }
    } else {
        let quoted = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
        match rest {
            Some(rest) => format!("~/{}", quoted(rest)),
            None => quoted(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Workspace, make_profile, make_t3_profile};

    fn put(dir: &Path) {
        let dir = dir.join("skills/token-audit");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "synthetic\n").unwrap();
    }

    #[test]
    fn each_harness_finds_the_skill_where_it_reads_skills() {
        let w = Workspace::new();
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let (home, claude, codex) = (text(&w.home), text(&w.claude), text(&w.codex));
        let gemini: Vec<String> = vec![];
        let look = |h, root: &str, active: &str| {
            found(
                h,
                root,
                &Homes {
                    user: &home,
                    active,
                    gemini: &gemini,
                },
            )
            .unwrap()
        };
        let installed = |h, root: &str| look(h, root, root).installed;
        assert!(!installed(Harness::Claude, &claude) && !installed(Harness::Codex, &codex));
        // ~/.agents is Codex's, never Claude Code's.
        put(&w.home.join(".agents"));
        assert!(!installed(Harness::Claude, &claude) && installed(Harness::Codex, &codex));
        fs::remove_dir_all(w.home.join(".agents")).unwrap();
        // Codex still reads its deprecated home copy.
        put(&w.codex);
        assert!(installed(Harness::Codex, &codex));
        // An outdated copy pre-approves npx, so it counts as missing.
        fs::write(w.codex.join("skills/token-audit/SKILL.md"), OUTDATED[0]).unwrap();
        assert!(!installed(Harness::Codex, &codex));
        // A release's copy that still works counts.
        for stub in COMPATIBLE {
            fs::write(w.codex.join("skills/token-audit/SKILL.md"), stub).unwrap();
            assert!(installed(Harness::Codex, &codex));
        }
        put(&w.codex);
        // A link to a SKILL.md counts; a dangling one doesn't.
        #[cfg(unix)]
        {
            let dir = w.claude.join("skills/token-audit");
            fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink(w.home.join("elsewhere"), dir.join("SKILL.md")).unwrap();
            assert!(!installed(Harness::Claude, &claude));
            fs::write(w.home.join("elsewhere"), "synthetic\n").unwrap();
            assert!(installed(Harness::Claude, &claude));
        }
        // A bare install writes the Claude Code home the shell selects, and Codex's copy in
        // ~/.agents while it or the shell's Codex home exists.
        assert!(look(Harness::Claude, &claude, &claude).default);
        assert!(!look(Harness::Claude, &claude, &codex).default);
        assert!(look(Harness::Codex, &codex, &codex).default);
        let moved = text(&w.home.join("moved"));
        assert!(!look(Harness::Codex, &codex, &moved).default);
        fs::create_dir(w.home.join(".agents")).unwrap();
        assert!(look(Harness::Codex, &codex, &moved).default);
    }

    #[test]
    fn the_card_names_each_profile_missing_it_and_the_install_that_reaches_it() {
        let profile = |id: &str, harness, root: &str, installed, default| {
            let mut p = make_profile(id, root);
            p.harness = harness;
            p.skill = Some(Found {
                installed,
                default,
                shared: !installed && harness != Harness::Claude,
                ..Found::default()
            });
            p
        };
        let home = Some("/home/me");
        // No profile looked: no card, as under --defaults.
        assert_eq!(item(&[make_profile("a", "/home/me/.claude")], home), None);
        let claude = profile("a", Harness::Claude, "/home/me/.claude", true, true);
        let codex = profile("b", Harness::Codex, "/home/me/.codex", true, true);
        let card = item(&[claude.clone(), codex.clone()], home).unwrap();
        assert!(card.quiet && card.how.is_none(), "{card:?}");
        let step = |card: Item| match card.how {
            Some(How::Manual { step, .. }) => step,
            other => panic!("{other:?}"),
        };
        // A shared install must leave Claude Code's possibly edited copy alone.
        let missing = Found {
            installed: false,
            default: true,
            shared: true,
            ..Found::default()
        };
        let partial = item(
            &[
                claude.clone(),
                Profile {
                    skill: Some(missing.clone()),
                    ..codex.clone()
                },
            ],
            home,
        )
        .unwrap();
        assert!(!partial.quiet);
        let codex_only = "Missing or out of date for Codex in ~/.codex. ";
        assert!(partial.text.starts_with(codex_only));
        assert!(step(partial).contains("`token-max skill install --claude-dir ~/.agents`"));
        // Only Claude Code missing it, even in the shell's home: --claude-dir, since a bare
        // install also writes ~/.agents and refuses when Codex's copy there differs.
        let claude_only = item(
            &[
                Profile {
                    skill: Some(Found {
                        shared: false,
                        ..missing.clone()
                    }),
                    ..claude.clone()
                },
                codex.clone(),
            ],
            home,
        )
        .unwrap();
        let named =
            "run `token-max skill install --claude-dir ~/.claude`, then start a new session. ";
        assert!(step(claude_only).starts_with(named));
        // A Claude home the shell doesn't select gets --claude-dir, beside the shared directory.
        let work = profile("c", Harness::Claude, "/home/me/.claude-work", false, false);
        let both = item(
            &[
                claude.clone(),
                work.clone(),
                Profile {
                    skill: Some(missing.clone()),
                    ..codex
                },
            ],
            home,
        )
        .unwrap();
        let text =
            "Missing or out of date for Claude Code in ~/.claude-work and Codex in ~/.codex. ";
        assert!(both.text.starts_with(text), "{}", both.text);
        let named = "run `token-max skill install --claude-dir ~/.claude-work --claude-dir ~/.agents`, then start a new session. ";
        assert!(step(both).contains(named));
        // A disabled T3 instance starts no session, so it is not counted; aliases share a card.
        let mut t3 = make_t3_profile("t", "/state/claude");
        t3.skill = Some(Found {
            installed: false,
            default: false,
            ..Found::default()
        });
        t3.t3.as_mut().unwrap().enabled = false;
        let card = item(&[claude.clone(), claude.clone(), t3.clone()], home).unwrap();
        assert!(card.quiet);
        // An enabled one reads its own home, which its environment selects but the shell
        // may not, so it is named; so is a path that needs quoting, whole.
        t3.t3.as_mut().unwrap().enabled = true;
        t3.skill = Some(Found {
            shared: false,
            ..missing
        });
        let spaced = profile("d", Harness::Claude, "/home/me/my claude", false, false);
        let card = item(&[claude.clone(), t3, spaced], home).unwrap();
        let named = "run `token-max skill install --claude-dir /state/claude --claude-dir ~/'my claude'`, then start a new session. Where token-max isn't on the PATH, such as on a host reached with --ssh, run it as `npx @kixel/crabx token-max`.";
        assert_eq!(step(card), named);
        // A Codex home whose bare install has no ~/.agents or ~/.codex to write creates it,
        // named from a home with this platform's separators, as discovery reads one.
        let native = crate::test_support::native_path("/home/me");
        let alone = profile("e", Harness::Codex, "/srv/codex", false, false);
        let card = item(&[claude, alone], Some(&native)).unwrap();
        let create = format!(
            "create {} if absent, where Codex reads skills, then run `token-max skill install --claude-dir {}`, then",
            crate::test_support::native_path("~/.agents"),
            if cfg!(windows) {
                r#""$HOME\.agents""#
            } else {
                "~/.agents"
            }
        );
        assert!(step(card).starts_with(&create));
    }

    #[test]
    fn opencode_and_antigravity_find_the_skill_where_they_read_skills() {
        let w = Workspace::new();
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let home = text(&w.home);
        let agy = w.home.join(".gemini/antigravity-cli");
        let opencode = w.home.join(".local/share/opencode");
        let gone = text(&w.home.join("gone"));
        let gemini = vec![text(&w.home.join(".gemini"))];
        let look = |h, root: &Path, active: &str| {
            found(
                h,
                &text(root),
                &Homes {
                    user: &home,
                    active,
                    gemini: &gemini,
                },
            )
            .unwrap()
        };
        let installed = |h, root: &Path| look(h, root, &gone).installed;
        assert!(!installed(Harness::OpenCode, &opencode));
        assert!(!installed(Harness::Antigravity, &agy));
        // Antigravity reads its root's skills and $GEMINI_HOME/config's, OpenCode Claude
        // Code's in ~/.claude.
        put(&w.home.join(".gemini/config"));
        assert!(installed(Harness::Antigravity, &agy));
        fs::remove_dir_all(w.home.join(".gemini/config")).unwrap();
        put(&agy);
        assert!(installed(Harness::Antigravity, &agy));
        assert!(!installed(Harness::OpenCode, &opencode));
        put(&w.home.join(".claude"));
        assert!(installed(Harness::OpenCode, &opencode));
        fs::remove_dir_all(w.home.join(".claude/skills")).unwrap();
        fs::remove_dir_all(agy.join("skills")).unwrap();
        // Both read ~/.agents, which a bare install writes once it or the Codex home exists.
        assert!(!look(Harness::OpenCode, &opencode, &gone).default);
        assert!(look(Harness::OpenCode, &opencode, &text(&w.codex)).default);
        put(&w.home.join(".agents"));
        assert!(installed(Harness::OpenCode, &opencode));
        assert!(installed(Harness::Antigravity, &agy));
        assert!(look(Harness::Antigravity, &agy, &gone).default);
        // Antigravity reads the GEMINI_HOME that selected it before ~/.agents, even when its
        // root links elsewhere, so an earlier release's copy there is the one it loads.
        let config = w.home.join(".gemini").join("config");
        put(&config);
        fs::write(config.join("skills/token-audit/SKILL.md"), OUTDATED[0]).unwrap();
        let linked = look(Harness::Antigravity, &w.home.join("elsewhere/cli"), &gone);
        assert!(!linked.installed);
        assert_eq!(linked.stale, vec![text(&config)]);
        assert!(linked.links.is_empty() && !linked.shared);
        // A linked earlier copy is named, since the install won't write through it.
        #[cfg(unix)]
        {
            let file = config.join("skills").join("token-audit").join("SKILL.md");
            let target = w.home.join("old.md");
            fs::rename(&file, &target).unwrap();
            std::os::unix::fs::symlink(&target, &file).unwrap();
            let found = look(Harness::Antigravity, &agy, &gone);
            assert_eq!(found.links, vec![text(&file)]);
            assert_eq!(found.stale, vec![text(&config)]);
            fs::remove_file(&file).unwrap();
        }
        // A stub a manifest or a renamed directory supplies is updated where it is; ~/.agents'
        // own copy is the bare install's to replace.
        fs::remove_dir_all(config.join("skills")).unwrap();
        // Native separators, as the inventory joins them.
        let renamed = w
            .home
            .join(".agents")
            .join("skills")
            .join("old-token-audit");
        fs::create_dir_all(&renamed).unwrap();
        fs::write(renamed.join("SKILL.md"), OUTDATED[0]).unwrap();
        fs::remove_dir_all(w.home.join(".agents/skills/token-audit")).unwrap();
        let found_renamed = look(Harness::Antigravity, &agy, &gone);
        assert_eq!(found_renamed.update, vec![text(&renamed.join("SKILL.md"))]);
        assert!(!found_renamed.shared);
        fs::remove_dir_all(&renamed).unwrap();
        put(&w.home.join(".agents"));
        fs::write(
            w.home.join(".agents/skills/token-audit/SKILL.md"),
            OUTDATED[0],
        )
        .unwrap();
        let shared_stale = look(Harness::Antigravity, &agy, &gone);
        assert!(shared_stale.shared && shared_stale.stale.is_empty());
        put(&config);
        // Each GEMINI_HOME must load a copy: one home's doesn't reach another's sessions.
        fs::write(config.join("skills/token-audit/SKILL.md"), "synthetic\n").unwrap();
        fs::remove_dir_all(w.home.join(".agents/skills")).unwrap();
        assert!(installed(Harness::Antigravity, &agy));
        let both = [gemini[0].clone(), text(&w.home.join(".gemini-work"))];
        let homes = Homes {
            user: &home,
            active: &gone,
            gemini: &both,
        };
        assert!(
            !found(Harness::Antigravity, &text(&agy), &homes)
                .unwrap()
                .installed
        );
    }

    #[test]
    fn the_card_names_opencode_and_antigravity_beside_claude_code_and_codex() {
        let profile = |id: &str, harness, root: &str, installed, default| {
            let mut p = make_profile(id, root);
            p.harness = harness;
            p.skill = Some(Found {
                installed,
                default,
                shared: !installed && harness != Harness::Claude,
                ..Found::default()
            });
            p
        };
        let home = Some("/home/me");
        let claude = profile("a", Harness::Claude, "/home/me/.claude", true, true);
        let opencode = profile(
            "o",
            Harness::OpenCode,
            "/home/me/.local/share/opencode",
            true,
            true,
        );
        // With no Claude Code or Codex profile, the skill can still audit hosts over --ssh.
        let alone = Profile {
            skill: Some(Found {
                installed: false,
                default: true,
                shared: true,
                ..Found::default()
            }),
            ..opencode.clone()
        };
        assert!(!item(&[alone], home).unwrap().quiet);
        let card = item(&[claude.clone(), opencode.clone()], home).unwrap();
        assert!(card.quiet);
        assert_eq!(
            card.text,
            "Installed for every Claude Code, Codex and OpenCode profile here: ask for /token-audit in Claude Code, $token-audit in Codex or a token audit in OpenCode."
        );
        // Missing for Antigravity with no ~/.agents to write: create it, then a scoped install.
        let agy = profile(
            "g",
            Harness::Antigravity,
            "/home/me/.gemini/antigravity-cli",
            false,
            false,
        );
        let card = item(&[claude.clone(), opencode.clone(), agy.clone()], home).unwrap();
        let missing = "Missing or out of date for Antigravity in ~/.gemini/antigravity-cli. ";
        assert!(card.text.starts_with(missing), "{}", card.text);
        match card.how {
            Some(How::Manual { step, .. }) => assert!(
                step.starts_with("create ")
                    && step.contains(", where Antigravity reads skills, then run `token-max skill install --claude-dir ~/.agents`, then"),
                "{step}"
            ),
            other => panic!("{other:?}"),
        }
        // An earlier release's copy Antigravity reads first is replaced where it is.
        let mut stale = agy;
        let skill = stale.skill.as_mut().unwrap();
        skill.stale = vec!["/home/me/.gemini/config".into()];
        skill.shared = false;
        let replaced = "run `token-max skill install --claude-dir ~/.gemini/config`, then";
        match item(&[claude.clone(), opencode.clone(), stale.clone()], home)
            .unwrap()
            .how
        {
            Some(How::Manual { step, .. }) => assert!(step.starts_with(replaced), "{step}"),
            other => panic!("{other:?}"),
        }
        stale.skill.as_mut().unwrap().links =
            vec!["/home/me/.gemini/config/skills/token-audit/SKILL.md".into()];
        let unlinked = "remove ~/.gemini/config/skills/token-audit/SKILL.md, a link to an earlier release's copy, then run `token-max skill install --claude-dir ~/.gemini/config`";
        match item(&[claude.clone(), opencode.clone(), stale.clone()], home)
            .unwrap()
            .how
        {
            Some(How::Manual { step, .. }) => assert!(step.starts_with(unlinked), "{step}"),
            other => panic!("{other:?}"),
        }
        // Another home with no copy still needs the shared directory beside the named one, and a
        // manifest's copy is updated where it is.
        let skill = stale.skill.as_mut().unwrap();
        skill.links.clear();
        skill.shared = true;
        skill.default = true;
        skill.update = vec!["/home/me/team/token-audit.md".into()];
        let both = "then run `token-max skill install --claude-dir ~/.gemini/config --claude-dir ~/.agents`, then";
        match item(&[claude, opencode.clone(), stale], home).unwrap().how {
            Some(How::Manual { step, .. }) => assert!(
                step.contains("replace ~/team/token-audit.md") && step.contains(both),
                "{step}"
            ),
            other => panic!("{other:?}"),
        }
        // A host with only OpenCode names only OpenCode when it is installed.
        let card = item(&[opencode], home).unwrap();
        assert!(card.quiet);
        assert_eq!(
            card.text,
            "Installed for every OpenCode profile here: ask for a token audit in OpenCode."
        );
    }

    #[test]
    fn a_path_that_needs_quoting_keeps_its_home_outside_the_quotes() {
        let home = Some("/home/me");
        let shown = |p: &str| crate::report::home_path(home, p);
        let plain = "/home/me/.claude-work";
        assert_eq!(arg(plain, shown(plain), home), shown(plain));
        let odd = "/home/me/it's mine";
        assert_eq!(arg(odd, shown(odd), home), r"~/'it'\''s mine'");
        let outside = "/srv/my claude";
        assert_eq!(arg(outside, shown(outside), home), "'/srv/my claude'");
        // A home that needs quoting stays outside the argument as `~`.
        let spaced = Some("/home/my me");
        let under = "/home/my me/.claude";
        let printed = crate::report::home_path(spaced, under);
        assert_eq!(arg(under, printed, spaced), "~/.claude");
        let home = Some(r"C:\Users\me");
        let windows = r"C:\Users\me\my $claude";
        assert_eq!(arg(windows, String::new(), home), r#""$HOME\my `$claude""#);
        let spaced = Some(r"C:\Users\John Smith");
        assert_eq!(
            arg(r"C:\Users\John Smith\.claude", String::new(), spaced),
            r#""$HOME\.claude""#
        );
        let elsewhere = r"D:\it's mine";
        assert_eq!(arg(elsewhere, String::new(), home), r"'D:\it''s mine'");
    }
}
