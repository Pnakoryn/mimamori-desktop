#!/usr/bin/env bash
# Every package Cargo.lock gains against a base ref must be at least N days old on crates.io
# (the dependency rule: 14 days; a release that fixes a known security issue may be taken at 3).
# Usage: scripts/check-crate-age.sh [base-ref] [days]   (defaults: origin/main, 14)
# Runs on the host: it needs crates.io, which loop sessions cannot reach. Prints each young
# package with its date and the newest release old enough, for `cargo update -p <name>
# --precise <version>`. Exit 1 when any package is too young, 2 when crates.io cannot be read.
set -euo pipefail

base=${1:-origin/main}
days=${2:-14}
root=$(git rev-parse --show-toplevel)
cutoff=$(date -u -d "-$days days" +%Y-%m-%d)

# Registry packages only: workspace members and path or git dependencies have another source.
packages() {
  awk -F'"' '/^name = /{n=$2} /^version = /{v=$2} /^source = "registry\+/{print n, v}' | sort -u
}
# Lines only in the working tree's lockfile: the packages it gains.
added=$(comm -13 <(git -C "$root" show "$base:Cargo.lock" | packages) <(packages <"$root/Cargo.lock"))

if [ -z "$added" ]; then
  echo "check-crate-age: Cargo.lock gains no package against $base"
  exit 0
fi

young=0
while read -r name version; do
  json=$(curl -fsS -A 'mimamori-desktop crate-age check' "https://crates.io/api/v1/crates/$name/versions") ||
    { echo "check-crate-age: cannot read crates.io for $name" >&2; exit 2; }
  date=$(jq -r --arg v "$version" '.versions[] | select(.num == $v) | .created_at[:10]' <<<"$json")
  if [ -z "$date" ]; then
    echo "check-crate-age: $name $version is not on crates.io" >&2
    exit 2
  fi
  if [[ "$date" > "$cutoff" ]]; then
    major=${version%%.*}
    [ "$major" = 0 ] && major=$(cut -d. -f1-2 <<<"$version")
    older=$(jq -r --arg c "$cutoff" --arg m "$major." \
      '[.versions[] | select(.yanked | not) | select(.created_at[:10] <= $c) | select(.num | startswith($m)) | select(.num | contains("-") | not) | .num][0] // "none"' <<<"$json")
    echo "young: $name $version ($date); newest from $cutoff or before: $older"
    young=1
  fi
  sleep 1 # crates.io asks clients for at most one request a second
done <<<"$added"

count=$(wc -l <<<"$added")
if [ "$young" = 1 ]; then
  echo "check-crate-age: packages younger than $days days (published after $cutoff)"
  exit 1
fi
echo "check-crate-age: all $count packages Cargo.lock gains are $days days old or more"
