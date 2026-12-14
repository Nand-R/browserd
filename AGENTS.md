# Agent instructions: browserd

Read README.md first. Rust (edition 2024, `~/.cargo/bin`), one binary `bx`.

## The fix loop (a site blocks us)
1. Add `sites/<name>.toml` with the URL and a positive pass check (`pass` regex on visible text, or `pass_js`). Optional `profile = "default"` for a check that needs the maintainer's sign-in (runs in a tab of the service's browser; run those rarely, read-only). `background = true` runs it in a background tab.
2. `bx bench <name>` must reproduce the failure through the real launch path. To look at it, use a profile of your own (`scratch-<session>`, so a parallel agent's stop never closes yours): `bx ab -p scratch-<session> -s <session> -- open <url>`, then `bx handoff -p scratch-<session> -s <session>`; after, `bx stop -p scratch-<session> && rm -rf ~/.local/share/browserd/profiles/scratch-<session>` (one per session adds up).
3. Fix in `src/browser.rs` (flags, env, prefs, detector). Use `bench/probe/` only to compare engines on the one failing site; never run probes against signed-in profiles.
4. `cargo install --path . --root ~/.local`, then `bx bench --fresh` (3 runs) must pass: fresh cases launch from the new binary. Signed-in cases run in the service, which still has the old code: restart it (`systemctl --user restart browserd`, only when `bx list` shows no handoff and every profile idle over 10 minutes, or all recent use was yours: it closes every agent's browser), then `bx bench` (all cases) must pass. Note the finding in bench/RESULTS.md and commit case + fix.

Changing handoffs, the live view or the relay's live-view rule (src/daemon.rs, src/relay.rs, assets/live.html): `bench/handoff/run.sh` (it builds first) must pass (real keypresses through x11vnc plus other agents' tabs, on a sandbox service).

For an approved local update of the running service, use `ops/install-local.sh` after testing. A release or `cargo install` alone leaves the old service and live page running.

## Rules
- Launch decides detection: keep headful, no `--enable-automation`, `AutomationControlled` disabled, `TZ` matching the exit IP, and agents' `Runtime.enable` answered by the relay, never sent to Chrome. Change any of these only with a bench result.
- Never kill Chrome with a signal while it holds a profile; use `bx stop` (graceful `Browser.close` flushes cookies). Kill processes by pid, never `pkill -f`.
- No paid proxies without the maintainer's OK.
- Never print or commit secrets, profiles or screenshots of signed-in pages.
- Don't break other browser services on the host.

## Releasing
Users install and update from GitHub releases (`install.sh`, `bx update`). To publish: bump `version` in Cargo.toml, commit, then `git tag v<version> && git push origin v<version>`; `.github/workflows/release.yml` builds and attaches the binary and `install.sh`. Release only from a commit whose harness and bench pass. A change to `install.sh` or `ops/` needs a release before users get it.
