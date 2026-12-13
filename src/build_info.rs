//! What Cargo and `build.rs` embed about this build, for code that must tell one build from another.

/// This build's package version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The fingerprint of this build's analyzer: its sources, manifest and lockfile (see
/// `fingerprint.rs`), whatever the platform, commit or package it was built from. Two binaries
/// with the same fingerprint say the same thing about the same transcripts.
///
/// `token-max --ssh-build` prints it, and every build from 0.1.0 on answers that the same way,
/// since an `--ssh` run on another platform asks each candidate binary it finds there.
pub const ANALYZER: &str = env!("TOKEN_MAX_ANALYZER");

/// The digest of the rules this build prices requests with (`fingerprint::pricing_rules`),
/// which a catalog's revision includes.
pub const PRICING_RULES: &str = env!("TOKEN_MAX_PRICING_RULES");

/// The git commit this build's inputs are exactly, or none when its tree was modified, had no
/// git or commit record, or git failed. Under Nix the flake's `self.rev` stands in for git.
pub const REVISION: Option<&str> = if env!("TOKEN_MAX_BUILD_REVISION").is_empty() {
    None
} else {
    Some(env!("TOKEN_MAX_BUILD_REVISION"))
};
