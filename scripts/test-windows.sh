#!/usr/bin/env bash
# test-windows.sh [regex]: cross-builds every test for Windows and runs them (those whose name
# matches) under Wine in a podman container without a network. Run it as
#   mise x zig@0.15.2 -- scripts/test-windows.sh
# Needs podman, jq and cargo-zigbuild. Wine is not Windows: a release is also tested on a real one.
set -euo pipefail
cd "$(dirname "$0")/.."
repo=$PWD
image=localhost/mimamori-wine

podman build -q -t "$image" - <<'EOF' >/dev/null
FROM docker.io/library/debian:13
RUN apt-get update && apt-get install -y --no-install-recommends wine wine64
ENV LANG=C.UTF-8 LC_ALL=C.UTF-8 WINEDEBUG=-all WINEPREFIX=/wine XDG_RUNTIME_DIR=/tmp
RUN wineboot -i && wineserver -w
EOF

list=$(cargo zigbuild --workspace --tests --locked --target x86_64-pc-windows-gnu --message-format=json |
  jq -r 'select(.executable != null and .profile.test) | "\(.manifest_path | rtrimstr("/Cargo.toml"))|\(.executable)"')
target=$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)

# The tests read testdata/ at its path on this machine, so the repo is mounted at the same one.
podman run --rm -i --network none -v "$repo:$repo:ro" -v "$target:$target:ro" \
  -e LIST="$list" -e PATTERN="${1:-.}" "$image" bash -s <<'EOF'
failed=0 ran=0
while IFS='|' read -r dir exe; do
  name=$(basename "$exe")
  [[ $name =~ $PATTERN ]] || continue
  cd "$dir"
  ran=$((ran + 1))
  if out=$(timeout 300 wine "$exe" </dev/null 2>&1); then
    echo "ok   $name"
  else
    failed=$((failed + 1))
    printf 'FAIL %s\n%s\n' "$name" "$out"
  fi
done <<<"$LIST"
echo "test-windows: $ran programs, $failed failed"
[ "$ran" -gt 0 ] && [ "$failed" -eq 0 ]
EOF
