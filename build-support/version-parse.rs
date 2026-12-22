// Version derivation logic, the **SINGLE SOURCE**.
//
// `include!`d by both `build.rs` (build time) and `src/version.rs` (runtime): same inputs → same
// result. No external dependencies.
//
// Contract (semver):
// * The `Cargo.toml` version is the **base**; the release script updates it and creates the
//   `vX.Y.Z` tag.
// * Exactly on the tag with a clean tree → plain `X.Y.Z` (`is_release`).
// * Commits after the tag → build metadata `X.Y.Z+5.g8fc2692` (5 commits, short sha), plus `.dirty`
//   for a dirty tree.
// * No tag at all → `X.Y.Z+dev.g8fc2692` (development version).
// * No git/tag information → `X.Y.Z+local`.

/// Raw version inputs embedded at build time (and derived again at runtime).
#[derive(Debug, Clone, Default)]
pub struct RawVersionInputs<'a> {
    /// The `Cargo.toml` version, the base.
    pub pkg_version: &'a str,
    /// Explicit version override (`BOTGEK_BUILD_VERSION`; `vX.Y.Z` in a CI tag build).
    pub override_version: Option<&'a str>,
    /// Output of `git describe --tags --long --dirty --always --match "v[0-9]*"`.
    pub describe: Option<&'a str>,
    /// `git rev-parse --short HEAD` (used without a describe output).
    pub git_sha: Option<&'a str>,
}

/// Version information derived from the raw inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedVersion {
    /// Semver base (e.g. `X.Y.Z`), used in the API and notifications.
    pub semver: String,
    /// Full version (e.g. `X.Y.Z+5.g8fc2692.dirty`).
    pub display: String,
    /// Full version with a `v` prefix (e.g. `vX.Y.Z+5.g8fc2692`).
    pub full: String,
    /// Exact tag match + clean tree → release.
    pub is_release: bool,
    /// Is the working tree dirty (`-dirty` from `git describe`)?
    pub is_dirty: bool,
    /// Commits since the tag (`None` without one).
    pub commits_since_tag: Option<u32>,
    /// Nearest tag (e.g. `vX.Y.Z`), or `None`.
    pub tag: Option<String>,
    /// Short commit id, or `None`.
    pub git_sha: Option<String>,
}

/// Parsed `git describe` output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DescribeParts {
    tag: Option<String>,
    commits: Option<u32>,
    sha: Option<String>,
    dirty: bool,
}

/// Parses the output of `git describe --tags --long --dirty --always --match "v[0-9]*"`.
///
/// Accepted forms: `vX.Y.Z-5-g8fc2692`, `vX.Y.Z-0-g8fc2692-dirty`, `8fc2692` (no tag) and
/// `8fc2692-dirty`. Anything else returns `Default` (empty).
fn parse_describe(raw: &str) -> DescribeParts {
    let raw = raw.trim();
    let (rest, dirty) = match raw.strip_suffix("-dirty") {
        Some(head) => (head, true),
        None => (raw, false),
    };

    // "…-<n>-g<sha>" suffix: the tagged form.
    if let Some(index) = rest.rfind("-g") {
        let (left, sha_part) = rest.split_at(index);
        let sha = &sha_part[2..];
        if !left.is_empty() && is_hex(sha) {
            // "vX.Y.Z-5" → (tag "vX.Y.Z", commits 5)
            if let Some(dash) = left.rfind('-') {
                let (tag, count) = left.split_at(dash);
                if let Ok(commits) = count[1..].parse::<u32>() {
                    return DescribeParts {
                        tag: Some(tag.to_string()),
                        commits: Some(commits),
                        sha: Some(sha.to_string()),
                        dirty,
                    };
                }
            }
        }
    }

    // No tag: `git describe --always` prints only the short SHA.
    if is_hex(rest) {
        return DescribeParts {
            tag: None,
            commits: None,
            sha: Some(rest.to_string()),
            dirty,
        };
    }

    DescribeParts {
        tag: None,
        commits: None,
        sha: None,
        dirty,
    }
}

/// Only lowercase hex characters (and not empty)?
fn is_hex(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Normalizes a version string: strips a leading `refs/tags/` and `v` and validates the semver
/// form. Returns an empty string if invalid.
fn normalize_semver(raw: &str) -> String {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_prefix("refs/tags/").unwrap_or(trimmed);
    let trimmed = trimmed.strip_prefix('v').or_else(|| trimmed.strip_prefix('V')).unwrap_or(trimmed);
    if is_semver(trimmed) {
        trimmed.to_string()
    } else {
        String::new()
    }
}

/// Is it `MAJOR.MINOR.PATCH` (+ optional `-prerelease`)?
fn is_semver(value: &str) -> bool {
    let (core, pre) = match value.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (value, None),
    };
    if let Some(pre) = pre
        && (pre.is_empty() || !pre.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))) {
        return false;
    }
    let mut parts = core.split('.');
    let (major, minor, patch) = (parts.next(), parts.next(), parts.next());
    match (major, minor, patch, parts.next()) {
        (Some(a), Some(b), Some(c), None) => {
            !a.is_empty()
                && !b.is_empty()
                && !c.is_empty()
                && [a, b, c].iter().all(|p| p.chars().all(|c| c.is_ascii_digit()))
        }
        _ => false,
    }
}

/// Formats a Unix timestamp as `YYYY-MM-DDTHH:MM:SSZ` (UTC).
///
/// Uses **Howard Hinnant's `civil_from_days`**, so no `chrono`/`time` dependency is needed, and
/// supports **reproducible builds** with `SOURCE_DATE_EPOCH`. `build.rs` uses it in production; at
/// runtime the timestamp is already embedded and only tests call it.
#[allow(dead_code, reason = "build.rs uses it; the binary calls it only from tests")]
pub fn format_unix_utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let rem = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);

    // civil_from_days: 1970-01-01 = day 0.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    if month <= 2 {
        year += 1;
    }

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Derives the version information from the raw inputs (pure; no I/O). Called by both `build.rs`
/// (build time) and `src/version.rs` (runtime).
pub fn derive_version(inputs: &RawVersionInputs<'_>) -> DerivedVersion {
    let parts = inputs.describe.map(parse_describe).unwrap_or_default();

    let pkg = normalize_semver(inputs.pkg_version);
    let pkg = if pkg.is_empty() { "0.0.0".to_string() } else { pkg };
    let override_version = inputs
        .override_version
        .map(normalize_semver)
        .filter(|value| !value.is_empty());
    let tag_version = parts
        .tag
        .as_deref()
        .map(normalize_semver)
        .filter(|value| !value.is_empty());

    // Precedence: explicit override (`BOTGEK_BUILD_VERSION`) → nearest tag → `Cargo.toml`.
    let semver = match (&override_version, &tag_version) {
        (Some(value), _) | (None, Some(value)) => value.clone(),
        (None, None) => pkg.clone(),
    };

    let git_sha = parts.sha.clone().or_else(|| {
        inputs
            .git_sha
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    });

    // Release: exactly on the tag with a clean tree. Without git information (e.g. a tarball build)
    // an explicit override counts as a release only if it **equals** `Cargo.toml`, so "tagged but
    // version not bumped" is not taken for a release.
    let is_release = if parts.commits.is_some() {
        !parts.dirty && parts.commits == Some(0)
    } else {
        !parts.dirty && override_version.as_deref() == Some(pkg.as_str())
    };

    // Build metadata: **empty** for a release (plain `X.Y.Z`), otherwise `<commit count | dev |
    // local>[.g<sha>][.dirty]`.
    let mut metadata: Vec<String> = Vec::new();
    if !is_release {
        if parts.commits.is_none() && git_sha.is_none() {
            metadata.push("local".to_string());
        } else {
            match parts.commits {
                Some(0) | None => metadata.push("dev".to_string()),
                Some(count) => metadata.push(count.to_string()),
            }
            if let Some(sha) = &git_sha {
                metadata.push(format!("g{sha}"));
            }
        }
        if parts.dirty {
            metadata.push("dirty".to_string());
        }
    }

    let display = if metadata.is_empty() {
        semver.clone()
    } else {
        format!("{semver}+{}", metadata.join("."))
    };

    DerivedVersion {
        full: format!("v{display}"),
        display,
        semver,
        is_release,
        is_dirty: parts.dirty,
        commits_since_tag: parts.commits,
        tag: parts.tag,
        git_sha,
    }
}
