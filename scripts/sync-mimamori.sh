#!/usr/bin/env bash
# Copy mimamori's shared test data and the Go reference source for the packages being ported,
# from a mimamori checkout at a given tag or commit (docs/decisions/2026-12-13-7-shared-testdata.md).
# Usage: scripts/sync-mimamori.sh <mimamori-checkout> <tag-or-commit>
# The checkout is not changed; the files are read with `git archive`, so local edits never leak in.
set -euo pipefail

src=${1:?usage: sync-mimamori.sh <mimamori-checkout> <tag-or-commit>}
ref=${2:?usage: sync-mimamori.sh <mimamori-checkout> <tag-or-commit>}
root=$(git rev-parse --show-toplevel)
commit=$(git -C "$src" rev-parse --verify "$ref^{commit}")

# Test data: language-neutral cases both apps run, as "<path in mimamori>:<path under testdata/shared>".
data=(
  testdata/releases:releases
  testdata/catalog:catalog
  testdata/recognition:recognition
  internal/relations/anime-relations.txt:relations/anime-relations.txt
  internal/library/testdata/layouts:library/layouts
  internal/e2e/testdata/scenarios:scenarios
)
# Go reference: the packages being ported, with their tests (the inline cases to port).
ref_pkgs=(
  internal/release
  internal/recognition
  internal/relations
  internal/ledger
  internal/gates
  internal/wanted
  internal/rules
  internal/upgrade
  internal/store
  internal/library
  internal/layout
  # Step 7 (#68): metadata and lists.
  internal/provider
  internal/metadata
  internal/animelist
  internal/anilist
  internal/idmap
  internal/listsync
  internal/follow
  internal/season
  internal/franchise
  internal/covers
  # Step 8 (#95): sources, planner, manual search. internal/source also holds animetosho,
  # torznab and example, which are not ported (later).
  internal/source
  internal/planner
  internal/manual
  # Step 9 (#109): engine, dispatch, approvals, disk guard, orchestrator, e2e harness.
  internal/client
  internal/dispatch
  internal/orchestrator
  internal/diskguard
  internal/approval
  internal/e2e
)
# Left out of ref_pkgs (git pathspecs): the external clients the desktop does not port.
ref_exclude=(
  ':(exclude)internal/client/qbittorrent'
  ':(exclude)internal/client/transmission'
  ':(exclude)internal/client/deluge'
)

tmp=$(mktemp -d)
git -C "$src" archive "$commit" "${data[@]%%:*}" "${ref_pkgs[@]}" "${ref_exclude[@]}" | tar -x -C "$tmp"

dst_data="$root/testdata/shared"
dst_ref="$root/reference/mimamori"
# Replace only what this script owns: everything but the folder's own README.md (licence notes).
for d in "$dst_data" "$dst_ref"; do
  if [ -d "$d" ]; then find "$d" -mindepth 1 ! -path "$d/README.md" -delete; fi
  mkdir -p "$d"
done
for pair in "${data[@]}"; do
  from=${pair%%:*} to=${pair#*:}
  mkdir -p "$dst_data/$(dirname "$to")"
  cp -R "$tmp/$from" "$dst_data/$to"
done
for p in "${ref_pkgs[@]}"; do
  mkdir -p "$dst_ref/$(dirname "$p")"
  cp -R "$tmp/$p" "$dst_ref/$p"
done
find "$tmp" -mindepth 1 -delete
rmdir "$tmp"

printf 'repository: https://github.com/Pnakoryn/mimamori\ncommit: %s\nref: %s\n' "$commit" "$ref" > "$dst_data/SOURCE"
cp "$dst_data/SOURCE" "$dst_ref/SOURCE"
echo "synced mimamori $ref ($commit)"
