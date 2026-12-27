#!/usr/bin/env bash
# Handoff focus regression test: real keypresses (RFB over x11vnc's socket) and other agents' tabs
# against a sandbox `bx serve` built from this checkout. Never touches the real service.
# Usage: bench/handoff/run.sh   (builds target/release/bx first, so it never tests a stale binary)
set -uo pipefail
cd "$(dirname "$0")/../.."
PATH=$HOME/.cargo/bin:$PATH cargo build --release -q || exit 1
BX=$PWD/target/release/bx H=$PWD/bench/handoff
# Fully isolated: throwaway HOME (profiles, logs, agent-browser state), runtime dir, a live port
# the OS picks and a fixed live URL (no Tailscale needed), so runs never meet the real service or
# each other.
export BX_CHROME="${BX_CHROME:-$(readlink -f ~/.local/opt/google-chrome)/opt/google/chrome/chrome}"
export HOME=$(mktemp -d) XDG_RUNTIME_DIR=$(mktemp -d) BX_LIVE_PORT=0 BX_LIVE_USER=test@example BX_LIVE_URL=https://sandbox.invalid
# A silent viewer is dropped after 10 s instead of 60, so the check below doesn't sleep a minute.
export BX_VIEWER_SILENT_S=10
chmod 700 "$XDG_RUNTIME_DIR"
# bx keeps agent-browser's sessions here (in the private runtime dir), so `close --all` below never
# reaches real agents' sessions.
export AGENT_BROWSER_SOCKET_DIR=$XDG_RUNTIME_DIR/browserd/ab AGENT_BROWSER_NAMESPACE=bx; unset AGENT_BROWSER_SESSION
$BX serve >"$XDG_RUNTIME_DIR/serve.log" 2>&1 & SP=$!
P=handoff-test; fails=0
VNCPIDS=()   # this test's x11vnc processes; only their shared memory counts as a leak
note_vnc() { VNCPIDS+=($(pgrep -f "unixsock $XDG_RUNTIME_DIR" || true)); }
cleanup() { agent-browser close --all >/dev/null 2>&1; $BX stop -p $P >/dev/null 2>&1; kill $SP 2>/dev/null; wait $SP 2>/dev/null; rm -rf "$HOME" "$XDG_RUNTIME_DIR"; }
trap cleanup EXIT
sleep 1
front() { node $H/front.mjs "$PORT"; }
expect() { local got; sleep "$2"; got=$(front); if [[ $got == *"$3"* ]]; then echo "ok    $1"; else echo "FAIL  $1: front is $got, want $3"; fails=$((fails+1)); fi; }
# An agent action that fails would leave focus alone and let the focus check pass for nothing.
must() { "$@" >/dev/null 2>&1 || { echo "FAIL  agent action failed: ${*: -2}"; fails=$((fails+1)); }; }
agent_tab() { must $BX ab -p $P -s "web-$(openssl rand -hex 4)" -- open "$1"; }
$BX ab -p $P -s web-a0000001 -- open https://example.com/ >/dev/null 2>&1; PORT=$($BX port -p $P)
export XDISPLAY=$($BX start -p $P | jq -r .display)   # front.mjs asks X which window has the keyboard
LIVE=$(grep -o 'live 127.0.0.1:[0-9]*' "$XDG_RUNTIME_DIR/serve.log" | cut -d: -f2)
VNC=$XDG_RUNTIME_DIR/browserd/vnc-$P.sock
# A handoff on session $1: its id and link token. watch_on/off: his live view connects/leaves.
handoff_of() { local r; r=$($BX handoff -p $P -s "$1"); ID=$(jq -r .id <<<"$r"); TOKEN=$(jq -r .url <<<"$r" | sed 's|.*/live/||'); note_vnc; }
watch_on() { node $H/viewer.mjs "$LIVE" "$TOKEN" & VW=$!; sleep 1; }
watch_off() { kill $VW 2>/dev/null; wait $VW 2>/dev/null; sleep 0.5; }
held() { [[ $("$@" 2>&1) == *"is in a live view"* ]]; }
abc=abcdefghijklmnopqrstuvwxyz0123456789
handoff_of web-a0000001
# Agents run while no live view is connected; when his connects, his tab is back on top.
must $BX ab -p $P -s web-b0000001 -- open https://example.net/
watch_on; expect "his tab back on top when his view connects (an agent's tab covered it)" 0.5 example.com
# While he watches, every agent command is refused with the retry message: open, eval, click, a
# new session's first command, and `bx dismiss` (its Escape would land in his view).
n=0; held $BX ab -p $P -s web-b0000001 -- open https://example.net/x && n=$((n+1)); held $BX ab -p $P -s web-b0000001 -- eval 1 && n=$((n+1))
held $BX ab -p $P -s web-b0000001 -- click body && n=$((n+1)); held $BX ab -p $P -s web-b0000002 -- open https://example.net/new && n=$((n+1))
held $BX dismiss -p $P -s web-b0000001 && n=$((n+1))
[ $n = 5 ] && echo "ok    while he watches, agents' commands get the retry message" || { echo "FAIL  only $n/5 agent commands refused while he watched"; fails=$((fails+1)); }
# His typing reaches only his page while agents keep trying (clicks, new tabs).
node $H/front.mjs "$PORT" field example.com; python3 $H/keys.py "$VNC" slow:$abc$abc & KP=$!
while kill -0 $KP 2>/dev/null; do $BX ab -p $P -s web-b0000001 -- click body >/dev/null 2>&1; $BX ab -p $P -s web-d$(openssl rand -hex 4) -- open https://example.net/typing >/dev/null 2>&1; sleep 0.3; done
[ "$(node $H/front.mjs "$PORT" value example.com)" = $abc$abc ] && echo "ok    his typing stays in his page while agents keep trying" || { echo "FAIL  his typing: '$(node $H/front.mjs "$PORT" value example.com)'"; fails=$((fails+1)); }
# He moves on (ctrl+T and a URL) and leaves; agents work meanwhile; back, he is where he left.
python3 $H/keys.py "$VNC" ctrl+t 'example.org/typed\n'; sleep 2; watch_off
must $BX ab -p $P -s web-b0000001 -- open https://example.net/while-away; agent_tab https://example.net/away
watch_on; expect "his view comes back where he left (his own new tab)" 0.5 example.org/typed
# His file picker: open when he leaves, agents cover it; back, it is on top and takes his typing.
node $H/front.mjs "$PORT" pick example.org/typed; python3 $H/keys.py "$VNC" click:960,600 pause; sleep 1; watch_off
agent_tab https://example.net/over-picker; must $BX ab -p $P -s web-b0000001 -- open https://example.net/b-over
watch_on; python3 $H/keys.py "$VNC" ctrl+l pause '/etc/hostname\n'; sleep 1.5
[ "$(node $H/front.mjs "$PORT" picked example.org/typed)" = hostname ] && echo "ok    his file picker comes back on top and takes his typing" || { echo "FAIL  his file picker didn't come back"; fails=$((fails+1)); }
watch_off; must $BX ab -p $P -s web-b0000001 -- click body   # after he leaves, agents work again
# His real live page, in a browser: agents are held while it's shown, not while it's hidden behind
# another tab (paused), and held again once it's shown.
V="$BX ab -p viewer -s web-v0000001 --"; gate() { $BX ab -p $P -s web-b0000001 -- eval 1 2>&1 | grep -c "is in a live view"; }
must $V open "http://127.0.0.1:$LIVE/live/$TOKEN"; sleep 3; shown=$(gate)
# ctrl+V on the screen types his clipboard into his page, any script.
F=$(front); node $H/front.mjs "$PORT" field "$F"
pause_view() {
  must $V eval "Object.defineProperty(document, 'hidden', { value: true, configurable: true }); document.dispatchEvent(new Event('visibilitychange')); delete document.hidden"
  sleep 0.5
}
# He copies with ctrl+C from the page's text box (agent-browser's clipboard needs a focused https page).
paste() { must $V eval "text.value = '$1'; text.select()"; must $V press Control+c
  must $V eval "text.value = ''; document.querySelector('#screen canvas').focus()"
  case ${2:-ctrl} in
    cmd) must node "$H/front.mjs" "$($BX port -p viewer)" cmdv; must $V press z ;;
    paused)
      pause_view
      must $V press Control+v
      must $V wait --fn "document.getElementById('status').textContent === 'live'" --timeout 8000 ;;
    ctrl) must $V press Control+v ;;
  esac
  sleep 1
}
paste 'pasted ok'; paste ' → ü'; got=$(node $H/front.mjs "$PORT" value "$F")
[ "$got" = 'pasted ok → ü' ] && echo "ok    ctrl+V on the live view pastes his clipboard" || { echo "FAIL  pasted '$got', want 'pasted ok → ü'"; fails=$((fails+1)); }
node $H/front.mjs "$PORT" field "$F"
paste 'from Mac' cmd; got=$(node $H/front.mjs "$PORT" value "$F")
[ "$got" = 'from Macz' ] && echo "ok    Cmd+V pastes with Command held and the next key types normally" || { echo "FAIL  Cmd+V and z gave '$got'"; fails=$((fails+1)); }
node $H/front.mjs "$PORT" field "$F"
paste 'wake up' paused; got=$(node $H/front.mjs "$PORT" value "$F")
[ "$got" = 'wake up' ] && echo "ok    Ctrl+V wakes a paused view and pastes once" || { echo "FAIL  paste after pause gave '$got'"; fails=$((fails+1)); }
VT=$($V tab list --json | jq -r '.data.tabs[] | select(.url | test("/live/")) | .tabId')
must $V eval "document.body.insertAdjacentHTML('beforeend', '<a id=away target=_blank href=about:blank>away</a>')"
must $V click '#away'; sleep 2; hidden=$(gate)
must $V tab "$VT"; sleep 3; back=$(gate); st=$($V eval "document.getElementById('status').textContent" 2>&1)
[ "$shown$hidden$back" = 101 ] && echo "ok    live page holds agents while shown, not while hidden" \
  || { echo "FAIL  live page gate shown/hidden/shown-again: $shown$hidden$back (want 101), status $st"; fails=$((fails+1)); }
$BX stop -p viewer >/dev/null 2>&1
# A viewer that stops answering (a laptop asleep) stops holding agents (60 s; 10 s here).
node $H/viewer.mjs "$LIVE" "$TOKEN" & VW=$!; sleep 1; before=$(gate); kill -STOP $VW; sleep 13; after=$(gate); kill -9 $VW 2>/dev/null
[ "$before$after" = 10 ] && echo "ok    a silent viewer stops holding agents" || { echo "FAIL  silent viewer gate before/after: $before$after (want 10)"; fails=$((fails+1)); }
$BX handoff -p $P --cancel --id "$ID" >/dev/null
# Page Escape can leave the popup reporting focus even when X gives another window the keyboard.
S=web-k0000001; K="$BX ab -p $P -s $S --"
must $K open https://example.com/pk-opener
must $K eval "document.body.innerHTML = '<button id=go>sign in</button>'; go.onclick = () => window.open('https://example.org/pk-signin', 'pk', 'popup')"
must $K click '#go'; sleep 1
must $K tab "$($K tab list --json | jq -r '.data.tabs[] | select(.url | contains("pk-signin")) | .tabId')"
must $K eval "document.body.innerHTML = '<button id=pk>passkey</button><button id=pw>password</button><p id=st>idle</p>'
  pk.onclick = () => { st.textContent = 'pending'; navigator.credentials.get({ publicKey: { challenge: new Uint8Array(32) } }).then(() => st.textContent = 'resolved', e => st.textContent = e.name) }
  pw.onclick = () => st.textContent += ' password'"
must $K click '#pk'; sleep 1.5; must $K press Escape
agent_tab https://example.net/pk-cover
node $H/front.mjs "$PORT" eval example.net/pk-cover "document.title = 'pk-cover'; window.onkeydown = e => document.title = e.key; 1" >/dev/null
sleep 0.5; covered=$(python3 "$H/xname.py" "$XDISPLAY")
passkey_state() { node $H/front.mjs "$PORT" eval example.org/pk-signin st.textContent; }
before=$(passkey_state); must $BX dismiss -p $P -s $S; sleep 1; after=$(passkey_state)
must $K click '#pw'; final=$(passkey_state); other=$(node $H/front.mjs "$PORT" eval example.net/pk-cover document.title)
[[ $covered == *pk-cover* && $other = pk-cover && "$before|$after|$final" = "pending|NotAllowedError|NotAllowedError password" ]] \
  && echo "ok    bx dismiss cancels a covered popup's passkey dialog and the agent clicks Password" \
  || { echo "FAIL  popup passkey: front $covered, other tab $other, before/after dismiss/after click: $before|$after|$final"; fails=$((fails+1)); }
$BX stop -p bare >/dev/null 2>&1
$BX handoff -p bare >/dev/null 2>&1 && { echo "FAIL  handoff without a tab was accepted"; fails=$((fails+1)); } \
  || { [ "$($BX list | jq '[.running[] | select(.profile == "bare")] | length')" = 0 ] && echo "ok    handoff needs a tab, and starts nothing without one" || { echo "FAIL  bare handoff started a browser"; fails=$((fails+1)); }; }
$BX handoff -p bare --url example.org >/dev/null 2>&1 || [ "$($BX list | jq '[.running[] | select(.profile == "bare")] | length')" != 0 ] \
  && { echo "FAIL  handoff --url on a stopped profile started it or passed"; fails=$((fails+1)); } || echo "ok    handoff --url on a stopped profile fails without starting it"
$BX check -p bare -s web-x >/dev/null 2>&1 || [ "$($BX list | jq '[.running[] | select(.profile == "bare")] | length')" != 0 ] \
  && { echo "FAIL  check -s on a stopped profile started it or passed"; fails=$((fails+1)); } || echo "ok    check -s on a stopped profile fails without starting it"
$BX handoff -p $P -s web-typo0001 >/dev/null 2>&1 && { echo "FAIL  handoff on a session with no page was accepted"; fails=$((fails+1)); } || echo "ok    handoff refuses a session with no page (typo)"
# An agent's own agent-browser namespace (variable or config file) doesn't hide its session from bx.
mkdir -p "$HOME/.agent-browser"; echo '{"namespace":"cfg-ns"}' > "$HOME/.agent-browser/config.json"
must env AGENT_BROWSER_NAMESPACE=agent-ns $BX ab -p $P -s web-ns000001 -- open https://example.com/ns
AGENT_BROWSER_NAMESPACE=other-ns $BX check -p $P -s web-ns000001 >/dev/null 2>&1 && echo "ok    check finds a session opened under an agent-browser namespace" \
  || { echo "FAIL  check lost a session opened under an agent-browser namespace"; fails=$((fails+1)); }
$BX ab -p $P -s web-ns000002 -- --namespace x open https://example.com/ns2 >/dev/null 2>&1 && { echo "FAIL  bx ab accepted --namespace"; fails=$((fails+1)); } || echo "ok    bx ab refuses agent-browser's --namespace"
$BX ab -p $P -s web-ns000002 -- open https://example.com/ns2 --session other >/dev/null 2>&1 && { echo "FAIL  bx ab accepted --session"; fails=$((fails+1)); } || echo "ok    bx ab refuses a second --session"
# --restore (or its variable) would save the whole profile's cookies to a plaintext file.
$BX ab -p $P -s web-ns000002 -- --restore open https://example.com/ns2 >/dev/null 2>&1 && { echo "FAIL  bx ab accepted --restore"; fails=$((fails+1)); } || echo "ok    bx ab refuses --restore"
AGENT_BROWSER_RESTORE=1 $BX ab -p $P -s web-ns000001 -- eval 1 >/dev/null 2>&1
[ -z "$(ls -A "$HOME/.agent-browser/sessions" 2>/dev/null)" ] && echo "ok    AGENT_BROWSER_RESTORE saves no cookies" || { echo "FAIL  AGENT_BROWSER_RESTORE saved a session file"; fails=$((fails+1)); }
must $BX ab -p $P -s web-ns000001 -- eval "document.body.innerHTML = '<input id=x>'"
$BX ab -p $P -s web-ns000001 -- fill '#x' -- '--namespace=dummy' >/dev/null 2>&1 && [ "$($BX ab -p $P -s web-ns000001 -- eval 'x.value' 2>&1 | tr -d '"')" = --namespace=dummy ] \
  && echo "ok    a fill value that looks like --namespace passes" || { echo "FAIL  a fill value '--namespace=dummy' was refused"; fails=$((fails+1)); }
# check doesn't wait for the session's running command.
$BX ab -p $P -s web-ns000001 -- wait 8000 >/dev/null 2>&1 & WP=$!; sleep 1
t0=$(date +%s%N); $BX check -p $P -s web-ns000001 >/dev/null 2>&1; ms=$(( ($(date +%s%N) - t0) / 1000000 )); wait $WP
[ $ms -lt 3000 ] && echo "ok    check doesn't wait behind the session's running command (${ms} ms)" || { echo "FAIL  check waited ${ms} ms behind the session's command"; fails=$((fails+1)); }
n0=$(curl -s "http://127.0.0.1:$PORT/json" | jq '[.[] | select(.type == "page")] | length')
$BX check -p $P -s web-typo0002 >/dev/null 2>&1 && { echo "FAIL  check on a typo'd session was accepted"; fails=$((fails+1)); } \
  || { [ "$(curl -s "http://127.0.0.1:$PORT/json" | jq '[.[] | select(.type == "page")] | length')" = "$n0" ] && echo "ok    check refuses a typo'd session without opening a tab" || { echo "FAIL  check on a typo'd session opened a tab"; fails=$((fails+1)); }; }
# Agents' tabs have windows of their own, so a tab under other windows still renders.
S=$XDG_RUNTIME_DIR/shot.png; t0=$(date +%s%N); $BX shot -p $P -s web-b0000001 "$S" >/dev/null 2>&1; ms=$(( ($(date +%s%N) - t0) / 1000000 ))
t0=$(date +%s%N); $BX shot -p $P -s web-b0000001 "$S" >/dev/null 2>&1; again=$?; ms2=$(( ($(date +%s%N) - t0) / 1000000 ))
[ "$(stat -c %a "$S" 2>/dev/null)" = 600 ] && [ $ms -lt 3000 ] && [ $again -ne 0 ] && [ $ms2 -lt 1000 ] && echo "ok    bx shot: background tab in ${ms} ms, 0600, refuses to overwrite" || { echo "FAIL  bx shot (${ms} ms, mode $(stat -c %a "$S" 2>/dev/null), overwrite exit $again in ${ms2} ms)"; fails=$((fails+1)); }
# The agents' relay keeps Chrome's handshake checks: secret path, no Origin (web pages), local Host.
AWS=$($BX start -p $P | jq -r .agent_ws); hs() { curl -s -o /dev/null -w '%{http_code}' --max-time 3 -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' "$@"; }
U=${AWS/ws:/http:}; R=${U%/devtools*}
codes="$(hs "$U") $(hs "$R/devtools/browser/x") $(hs -H 'Origin: https://evil.example' "$U") $(hs -H 'Host: evil.example' "$U")"
[ "$codes" = "101 403 403 403" ] && echo "ok    relay refuses wrong path, web origins and foreign hosts" || { echo "FAIL  relay handshake codes: $codes (want 101 403 403 403)"; fails=$((fails+1)); }
# A handoff starts on the agent's page, not on a link it opened in a new tab, even after another
# agent took the screen.
must $BX ab -p $P -s web-a0000006 -- open https://example.com/captcha
must $BX ab -p $P -s web-a0000006 -- eval "document.body.innerHTML = '<a id=terms href=https://example.org/terms target=_blank>terms</a>'"
must $BX ab -p $P -s web-a0000006 -- click '#terms'; agent_tab https://example.net/other; sleep 1
handoff_of web-a0000006; expect "handoff lands on the agent's page, not its new-tab link" 1 example.com/captcha
# A repeat call leaves his screen alone (he may be in a popup of that tab by now).
node $H/front.mjs "$PORT" popup; sleep 1; $BX handoff -p $P -s web-a0000006 >/dev/null; expect "repeat handoff leaves his popup in front" 1 example.org/popup
$BX handoff -p $P --cancel --id "$ID" >/dev/null
# An agent's sign-in popup stays above its opener at handoff, and when his view connects after
# other agents covered it.
must $BX ab -p $P -s web-a0000005 -- open https://example.com/opener
must $BX ab -p $P -s web-a0000005 -- eval "document.body.innerHTML = '<button id=go>sign in</button>'; go.onclick = () => window.open('https://example.org/oauth', 'auth', 'popup')"
must $BX ab -p $P -s web-a0000005 -- click '#go'; agent_tab https://example.net/other2; sleep 1
handoff_of web-a0000005; expect "agent's popup in front at handoff" 1 example.org/oauth
agent_tab https://example.org/later; watch_on; expect "his view connects -> the agent's popup, not the tab that covered it" 0.5 example.org/oauth
watch_off; $BX handoff -p $P --cancel --id "$ID" >/dev/null
# The same with a dialog in the popup (no page has the keyboard: a passkey or auth prompt).
must $BX ab -p $P -s web-a0000008 -- open https://example.com/opener2
must $BX ab -p $P -s web-a0000008 -- eval "document.body.innerHTML = '<button id=go>sign in</button>'; go.onclick = () => window.open('https://example.org/auth2', 'auth2', 'popup')"
must $BX ab -p $P -s web-a0000008 -- click '#go'; sleep 1
node $H/front.mjs "$PORT" eval example.org/auth2 "document.title = 'auth-popup'; setTimeout(() => confirm('x'), 100), 1" >/dev/null
agent_tab https://example.net/cover2; sleep 1
handoff_of web-a0000008; sleep 1; agent_tab https://example.net/after2
watch_on; expect "agent's popup with a dialog comes back on top of its opener" 0.5 auth-popup
watch_off; $BX handoff -p $P --cancel --id "$ID" >/dev/null
# An agent opened a file picker (then another agent's window covered it) and hands off: the
# picker comes back when his view connects and is his to type into.
must $BX ab -p $P -s web-a0000007 -- open https://example.org/upload
node $H/front.mjs "$PORT" openpick example.org/upload; sleep 1.5; agent_tab https://example.net/over-picker2; sleep 1
handoff_of web-a0000007; sleep 1; agent_tab https://example.net/after-picker
watch_on; python3 $H/keys.py "$VNC" ctrl+l pause '/etc/hostname\n'; sleep 1.5
[ "$(node $H/front.mjs "$PORT" picked example.org/upload)" = hostname ] && echo "ok    handoff on an agent's open file picker keeps it his" || { echo "FAIL  handoff buried the agent's file picker"; fails=$((fails+1)); }
watch_off; $BX handoff -p $P --cancel --id "$ID" >/dev/null
$BX stop -p $P >/dev/null 2>&1
# Every x11vnc run must leave no SysV shared memory behind (they once exhausted the system limit).
leaked=$(ipcs -mp | awk -v pids=" ${VNCPIDS[*]} " 'NR>3 && index(pids, " " $3 " ") {n++} END {print n+0}')
if [ "${#VNCPIDS[@]}" -eq 0 ]; then echo "FAIL  no x11vnc seen"; fails=$((fails+1))
elif [ "$leaked" -gt 0 ]; then echo "FAIL  x11vnc left $leaked shared memory segments"; fails=$((fails+1))
else echo "ok    no shared memory left by x11vnc"; fi
echo "$fails failure(s)"; exit $((fails > 0))
