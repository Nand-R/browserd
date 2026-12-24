#!/usr/bin/env bash
# Updates the Google Chrome that bx uses, without sudo and without restarting anything.
# Builds live in ~/.local/opt/chrome-versions/<version>; ~/.local/opt/google-chrome is a symlink
# to the current one. A new build is benched on throwaway profiles (BX_CHROME) before the symlink
# moves; browsers already running keep their build (its dir is kept), new launches get the new one.
set -euo pipefail
# The bench drives cases through agent-browser, as agents do; without it nothing is tested.
command -v agent-browser >/dev/null || { echo "agent-browser is not on PATH" >&2; exit 1; }
OPT=~/.local/opt
VERS=$OPT/chrome-versions
mkdir -p "$VERS"
# One-time migration from a plain directory to the symlink layout.
if [ -d "$OPT/google-chrome" ] && [ ! -L "$OPT/google-chrome" ]; then
  v=$("$OPT/google-chrome/opt/google/chrome/chrome" --version | tr -cd '0-9.')
  mv "$OPT/google-chrome" "$VERS/$v"
  ln -sfn "$VERS/$v" "$OPT/google-chrome"
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSLo "$tmp/chrome.deb" https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb
dpkg-deb -x "$tmp/chrome.deb" "$tmp/x"
new=$("$tmp/x/opt/google/chrome/chrome" --version | tr -cd '0-9.')
[[ $new =~ ^[0-9]+(\.[0-9]+){3}$ ]] || { echo "unexpected Chrome version '$new'" >&2; exit 1; }
cur=$(basename "$(readlink -f "$OPT/google-chrome")")
echo "current: $cur; latest: $new"
[ "$new" = "$cur" ] && exit 0
# The same version may already be installed (a rollback) and in use: then reuse it, never replace it.
created=0
if [ ! -d "$VERS/$new" ]; then mv "$tmp/x" "$VERS/$new"; created=1; fi
# Live third-party sites flake now and then, so the new build is compared with the current one,
# back to back, case by case: it may lose one run per case, but must pass every case the current
# build passes at least once.
bench() { BX_CHROME="$VERS/$1/opt/google/chrome/chrome" bx bench --fresh --runs 3 >"$tmp/$1.txt" 2>&1 || true; }
passes() { awk 'NR>1 && $2 ~ /^[0-9]+\/[0-9]+$/ {split($2,a,"/"); print $1, a[1]}' "$tmp/$1.txt" | sort; }
bench "$new"; bench "$cur"
r_new=$(passes "$new"); r_cur=$(passes "$cur")
printf 'bench passes (case new current):\n%s\n' "$(join <(echo "$r_new") <(echo "$r_cur"))"
reject() { echo "kept $cur: $1" >&2; [ "$created" = 1 ] && rm -rf "${VERS:?}/$new"; exit 1; }
# A run that errored (tooling, launch, network) measured nothing: try again next time.
! grep -h 'error:' "$tmp/$new.txt" "$tmp/$cur.txt" >&2 || reject "bench errors (above)"
# Every fresh case (no `profile =`) must have a result on both builds.
want=$(bx bench --fresh --list | sort) || reject "cannot list bench cases"
[ -n "$want" ] && [ "$(cut -d' ' -f1 <<<"$r_new")" = "$want" ] && [ "$(cut -d' ' -f1 <<<"$r_cur")" = "$want" ] || reject "bench did not run every case on both builds"
[ "$(awk '{s+=$2} END {print s+0}' <<<"$r_new")" -gt 0 ] || reject "$new passed nothing"
# Known failures run once and never gate: one lucky pass on the current build must not block an update.
known=$(grep -h 'known failure' "$tmp/$new.txt" "$tmp/$cur.txt" | awk '{print $1}' | sort -u)
worse=$(join <(echo "$r_new") <(echo "$r_cur") | awk '$2 + 1 < $3 || ($3 > 0 && $2 == 0) {print $1}' | grep -vxF -f <(echo "$known") || true)
[ -z "$worse" ] || reject "$new does worse on: $worse"
ln -sfn "$VERS/$new" "$OPT/google-chrome.tmp" && mv -T "$OPT/google-chrome.tmp" "$OPT/google-chrome"
# Keep the new and previous build, and any build a running Chrome still uses.
used=$(for e in /proc/[0-9]*/exe; do readlink "$e" 2>/dev/null || true; done | grep -o "^$VERS/[^/]*" | sort -u || true)
for d in "$VERS"/*; do
  case "$(basename "$d")" in "$new"|"$cur") continue ;; esac
  grep -qxF "$d" <<<"$used" || rm -rf "$d"
done
echo "updated to $new (new browser launches use it; running ones keep $cur until they close)"
