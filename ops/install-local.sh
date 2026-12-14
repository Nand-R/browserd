#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked
build=${CARGO_TARGET_DIR:-target}/release/bx
bin=$HOME/.local/bin/bx

pid=$(systemctl --user show browserd -p MainPID --value)
if [[ /proc/$pid/exe -ef "$bin" ]] && cmp -s "$build" "$bin"; then
  echo "Already running $("$bin" --version)"
  exit 0
fi

if ! "$build" list | jq -e '.running | type == "array" and all(.[]; .handoff == null and (.idle_s | type == "number" and . > 600))' >/dev/null; then
  echo "Skipped install. Check bx list for handoffs, busy profiles or recent activity." >&2
  exit 1
fi

tmp=$(mktemp "$bin.XXXXXX")
trap 'rm -f "$tmp"' EXIT
install -m 755 "$build" "$tmp"
mv -f "$tmp" "$bin"
systemctl --user restart browserd
pid=$(systemctl --user show browserd -p MainPID --value)
for _ in {1..30}; do
  if [[ /proc/$pid/exe -ef "$bin" ]] && "$bin" list >/dev/null 2>&1; then
    echo "Installed and running $("$bin" --version)"
    exit 0
  fi
  sleep 0.1
done
echo "Installed bx but could not verify the new service. Check systemctl --user status browserd." >&2
exit 1
