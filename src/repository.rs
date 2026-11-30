//! The repositories a session worked in, resolved on the host that ran it, for the session
//! export.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::collections::{HashMap, HashSet};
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

/// An address with its export value and, for a plain remote, its cross-host key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    pub(crate) printed: String,
    key: Key,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Plain(String),
    Relative,
    Opaque,
}

impl Address {
    /// Sanitize the address and classify the original spelling before it loses its userinfo.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::from_config(value, false)
    }

    fn from_config(value: &str, helper: bool) -> Option<Self> {
        let printed = url(value)?;
        let key = if helper {
            Key::Opaque
        } else if let Some(key) = canonical(value) {
            Key::Plain(key)
        } else if relative_path(value) {
            Key::Relative
        } else {
            Key::Opaque
        };
        Some(Self { printed, key })
    }
}

/// Match keys for a checkout's remotes. Only keys from plain network addresses travel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RemoteKeys {
    /// Canonical keys safe to use on other hosts.
    pub plain: Vec<String>,
    // Opaque Git addresses can contain helper command arguments or local paths.
    #[serde(skip)]
    local: Vec<String>,
}

impl RemoteKeys {
    fn is_empty(&self) -> bool {
        self.plain.is_empty() && self.local.is_empty()
    }

    fn contains(&self, address: &Address, root: Option<&str>) -> bool {
        match &address.key {
            // Recorded evidence lacks the checkout's `vcs`. The original spelling can be
            // a marked helper argument, unless sanitizing it changed its address shape.
            Key::Plain(key) => {
                self.plain.contains(key)
                    || (self.local.contains(&address.printed)
                        && canonical(&address.printed).is_some())
            }
            Key::Relative => {
                !self.local.is_empty()
                    && root.is_some_and(|root| {
                        self.local.contains(&relative_key(root, &address.printed))
                    })
            }
            Key::Opaque => self.local.contains(&address.printed),
        }
    }

    fn intersects(&self, other: &Self) -> bool {
        self.plain.iter().any(|key| other.plain.contains(key))
            || self.local.iter().any(|key| other.local.contains(key))
    }
}

/// Which sessions a repository selection covers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Filter {
    /// Every session.
    #[default]
    All,
    /// Sessions in a repository with one of these remotes.
    Remotes(RemoteKeys),
    /// Sessions in a checkout sharing this resolved Git common directory, for a repository
    /// with no comparable remote; it names a directory on this host alone.
    Common(String),
}

impl Filter {
    /// The filter for the checkout containing `dir`; None when it is in no checkout.
    pub fn of(dir: &str) -> Result<Option<Filter>, ScanError> {
        Ok(locate(dir, true)?.map(|found| {
            if found.keys.is_empty() {
                Filter::Common(found.common)
            } else {
                Filter::Remotes(found.keys)
            }
        }))
    }
}

/// Whether a session is in scope, from its directory and recorded repository.
pub(crate) struct Scope<'a> {
    filter: &'a Filter,
    checkouts: HashMap<String, Option<Checkout>>,
}

impl<'a> Scope<'a> {
    /// Reuse checkout lookups for sessions sharing a directory.
    pub(crate) fn new(filter: &'a Filter) -> Self {
        Self {
            filter,
            checkouts: HashMap::default(),
        }
    }

    /// Resolve a session directory's checkout once per host.
    pub(crate) fn checkout(&mut self, cwd: &str) -> Result<Option<&Checkout>, ScanError> {
        if !self.checkouts.contains_key(cwd) {
            let local = matches!(self.filter, Filter::Remotes(keys) if !keys.local.is_empty());
            self.checkouts.insert(cwd.to_string(), locate(cwd, local)?);
        }
        Ok(self.checkouts[cwd].as_ref())
    }

    /// Match the recorded remote or the session's current checkout.
    pub(crate) fn covers(
        &mut self,
        cwd: Option<&str>,
        recorded: Option<&Address>,
    ) -> Result<bool, ScanError> {
        let filter = self.filter;
        match filter {
            Filter::All => return Ok(true),
            Filter::Remotes(remotes) if remotes.is_empty() => return Ok(false),
            Filter::Remotes(remotes)
                if recorded.is_some_and(|address| remotes.contains(address, None)) =>
            {
                return Ok(true);
            }
            _ => {}
        }
        let Some(cwd) = cwd else { return Ok(false) };
        let Some(found) = self.checkout(cwd)? else {
            return Ok(false);
        };
        Ok(match filter {
            Filter::All => true,
            Filter::Remotes(remotes) => {
                found.keys.intersects(remotes)
                    || recorded.is_some_and(|address| {
                        address.key == Key::Relative && remotes.contains(address, Some(&found.root))
                    })
            }
            Filter::Common(common) => &found.common == common,
        })
    }
}

/// A Git checkout found from a directory in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Checkout {
    /// The resolved directory holding the repository's shared config, which every worktree
    /// of one repository shares.
    pub common: String,
    /// Remote URLs without userinfo, in the order its config lists them; empty for none.
    pub urls: Vec<String>,
    root: String,
    keys: RemoteKeys,
}

/// The Git checkout containing `cwd`.
///
/// None when `cwd` no longer exists or cannot be read, is in no checkout, or has an
/// unreadable config. Fails only on Git metadata Git itself would reject.
fn locate(cwd: &str, local: bool) -> Result<Option<Checkout>, ScanError> {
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
    if unreadable_pointer(root) {
        return Ok(None);
    }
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
    let mut keys = RemoteKeys::default();
    for Address { printed, key } in remotes
        .iter()
        .filter_map(|remote| Address::from_config(&remote.url, remote.helper))
    {
        let entry = match key {
            Key::Plain(key) => Some((&mut keys.plain, key)),
            Key::Relative if local => Some((&mut keys.local, relative_key(root, &printed))),
            Key::Opaque if local => Some((&mut keys.local, printed.clone())),
            _ => None,
        };
        if let Some((keys, key)) = entry
            && !keys.contains(&key)
        {
            keys.push(key);
        }
        if !urls.contains(&printed) {
            urls.push(printed);
        }
    }
    let common = realpath(&git.common).unwrap_or(git.common);
    Ok(Some(Checkout {
        common,
        urls,
        root: root.clone(),
        keys,
    }))
}

/// Recognize relative filenames, including names with spaces. A colon before the first
/// separator instead denotes a transport or Windows drive prefix.
fn relative_path(address: &str) -> bool {
    match Path::new(address).components().next() {
        Some(Component::CurDir | Component::ParentDir) => true,
        Some(Component::Normal(first)) => !first.to_string_lossy().contains(':'),
        _ => false,
    }
}

/// Resolve against the checkout before collapsing any `..`, which can follow a symlink.
fn relative_key(root: &str, address: &str) -> String {
    let path = Path::new(root).join(address);
    if let Ok(resolved) = realpath(path.to_str().expect("joined UTF-8 paths")) {
        return resolved;
    }
    // A space-delimited argument string with no path component can be an opaque helper
    // value even when the config that selects its helper is unavailable.
    if !address.contains(['/', std::path::MAIN_SEPARATOR]) && address.contains(char::is_whitespace)
    {
        return address.into();
    }
    join(&[root, address])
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
        (host, path)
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
        // a colon at the start of the SSH path. A bare drive prefix is ambiguous with a path.
        if path.is_empty()
            || (!user && !host.starts_with('[') && path.starts_with(':'))
            || (!user && host.len() == 1 && host.as_bytes()[0].is_ascii_alphabetic())
        {
            return None;
        }
        (host, path)
    };
    let host = host.to_ascii_lowercase();
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path).trim_matches('/');
    Some(format!("{host}/{path}"))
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

/// Whether this host lacks permission to read the `.git` pointer file at `root` or the
/// `commondir` it leads to, which leaves the checkout unknown rather than invalid.
fn unreadable_pointer(root: &str) -> bool {
    let denied = |e: std::io::Error| e.kind() == ErrorKind::PermissionDenied;
    let dotgit = join(&[root, ".git"]);
    if !fs::metadata(&dotgit).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let text = match read_regular_capped(&dotgit, MAX_CONFIG_BYTES) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) => return denied(e),
    };
    let Some(gitdir) = text.trim().strip_prefix("gitdir: ") else {
        return false;
    };
    let common = Path::new(root).join(gitdir).join("commondir");
    read_regular_capped(common, MAX_CONFIG_BYTES).is_err_and(denied)
}

#[derive(Debug, PartialEq, Eq)]
struct Remote {
    url: String,
    helper: bool,
}

/// Each `remote.<name>.url` and whether `vcs` selects its helper, or the invalid line number.
///
/// Includes are not followed, and `url.<base>.insteadOf` rewrites are not applied.
fn remotes(text: &str) -> Result<Vec<Remote>, u64> {
    let mut urls = vec![];
    let mut helpers = HashSet::default();
    let mut remote = None;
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
                // `[remote "origin"]`, or the deprecated `[remote.origin]`.
                let (section, dotted) = name.split_once('.').unwrap_or((&name, ""));
                remote = match (section.eq_ignore_ascii_case("remote"), dotted, subsection) {
                    (true, "", sub) => sub,
                    (true, dotted, Some(sub)) => {
                        Some(format!("{}.{sub}", dotted.to_ascii_lowercase()))
                    }
                    (true, dotted, None) => Some(dotted.to_ascii_lowercase()),
                    (false, _, _) => None,
                };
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
                if let Some(remote) = &remote {
                    if key.eq_ignore_ascii_case("vcs") {
                        helpers.insert(remote.clone());
                    } else if key.eq_ignore_ascii_case("url")
                        && let Some(value) = value
                    {
                        urls.push((remote.clone(), value));
                    }
                }
            }
            _ => return Err(line),
        }
    }
    Ok(urls
        .into_iter()
        .map(|(name, url)| Remote {
            url,
            helper: helpers.contains(&name),
        })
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
            [remote \"up \\\"q\\\"\"] VCS = ext\n\
            [remote.old]\n\turl = a\\\n b\n\
            [branch \"main\"]\n\tremote = origin\n\turl = not-a-remote\n\
            [remote \"bool\"]\n\turl\n";
        assert_eq!(
            remotes(config),
            Ok(vec![
                Remote {
                    url: "https://github.com/o/r.git".into(),
                    helper: false
                },
                Remote {
                    url: "git@host:o/r.git".into(),
                    helper: true
                },
                Remote {
                    url: "a b".into(),
                    helper: false
                },
            ])
        );
        assert_eq!(
            remotes("\u{feff}[remote \"o\"]\nurl = x\n"),
            Ok(vec![Remote {
                url: "x".into(),
                helper: false
            }])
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
    fn only_plain_network_addresses_get_cross_host_keys() {
        let recorded = Address::parse("git@host::repo").unwrap();
        assert_eq!(recorded.printed, "host::repo");
        // slash ok: a repository key, not a file path
        assert_eq!(recorded.key, Key::Plain("host/:repo".into()));

        for (address, expected) in [
            (
                "https://user:token@HOST:443/o/r.git?q=secret#token",
                Some("host/o/r"),
            ),
            ("ssh://git@HOST/o/r@work.git", Some("host/o/r@work")),
            ("git://HOST/o/r.git/", Some("host/o/r")),
            ("ssh://git@[::1]:22/o/r.git", Some("[::1]/o/r")),
            ("git@[::1]:o/r.git", Some("[::1]/o/r")),
            ("ext::ssh% -i% private", None),
            ("ext::private", None),
            ("host::repo", None),
            ("ssh host -i secret@host:o/r", None),
            ("https://user:space in token@host/o/r", None),
            ("https://host:secret/o/r", None),
            ("http://host/o/r", None),
            ("file:///private/repo", None),
            ("../mirror/repo", None),
            ("C:/private/repo", None),
            ("D:mirrors/project.git", None),
        ] {
            assert_eq!(canonical(address).as_deref(), expected, "{address}");
        }
    }

    #[test]
    fn relative_remote_paths_match_only_from_the_same_base() {
        let w = crate::test_support::Workspace::new();
        let checkout = |name: &str, remote: &str| {
            let root = w.home.join(name);
            fs::create_dir_all(root.join(".git")).unwrap();
            fs::write(
                root.join(".git/config"),
                format!("[remote \"origin\"]\nurl = {remote}\n"),
            )
            .unwrap();
            realpath(root.to_str().unwrap()).unwrap()
        };
        let first = checkout("a/first", "../mirror.git");
        let same = checkout("a/same", "../mirror.git");
        let other = checkout("b/other", "../mirror.git");
        let recorded = Address::parse("../mirror.git").unwrap();
        let no_remote = checkout("a/no-remote", "");
        let filter = Filter::of(&first).unwrap().unwrap();
        let mut scope = Scope::new(&filter);
        assert!(scope.covers(Some(&same), None).unwrap());
        assert!(!scope.covers(Some(&other), None).unwrap());
        assert!(!scope.covers(None, Some(&recorded)).unwrap());
        assert!(scope.covers(Some(&no_remote), Some(&recorded)).unwrap());
    }

    #[test]
    fn relative_remote_paths_with_spaces_are_checkout_relative() {
        let w = crate::test_support::Workspace::new();
        let checkout = |name: &str| {
            let root = w.home.join(name);
            fs::create_dir_all(root.join(".git")).unwrap();
            fs::create_dir_all(root.join("mirror copies/project.git")).unwrap();
            fs::write(
                root.join(".git/config"),
                "[remote \"origin\"]\nurl = mirror copies/project.git\n",
            )
            .unwrap();
            realpath(root.to_str().unwrap()).unwrap()
        };
        let first = checkout("first");
        let other = checkout("other");
        let filter = Filter::of(&first).unwrap().unwrap();
        let mut scope = Scope::new(&filter);
        assert!(!scope.covers(Some(&other), None).unwrap());
        assert!(
            !scope
                .covers(None, Address::parse("mirror copies/project.git").as_ref())
                .unwrap()
        );
    }

    #[test]
    fn recorded_helper_spelling_matches_the_coordinator_filter() {
        let w = crate::test_support::Workspace::new();
        fs::create_dir_all(w.home.join(".git")).unwrap();
        fs::write(
            w.home.join(".git/config"),
            "[remote \"origin\"]\nurl = vault:team/project\nvcs = vault\n",
        )
        .unwrap();
        let filter = Filter::of(w.home.to_str().unwrap()).unwrap().unwrap();
        let recorded = Address::parse("vault:team/project").unwrap();
        assert!(Scope::new(&filter).covers(None, Some(&recorded)).unwrap());
        let wire: Filter = serde_json::from_value(serde_json::to_value(filter).unwrap()).unwrap();
        assert!(!Scope::new(&wire).covers(None, Some(&recorded)).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn relative_remotes_follow_symlinks_before_parent_components() {
        let w = crate::test_support::Workspace::new();
        fs::create_dir_all(w.home.join("storage/project")).unwrap();
        fs::create_dir_all(w.home.join("storage/mirror.git")).unwrap();
        fs::create_dir_all(w.home.join("work/mirror.git")).unwrap();
        std::os::unix::fs::symlink(w.home.join("storage/project"), w.home.join("work/current"))
            .unwrap();
        let checkout = |name: &str, remote: &str| {
            let root = w.home.join(name);
            fs::create_dir_all(root.join(".git")).unwrap();
            fs::write(
                root.join(".git/config"),
                format!("[remote \"origin\"]\nurl = {remote}\n"),
            )
            .unwrap();
            realpath(root.to_str().unwrap()).unwrap()
        };
        let first = checkout("work/first", "../mirror.git");
        let other = checkout("work/other", "../current/../mirror.git");
        let same = checkout("storage/same", "../mirror.git");
        let filter = Filter::of(&other).unwrap().unwrap();
        let mut scope = Scope::new(&filter);
        assert!(!scope.covers(Some(&first), None).unwrap());
        assert!(scope.covers(Some(&same), None).unwrap());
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
        let expected = vec![
            "https://host/o/r.git".to_string(),
            "host:me/r.git".to_string(),
        ];
        // A symlink resolves as Git resolves it, through the real path's parents.
        let alias = w.home.join("alias");
        std::os::unix::fs::symlink(main.join("src/deep"), &alias).unwrap();
        for cwd in [&main, &main.join("src/deep"), &work.join("sub"), &alias] {
            assert_eq!(
                locate(&text(cwd), false).unwrap().unwrap().urls,
                expected,
                "{cwd:?}"
            );
        }
        // A directory this user cannot enter, as under another user's home.
        let locked = w.home.join("locked");
        std::fs::create_dir_all(locked.join("inside")).unwrap();
        let mode = |m| std::os::unix::fs::PermissionsExt::from_mode(m);
        std::fs::set_permissions(&locked, mode(0o000)).unwrap();
        let entered = std::fs::read_dir(&locked).is_ok();
        let found = locate(&text(&locked.join("inside")), false);
        std::fs::set_permissions(&locked, mode(0o755)).unwrap();
        // Root reads it anyway.
        if !entered {
            assert_eq!(found.unwrap(), None);
        }
        // A pointer file or commondir this user cannot read leaves the checkout unknown.
        let commondir = main.join(".git/worktrees/branch/commondir");
        for denied in [&work.join(".git"), &commondir] {
            std::fs::set_permissions(denied, mode(0o000)).unwrap();
            let readable = std::fs::read(denied).is_ok();
            let found = locate(&text(&work.join("sub")), false);
            std::fs::set_permissions(denied, mode(0o644)).unwrap();
            if !readable {
                assert_eq!(found.unwrap(), None, "{denied:?}");
            }
        }
        let file = main.join("src/file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(locate(&text(&file), false).unwrap(), None);

        // A submodule's own directory, a checkout without remotes, outside any checkout, gone.
        let module = w.home.join("super/.git/modules/sub");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("config"), "[remote \"origin\"]\nurl = ../sub\n").unwrap();
        let sub = w.home.join("super/sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();
        assert_eq!(
            locate(&text(&sub), false).unwrap().unwrap().urls,
            ["../sub"]
        );
        let bare = w.home.join("bare");
        std::fs::create_dir_all(bare.join(".git")).unwrap();
        std::fs::write(bare.join(".git/config"), "[core]\nbare = false\n").unwrap();
        assert!(
            locate(&text(&bare), false)
                .unwrap()
                .unwrap()
                .urls
                .is_empty()
        );
        let outside = w.home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        assert_eq!(locate(&text(&outside), false).unwrap(), None);
        assert_eq!(locate(&text(&main.join("gone")), false).unwrap(), None);
        assert_eq!(locate("relative", false).unwrap(), None);

        std::fs::write(main.join(".git/config"), "[remote \"o\"\n").unwrap();
        let error = locate(&text(&main), false).unwrap_err();
        assert_eq!(error.message, "invalid git config");
        assert_eq!(error.location.unwrap().line, 1);
    }
}
