//! The repositories a session worked in, resolved on the host that ran it, for the session
//! export.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::collections::HashMap;
use crate::discovery::{absent, error, git_dir, join, project_directories, realpath};
use crate::safe::{MAX_CONFIG_BYTES, ScanError, read_regular_capped};

/// Where a session's repositories came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// The transcript recorded it, as Codex does when a session starts.
    Recorded,
    /// Read now from the checkout at the session's directory, which may have changed since.
    Checkout,
}

/// A remote URL as it may be printed: without userinfo, query or fragment, any of which can
/// hold a credential that must not leave the host, and None when it is empty, holds control
/// characters, or can't be split safely (see [`crate::safe::url_parts`]).
fn url(value: &str) -> Option<String> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    if let Some(at) = value.find("://") {
        let (prefix, rest) = value.split_at(at + 3);
        return Some(format!("{prefix}{}", crate::safe::url_parts(rest)?.path));
    }
    // Git reads `[user@]host:path` as SSH when a colon comes before any slash. As in
    // `canonical`, only a URL has a query or fragment; an scp-style path keeps them.
    match value.find([':', '/']) {
        Some(colon) if value[colon..].starts_with(':') => {
            let rest = match value[..colon].rfind('@') {
                Some(at) => &value[at + 1..],
                None => value,
            };
            (!rest.is_empty()).then(|| rest.into())
        }
        _ => Some(value.into()),
    }
}

/// A sanitized export value with its canonical key, classified before sanitizing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Address {
    pub(crate) printed: String,
    /// None for a remote that isn't a plain network address, which matches nothing.
    key: Option<String>,
}

impl Address {
    /// Classify a recorded address without assuming the checkout still exists.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(Self {
            printed: url(value)?,
            key: canonical(value),
        })
    }
}

/// The repository evidence available on the host running a scan.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum Filter<'a> {
    /// Every session.
    #[default]
    All,
    /// The selected checkout and its remotes, on the coordinator only.
    Local(&'a Checkout),
    /// Canonical keys of plain network remotes, sent to an SSH destination.
    Plain(&'a [String]),
}

/// Share checkout lookups while selecting and exporting sessions on one host.
pub(crate) struct Scope<'a> {
    filter: Filter<'a>,
    checkouts: HashMap<String, Option<Checkout>>,
}

impl<'a> Scope<'a> {
    /// Create a matcher for one host's scan.
    pub(crate) fn new(filter: Filter<'a>) -> Self {
        Self {
            filter,
            checkouts: HashMap::default(),
        }
    }

    /// Read each checkout at most once per recorded directory.
    pub(crate) fn checkout(&mut self, cwd: &str) -> Result<Option<&Checkout>, ScanError> {
        if !self.checkouts.contains_key(cwd) {
            self.checkouts.insert(cwd.to_string(), locate(cwd)?);
        }
        Ok(self.checkouts[cwd].as_ref())
    }

    /// Match either recorded evidence or the checkout on this host.
    pub(crate) fn covers(
        &mut self,
        cwd: Option<&str>,
        recorded: Option<&Address>,
    ) -> Result<bool, ScanError> {
        let filter = self.filter;
        let keys = match filter {
            Filter::All => return Ok(true),
            Filter::Local(selected) => selected.plain(),
            Filter::Plain(keys) => keys,
        };
        if recorded
            .and_then(|address| address.key.as_ref())
            .is_some_and(|key| keys.contains(key))
        {
            return Ok(true);
        }
        let Some(cwd) = cwd else { return Ok(false) };
        let Some(found) = self.checkout(cwd)? else {
            return Ok(false);
        };
        Ok(
            matches!(filter, Filter::Local(selected) if found.common == selected.common)
                || found.plain.iter().any(|key| keys.contains(key)),
        )
    }
}

/// A Git checkout found from a directory in it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Checkout {
    /// The resolved directory holding the repository's shared config, which every worktree
    /// of one repository shares.
    pub common: String,
    /// Remote URLs without userinfo, in the order its config lists them; empty for none.
    pub urls: Vec<String>,
    plain: Vec<String>,
}

impl Checkout {
    /// Select the repository containing a local directory.
    pub(crate) fn select(dir: &str) -> Result<Option<Self>, ScanError> {
        locate(dir)
    }

    /// The only keys that can be printed in audit scope or sent over SSH.
    pub(crate) fn plain(&self) -> &[String] {
        &self.plain
    }
}

/// The Git checkout containing `cwd`.
///
/// None when `cwd` no longer exists or cannot be read, is in no checkout, or has an
/// unreadable config. Fails on Git metadata Git itself would reject, and on a `.git`
/// pointer or `commondir` this host cannot read.
fn locate(cwd: &str) -> Result<Option<Checkout>, ScanError> {
    // The repository is evidence beside the session's cost, so a directory this host cannot
    // read, such as another user's or a dropped network mount, leaves it unknown rather than
    // failing the export. Git finds the checkout from the resolved path, past any symlink.
    if !Path::new(cwd).is_absolute() {
        return Ok(None);
    }
    let Ok(cwd) = realpath(cwd) else {
        return Ok(None);
    };
    if !fs::metadata(&cwd).is_ok_and(|meta| meta.is_dir()) {
        return Ok(None);
    }
    let Ok(paths) = project_directories(&cwd, &[".git".into()]) else {
        return Ok(None);
    };
    let root = paths.last().expect("cwd is included");
    let Some(git) = git_dir(root)? else {
        return Ok(None);
    };
    let file = join(&[&git.common, "config"]);
    let text = match read_regular_capped(&file, MAX_CONFIG_BYTES) {
        Ok(bytes) => bytes,
        // Metadata a removed main checkout left dangling, or another user's, names no remote.
        Err(e) if absent(e.kind()) || e.kind() == ErrorKind::PermissionDenied => {
            return Ok(None);
        }
        Err(_) => return Err(error("cannot read git config", &file, 0)),
    };
    let text = String::from_utf8_lossy(&text);
    let remotes = remotes(&text).map_err(|line| error("invalid git config", &file, line))?;
    let mut urls = vec![];
    let mut plain = vec![];
    for address in remotes.iter().filter_map(|remote| Address::parse(remote)) {
        if let Some(key) = address.key
            && !plain.contains(&key)
        {
            plain.push(key);
        }
        if !urls.contains(&address.printed) {
            urls.push(address.printed);
        }
    }
    let common = realpath(&git.common).unwrap_or(git.common);
    Ok(Some(Checkout {
        common,
        urls,
        plain,
    }))
}

/// Reduce a plain network address to a shared repository key. Classify the whole original
/// spelling, since sanitizing its userinfo could hide a non-address prefix.
fn canonical(address: &str) -> Option<String> {
    if address.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\') {
        return None;
    }
    let (host, path) = if let Some((scheme, rest)) = address.split_once("://") {
        if !matches!(scheme, "https" | "ssh" | "git") {
            return None;
        }
        let (host, rest) = host(crate::safe::url_parts(rest)?.path)?;
        let (port, path) = rest.split_once('/').unwrap_or((rest, ""));
        if !port.is_empty() {
            let port = port.strip_prefix(':')?;
            if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err() {
                return None;
            }
        }
        (host, path.trim_start_matches('/'))
    } else {
        let authority = &address[..address.find([':', '/'])?];
        let (user, rest) = match authority.rsplit_once('@') {
            Some((user, _)) if !user.is_empty() && !user.contains('@') => {
                (true, &address[user.len() + 1..])
            }
            Some(_) => return None,
            None => (false, address),
        };
        let (host, rest) = host(rest)?;
        let path = rest.strip_prefix(':')?;
        // `transport::` selects a Git helper. An explicit user or IPv6 literal disambiguates
        // a colon at the start of the SSH path. On Windows, a bare drive prefix denotes a path.
        if path.is_empty()
            || (!user && !host.starts_with('[') && path.starts_with(':'))
            || (cfg!(windows)
                && !user
                && host.len() == 1
                && host.as_bytes()[0].is_ascii_alphabetic())
        {
            return None;
        }
        (host, path)
    };
    let host = host.to_ascii_lowercase();
    // The first slash of an scp-style path distinguishes a root from a home directory.
    let (root, path) = path
        .strip_prefix('/')
        .map_or(("", path), |path| ("/", path));
    let path = path.trim_end_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    Some(format!("{host}/{root}{path}"))
}

/// Split a hostname, SSH alias, or bracketed IPv6 address from its port or path.
fn host(address: &str) -> Option<(&str, &str)> {
    let end = if let Some(ip) = address.strip_prefix('[') {
        let (ip, _) = ip.split_once(']')?;
        ip.parse::<std::net::Ipv6Addr>().ok()?;
        ip.len() + 2
    } else {
        let end = address.find([':', '/']).unwrap_or(address.len());
        let host = &address[..end];
        if !host.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return None;
        }
        end
    };
    Some(address.split_at(end))
}

/// Each `remote.<name>.url`, or the invalid line number.
///
/// Includes are not followed, and `url.<base>.insteadOf` rewrites are not applied.
fn remotes(text: &str) -> Result<Vec<String>, u64> {
    // Each remote's URLs by name, and the names whose `vcs` helper takes the URL as its own
    // argument, which may name anything and so never leaves this host as a key.
    let mut urls: Vec<(String, String)> = vec![];
    let mut helpers: Vec<String> = vec![];
    let mut remote: Option<String> = None;
    let mut line = 1;
    // Git skips a leading UTF-8 byte order mark, as some Windows editors write.
    let mut chars = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .chars()
        .peekable();
    while let Some(&c) = chars.peek() {
        match c {
            '\n' => {
                chars.next();
                line += 1;
            }
            c if c.is_whitespace() => {
                chars.next();
            }
            '#' | ';' => skip_line(&mut chars, &mut line),
            '[' => {
                chars.next();
                let mut name = String::new();
                while let Some(&c) = chars.peek() {
                    if !(c.is_ascii_alphanumeric() || c == '-' || c == '.') {
                        break;
                    }
                    name.push(c);
                    chars.next();
                }
                let mut subsection = None;
                if chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                    while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
                    if chars.next() != Some('"') {
                        return Err(line);
                    }
                    let mut sub = String::new();
                    loop {
                        match chars.next() {
                            Some('"') => break,
                            Some('\\') => {
                                sub.push(chars.next().filter(|c| *c != '\n').ok_or(line)?);
                            }
                            Some('\n') | None => return Err(line),
                            Some(c) => sub.push(c),
                        }
                    }
                    subsection = Some(sub);
                }
                if chars.next() != Some(']') || name.is_empty() {
                    return Err(line);
                }
                remote = subsection.filter(|_| name.eq_ignore_ascii_case("remote"));
            }
            c if c.is_ascii_alphabetic() => {
                let mut key = String::new();
                while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '-') {
                    key.push(c);
                }
                while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
                let value = match chars.peek() {
                    Some('=') => {
                        chars.next();
                        Some(value(&mut chars, &mut line)?)
                    }
                    // A key alone is a boolean true.
                    None | Some('\n' | '\r' | '#' | ';') => {
                        skip_line(&mut chars, &mut line);
                        None
                    }
                    Some(_) => return Err(line),
                };
                if let Some(name) = &remote {
                    if key.eq_ignore_ascii_case("vcs") {
                        helpers.push(name.clone());
                    } else if key.eq_ignore_ascii_case("url")
                        && let Some(value) = value
                    {
                        urls.push((name.clone(), value));
                    }
                }
            }
            _ => return Err(line),
        }
    }
    Ok(urls
        .into_iter()
        .filter(|(name, _)| !helpers.contains(name))
        .map(|(_, url)| url)
        .collect())
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// Skip the rest of a comment's or a value-less key's line.
fn skip_line(chars: &mut Chars, line: &mut u64) {
    for c in chars.by_ref() {
        if c == '\n' {
            *line += 1;
            break;
        }
    }
}

/// One value after its `=`, through the end of its last continued line, as Git reads it.
fn value(chars: &mut Chars, line: &mut u64) -> Result<String, u64> {
    let mut value = String::new();
    // Unquoted whitespace, kept only when more of the value follows it.
    let mut space = String::new();
    let mut quoted = false;
    loop {
        let Some(c) = chars.next() else {
            return if quoted { Err(*line) } else { Ok(value) };
        };
        match c {
            '\n' if quoted => return Err(*line),
            '\n' => {
                *line += 1;
                return Ok(value);
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '#' | ';' if !quoted => {
                skip_line(chars, line);
                return Ok(value);
            }
            ' ' | '\t' if !quoted => {
                if !value.is_empty() {
                    space.push(c);
                }
            }
            '"' => {
                value.push_str(&std::mem::take(&mut space));
                quoted = !quoted;
            }
            '\\' => {
                let escaped = match chars.next() {
                    Some('\n') => {
                        *line += 1;
                        continue;
                    }
                    Some('\r') if chars.next_if_eq(&'\n').is_some() => {
                        *line += 1;
                        continue;
                    }
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('b') => '\u{8}',
                    Some(c @ ('"' | '\\')) => c,
                    _ => return Err(*line),
                };
                value.push_str(&std::mem::take(&mut space));
                value.push(escaped);
            }
            c => {
                value.push_str(&std::mem::take(&mut space));
                value.push(c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn checkout(cwd: &str) -> Result<Option<Vec<String>>, ScanError> {
        Ok(locate(cwd)?.and_then(|found| (!found.urls.is_empty()).then_some(found.urls)))
    }

    #[test]
    fn urls_lose_their_userinfo_query_and_fragment_and_keep_everything_else() {
        for (given, printed) in [
            (
                "https://github.com/o/r.git",
                Some("https://github.com/o/r.git"),
            ),
            (
                "https://user:token@github.com/o/r.git",
                Some("https://github.com/o/r.git"),
            ),
            (
                "https://a@b:c@host:8443/p@q?x=@#@",
                Some("https://host:8443/p@q"),
            ),
            (
                "https://host/o/r.git?access_token=secret",
                Some("https://host/o/r.git"),
            ),
            ("https://host/o/r#token", Some("https://host/o/r")),
            ("https://host?token=t", Some("https://host")),
            // An `@` after a `?` or `#` before the path may end a password that holds them
            // unencoded, or sit in a query, so nothing of it is printed.
            ("https://u:p?a@host/o/r", None),
            ("https://host?x=a@b", None),
            ("https://host/o/r?x=a@b", Some("https://host/o/r")),
            ("git@host:o/r?x#y", Some("host:o/r?x#y")),
            ("ssh://git@host/o/r", Some("ssh://host/o/r")),
            ("git@github.com:o/r.git", Some("github.com:o/r.git")),
            ("host:o/r", Some("host:o/r")),
            ("/srv/a@b:c/r.git", Some("/srv/a@b:c/r.git")),
            ("../sibling", Some("../sibling")),
            ("file:///srv/r", Some("file:///srv/r")),
            ("", None),
            ("/srv/my repo", Some("/srv/my repo")),
            ("https://host/\u{1b}[0m", None),
        ] {
            assert_eq!(url(given).as_deref(), printed, "{given}");
        }
    }

    #[test]
    fn remotes_reads_every_remote_url_as_git_parses_it() {
        let config = "[core]\n\tbare = false\n\turl = not-a-remote\n\
            [remote \"origin\"]\n\tURL = https://github.com/o/r.git ; comment\n\
            \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
            [Remote \"up \\\"q\\\"\"] url = \"git@host:o/\"r.git # trailing\n\
            [remote \"old\"]\n\turl = a\\\n b\n\
            [branch \"main\"]\n\tremote = origin\n\turl = not-a-remote\n\
            [remote \"bool\"]\n\turl\n";
        assert_eq!(
            remotes(config),
            Ok(vec![
                "https://github.com/o/r.git".into(),
                "git@host:o/r.git".into(),
                "a b".into(),
            ])
        );
        assert_eq!(
            remotes("\u{feff}[remote \"o\"]\nurl = x\n"),
            Ok(vec!["x".into()])
        );
        // A helper's URL is its argument, whichever section of the remote names the helper.
        assert_eq!(
            remotes(
                "[remote \"h\"]\nurl = https://h/x\n[remote \"h\"]\nvcs = hg\n[remote \"o\"]\nurl = y\n"
            ),
            Ok(vec!["y".into()])
        );
        for (config, line) in [
            // Only a leading byte order mark is skipped.
            ("\n\u{feff}[core]\n", 2),
            ("[remote \"origin\"\n", 1),
            ("\n[remote \"o]\n", 2),
            ("[core]\n\n  = x\n", 3),
            ("[remote \"o\"]\nurl = \"open\n", 2),
            ("[remote \"o\"]\nurl = bad\\escape\n", 2),
            ("[remote \"o\"]\nurl x\n", 2),
        ] {
            assert_eq!(remotes(config), Err(line), "{config:?}");
        }
    }

    #[test]
    fn repository_keys_preserve_at_in_paths_and_keep_helpers_local() {
        for address in [
            "https://user:token@HOST:443/o/r@mirror.git?token=secret",
            "ssh://git@host:22/o/r@mirror",
            "git://host/o/r@mirror",
            "git@host:o/r@mirror.git",
        ] {
            assert_eq!(canonical(address).as_deref(), Some("host/o/r@mirror"));
        }
        for address in [
            "git+ssh://host/o/r",
            "ssh+git://host/o/r",
            "ext::ssh -i PRIVATE git@host %S /r",
            "command -o option@host:o/r",
            "file:///tmp/r.git",
        ] {
            assert_eq!(canonical(address), None, "{address}");
        }
    }

    #[test]
    fn scp_keys_distinguish_absolute_from_home_relative_paths() {
        for (address, key) in [
            ("git@host:/team/r.git/", "host//team/r"),
            ("git@host:team/r.git", "host/team/r"),
            ("ssh://git@host/team/r.git", "host/team/r"),
            ("git@host:/", "host//"),
        ] {
            assert_eq!(canonical(address).as_deref(), Some(key), "{address}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_resolves_from_subdirectories_and_linked_worktrees() {
        let w = crate::test_support::Workspace::new();
        let text = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let main = w.home.join("main");
        std::fs::create_dir_all(main.join("src/deep")).unwrap();
        std::fs::create_dir_all(main.join(".git/worktrees/branch")).unwrap();
        std::fs::write(
            main.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://u:secret@host/o/r.git\n\
             [remote \"fork\"]\n\turl = git@host:me/r.git\n\
             [remote \"mirror\"]\n\turl = https://host/o/r.git\n",
        )
        .unwrap();
        let work = w.home.join("worktree");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::write(
            work.join(".git"),
            format!("gitdir: {}\n", text(&main.join(".git/worktrees/branch"))),
        )
        .unwrap();
        std::fs::write(main.join(".git/worktrees/branch/commondir"), "../..\n").unwrap();
        let expected = Some(vec![
            "https://host/o/r.git".to_string(),
            "host:me/r.git".to_string(),
        ]);
        // A symlink resolves as Git resolves it, through the real path's parents.
        let alias = w.home.join("alias");
        std::os::unix::fs::symlink(main.join("src/deep"), &alias).unwrap();
        for cwd in [&main, &main.join("src/deep"), &work.join("sub"), &alias] {
            assert_eq!(checkout(&text(cwd)).unwrap(), expected, "{cwd:?}");
        }
        let selected = Checkout::select(&text(&main)).unwrap().unwrap();
        let mut scope = Scope::new(Filter::Local(&selected));
        assert!(scope.covers(work.to_str(), None).unwrap());
        let mut scope = Scope::new(Filter::Plain(selected.plain()));
        assert!(
            scope
                .covers(
                    Some("/gone"),
                    Address::parse("ssh://git@host:22/o/r.git").as_ref()
                )
                .unwrap()
        );

        // A directory this user cannot enter, as under another user's home.
        let locked = w.home.join("locked");
        std::fs::create_dir_all(locked.join("inside")).unwrap();
        let mode = |m| std::os::unix::fs::PermissionsExt::from_mode(m);
        std::fs::set_permissions(&locked, mode(0o000)).unwrap();
        let entered = std::fs::read_dir(&locked).is_ok();
        let found = checkout(&text(&locked.join("inside")));
        std::fs::set_permissions(&locked, mode(0o755)).unwrap();
        // Root reads it anyway.
        if !entered {
            assert_eq!(found.unwrap(), None);
        }
        let file = main.join("src/file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(checkout(&text(&file)).unwrap(), None);

        // A submodule's own directory, a checkout without remotes, outside any checkout, gone.
        let module = w.home.join("super/.git/modules/sub");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("config"), "[remote \"origin\"]\nurl = ../sub\n").unwrap();
        let sub = w.home.join("super/sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();
        assert_eq!(
            checkout(&text(&sub)).unwrap(),
            Some(vec!["../sub".to_string()])
        );
        let bare = w.home.join("bare");
        std::fs::create_dir_all(bare.join(".git")).unwrap();
        std::fs::write(bare.join(".git/config"), "[core]\nbare = false\n").unwrap();
        assert_eq!(checkout(&text(&bare)).unwrap(), None);
        let outside = w.home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        assert_eq!(checkout(&text(&outside)).unwrap(), None);
        assert_eq!(checkout(&text(&main.join("gone"))).unwrap(), None);
        assert_eq!(checkout("relative").unwrap(), None);

        std::fs::write(main.join(".git/config"), "[remote \"o\"\n").unwrap();
        let error = checkout(&text(&main)).unwrap_err();
        assert_eq!(error.message, "invalid git config");
        assert_eq!(error.location.unwrap().line, 1);
    }
}
