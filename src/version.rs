//! Version information, from a **single source**.
//!
//! The version is derived from the git tags and embedded into the binary **at build time**
//! (`build.rs`, `cargo:rustc-env`). The derivation logic is in `build-support/version-parse.rs`,
//! which both `build.rs` and this module `include!`, so the embedded and the reported version
//! cannot diverge (a test verifies it).
//!
//! Contract:
//! - `SEMVER` → the `Cargo.toml` version (API/notifications; from the tag if there is one).
//! - `DISPLAY` → `X.Y.Z+5.g8fc2692` (5 commits after the tag), or plain `X.Y.Z` for a release.
//! - `FULL` → `vX.Y.Z+5.g8fc2692` (shown in the panel).
//! - `IS_RELEASE` → exact tag match + clean tree.
//!
//! Without git information (Docker/tarball context) the `Cargo.toml` version is used with a
//! development mark (`X.Y.Z+local`); the build never fails because of this.

use std::sync::LazyLock;

include!("../build-support/version-parse.rs");

/// Uses the build output if present, otherwise (`build.rs` did not run) a safe fallback.
macro_rules! build_or {
    ($key:literal, $fallback:expr) => {
        match option_env!($key) {
            Some(value) => value,
            None => $fallback,
        }
    };
}

/// Reads the `"true"`/`"false"` flag written by `build.rs` at compile time. Compares bytes because
/// `&str` equality is not stable in const context.
const fn build_flag(value: Option<&str>) -> bool {
    match value {
        Some(text) => matches!(text.as_bytes(), [b't', b'r', b'u', b'e']),
        None => false,
    }
}

/// Semver base version (e.g. `0.2.0`), used by `/api/info` and notifications.
pub const SEMVER: &str = build_or!("BOTGEK_VERSION_SEMVER", env!("CARGO_PKG_VERSION"));
/// Full version (e.g. `0.2.0+5.g8fc2692.dirty`).
pub const DISPLAY: &str = build_or!("BOTGEK_VERSION_DISPLAY", env!("CARGO_PKG_VERSION"));
/// Full version with a `v` prefix (shown in the panel).
pub const FULL: &str = build_or!(
    "BOTGEK_VERSION_FULL",
    concat!("v", env!("CARGO_PKG_VERSION"))
);
/// Short commit id, `unknown` if not found.
pub const GIT_SHA: &str = build_or!("BOTGEK_GIT_SHA", "unknown");
/// Nearest tag (e.g. `v0.2.0`); empty without one.
pub const GIT_TAG: &str = build_or!("BOTGEK_GIT_TAG", "");
/// Commits since the tag; empty without one (`commits_since_tag()` converts it to a number).
pub const COMMITS_SINCE_TAG: &str = build_or!("BOTGEK_COMMITS_SINCE_TAG", "");
/// Build time (UTC, reproducible with `SOURCE_DATE_EPOCH`).
pub const BUILD_DATE: &str = build_or!("BOTGEK_BUILD_DATE", "unknown");
/// Build target triple (e.g. `aarch64-unknown-linux-gnu`).
pub const TARGET: &str = build_or!("BOTGEK_TARGET", "unknown");
/// Exact tag match + clean tree → release.
pub const IS_RELEASE: bool = build_flag(option_env!("BOTGEK_IS_RELEASE"));
/// Was the working tree dirty at build time?
pub const IS_DIRTY: bool = build_flag(option_env!("BOTGEK_IS_DIRTY"));

/// User-Agent that identifies the bot to external services (used by `media`, `reddit_video` etc.).
pub const USER_AGENT: &str = build_or!(
    "BOTGEK_USER_AGENT",
    "Botgek/unknown (Discord link converter)"
);
/// User-Agent for the Discord REST API in its official format (`DiscordBot ($url,
/// $versionNumber)`).
pub const DISCORD_USER_AGENT: &str = build_or!(
    "BOTGEK_DISCORD_USER_AGENT",
    "DiscordBot (https://github.com/zoltrons/botgek)"
);

/// The version derived again from the **raw** git inputs embedded at build time, with the same
/// function (`derive_version`) as the embedded constants. Used by the diagnostic log and
/// `/api/info`.
static PROVENANCE: LazyLock<DerivedVersion> = LazyLock::new(|| {
    derive_version(&RawVersionInputs {
        pkg_version: env!("CARGO_PKG_VERSION"),
        override_version: non_empty(option_env!("BOTGEK_VERSION_OVERRIDE")),
        describe: non_empty(option_env!("BOTGEK_GIT_DESCRIBE")),
        git_sha: non_empty(option_env!("BOTGEK_GIT_SHA")),
    })
});

/// Treats `Some("")`/`Some("  ")` as `None`.
fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|inner| !inner.is_empty())
}

/// Rich view of the version: commit count, tag, dirty flag.
pub fn provenance() -> &'static DerivedVersion {
    &PROVENANCE
}

/// Commits since the tag (`None` without one).
pub fn commits_since_tag() -> Option<u32> {
    COMMITS_SINCE_TAG.parse::<u32>().ok()
}

/// Nearest tag (`None` without one).
pub fn tag() -> Option<&'static str> {
    if GIT_TAG.is_empty() {
        None
    } else {
        Some(GIT_TAG)
    }
}

/// One-line diagnostic summary: version · release/development · sha · tag · date · target.
pub fn summary() -> String {
    let details = provenance();
    let tag = match (&details.tag, details.commits_since_tag) {
        (Some(tag), Some(count)) => format!("{tag}+{count}"),
        (Some(tag), None) => tag.clone(),
        (None, _) => "no tag".to_string(),
    };
    format!(
        "{} · {} · {} · {} · {} · {}{}",
        details.full,
        if details.is_release {
            "release"
        } else {
            "development"
        },
        details.git_sha.as_deref().unwrap_or("unknown"),
        tag,
        BUILD_DATE,
        TARGET,
        if details.is_dirty {
            " · dirty tree"
        } else {
            ""
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs<'a>(
        pkg: &'a str,
        override_version: Option<&'a str>,
        describe: Option<&'a str>,
        sha: Option<&'a str>,
    ) -> RawVersionInputs<'a> {
        RawVersionInputs {
            pkg_version: pkg,
            override_version,
            describe,
            git_sha: sha,
        }
    }

    /// Exactly on the tag: plain version, no build metadata.
    #[test]
    fn derive_release_on_tag_is_plain() {
        let derived = derive_version(&inputs("0.2.0", None, Some("v0.2.0-0-g8fc2692"), None));
        assert_eq!(derived.semver, "0.2.0");
        assert_eq!(derived.display, "0.2.0");
        assert_eq!(derived.full, "v0.2.0");
        assert!(derived.is_release);
        assert!(!derived.is_dirty);
        assert_eq!(derived.commits_since_tag, Some(0));
        assert_eq!(derived.tag.as_deref(), Some("v0.2.0"));
    }

    /// Commits after the tag: commit count + short sha go into the metadata.
    #[test]
    fn derive_after_tag_counts_commits() {
        let derived = derive_version(&inputs("0.2.0", None, Some("v0.2.0-5-g8fc2692"), None));
        assert_eq!(derived.semver, "0.2.0");
        assert_eq!(derived.display, "0.2.0+5.g8fc2692");
        assert_eq!(derived.full, "v0.2.0+5.g8fc2692");
        assert!(!derived.is_release);
        assert_eq!(derived.commits_since_tag, Some(5));
    }

    /// A dirty working tree is marked `.dirty` and does not count as a release.
    #[test]
    fn derive_dirty_tree_is_marked() {
        let derived = derive_version(&inputs(
            "0.2.0",
            None,
            Some("v0.2.0-0-g8fc2692-dirty"),
            None,
        ));
        assert_eq!(derived.display, "0.2.0+dev.g8fc2692.dirty");
        assert!(!derived.is_release);
        assert!(derived.is_dirty);
    }

    /// Without any tag a development version is produced (`+dev.g<sha>`).
    #[test]
    fn derive_without_tags_uses_dev_marker() {
        let derived = derive_version(&inputs("0.2.0", None, Some("8fc2692"), None));
        assert_eq!(derived.semver, "0.2.0");
        assert_eq!(derived.display, "0.2.0+dev.g8fc2692");
        assert!(!derived.is_release);
        assert_eq!(derived.tag, None);
    }

    /// Without git (Docker/tarball) the `Cargo.toml` version + `local` is used.
    #[test]
    fn derive_without_git_falls_back_to_package_version() {
        let derived = derive_version(&inputs("0.2.0", None, None, None));
        assert_eq!(derived.semver, "0.2.0");
        assert_eq!(derived.display, "0.2.0+local");
        assert!(!derived.is_release);
        assert_eq!(derived.git_sha, None);
    }

    /// An explicit override (CI/Docker) takes precedence over both the tag and `Cargo.toml`.
    #[test]
    fn derive_override_wins_over_tag_and_package() {
        let derived = derive_version(&inputs(
            "0.1.0",
            Some("v0.3.0"),
            Some("v0.2.0-4-g8fc2692"),
            None,
        ));
        assert_eq!(derived.semver, "0.3.0", "the `v` prefix must be stripped");
        assert_eq!(derived.commits_since_tag, Some(4));
    }

    /// Without git an override counts as a release only if it equals `Cargo.toml` (version sync).
    #[test]
    fn derive_override_without_git_requires_package_sync() {
        assert!(derive_version(&inputs("0.2.0", Some("v0.2.0"), None, None)).is_release);
        assert!(
            !derive_version(&inputs("0.1.0", Some("v0.2.0"), None, None)).is_release,
            "must not count as a release if Cargo.toml was not updated"
        );
    }

    /// A raw tag input such as `refs/tags/v1.2.3` is accepted too.
    #[test]
    fn derive_normalizes_raw_tag_input() {
        let derived = derive_version(&inputs("0.0.0", Some("refs/tags/v1.2.3"), None, None));
        assert_eq!(derived.semver, "1.2.3");
    }

    /// An invalid `Cargo.toml` version falls back to a safe base (no panic).
    #[test]
    fn derive_invalid_package_version_falls_back() {
        let derived = derive_version(&inputs("bilinmeyen", None, None, None));
        assert_eq!(derived.semver, "0.0.0");
        assert!(is_semver(&derived.semver));
    }

    /// Prerelease tags (`v1.0.0-rc.1`) pass through unchanged.
    #[test]
    fn derive_keeps_prerelease_tags() {
        let derived = derive_version(&inputs("1.0.0", None, Some("v1.0.0-rc.1-2-g8fc2692"), None));
        assert_eq!(derived.semver, "1.0.0-rc.1");
        assert_eq!(derived.display, "1.0.0-rc.1+2.g8fc2692");
    }

    /// The timestamp conversion is checked against known values.
    #[test]
    fn format_unix_utc_matches_known_dates() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_000_000_000), "2001-09-09T01:46:40Z");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}

#[cfg(test)]
mod compiled {
    use super::*;

    /// **Build ↔ runtime consistency:** the embedded constants must equal the values derived again
    /// from the raw inputs.
    #[test]
    fn compiled_constants_match_runtime_provenance() {
        let derived = provenance();
        assert_eq!(
            SEMVER, derived.semver,
            "the embedded semver differs from runtime"
        );
        assert_eq!(
            DISPLAY, derived.display,
            "the embedded display version differs"
        );
        assert_eq!(FULL, derived.full, "the embedded full version differs");
        assert_eq!(IS_RELEASE, derived.is_release, "the release flag differs");
        assert_eq!(IS_DIRTY, derived.is_dirty, "the dirty flag differs");
        assert_eq!(GIT_SHA, derived.git_sha.as_deref().unwrap_or("unknown"));
        assert_eq!(GIT_TAG, derived.tag.as_deref().unwrap_or(""));
    }

    /// Format of the embedded values.
    #[test]
    fn compiled_constants_have_expected_shape() {
        assert!(is_semver(SEMVER), "invalid semver: {SEMVER}");
        assert!(
            DISPLAY.starts_with(SEMVER),
            "the display version must start with the semver: {DISPLAY}"
        );
        assert_eq!(FULL, format!("v{DISPLAY}"));
        assert!(USER_AGENT.starts_with("Botgek/"), "UA format: {USER_AGENT}");
        assert!(
            DISCORD_USER_AGENT.starts_with("DiscordBot (https://"),
            "UA format"
        );
        assert!(
            DISCORD_USER_AGENT.contains(SEMVER),
            "the Discord UA must contain the semver"
        );
        assert!(summary().contains(SEMVER));
        assert!(!BUILD_DATE.is_empty() && !TARGET.is_empty());
    }

    /// A release version has no build metadata (clean semver contract).
    #[test]
    fn release_display_has_no_build_metadata() {
        if IS_RELEASE {
            assert_eq!(DISPLAY, SEMVER, "a release version must have no metadata");
        }
    }
}
