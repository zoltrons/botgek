#!/usr/bin/env bash
# Releases Botgek: bumps the version, syncs `Cargo.lock`, commits, creates an **annotated tag** and
# (optionally) pushes. The tag push triggers CI: tests → `.tar.gz` → GitHub Release → arm64 Docker
# image (see `.github/workflows/build-release.yml`).
#
# Usage:
#   ./release.sh patch|minor|major        # 0.1.0 → 0.1.1 / 0.2.0 / 1.0.0
#   ./release.sh 1.2.0                    # explicit version
#   ./release.sh minor --push             # push (starts the CI release)
#   ./release.sh patch --no-test          # skip the tests (not recommended)
#
# Contract:
#   * The **single source** of the version is `Cargo.toml` (`[package] version`) + the `vX.Y.Z` tag.
#     `build.rs` derives the full details from the tag (`0.2.0+5.g8fc2692`).
#   * The working tree must be **clean**, or the release commit would include unrelated changes.
#   * Bumping a prerelease (`1.0.0-rc.1`) releases the version itself: `patch` → 1.0.0.
#     `minor`/`major` drop the suffix if the base is already at that level (`1.1.0-rc.1` → 1.1.0,
#     `2.0.0-rc.1` → 2.0.0), otherwise go to the next version.
#   * If the tests or the commit fail, `Cargo.toml` + `Cargo.lock` are restored.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

bump=""
push=0
run_tests=1

for arg in "$@"; do
    case "$arg" in
        --push) push=1 ;;
        --no-test) run_tests=0 ;;
        -h|--help)
            # Prints only the comment block at the top (the usage text).
            awk 'NR > 1 { if ($0 !~ /^#/) exit; sub(/^# ?/, ""); print }' "$0"
            exit 0
            ;;
        -*) echo "unknown option: $arg" >&2; exit 2 ;;
        *)
            if [ -n "$bump" ]; then echo "too many arguments: $arg" >&2; exit 2; fi
            bump="$arg"
            ;;
    esac
done

if [ -z "$bump" ]; then
    echo "usage: ./release.sh patch|minor|major|<x.y.z> [--push] [--no-test]" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "error: the working tree is not clean; commit first" >&2
    git status --short >&2
    exit 1
fi

# The version in the `[package]` section (ignores the `version =` lines of dependencies).
current="$(awk -F'"' '
    /^\[package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && !found && /^version[[:space:]]*=/ { print $2; found = 1 }
' Cargo.toml)"

if [ -z "$current" ]; then
    echo "error: no [package] version found in Cargo.toml" >&2
    exit 1
fi

# If the bump already targets the base itself, only the prerelease suffix is dropped (npm/semver behavior).
base="${current%%-*}"
major="${base%%.*}"
rest="${base#*.}"
minor="${rest%%.*}"
patch="${rest#*.}"
prerelease=0
if [ "$base" != "$current" ]; then
    prerelease=1
fi

case "$bump" in
    major)
        if [ "$prerelease" = 1 ] && [ "$minor" = 0 ] && [ "$patch" = 0 ]; then
            next="$base"
        else
            next="$((major + 1)).0.0"
        fi
        ;;
    minor)
        if [ "$prerelease" = 1 ] && [ "$patch" = 0 ]; then
            next="$base"
        else
            next="$major.$((minor + 1)).0"
        fi
        ;;
    patch)
        if [ "$prerelease" = 1 ]; then
            next="$base"
        else
            next="$major.$minor.$((patch + 1))"
        fi
        ;;
    *) next="$bump" ;;
esac

if ! printf '%s' "$next" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
    echo "error: invalid version: $next" >&2
    exit 2
fi

if git rev-parse -q --verify "refs/tags/v$next" >/dev/null 2>&1; then
    echo "error: tag v$next already exists" >&2
    exit 1
fi

echo "version: $current → $next"

# Until the release commit exists any change to the version files is reverted, so an unfinished bump does
# not dirty the working tree.
restore_version_files() {
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "error: release not completed; restoring Cargo.toml and Cargo.lock" >&2
        git checkout -q HEAD -- Cargo.toml Cargo.lock 2>/dev/null || true
        rm -f -- "${tmp:-}"
    fi
    exit "$status"
}
trap restore_version_files EXIT

# 1) The [package] version in `Cargo.toml` (only that line).
# The awk variable is `newver` because `next` is a reserved word in gawk.
tmp="$(mktemp)"
awk -v newver="$next" '
    /^\[package\]/ { in_pkg = 1; print; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && !done && /^version[[:space:]]*=/ { print "version = \"" newver "\""; done = 1; next }
    { print }
' Cargo.toml > "$tmp"
mv "$tmp" Cargo.toml
grep -q "^version = \"$next\"$" Cargo.toml || { echo "error: Cargo.toml could not be updated" >&2; exit 1; }

# 2) Sync `Cargo.lock`: `--locked` builds fail if the versions differ.
if command -v cargo >/dev/null 2>&1; then
    cargo update --package botgek --precise "$next" >/dev/null
else
    echo "warning: cargo not found; update Cargo.lock by hand (--locked builds will fail)" >&2
fi

# 3) Tests (default): never tag broken code.
if [ "$run_tests" = 1 ]; then
    if command -v cargo >/dev/null 2>&1; then
        echo "running tests (cargo test)..."
        cargo test --quiet
    else
        echo "warning: cargo not found; tests skipped" >&2
    fi
fi

# 4) Commit + annotated tag.
git add Cargo.toml
[ -f Cargo.lock ] && git add Cargo.lock
git commit -q -m "chore(release): v$next" -m "Version source: Cargo.toml + tag v$next; build.rs derives the full details from the tag."
# The commit exists: nothing to restore anymore.
trap - EXIT
git tag -a "v$next" -m "Botgek v$next"

# 5) Push (optional): the tag push triggers the CI release chain.
if [ "$push" = 1 ]; then
    branch="$(git rev-parse --abbrev-ref HEAD)"
    git push origin "HEAD:refs/heads/$branch"
    git push origin "v$next"
    # A push with `GITHUB_TOKEN` starts no workflow; `release.yml` then starts the chain with `gh workflow run`.
    echo "pushed: $branch + v$next"
else
    echo "ready locally. To publish: git push origin HEAD && git push origin v$next"
fi

echo "verify: cargo run -- --version"
