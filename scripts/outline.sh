#!/usr/bin/env bash
# Fast code navigation for agents and developers: look at the outline of a large file first, then read
# only the range you need.
#
#   scripts/outline.sh --tree            # every source file: line count + first //! line
#   scripts/outline.sh FILE|DIR ...      # item outline (fn/struct/enum/...) with line numbers
#   scripts/outline.sh --find NAME       # where a definition is (fn/struct/enum/trait/const/...)
#   scripts/outline.sh --refs NAME       # files that use NAME, with counts
#   scripts/outline.sh --check           # does docs/agents/MAP.md match the repository?
#
# The output always reflects the current working tree, so the line numbers are reliable; they are not
# stored anywhere.

set -euo pipefail
cd "$(dirname "$0")/.."

# Pick a UTF-8 locale so that `cut -c` does not split a multi-byte character.
for loc in C.UTF-8 C.utf8 en_US.UTF-8; do
  if locale -a 2>/dev/null | grep -qix "$loc"; then export LC_ALL=$loc; break; fi
done

MAP=docs/agents/MAP.md
ITEM='^[[:space:]]{0,4}(pub(\([a-z]+\))? )?(async )?(unsafe )?(fn|struct|enum|trait|type|const|static|mod|impl|macro_rules!) '

src_files() { git ls-files --cached --others --exclude-standard 'src/*' | grep -E '\.(rs|js|css|html)$'; }

# Test modules (`#[cfg(test)] mod ... { }`) are skipped except for their position and test count;
# production code after a test module in the middle of a file is still listed.
outline_rs() {
  local f=$1
  echo "== $f ($(wc -l <"$f" | tr -d ' ') lines)"
  awk '
    /^#\[cfg\(test\)\]/ { pend = 1; next }
    pend && /^mod [A-Za-z_0-9]+ *\{/ { intest = 1; start = NR; nt = 0; pend = 0; next }
    { pend = 0 }
    intest {
      if ($0 ~ /^[[:space:]]*#\[(tokio::)?test\]/) nt++
      if ($0 ~ /^\}/) { intest = 0; printf "@tests %d-%d (%d tests)\n", start, NR, nt }
      next
    }
    { printf "%d:%s\n", NR, $0 }
  ' "$f" |
    grep -E "^@tests|^[0-9]+:${ITEM#^}" |
    sed -E 's/[[:space:]]*\{[[:space:]]*$//; s/[[:space:]]+/ /g' | cut -c1-110 || true
}

outline_js() {
  local f=$1
  echo "== $f ($(wc -l <"$f" | tr -d ' ') lines)"
  grep -nE '^(async )?function |^(const|let) [A-Za-z_$]+ = (async )?(\(|function)|^/\* [^.:]+ \*/$' "$f" |
    sed -E 's/[[:space:]]*\{[[:space:]]*$//' | cut -c1-110
}

outline_other() {
  local f=$1
  echo "== $f ($(wc -l <"$f" | tr -d ' ') lines)"
  grep -nE '^(/\* [^.:]+ \*/$|<!-- |  <(section|template) |<section )' "$f" | cut -c1-110 || true
}

outline() {
  local target=$1 f
  if [ -d "$target" ]; then
    git ls-files "$target" | grep -E '\.(rs|js)$' | while read -r f; do outline "$f"; done
    return
  fi
  [ -f "$target" ] || { echo "not found: $target" >&2; return 1; }
  case "$target" in
    *.rs) outline_rs "$target" ;;
    *.js) outline_js "$target" ;;
    *) outline_other "$target" ;;
  esac
}

tree() {
  local f lines doc
  src_files | while read -r f; do
    lines=$(wc -l <"$f" | tr -d ' ')
    doc=$(grep -m1 -E '^//! ' "$f" 2>/dev/null | sed 's|^//! ||' | cut -c1-80 || true)
    printf '%5s  %-46s %s\n' "$lines" "$f" "$doc"
  done
}

find_def() {
  local name=$1
  git grep -nE "^[[:space:]]*(pub(\([a-z]+\))? )?(async )?(unsafe )?(fn|struct|enum|trait|type|const|static|mod|macro_rules!) ${name}([^A-Za-z0-9_]|$)" -- 'src/*.rs' |
    cut -c1-140
  git grep -nE "^(async )?function ${name}([^A-Za-z0-9_]|$)|^(const|let) ${name} = " -- 'src/web/ui/*.js' | cut -c1-140 || true
}

refs() {
  git grep -cwF -- "$1" -- 'src/*' 'tests/*' 'docs/*' | sed 's/:/  /' | sort -t' ' -k3 -nr
}

check() {
  local bad=0 f p
  [ -f "$MAP" ] || { echo "$MAP not found" >&2; exit 1; }
  # 1) Every source file must be on the map.
  for f in $(git ls-files --cached --others --exclude-standard 'src/*.rs' 'tests/*.cjs'); do
    if ! grep -qF "$f" "$MAP"; then
      echo "not on the map: $f"
      bad=1
    fi
  done
  # 2) Every module doc must be in the module index (docs/modules/README.md), which the map points to.
  for f in $(git ls-files --cached --others --exclude-standard 'docs/modules/*.md' 'docs/modules/platforms/*.md'); do
    [ "$f" = docs/modules/README.md ] && continue
    if ! grep -qF "${f#docs/modules/}" docs/modules/README.md; then
      echo "not in the module index: $f"
      bad=1
    fi
  done
  # 3) Every path on the map must exist.
  for p in $(grep -oE '`(src|docs|tests|scripts)/[A-Za-z0-9_./-]+`' "$MAP" | tr -d '`' | sort -u); do
    if [ ! -e "$p" ] && ! git ls-files --error-unmatch "$p" >/dev/null 2>&1; then
      echo "path on the map does not exist: $p"
      bad=1
    fi
  done
  # 4) Bare doc names on the map (such as converters.md) must exist under docs/.
  for p in $(grep -oE '[A-Za-z_-]+\.md' "$MAP" | sort -u); do
    if ! git ls-files --cached --others --exclude-standard 'docs/*' '*.md' | grep -qE "(^|/)${p}$"; then
      echo "doc on the map does not exist: $p"
      bad=1
    fi
  done
  if [ "$bad" -eq 0 ]; then
    echo "map is up to date"
  else
    echo "-> update $MAP" >&2
    exit 1
  fi
}

case "${1:-}" in
  --tree) tree ;;
  --find) [ -n "${2:-}" ] || { echo "usage: --find NAME" >&2; exit 2; }; find_def "$2" ;;
  --refs) [ -n "${2:-}" ] || { echo "usage: --refs NAME" >&2; exit 2; }; refs "$2" ;;
  --check) check ;;
  ""|-h|--help) sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//' ;;
  *) for t in "$@"; do outline "$t"; done ;;
esac
