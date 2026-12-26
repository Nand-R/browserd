#!/usr/bin/env bash
# `open` and a 3-step recipe, before vs after, on a sandbox `bx serve` (never the real service),
# interleaved per run, under Network.emulateNetworkConditions on the session's tab.
# Usage: bench/open/run.sh <before-bx> <after-bx> [runs] [conditions...]
#   conditions: normal slow 3g (HTTP cache off) and slow-warm 3g-warm (cache primed first)
# Prints TSV rows (cond kind bin site run exit ms refs|links readyState), then a summary table.
set -uo pipefail
BEFORE=$(readlink -f "$1") AFTER=$(readlink -f "$2") RUNS=${3:-5}; shift $(( $# < 3 ? $# : 3 ))
CONDS=("${@:-normal}")
O=$(cd "$(dirname "$0")" && pwd)
export BX_CHROME="${BX_CHROME:-$(readlink -f ~/.local/opt/google-chrome)/opt/google/chrome/chrome}"
export HOME=$(mktemp -d) XDG_RUNTIME_DIR=$(mktemp -d) BX_LIVE_PORT=0 BX_LIVE_USER=test@example BX_LIVE_URL=https://sandbox.invalid
chmod 700 "$XDG_RUNTIME_DIR"
export AGENT_BROWSER_SOCKET_DIR=$XDG_RUNTIME_DIR/browserd/ab AGENT_BROWSER_NAMESPACE=bx; unset AGENT_BROWSER_SESSION
P=scratch-open S=web-00000001 SV=$BEFORE OUT=$XDG_RUNTIME_DIR/rows.tsv
$SV serve >"$XDG_RUNTIME_DIR/serve.log" 2>&1 & SP=$!
node "$O/hang.mjs" 8765 >/dev/null & HP=$!
cleanup() { agent-browser close --all >/dev/null 2>&1; $SV stop -p $P >/dev/null 2>&1; kill $SP $HP 2>/dev/null; wait $SP $HP 2>/dev/null; rm -rf "$HOME" "$XDG_RUNTIME_DIR"; }
trap cleanup EXIT
sleep 1
declare -A SITE=([verge]=https://www.theverge.com [cnn]=https://www.cnn.com [wikipedia]=https://en.wikipedia.org/wiki/Web_browser [example]=https://example.com [hang]=http://127.0.0.1:8765/ [refused]=http://127.0.0.1:59999/)
ms() { echo $(( ($(date +%s%N) - $1) / 1000000 )); }
blank() { $SV ab -p $P -s $S -- open about:blank >/dev/null 2>&1; }
for cond in "${CONDS[@]}"; do
  case $cond in   # latency ms, down and up bytes/s; 3G: 400 kbit/s
    normal) net=(0 -1 -1) ;; slow) net=(1500 20000 20000) ;; 3g) net=(300 50000 50000) ;;
    slow-warm) net=(1500 20000 20000 warm) ;; 3g-warm) net=(300 50000 50000 warm) ;;
    *) echo "unknown condition $cond" >&2; exit 2 ;;
  esac
  sites=(verge cnn wikipedia example); [ $cond = normal ] && sites+=(hang refused)
  blank
  [[ $cond == *-warm ]] && { for w in "${sites[@]}"; do $SV ab -p $P -s $S -- open "${SITE[$w]}" >/dev/null 2>&1; done; blank; }
  WS=$($SV list | jq -r ".running[]|select(.profile==\"$P\").ws")
  T=$(jq -r .targetId "$AGENT_BROWSER_SOCKET_DIR/namespaces/bx/run/p12-$P-$S.target")
  node "$O/throttle.mjs" "$WS" "$T" "${net[@]}" >/dev/null & TP=$!; sleep 1
  for site in "${sites[@]}"; do for run in $(seq 1 "$RUNS"); do for bin in before after; do
    [ $bin = before ] && B=$BEFORE || B=$AFTER
    blank; s=$(date +%s%N); $B ab -p $P -s $S -- open "${SITE[$site]}" >/dev/null 2>&1; e=$?; t=$(ms $s)
    st=$($SV ab -p $P -s $S -- eval document.readyState 2>/dev/null | tr -d '"')
    refs=$($SV ab -p $P -s $S -- snapshot -i 2>/dev/null | grep -c 'ref=')
    printf '%s\topen\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' $cond $bin $site $run $e $t $refs "$st" | tee -a "$OUT"
    blank; s=$(date +%s%N); r=$($B run "$O/open3.toml" -p $P -s $S --param url="${SITE[$site]}" 2>/dev/null); e=$?; t=$(ms $s)
    n=$(jq -r '.items[0].links // "-"' <<<"$r" 2>/dev/null)
    printf '%s\trecipe\t%s\t%s\t%s\t%s\t%s\t%s\t-\n' $cond $bin $site $run $e $t "${n:--}" | tee -a "$OUT"
  done; done; done
  kill $TP; wait $TP 2>/dev/null
done
python3 "$O/summarize.py" "$OUT"
