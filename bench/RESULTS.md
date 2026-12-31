# Bench results (2026-12-03, riz-server, home IP, no proxy)

3 runs per cell, fresh profile per run, 45 s limit. Locale nl-NL, timezone Europe/Amsterdam.
Raw rows: `results/runs.jsonl`. Rerun: `RUNS=3 probe/matrix.sh`.

| Engine | CF Turnstile | CF antibot | Meta Ad Library | LinkedIn ads | Google ATC |
|---|---|---|---|---|---|
| **Patchright + Google Chrome, headful (Xvfb)** | **3/3** | **3/3** | 3/3 | 3/3 | 3/3 |
| nodriver + Google Chrome, headful (Xvfb) | 3/3 | 3/3 | 3/3 | 3/3 | 3/3 |
| Camoufox, headful (Xvfb) | 3/3 | 3/3 | 3/3 | 3/3 | 3/3 |
| Camoufox, headless | 3/3 | 3/3 | 3/3 | 3/3 | 3/3 |
| Patchright + Google Chrome, headless | 0/3 | 0/3 | 3/3 | 3/3 | 2/3 |
| nodriver + Google Chrome, headless | 0/3 | 0/3 | 3/3 | 3/3 | 3/3 |
| Playwright + Google Chrome, headful | 0/3 | 0/3 | 3/3 | 3/3 | 3/3 |
| Playwright Chromium, headful | 0/3 | 0/3 | 3/3 | 3/3 | 3/3 |
| Playwright Chromium, headless | 0/3 | 0/3 | 3/3 | 3/3 | 3/3 |

- CF Turnstile = scrapingcourse.com/cloudflare-challenge; CF antibot = scrapingcourse.com/antibot-challenge.
- nowsecure.nl dropped: it now shows a Turnstile with Cloudflare's *test* sitekey ("For testing only"), which always asks for a click, so it measures nothing.
- Persistent profile: second and third visits to CF antibot loaded at the first poll (≤ 2.1 s); no challenge.

## What decides Turnstile here
Follow-up A/B tests (2 runs × both CF pages each, real Chrome 158 headful on Xvfb) corrected the first reading. The `Runtime.enable` leak is **not** what blocks these pages:

| Setup | TZ=Europe/Amsterdam | TZ=UTC |
|---|---|---|
| Patchright launch (Node) | pass | **challenge** |
| Patchright attached to Chrome we launched | pass | **challenge** |
| Stagehand v4.5 (sends `Runtime.enable`) | pass | challenge |
| Vercel agent-browser 0.45 (Rust, sends `Runtime.enable`) attached to our Chrome | pass | – |
| Stock Playwright, default flags | challenge | – |
| Stock Playwright, `--enable-automation` dropped only | challenge | – |
| Stock Playwright, `--enable-automation` dropped + `AutomationControlled` disabled | pass | – |

1. **Timezone must match the IP** (NL home IP → Europe/Amsterdam). The server's UTC fails.
2. **No automation flags**: no `--enable-automation`, `--disable-blink-features=AutomationControlled` (so `navigator.webdriver` is false).
3. **Headful.** Headless fails even with the above (`HeadlessChrome` in UA and client hints).
4. Not needed on these sites: a GPU (headful Chrome on Xvfb exposes *no* WebGL and still passes; no longer true, see 2026-12-31), `nl-NL` languages, aged profiles, avoiding `Runtime.enable`.

So whoever launches Chrome decides the outcome; any CDP client can drive it afterwards.
- Camoufox (Firefox, C++-level spoofing) passes everything, headless too, but it fakes the GPU ("Apple M1" on Linux) and is beta.

## Real GPU (optional)
The Radeon 780M works for Chrome in Docker with `/dev/dri` (`--use-angle=gl-egl` or Vulkan): WebGL reports `AMD Radeon Graphics (radeonsi)` instead of SwiftShader. Natively it needs `nand` in the `render` group (sudo). Headful + GPU under Xvfb hung in Docker; untested further because no bench site needed it.

## bx (the shipped launch path), 2026-12-03
`bx bench --runs 3`, fresh profile per run, Chrome 158, TZ Europe/Amsterdam. Raw: `results/bx.jsonl`.

| Case | Result | Seconds |
|---|---|---|
| cf-turnstile | 3/3 | 3.1–4.3 |
| cf-antibot | 3/3 | 3.1–4.3 |
| meta-ads | 3/3 | 3.1 |
| linkedin-ads | 3/3 | 2.2 |
| google-atc | 3/3 | 1.1 |

- LinkedIn first read as `challenge`: it embeds an invisible reCAPTCHA. The detector now counts only visible check iframes.
- Persistence: persistent and session-only cookies both survive `systemctl --user restart browserd` (graceful `Browser.close`, `KillMode=mixed`, "continue where you left off" on new profiles). Before those fixes a restart lost both.

## After council review 1 (2026-12-03)
Launch now also sets `--disable-renderer-backgrounding --disable-background-timer-throttling --disable-backgrounding-occluded-windows` (agents share one window) and `--enable-unsafe-swiftshader` (WebGL exists, in software). `bx bench --runs 3`: all 7 cases 3/3 (cf-turnstile, cf-antibot, cf-background-tab, meta-ads, linkedin-ads, google-atc, webgl). Turnstile passes in a background tab too (3.1–9.3 s).

## After council review 3 (2026-12-03)
Chrome's stderr is now a pipe read by bx (DevTools URL from the child itself) instead of a log file. `bx bench --runs 3`: 6 cases 3/3, cf-antibot 2/3. A/B on cf-antibot, alternating the previous and new binary 4×3 runs: old 11/12, new 11/12. Cloudflare's antibot page occasionally challenges a burst of fresh profiles from one IP; it isn't a launch regression. Treat a single cf-antibot miss in a burst as noise; two misses in 3 runs as a real failure.

## First signed-in case (2026-12-03)
Nand signed into Google on profile `default` through the live view, with his password and a 2FA code: his passkey did not work (a phone passkey needs Bluetooth range of the browser's host; riz-server's Bluetooth service is off). `google-signin` (myaccount.google.com shows the signed-in account) passes 3/3, also right after `systemctl --user restart browserd`, so the session survives restarts; the same check fails on a fresh profile (0/1), so it really asserts the sign-in.

Live-view gotcha found on the way: riz-server is a tagged Tailscale node (`tag:riz-server`), so its "owner" is the tag and live views refused Nand. `BX_LIVE_USER` is now set (README); a tagged node no longer guesses an owner.

x11vnc leak: each killed x11vnc left 62 SysV shm segments; a day of handoff tests exhausted the 4096 limit and x11vnc couldn't start. Orphans removed; x11vnc runs with `-noshm`; bench/handoff/run.sh fails on any leak.

## 2026-12-03: a window per agent tab

Agents' tabs shared one window, so all but the front one got no frames: `bx shot` timed out (~20 s), agent-browser `screenshot` timed out, clicks took ~5 s. `bx ab` now connects through a relay in the service that adds `newWindow: true` to agents' `Target.createTarget`. Covered windows keep rendering on Xvfb (no occlusion tracking): two agents plus `tab new`, each in its own window; `bx shot` 40–60 ms on a covered tab, click 10 ms, agent-browser `screenshot` 0.1 s. Windows open at 0,0 at full size, so `screenX` stays 0 (an off-screen window, 3000 px left, also rendered but would show `screenX > screen.width`). `bx bench --fresh`: 6/7 at 3/3, cf-antibot 2/3 (known noise, see the A/B above); google-signin 3/3 on the restarted service; `bench/handoff/run.sh` 13/13.

## 2026-12-03: the bench drives cases as agents do

With the relay, raw-CDP bench tabs in a new window passed cf-turnstile only 19/27 (the old first-tab path 6/6), while agent-browser through the relay passed 10/10 in fresh browsers. The bench now runs every case through agent-browser and the relay (`background = true` keeps raw CDP in a hidden tab). `bx bench --fresh`: 7/7 at 3/3; cf-turnstile 6/6; google-signin 3/3.

## 2026-12-04: real use (Meta Ads Manager, LinkedIn, Search Console)

Driven the way a fresh agent would, from skill/browser/SKILL.md only, on profile `default`. Meta Ads Manager started logged out: one handoff (`--reason` asked for password and 2FA, no passkey), Nand signed in, `bx wait` returned `done`, and the campaigns view read fine. LinkedIn's first check landed on /login/; by the time of the task the feed and his profile loaded signed in, with no bot check. Search Console was signed in through the Google session; the performance totals read by URL. During the Meta handoff an agent's click on the same profile was refused with the retry message, as designed, while reading and `open` worked. New signed-in cases (read-only): `meta-adsmanager`, `linkedin-signin`, `search-console`.

One real breakage: a session's first command failed in ~1 of 12 bench runs with "CDP connection failed: Target.attachToTarget: No target with given id found": agent-browser attaches to every tab as a session starts, and a tab another session closed at that moment fails the whole command before it runs. `bx ab` and the bench now retry that error (twice, 300 ms apart); 24/24 signed-in runs pass afterwards (before: 22/24).

## 2026-12-04: one rule for handoffs

Nand asked for a pass that only deletes handoff and focus code, toward one rule: while he is in a live view, other agents' commands on that profile wait. Probe: agent-browser can't wait; a command held by the relay failed after 5-8 s ("did not answer Browser.getVersion"), a new session's first command after 5 s, though the session worked again once he left. So the relay refuses instead: every agent request while a live view is connected gets "Nand is in a live view ...; retry in a minute" at once, except agent-browser's connect check and `Runtime.runIfWaitingForDebugger` (a newly attached frame would stay paused). Deleted: `keep_front` and its X-window learning (`Front`), the click/tab-switch special cases and held-switch replay in the relay, background tabs while watched, and the CDP event stream (512 lines out, 123 in). Kept: `bring_front` at handoff start (agent's page, its sign-in popup, its file picker); new: when his view connects, the window he last had goes back on top (agents run while no view is connected). Behaviour changes: closing the handoff tab no longer cancels the handoff, and a page's own focus grab (a timer's alert) while he watches isn't undone. Harness rewritten to the rule (244 -> 156 lines): 28/28 in 2 runs; signed-in cases (Google, LinkedIn, Search Console, Meta Ads Manager) 3/3 each on the deployed build.

## Sign-in through the chat (2026-12-04)

The skill now has agents sign in themselves: saved login, else `request_secret` in the chat, past a passkey offer via "More options", 2FA code via `request_secret`; the live view only for human checks. Tested on GitHub (not signed in before): Nand answered two chat prompts (login, authenticator code), the agent filled both and reached the dashboard. No live view. Login stored as `github` (username, password).

## 2026-12-04: recipes (`bx run`)

Stagehand's cached actions and typed extract, with the agent as the model. Run the way a fresh agent would, through this branch's `bx` against the running service, on profile `scratch-web-f8a7d6c5`, public pages, logged out. The saved recipes are in `recipes/`.

| | Meta Ad Library (NL, active ads) | LinkedIn Ad Library (keyword) |
|---|---|---|
| First run: failures the agent repaired before saving | 6th platform icon (WhatsApp) failed the `enum`; an "Inactive" ad among active results had no start date; an Instagram-only advertiser has no Facebook link | `fill` left Search disabled, Enter didn't submit (`type` + a key press does); some member ads have no name; format `SPOTLIGHT_V2`; a "Show more" button every 72 results |
| Replay, new session, no decisions, `--limit 300` | nike 300 (33 s), adidas 300 (33 s) | nike 300 (56 s), adidas 300 (41 s) |
| No limit, small query | "hockeystick": 6; the page says ~6 | "hockeystick": 50; the page says 50 |
| Broken, then repaired | step 2 `wait --text Bibliotheek-ID`: "step 2 of 2 … timed out" (27 s); a changed icon key: "item 1 doesn't match … unknown icon" (2 s). Fixed: 50 | step 2 selector `Search by keyword`: "step 2 of 5 … Element not found" (1.4 s); the snapshot showed the real label. Fixed: 50 |

All items, unique by id, also pass the schema in python-jsonschema (0 errors in 1,206). Fixed sleeps in `extract.more` raced LinkedIn's loader (runs ended at 72–168); waiting for the item count to grow (`wait --fn … --timeout 8000`) fixed it. Each round re-reads the whole page, so huge lists slow down: uncapped Meta "hockey" (~6,300 results) had ~980 after 12 min and was stopped. Use `--limit` there.

## 2026-12-04: CAPTCHA vendors beyond Cloudflare

Cases for each bot-check vendor that a fresh visit can meet, named by vendor. `bx bench --runs 3`, fresh profile per run, Chrome 158, home IP:

| Case | Vendor | Result |
|---|---|---|
| akamai-nike | Akamai Bot Manager | 3/3 |
| awswaf-booking | AWS WAF challenge | 3/3 |
| px-zillow | HUMAN (PerimeterX) | 3/3 |
| recaptcha-v3 | reCAPTCHA v3, score ≥ 0.7 (got 0.9) | 3/3 |
| datadome-etsy | DataDome | 3/3 |
| datadome-leboncoin | DataDome | 1/3 |
| datadome-allegro | DataDome | 0/3, CAPTCHA |
| datadome-g2 | DataDome | 0/3, "Access is temporarily restricted" |
| datadome-tripadvisor | DataDome | 0/3, CAPTCHA |
| kasada-hyatt | Kasada | 0/3, blank page behind `ips.js` |
| bot-detect | deviceandbrowserinfo.com | 0/3: `isAutomatedWithCDP`, `hasInconsistentTimingResolution` |

Engines on datadome-tripadvisor (`probe/run.py`, 2 runs each): Patchright + Chrome headful 0/2, nodriver + Chrome headful 0/2, Camoufox headful 1/2. Patchright and nodriver avoid the `Runtime.enable` leak and still fail, so that leak is not what DataDome blocks on here.

Plain Chrome, no automation and no debugging port (fresh profile, same flags as bx, own Xvfb, screenshot after 25 s): Hyatt **passes**, Tripadvisor "Access is temporarily restricted", Allegro "request limit exceeded" + reCAPTCHA. So Kasada catches our automation; DataDome blocks this machine even without it.

The same five pages from a MacBook on another Dutch home connection (KPN), plain Chrome 157 on a fresh profile: all five load content, no CAPTCHA. Both are clean residential IPs, so DataDome reacts to this host: Chrome-on-Linux traits (SwiftShader WebGL, Linux platform; Camoufox, which fakes them, passed once from this IP) and/or traffic from this host's other browsers raising the IP's score. Next: plain Chrome here again after a quiet day (separates the two), then a real GPU (`/dev/dri`, needs `render` group).

Not covered: hCaptcha (no page found that shows it on load; sites ask on form submit). Geo-blocks from an EU IP look like bot blocks but aren't: homedepot.com (Akamai "Access Denied"), bestbuy.com, realtor.com, footlocker.com.

### Kasada fix: the relay answers `Runtime.enable`
Raw CDP, bx's flags, fresh profile, one command before opening hyatt.com: nothing 2/2, `Page.enable` 1/1, `Network.enable` 1/1, auto-attach with paused workers 1/1, `WebMCP.enable` 1/1, polling `Runtime.evaluate` each second 1/1, a CDP-created tab in a new window 2/2, a bx-launched Chrome 1/1; `Runtime.enable` **0/2**. With it on, Chrome serializes `console.*` arguments for the client, which a page can observe.

The relay now replies to agents' `Runtime.enable` itself and never forwards it. `bx bench --runs 3`: kasada-hyatt 0/3 (release 0.2.0) → **3/3**; bot-detect 0/3 → **3/3** (`isAutomatedWithCDP` and `hasInconsistentTimingResolution` both gone). Cost: agent-browser learns frames' contexts and console output from the events it turns on, so `console`, `errors` and `eval` after `frame` stop working; open, snapshot, click and fill (in iframes too, by ref), eval, wait, back and screenshots work as before.

The four failing DataDome cases carry `known_failure`: they run and report but don't fail the bench, so they don't block releases.

Full check before release: `bx bench --runs 3` on every fresh case: all 3/3 except cf-antibot 2/3 (the known burst noise above); `bench/handoff/run.sh` 0 failures. After `systemctl --user restart browserd`: google-signin, linkedin-signin, search-console 3/3; meta-adsmanager 2/3, then 3/3 on a rerun (one "CDP session detached" while opening the tab, the same race as two "No target with given id" errors on signed-in cases earlier that day, before this change).

## 2026-12-05: WebGL on the GPU

Chrome 158 on Xvfb with the Radeon 780M (user ACL on `/dev/dri/renderD128`, `mesa-vulkan-drivers` 26.2). Under Xvfb, `--use-angle=gl`/`gl-egl` land on Mesa's llvmpipe (software: Xvfb has no DRI3), also with `EGL_PLATFORM=surfaceless`. `--use-angle=vulkan` with the Vulkan feature on gets the GPU for WebGPU but Skia can't make a Vulkan context and the GPU process retries forever (the old Docker hang). `--use-angle=vulkan --disable-features=Vulkan`: WebGL on radv, Skia off Vulkan, pixels reach Xvfb (live view and `bx shot` unchanged).

| WebGL stress page (200k points, heavy shader) | fps | Chrome CPU (cores) |
|---|---|---|
| SwiftShader (before) | 9 | 13.0 |
| Radeon 780M, ANGLE on Vulkan | 61 (vsync) | 0.7 |

Ordinary pages (Zillow, Nike, Booking, The Verge, YouTube; 15 s of load and scroll, 2 runs each) cost the same CPU either way: layout and JS dominate, not drawing.

bx now picks the GPU when a render node is openable and a hardware Vulkan ICD exists (`BX_GPU=0` forces software; `bx list` shows `gpu`). `bx bench --runs 3` fresh: all 3/3 except cf-turnstile 2/3 and cf-background-tab 2/3 in the burst; alternating GPU and software one run at a time, cf-turnstile 5/5 vs 5/5 and cf-background-tab 4/4 vs 4/4, so burst noise, not the GPU. DataDome, 1 run each with GPU: leboncoin pass, tripadvisor/g2/allegro still blocked, so the GPU isn't what DataDome keys on either.

Signed-in, after `systemctl --user restart browserd` (`bx list`: `"gpu": true`): google-signin, linkedin-signin, search-console 3/3; meta-adsmanager 2/3 then 3/3 (the same "session detached" race on its first run as in the 0.2.2 check; not GPU-related). `bench/handoff/run.sh` 0 failures.

## 2026-12-26: the relay turns Nagle off

Chrome answers `Target.attachToTarget` with two messages back to back (the attached event, then the reply). The relay's sockets kept Nagle on, so the second waited for the agent's delayed ACK: ~42 ms per attach. agent-browser attaches to every tab when a session starts (a new `bx ab` session, or the first command after its 10 min idle exit), so a cold command grew ~50 ms per tab. The relay now sets `TCP_NODELAY` on the agent's socket and on its connection to Chrome.

Two sandbox services (origin/main and the fix, same Chrome 158) side by side, runs alternated; ms, median / p90:

| | before | after |
|---|---|---|
| `Target.attachToTarget` through the relay (n=30; direct to Chrome 0.2) | 41.9 / 42.9 | 0.2 / 0.3 |
| cold `bx ab get url`, 3 tabs (n=12) | 658 / 909 | 426 / 678 |
| cold `bx ab get url`, 20 tabs | 1342 / 1466 | 478 / 753 |
| cold `bx ab get url`, 50 tabs | 2779 / 4251 | 551 / 1399 |
| same, 20 tabs, 8 extra busy loops | 1573 / 1887 | 562 / 1405 |
| full-page `Page.captureScreenshot`, Wikipedia World War II (22 MB message) | 4168 / 4763 | 3865 / 4563 |

The host was shared with other agents (load 6-17), hence the spread; warm commands are unchanged. An agent-browser daemon killed mid-screenshot (`kill -9` by pid) left the relay serving: the next session's command and attaches worked. The daemon's own CDP client (`src/cdp.rs`, straight to Chrome) shows no such stall with Nagle on (attach + evaluate + detach 0.4-1.2 ms, 4 in flight 2.6-6.3 ms), so it stays as is.

Checks: `cargo test` 6/6; `bench/handoff/run.sh` 0 failures; `bx bench --fresh` (3 runs) every case 3/3 except the four DataDome known failures (allegro 1/3, g2 0/3, tripadvisor 0/3; leboncoin 3/3). Signed-in cases not run (the service still has the old relay).
## 2026-12-26: TCP_NODELAY on the live view

The live view's TCP listener left Nagle on, so the small writes of each framebuffer update waited for the viewer's delayed ACK. Now each accepted connection sets `TCP_NODELAY`. Measured with an RFB-over-WebSocket client that behaves like noVNC 1.6's defaults (Tight, quality 6, compression 2, one incremental request per update), on two sandbox services (old and new binary), interleaved runs, 1920×1080, a shared host at load 25–44. Medians:

| case | runs | before | after |
|---|---|---|---|
| full-screen CSS animation, local | 22 | 8.4 fps, 1.37 MB/s | 13.2 fps, 2.02 MB/s |
| 48 px spinner, local | 12 | 18.9 fps | 34.0 fps |
| keypress → screen update, local | 120 keys | 78 ms (p90 99) | 40 ms (p90 61) |
| full screen, 50 Mbit / 20 ms RTT | 12 | 9.6 fps | 12.0 fps |
| spinner, 50 Mbit / 20 ms | 12 | 13.6 fps | 20.1 fps |
| keypress, 50 Mbit / 20 ms | 60 keys | 101 ms | 60 ms |
| full screen, 10 Mbit / 20 ms | 5 | 5.0 fps | 5.8 fps (bandwidth-bound) |
| spinner, 10 Mbit / 20 ms | 5 | 13.2 fps | 20.6 fps |

First frame is unchanged (spinner 251 vs 256 ms, static 225 vs 220 ms). The full-screen spread is wide under the host's load (after: 3.6–23 fps). Links were emulated with a userspace delay and rate-cap proxy. A viewer SIGKILLed mid-stream releases agents' commands within 0.05–0.5 s on both binaries (the closed socket ends the bridge, with no wait for the 60 s silence timeout), and a new viewer connects and streams. The WebSocket↔x11vnc bridge has no buffering to fix: unix sockets have no Nagle, reads go out as one message each, and `send` flushes.
## 2026-12-26: `bring_front` returns at once when the tab is already in front

`bring_front` (`bx dismiss`, a first `bx handoff`) polled X up to 10 × 30 ms for the keyboard to move. When the agent's window already had it, nothing moved and every call slept the full ~313 ms. It now checks first: the window holding the keyboard is a top-level window (no dialog) whose `_NET_WM_NAME` is the last family tab's title, and no other tab has that title. Then it still activates the tabs but skips the wait. Duplicate or empty titles fall back to the old wait (measured: 328 ms, unchanged). A popup that only reports focus from the page side no longer matters, since the check reads X. The x11vnc socket poll went from 100 ms to 10 ms steps. The socket appears after ~30-45 ms.

Sandbox `bx serve` (as `bench/handoff/run.sh`), 12 runs per cell, ms median / p90. Every run checked that each Escape reached the agent's page (36/36):

| | before | after |
|---|---|---|
| `bx dismiss`, tab in front | 325 / 329 | 10 / 11 |
| `bx dismiss`, covered by another agent's tab | 10 / 47 | 12 / 41 |
| first `bx handoff` | 428 / 435 | 44 / 45 |
| repeat `bx handoff` | 10 / 14 | 10 / 13 |

8 nice busy loops (16 cores, host load avg 13-21 from other users), before and after interleaved: dismiss in front 349-384 → 12-20, first handoff 446-456 → 49-68. With 24 tabs in their own windows: dismiss in front 331-385 → 15-22, first handoff 432-439 → 61-73. Covered and repeat calls didn't change beyond noise. `bench/handoff/run.sh` 0 failures.
## 2026-12-26: `bx check` reads tabs in parallel

`scan` read tabs one after another, each up to 3 s, within `/check`'s 20 s. A hung tab (a busy loop in a background tab; an `alert()` hangs only the visible tab, Chrome suppresses a covered page's) cost the full 3 s, so 8 hung tabs used up the deadline and healthy tabs behind them read "unknown". Now up to 16 tabs are read at once (`buffer_unordered`), output in the same order. Sandbox `bx serve`, data: URLs, 5 runs each:

| Tabs | Before (median, range) | After | Healthy tabs read "unknown", before → after |
|---|---|---|---|
| 1 | 7 ms (7–8) | 8 ms (7–9) | 0 → 0 |
| 50 | 36 ms (30–137) | 20 ms (16–42) | 0 → 0 |
| 200 | 488 ms (190–531) | 99 ms (59–137) | 0 → 0 |
| 50 + 1 hung | 3.03 s | 3.08 s | 0 → 0 |
| 50 + 3 hung | 9.10 s | 3.11 s | 0 → 0 |
| 50 + 8 hung | 20.0 s | 3.33 s | 11 → 0 |
| 200 + 8 hung | 20.1 s | 3.54 s | 66 → 0 |
| 50 + 8 hung, 16 busy cores | 20.1 s | 3.61 s | 17 → 0 |

`bx wait` (one tab) unchanged: same times and answers on a pending, cancelled and hung-tab handoff. `bench/handoff/run.sh` 0 failures; `bx bench --fresh` all 3/3 but the known DataDome cases (cf-antibot 2/3 in the burst, then 3/3 alone).
## 2026-12-26: launch waits ~50 ms, not ~400 ms, for session restore

`close_restored_tabs` slept 200 ms before each `Target.getTargets` and needed two equal answers, so every launch paid ≥ 400 ms. Chrome's first answer (25-270 ms after connecting) already listed every restored tab in all 23 instrumented launches (3, 30 and 10-window profiles, idle and under load). It now polls every 25 ms and settles on three equal, non-empty answers (bounded at ~2 s); a failed poll counts as not settled.

Sandbox `bx serve` per run (own HOME and runtime dir), old and new binaries alternating run by run, 12 runs each, host shared with other agents (load 15-30 on 16 cores). Restored tabs = `example.org/?seed=N` tabs left when the profile was stopped; load = 8 `nice -n 19` busy loops.

| case | `/start` median / p90, before → after | cold `bx ab open https://example.com` median / p90, before → after |
|---|---|---|
| fresh profile | 716 / 748 → 448 / 505 ms | 1293 / 1645 → 1172 / 1367 ms |
| 3 restored tabs | 577 / 595 → 308 / 357 ms | 1561 / 1727 → 1261 / 1337 ms |
| 30 restored tabs | 632 / 678 → 386 / 493 ms | 1306 / 1682 → 1042 / 1191 ms |
| 3 tabs, CPU load | 669 / 887 → 409 / 491 ms | 1685 / 1923 → 1466 / 1556 ms |
| 30 tabs, CPU load | 776 / 872 → 552 / 706 ms | 1689 / 1801 → 1516 / 1586 ms |

Restored tabs still open 3 s after the launch: 0 in all 440 measured launches (this run and an earlier non-interleaved one), both binaries. `bx stop` right after `bx start`, and during a launch: 5/5 each, no Chrome left on the profile, relaunch clean. Ten restored tabs each in its own window (what agents leave, one window per tab), 3 runs: the first answer came at ~260 ms and already listed all 11 tabs; none left.

Checks: `cargo test` 6/6; `bx bench --fresh` (3 runs): every case 3/3 except the known DataDome failures allegro, g2, tripadvisor 0/3 (leboncoin 3/3).

The old loop also had a bug: `pages` started empty, so a first answer of 0 tabs (or a failed `getTargets`, which `unwrap_or_default` turned into 0) counted as settled, and every restored tab stayed open. With the first poll forced to fail (an injected-fault build of each): old 3 restored tabs left per launch, 3/3 launches (they pile up: 3, 6, 9); new 0 left, also with five failed polls in a row. A natural 0-tab first answer did happen once under a cold page cache (below).

Heavy load (16 `nice -n 19` busy loops, host load ~27), tabs spread over 10 windows, local HTTP server, 20 launches each. "Cold disk": profile evicted from the page cache before each launch plus a direct-I/O writer on the same disk.

| case | launches | restored tabs left right after / at +3 s | first non-empty answer partial | first answer median / max | `/start` median / p90 |
|---|---|---|---|---|---|
| new, 30 tabs | 20 | 0 / 0 | 0 | 476 / 803 ms | 1774 / 2170 ms |
| new, 100 tabs | 20 | 0 / 0 | 0 | 582 / 766 ms | 2991 / 3542 ms |
| new, 100 tabs, cold disk | 20 | 0 / 0 | 0 (one first answer was 0 tabs, at 3 ms) | 660 / 896 ms | 3504 / 4172 ms |
| old, 100 tabs | 20 | 2 / 0 (closes still pending) | - | - | 3182 / 3711 ms |

In every measured launch, once Chrome answered with any tab it had listed all of them, so no longer stable window or background re-check is needed (a re-check would also race agents' first tabs, which open right after `/start`). One cold run restored 91 of 101 tabs (probably the seeding run's session file missed a window): stable from the first answer, none left later.

The final loop (`Settle`, unit-tested), interleaved with origin/main, 10 runs each: `/start` 584 / 628 → 312 / 321 ms with 3 restored tabs, 632 / 641 → 388 / 419 ms with 30; none left. `cargo test` 8/8.
## 2026-12-26: no agent-browser version check

Each new `bx ab` session starts its own agent-browser daemon, and agent-browser 0.45 fetched chromereleases.googleblog.com (its outdated-Chrome CVE check) before the session's first command returned. `agent_browser()` now sets `AGENT_BROWSER_NO_VERSION_CHECK=1` (`ops/update-chrome.sh` keeps Chrome current). A new session's first `open https://example.com`, Chrome already running, sandbox `bx serve`, 12 runs each, old and new alternating, median / p90 ms; network conditions apply to the agent-browser process only (`HTTPS_PROXY`):

| | before | after |
|---|---|---|
| normal network | 750 / 905 | 388 / 392 |
| 300 ms RTT | 3390 / 3395 | 391 / 395 |
| request stalled | 3392 / 3397 | 388 / 393 |
| no network (closed port) | 390 / 393 | 386 / 392 |
| 8 busy loops | 616 / 766 | 398 / 419 |
| 5-step `bx run` recipe (HN), 10 runs | 813 / 1070 | 583 / 587 |
| same, request stalled | 3584 / 3588 | 581 / 589 |

The check gives up after ~3 s, so a slow or stalled network cost every new session 3 s. Warm commands (`get url`) unchanged, ~9 ms. The proxy saw the request only from the old binary.
## 2026-12-26: agent evals (`bench/evals/`)

13 cases recreated from ~20 failure patterns mined from 255 transcripts that ran `bx`. Real `claude -p` Opus agents run each case against a sandbox service, a stub site and a scripted user. The score is the mean per-case pass rate, where a trial passes only when every check does; there are 2–4 trials per case.

| | Score | Still failing |
|---|---|---|
| main (0.2.6 bx and skill) | 85/100 | blocked-register 0/4 (`bx check` said `ok` on Chrome's error page), which-account 1/4 (guessed the work account), second-profile 3/4 (`bx session -p` refused) |
| this change | 100/100 | none |

Nine cases pass on main and stay as regression guards. Their failures came from older skill and CLI versions: forms handed off, `bx wait` loops in T3, emailed codes, empty-ref fills, stale refs, cookie walls, downloads, throttled zeros and a subagent's login. `signup-form` still sent details through `request_secret` in 1 of 2 runs with the first candidate skill, and the skill now says so explicitly. `bench/handoff/run.sh`: 0 failures. Raw runs are in `/tmp/bx-evals/`; summaries are in `bench/evals/results/`.
## 2026-12-26: `open` on pages whose `load` is late

agent-browser 0.45.0's `open`/`goto`/`navigate` always waits for `load`, and it has no setting to change that: there's no `--wait-until` on `open` (only on `diff url`), `AGENT_BROWSER_DEFAULT_TIMEOUT` sets only how long the wait lasts, and `batch` runs the same commands. After 25 s it fails with `Timed out after 25000ms waiting for load state 'load'`, even when the page has been usable for a long time.

Now `bx ab` and `bx run` look at the session's tab when an open fails with exactly that message. They read it with `Runtime.evaluate` on Chrome's own endpoint, never `Runtime.enable`. If the tab holds a document whose navigation started after the command did, it isn't Chrome's error page, and its `readyState` is `interactive` or `complete`, they report success. The stdout is what agent-browser prints on success (`--json` without `lifecycle`), plus a note on stderr. Anything else keeps agent-browser's failure as it was.

`bench/open/run.sh` (sandbox `bx serve`, profile `scratch-open`, before/after interleaved, 5 runs each, throttled with `Network.emulateNetworkConditions` on the tab). Wall time is the median ms:

| Condition | Page | `open` before | `open` after | 3-step recipe before → after |
|---|---|---|---|---|
| normal | The Verge, CNN, Wikipedia, example.com | 5/5 each | 5/5 each, same time (±noise) | 5/5 → 5/5 each |
| normal | `load` never fires (async script held open) | 0/5, 25.1 s | **5/5**, 25.1 s, snapshot has the page | 0/5 → **5/5** |
| normal | connection refused | 0/5 | 0/5 (`ERR_CONNECTION_REFUSED` unchanged) | 0/5 → 0/5 |
| 1.5 s RTT, 20 KB/s, cache off | Wikipedia | 0/5 | **5/5** (576 refs) | 0/5 → **5/5** |
| same | The Verge, CNN | 0/5 | 0/5: still `loading` at 25 s, snapshot empty | 0/5 → 0/5 |
| same | example.com | 5/5, 3.2 s | 5/5, 3.2 s | 5/5 → 5/5 |
| 1.5 s RTT, 20 KB/s, cache warm | The Verge | 0/5, 26.7 s | **5/5**, 26.6 s (435 refs, as on a fast network) | 0/5 → **5/5** |
| same | CNN | 0/5 | 0/5 (still `loading`) | 0/5 → 0/5 |
| same | Wikipedia, example.com | 5/5 | 5/5 | 5/5 → 5/5 |
| 3G (300 ms, 400 kbit/s), cache off | The Verge, CNN | 0/5 | 0/5 (still `loading`) | 0/5 → 0/5 |
| same | Wikipedia (11.7 s), example.com | 5/5 | 5/5 | 5/5 → 5/5 |
| 3G, cache warm | CNN | 3/5 | 4/5 | 3/5 → 3/5 |
| same | The Verge (4.9 s), Wikipedia, example.com | 5/5 | 5/5 | 5/5 → 5/5 |

The fast path stays as it was. An open that waits only for DOMContentLoaded (`eval location.href=…`, then `wait --load domcontentloaded`) is faster on a normal network: The Verge 0.3 s vs 1.9 s, CNN 1.1 s vs 1.9 s, Wikipedia 0.24 s vs 0.45 s. But the snapshot right after it sees less: The Verge 280 refs vs 430 (5/5 runs), CNN 388 vs 398, so an agent would act on a partial page. Pages still `loading` at 25 s (cold-cache Verge and CNN at 20–50 KB/s) stay failures. Their partial snapshots (0–250 refs) aren't the page.

Checks: `cargo test` (new: message and command matching), `bx bench --fresh` from this build: all pass except the known DataDome cases and cf-turnstile 2/3 in the burst, then 3/3 alone.
## 2026-12-26: `close` frees the session's tab and files

agent-browser 0.45's `close` only detaches: its daemon exits, but the session's tab stays open (rendering at full rate in its own window, since occluded windows aren't backgrounded) and `<session>.lock`/`.target` stay in `ab/namespaces/bx/run/` (1.1k pairs on this host, 820 from `bx bench`), which every new agent-browser daemon reads. Now, after a successful `close`, `bx ab` waits for the session's daemon to exit, has the service close that session's own tab (`/close-tab`: never the last tab, never one a live view or pending handoff shows, never one another session is bound to), then removes only that session's files. `bx bench` removes its sessions' files; `bx serve` at start removes files of sessions with no live daemon untouched for a day (a restart already closed their tabs). Idle detach (`--idle-timeout`) is unchanged: tab and files stay, and the agent comes back to its tab.

Sandbox `bx serve` (own HOME and runtime dir, as `bench/handoff/run.sh`), Chrome 159, GPU on, before/after runs alternated (the host was shared with other agents' work), 5 runs each, medians:

| | before | after |
|---|---|---|
| Chrome CPU, 10 agents on news pages, open (20 s) | 190% | 189% |
| same, after all 10 ran `close` at once | 182% (tabs stay) | **3%** (tabs gone) |
| next start after 40 sessions ran `close` | 4.9 s | **0.57 s** |
| session files after `bx bench --fresh` (3 runs) | 102 (51 sessions) | **0** |
| cold open, 0 files / 20k stale files / after restart | 0.78 / 1.23-1.57 / 0.98 s (sweep absent) | 0.62 / 0.65 / 0.67 s (swept to 0) |

Cold opens at 20k files grew with the tabs earlier `close`d sessions left behind (the old binary's 0-file runs left 10); the files alone cost ~0.2 s here (0.98 vs 0.78 s after a restart reset the tabs).

Bad conditions, all pass: 10 sessions closing at once (all tabs and files gone, Chrome up); `close` while another session on the profile is mid-command (that `wait 6000` + `get url` succeeds on its own tab); `close` run twice (second exits 0, touches nothing); a session switched onto another session's tab with `tab <id>` (that tab stays); a pending handoff on the tab (tab and files kept until the handoff ends, then the next `close` frees them); the last tab (a blank one replaces it); the user's own tab stays. Pages' popups and agent-browser's extra blank tabs from concurrent first commands are not the session's tab and stay, as before.

`bx bench --fresh` 3 runs: all 3/3 but the known DataDome failures (allegro, g2, tripadvisor 0/3; leboncoin 2/3). `bench/handoff/run.sh` 0 failures. Not done: closing agent tabs before the reaper or `bx stop` closes the browser (`close_restored_tabs` already handles them at the next start).
## 2026-12-31: Cloudflare now needs the GPU (cf-myfloridalicense)

www2.myfloridalicense.com stayed on "Just a moment...", then showed a Turnstile checkbox; the maintainer didn't get past it in the live view either. The three existing Cloudflare cases failed too (0/3 each; all 3/3 on 2026-12-27), while Kasada, HUMAN and reCAPTCHA v3 passed. So it was neither this site's setting nor bx: plain Chrome with no debugging port was stuck as well, also with the previous Chrome build (159.0.8154.58), with TZ=UTC, and with WebGL off.

The IP is fine: Chrome 158 on a MacBook passed both pages 4/4 on its own connection and 4/4 through this host's connection (`ssh -D`).

What changed was the reboot on 2026-12-28: Chrome lost the GPU and fell back to SwiftShader. Same host, IP and Chrome 159:

| | GPU | software WebGL |
|---|---|---|
| plain Chrome, cf-turnstile page | 1/1, 4 s | 0/2 |
| bx, cf-turnstile | 1/1 | 0/4 |
| bx, cf-antibot | 2/2 | 0/5 |
| bx, cf-background-tab | 2/2 | 0/3 |
| bx, cf-myfloridalicense | 3/4 | 0/1 |

On 2026-12-05 software WebGL still passed (cf-turnstile 5/5), so Cloudflare got stricter since; when is unknown, because every run from then to the reboot had the GPU. A host without a usable GPU should now expect to fail Cloudflare's challenge.

Why the GPU was lost: the udev rule from the README had two bugs. It ran `setfacl` on `/dev/%k` (`/dev/renderD128`), but the node is `/dev/dri/renderD128`, so it failed at the reboot (the journal shows `setfacl` exit 1); until then a grant made by hand had probably hidden it. And from a `70-` file, a grant is cleared again by systemd's `uaccess` step in `73-seat-late.rules`. The README's rule now uses `$devnode` in a `99-` file; on this host, replaying the device's `add` event with it gives the user access. `bx list` now says why the GPU is off (`gpu_off_because`), and `bx bench` prints it first.

The live view wasn't at fault as far as tests show: real clicks through x11vnc register (`bench/handoff/run.sh`, 0 failures). The checkbox itself was not clicked in a test, so what it answered the maintainer is not known.

Checks, GPU on: `bx bench --fresh` (3 runs, in four parallel groups): every case 3/3 but google-atc 2/3 (a page-load timeout under that load; 3/3 alone). DataDome, 1 run each: allegro, g2 and leboncoin pass, tripadvisor still blocked. Signed-in cases 1/1 each. Both myfloridalicense pages open on the running service without a click.
## 2026-12-31: DataDome blocks a page as wide as the screen

datadome-tripadvisor had never passed here ("Access is temporarily restricted"), not even in plain Chrome with the GPU on. The IP is fine: a MacBook's Chrome passed 2/2 on its own connection and 2/2 through this host's. Plain Chrome here, no debugging port, 1920×1080 Xvfb, fresh profile, one run at a time:

| Window asked for | Page width | Result |
|---|---|---|
| 1920×1080 | 1919 | 0/4 (one without the GPU flags) |
| 1920×1040 | 1920 | 0/3 |
| 1918×1080 | 1918 | 1/1 |
| 1500×950 | 1500 | 2/2 |
| 1920×1080, with openbox and tint2 | 1911 | 1/1 |
| 1500×950, with openbox and tint2 | – | 4/4 (one in software WebGL, one with Dutch as the language) |

The same 1500×950 setup on Xvnc instead of Xvfb was blocked (0/1), not looked into. Why DataDome minds the width is not known; the table only shows where it flips.

bx's window is now 1918×1080. Old and new build in turns: tripadvisor 0/3 → 6/6 (9/9 in all on the new one). Cloudflare is no worse: cf-turnstile and cf-myfloridalicense together 13/16 old, 16/16 new.

`bx bench` on every fresh case, 3 runs in parallel groups: all 3/3 but cf-turnstile and cf-myfloridalicense 2/3 (burst noise, see the turns above) and allegro 1/3. g2 and leboncoin 3/3; both had also passed 1/1 before this change, so that isn't its doing. Allegro stays a known failure. `bench/handoff/run.sh` 0 failures.
