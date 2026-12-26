//! bx: persistent, signed-in browsers on riz-server for any agent, with a live view
//! for the human checks only Nand can do. See README.md and skill/browser/SKILL.md.

mod bench;
mod browser;
mod cdp;
mod daemon;
mod download;
mod recipe;
mod relay;
mod secrets;
mod sessions;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Parser)]
#[command(name = "bx", version, about = "Signed-in browsers for agents. Drive them with `bx ab -s <session> -- <agent-browser args>`.")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the service (systemd does this: `systemctl --user status browserd`).
    Serve,
    /// Print a fresh session name for `bx ab -s`. Get one per agent task and reuse it. A name works
    /// with every profile, so `-p` here changes nothing (accepted, since agents pass it everywhere).
    Session(P),
    /// Run agent-browser on the profile's browser (started if needed) in the session's own tab.
    /// Example: `bx ab -s web-1a2b3c -- open https://example.com`.
    Ab {
        #[command(flatten)]
        p: P,
        /// Your session name (from `bx session`).
        #[arg(short, long)]
        session: String,
        /// agent-browser arguments.
        #[arg(last = true, required = true)]
        args: Vec<String>,
    },
    /// Replay a saved recipe in your session's tab and print its typed results as JSON; with no
    /// name, list the saved recipes. A step that no longer matches the page fails at that step.
    Run {
        /// Recipe name (a file in ~/.local/share/browserd/recipes) or a path to one.
        name: Option<String>,
        #[command(flatten)]
        p: P,
        /// Your session name (from `bx session`).
        #[arg(short, long)]
        session: Option<String>,
        /// A param's value, `key=value` (repeatable); others keep the recipe's defaults.
        #[arg(long = "param")]
        params: Vec<String>,
        /// Stop once this many items are collected.
        #[arg(long)]
        limit: Option<std::num::NonZeroUsize>,
    },
    /// Start the profile's browser if needed; print its CDP endpoint as JSON.
    Start(P),
    /// Start if needed and print only the CDP port (stable per profile).
    Port(P),
    /// Your tab's state (with -s), or every tab's: ok, challenge (human check) or blocked.
    Check {
        #[command(flatten)]
        p: P,
        /// Your session: only its tab.
        #[arg(short, long)]
        session: Option<String>,
    },
    /// Open a live-view link for Nand (login, 2FA, human check). Prints the URL.
    Handoff {
        #[command(flatten)]
        p: P,
        /// What Nand should do, shown on the page.
        #[arg(long, default_value = "")]
        reason: String,
        /// Your session (from `bx session`): its tab is brought to the front for Nand.
        #[arg(short, long)]
        session: Option<String>,
        /// Or your tab's URL, if no other tab shows the same page.
        #[arg(long)]
        url: Option<String>,
        /// Cancel your handoff instead (needs --id).
        #[arg(long, requires = "id")]
        cancel: bool,
        /// With --cancel: the handoff id `bx handoff` printed.
        #[arg(long)]
        id: Option<String>,
    },
    /// Wait for your handoff to end: done, expired, cancelled or none. Repeat while "pending".
    Wait {
        #[command(flatten)]
        p: P,
        /// The id `bx handoff` printed.
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value_t = 100)]
        timeout: u64,
    },
    /// Close a dialog of Chrome's own over your tab (passkey / security key prompt): presses Escape
    /// in its window, which `bx ab -- press` can't reach. The page sees it as cancelled.
    Dismiss {
        #[command(flatten)]
        p: P,
        /// Your session (from `bx session`).
        #[arg(short, long)]
        session: String,
    },
    /// Close the profile's browser (the profile stays on disk). Other agents may be using it.
    Stop(P),
    /// Running browsers and known profiles.
    List,
    /// Run site cases from sites/*.toml (all, or the named ones). Exits 1 if any run fails.
    Bench {
        names: Vec<String>,
        #[arg(long, default_value_t = 3)]
        runs: u32,
        /// Skip cases that need a signed-in profile.
        #[arg(long)]
        fresh: bool,
        /// Print the case names that would run, and run nothing.
        #[arg(long)]
        list: bool,
    },
    /// Stored logins.
    #[command(subcommand)]
    Secret(SecretCmd),
    /// Install the latest release (only while no browser is open: it restarts the service).
    Update,
    /// Current 2FA code for a stored login with a `totp` field.
    Totp {
        name: String,
        /// Instead, check a code from Nand's phone (a request_secret file) against the stored key:
        /// prints {"match": true|false}.
        #[arg(long)]
        check: Option<String>,
    },
    /// Screenshot of your tab as PNG, also when it's in the background (agent-browser's
    /// `screenshot` times out there). Never share screenshots of signed-in pages.
    Shot {
        #[command(flatten)]
        p: P,
        #[arg(short, long)]
        session: String,
        /// Where to write the PNG.
        path: String,
    },
}

#[derive(clap::Args)]
struct P {
    /// Profile (one signed-in identity). Use `default` unless you need a second account.
    #[arg(short, long, default_value = "default")]
    profile: String,
}

#[derive(Subcommand)]
enum SecretCmd {
    /// Store one field (username, password, totp, …) from a file, e.g. a request_secret file.
    Set {
        name: String,
        field: String,
        #[arg(long)]
        file: String,
    },
    /// Print one field.
    Get { name: String, field: String },
    /// Names and field names (no values).
    List,
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        // stderr, so `$(bx …)` never substitutes an error into a page or a command.
        eprintln!("bx: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let out = match Cli::parse().cmd {
        Cmd::Serve => return daemon::serve().await,
        Cmd::Session(_) => {
            let mut b = [0u8; 4];
            getrandom::fill(&mut b)?;
            println!("web-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>());
            return Ok(());
        }
        Cmd::Ab { p, session, args } => {
            use std::io::Write;
            refuse_owned(&args)?;
            refuse_empty_ref(&args)?;
            // agent-browser refuses `download` over --cdp; bx saves the file itself.
            if let Some(d) = download::parse(&args)? {
                download::run(&p.profile, &session, d).await?
            } else {
                let base = ab_base(&p.profile, &session).await?;
                let started = now_ms();
                let mut out = run_ab(&[base.clone(), args.clone()].concat()).await.context("agent-browser did not run")?;
                if !out.status.success() && is_tab_gone(&String::from_utf8_lossy(&[out.stdout.as_slice(), &out.stderr].concat())) {
                    // `open` replaces the page anyway, so a new tab loses nothing. Anything else may depend on
                    // that tab's state (a popup it had switched to), so the agent decides, told in bx's words.
                    if let Some((retry, url)) = reopen_in_new_tab(&args) {
                        eprintln!("bx: your session's tab was gone (closed, or the browser restarted); opened {url} in a new tab");
                        out = run_ab(&[base, retry].concat()).await.context("agent-browser did not run")?;
                    }
                }
                touch(&p.profile, &session).await; // a long command (a `wait`) ends later than it began
                if let Some(json) = open_load_timeout(&args, &out)
                    && let Some(page) = still_loading(&p.profile, &session, started).await
                {
                    if json {
                        // agent-browser's key order (json! sorts keys); its `lifecycle` is left out.
                        println!(r#"{{"success":true,"data":{},"error":null}}"#, json!({ "targetId": page.target, "title": page.title, "url": page.url }));
                    } else {
                        println!("✓ {}\n  {}", page.title, page.url);
                    }
                    eprintln!("{STILL_LOADING}");
                    return Ok(());
                }
                let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                let fix = |t: &str| in_bx_terms(t, &p.profile, &session);
                std::io::stdout().write_all(fix(&stdout).as_bytes())?;
                std::io::stderr().write_all(fix(&stderr).as_bytes())?;
                if !out.status.success() {
                    for h in hints(&format!("{stdout}{stderr}")) {
                        eprintln!("bx: {h}");
                    }
                }
                if out.status.success() && closes(&args) {
                    end_session(&p.profile, &session).await;
                }
                if let Some(hint) = sleep_hint(&p.profile, &session) {
                    eprintln!("{hint}");
                }
                std::process::exit(out.status.code().unwrap_or(1));
            }
        }
        Cmd::Run { name: None, .. } => recipe::list()?,
        Cmd::Run { name: Some(name), p, session, params, limit } => {
            let session = session.context("name your session: `bx run <recipe> -s <session>`")?;
            recipe::run(&name, &p.profile, &session, &params, limit).await?
        }
        Cmd::Start(p) => call("POST", "/start", json!({ "profile": p.profile })).await?,
        Cmd::Port(p) => {
            let v = call("POST", "/start", json!({ "profile": p.profile })).await?;
            println!("{}", v["port"]);
            return Ok(());
        }
        Cmd::Check { p, session } => {
            let target = match &session {
                Some(s) => Some(session_tab(&p.profile, s).await?),
                None => None,
            };
            call("POST", "/check", json!({ "profile": p.profile, "target": target })).await?
        }
        Cmd::Handoff { p, reason, session, url, cancel, id } => {
            if !cancel && session.is_none() && url.is_none() {
                bail!("name your tab: `bx handoff -s <session>` (or --url)");
            }
            let target = match (&session, cancel) {
                (Some(s), false) => Some(session_tab(&p.profile, s).await?),
                _ => None,
            };
            let mut v = call("POST", "/handoff", json!({ "profile": p.profile, "reason": reason, "url": url, "target": target, "cancel": cancel, "id": id })).await?;
            if let (false, Some(id)) = (cancel, v["id"].as_str().map(String::from)) {
                t3_next(&mut v, &p.profile, &id);
            }
            v
        }
        Cmd::Wait { p, id, timeout } => {
            let mut v = call("POST", "/wait", json!({ "profile": p.profile, "id": id, "timeout": timeout })).await?;
            if let (true, Some(id)) = (v["handoff"] == "pending", &id) {
                t3_next(&mut v, &p.profile, id);
            }
            v
        }
        Cmd::Dismiss { p, session } => {
            let target = session_tab(&p.profile, &session).await?;
            call("POST", "/dismiss", json!({ "profile": p.profile, "target": target })).await?
        }
        Cmd::Stop(p) => call("POST", "/stop", json!({ "profile": p.profile })).await?,
        Cmd::List => {
            let mut list = call("GET", "/list", json!({})).await?;
            let versions = &mut list["versions"];
            versions["client"] = json!(env!("CARGO_PKG_VERSION"));
            if versions["service"].is_null() {
                versions["service"] = json!("unknown");
            }
            if versions["service"] != versions["client"] {
                versions["next"] = json!(RESTART);
            }
            list
        }
        Cmd::Bench { names, runs, fresh, list } => {
            let ok = bench::run(names, runs, fresh, list).await?;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Cmd::Secret(SecretCmd::Set { name, field, file }) => {
            secrets::set(&name, &field, &file)?;
            json!({ "stored": format!("{name}.{field}") })
        }
        Cmd::Secret(SecretCmd::Get { name, field }) => {
            println!("{}", secrets::get(&name, &field)?);
            return Ok(());
        }
        Cmd::Secret(SecretCmd::List) => json!(secrets::list()?),
        Cmd::Shot { p, session, path } => {
            use base64::Engine;
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            // Owner-only and never over an existing file: it may show a signed-in page. Created
            // first, so a taken path fails at once instead of after the capture.
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).with_context(|| format!("cannot create {path} (it must not exist yet)"))?;
            let png = async {
                let target = session_tab(&p.profile, &session).await?;
                let v = call("POST", "/start", json!({ "profile": p.profile })).await?;
                let cdp = cdp::Cdp::connect(v["ws"].as_str().context("no ws url")?).await?;
                let a = cdp.call("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None).await?;
                let sid = a["sessionId"].as_str().context("no session id")?.to_string();
                let shot = cdp.call("Page.captureScreenshot", json!({ "format": "png" }), Some(&sid)).await;
                let _ = cdp.call("Target.detachFromTarget", json!({ "sessionId": sid }), None).await;
                anyhow::Ok(base64::engine::general_purpose::STANDARD.decode(shot?["data"].as_str().context("no image")?)?)
            }
            .await;
            let png = match png.and_then(|png| Ok(f.write_all(&png).map(|_| png)?)) {
                Ok(png) => png,
                Err(e) => {
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
            };
            json!({ "saved": path, "bytes": png.len() })
        }
        Cmd::Update => {
            // The release's own install.sh does the work, so installing and updating stay one path.
            let url = "https://github.com/Nand-R/browserd/releases/latest/download/install.sh";
            let status = std::process::Command::new("bash").args(["-c", &format!("set -o pipefail; curl -fsSL {url} | bash")]).status()?;
            std::process::exit(status.code().unwrap_or(1));
        }
        Cmd::Totp { name, check: None } => {
            println!("{}", secrets::totp(&name)?);
            return Ok(());
        }
        Cmd::Totp { name, check: Some(file) } => {
            let code = std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
            json!({ "match": secrets::totp_matches(&name, &code)? })
        }
    };
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

/// In T3 Code, a handoff must show as "Needs input": a `bx wait` loop shows "Working" and the user
/// misses it. Said here as well as in the skill, because an agent keeps the skill text it loaded
/// when its session began, and a long session never sees a newer one.
fn t3_next(v: &mut Value, profile: &str, id: &str) {
    if std::env::var_os("T3CODE_THREAD_ID").is_some() {
        let p = if profile == "default" { String::new() } else { format!(" -p {profile}") };
        v["next"] = json!(format!(
            "In T3, don't loop `bx wait`: the thread shows Working and your user misses this. Ask now with your question tool (url in the question, options Done / Can't do it); without one, return the url and id to your parent. On any answer: `bx handoff{p} --cancel --id {id}`."
        ));
    }
}

/// bx owns the session and browser: these would move the session where `bx check/handoff/shot`
/// can't find it, onto another browser, or save the whole profile's cookies in a plaintext file
/// (`--restore`; the profile keeps sign-ins already). Only options count: after agent-browser's own
/// `--` come values (a fill).
pub fn refuse_owned(args: &[String]) -> Result<()> {
    const OWNED: [&str; 8] = ["--session", "--namespace", "--cdp", "--auto-connect", "--restore", "--session-name", "--state", "--no-pin-tab"];
    let opts = args.iter().take_while(|a| *a != "--");
    if let Some(a) = opts.into_iter().find(|a| OWNED.iter().any(|f| a == f || a.starts_with(&format!("{f}=")))) {
        bail!("`bx ab` doesn't take {}: -p and -s pick the browser and session, and the profile keeps sign-ins; drop it", a.split('=').next().unwrap_or(a));
    }
    Ok(())
}

/// A ref with nothing after `@` is a grep that matched nothing (`click @$r` with an empty `$r`):
/// agent-browser would act on whatever has focus, which typed a password into a username box.
pub fn refuse_empty_ref(args: &[String]) -> Result<()> {
    if args.iter().take_while(|a| *a != "--").any(|a| a == "@" || a == "@e") {
        bail!("empty ref `@`: the command that set it found nothing (a grep on a snapshot?). Run `snapshot -i` and use a ref it shows, or `find label \"…\" fill …`");
    }
    Ok(())
}

/// agent-browser's own advice, said in `bx` terms: its `agent-browser tab new` would leave bx's
/// browser, and its "run `agent-browser install`" concerns a Chrome bx doesn't use.
fn in_bx_terms(text: &str, profile: &str, session: &str) -> String {
    let p = if profile == "default" { String::new() } else { format!(" -p {profile}") };
    text.lines()
        .filter(|l| !l.contains("agent-browser install"))
        .map(|l| l.replace("`agent-browser tab new", &format!("`bx ab{p} -s {session} -- tab new")))
        .collect::<Vec<_>>()
        .join("\n")
        + if text.ends_with('\n') { "\n" } else { "" }
}

/// What to do next, for agent-browser errors that agents in the fleet's transcripts misread.
fn hints(text: &str) -> Vec<&'static str> {
    const HINTS: [(&str, &str); 6] = [
        ("Unknown ref", "the page changed since that snapshot, so its refs are gone: run `snapshot -i` again after every click that changes the page"),
        ("Unknown action '--", "put the action before its options: `find role button click --name \"Continue\"`"),
        ("is covered by", "something covers it (cookie bar, sticky footer, dialog): close that first (`snapshot -i` shows it), or `scrollintoview` the element"),
        ("has already been declared", "`eval` runs in the page's global scope, so a top-level let/const stays declared: wrap the code in `(() => { …; return x })()`"),
        ("Wait timed out", "the page doesn't show that (yet): `snapshot -i` to see what it shows instead (a cookie wall, an error, a login)"),
        ("download is not supported", "`download` can't work over bx's connection: fetch the file inside the page instead, e.g. `eval \"fetch('<url>').then(r => r.text())\"` (it keeps the page's sign-in), and write the output to a file"),
    ];
    HINTS.iter().filter(|(k, _)| text.contains(k)).map(|(_, h)| *h).collect()
}

/// The agent-browser options that put a command in the session's own tab of the profile's browser
/// (started if needed). Chrome's own announced endpoint, not a port probe. Idle sessions detach
/// after 10 min, so an abandoned agent doesn't keep Chrome "active". Names the session to the
/// service, which closes its tab after `BX_SESSION_IDLE_MIN` without a bx call for it.
pub async fn ab_base(profile: &str, session: &str) -> Result<Vec<String>> {
    let v = call("POST", "/start", json!({ "profile": profile, "session": session })).await?;
    let ws = v["agent_ws"].as_str().context("no agent endpoint")?.to_string();
    Ok(vec!["--cdp".into(), ws, "--session".into(), ab_session(profile, session), "--pin-tab".into(), "--idle-timeout".into(), "10m".into()])
}

/// Where `bx`'s agent-browser sessions keep their state.
pub fn ab_dir() -> std::path::PathBuf {
    daemon::run_dir().join("ab")
}

/// The `.target` file of `bx`'s session `session` on `profile`.
pub fn target_file(profile: &str, session: &str) -> std::path::PathBuf {
    sessions::run_dir().join(format!("{}.target", ab_session(profile, session)))
}

/// Tells the service the session is in use, so the idle backstop leaves its tab open. A service
/// older than this client has no `/touch`: then it does nothing.
pub async fn touch(profile: &str, session: &str) {
    let _ = call("POST", "/touch", json!({ "profile": profile, "session": session })).await;
}

/// agent-browser's namespace for `bx`'s sessions (the variable beats one in its config file).
pub const AB_NAMESPACE: &str = "bx";

/// agent-browser for `bx`: its sessions' state always under `ab_dir` and `AB_NAMESPACE`, whatever
/// the agent's environment or agent-browser config sets, so `session_tab` finds them.
pub fn agent_browser() -> std::process::Command {
    let mut c = std::process::Command::new("agent-browser");
    c.env("AGENT_BROWSER_SOCKET_DIR", ab_dir()).env("AGENT_BROWSER_NAMESPACE", AB_NAMESPACE);
    // Each session's daemon otherwise fetches chromereleases.googleblog.com before its first
    // command returns (+0.7 s, +3 s when that request stalls); `ops/update-chrome.sh` keeps Chrome current.
    c.env("AGENT_BROWSER_NO_VERSION_CHECK", "1");
    // The variable forms of the options `bx ab` refuses.
    for v in ["SESSION", "SESSION_NAME", "RESTORE", "RESTORE_SAVE", "STATE", "CDP", "AUTO_CONNECT", "PROVIDER"].map(|v| format!("AGENT_BROWSER_{v}")) {
        c.env_remove(v);
    }
    c
}

/// Runs agent-browser (stdin inherited, output captured), again up to twice when its session
/// lost a race with a closing tab: the session attaches to every tab as it starts, and a tab
/// closed meanwhile fails the whole command before it ran (seen in ~1 of 12 bench runs).
pub async fn run_ab(args: &[String]) -> std::io::Result<std::process::Output> {
    let mut tries = 0;
    loop {
        let out = tokio::process::Command::from(agent_browser()).args(args).stdin(std::process::Stdio::inherit()).kill_on_drop(true).output().await?;
        let text = [out.stdout.as_slice(), &out.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        let raced = !out.status.success() && text.contains("CDP connection failed") && text.contains("No target with given id");
        if !raced || tries == 2 {
            return Ok(out);
        }
        tries += 1;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

pub const STILL_LOADING: &str =
    "bx: the page is usable (past DOMContentLoaded) but its `load` event hadn't fired when agent-browser stopped waiting; snapshot it instead of opening again.";

pub fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Whether an `open` (or `goto`/`navigate`) failed only because `load` didn't fire within
/// agent-browser's wait (it has no `--wait-until` on `open`): `Some(json)` with the output's mode.
/// The command is the first argument that isn't an option; when an option's value comes first,
/// this says no and the failure stays as it was. `wait --load load` timing out is the agent's own
/// request, so it stays a failure too.
pub fn open_load_timeout(args: &[String], out: &std::process::Output) -> Option<bool> {
    if out.status.success() || !is_open(args) {
        return None;
    }
    // The output says the mode (`--json` anywhere, or AGENT_BROWSER_JSON): JSON on stdout, else a
    // `✗ <error>` line on stderr.
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(v) => (v["success"] == false && v["error"].as_str().is_some_and(is_load_timeout)).then_some(true),
        Err(_) => String::from_utf8_lossy(&out.stderr).lines().any(|l| l.strip_prefix("✗ ").is_some_and(is_load_timeout)).then_some(false),
    }
}

fn is_open(args: &[String]) -> bool {
    args.iter().find(|a| !a.starts_with('-')).is_some_and(|c| ["open", "goto", "navigate"].contains(&c.as_str()))
}

/// Exactly agent-browser 0.45's "Timed out after 25000ms waiting for load state 'load'" (any ms).
pub fn is_load_timeout(msg: &str) -> bool {
    msg.trim()
        .strip_prefix("Timed out after ")
        .and_then(|r| r.strip_suffix("ms waiting for load state 'load'"))
        .is_some_and(|ms| !ms.is_empty() && ms.chars().all(|c| c.is_ascii_digit()))
}

pub struct Page {
    pub target: String,
    pub url: String,
    pub title: String,
}

/// The session's tab, when it holds a document whose navigation began after `started` (so the one
/// this `open` asked for, wherever redirects took it) and has been parsed (`interactive` or
/// `complete`): usable for snapshots and clicks while images and ads still load. Anything else,
/// including Chrome's error page and any failure to look, is `None`. Read with `Runtime.evaluate`
/// on Chrome's own endpoint, never `Runtime.enable`.
pub async fn still_loading(profile: &str, session: &str, started: f64) -> Option<Page> {
    let look = async {
        let target = session_tab(profile, session).await?;
        let list = call("GET", "/list", json!({})).await?;
        let ws = list["running"].as_array().and_then(|r| r.iter().find(|p| p["profile"] == profile)).and_then(|p| p["ws"].as_str()).context("not running")?.to_string();
        let expr = "({ url: location.href, title: document.title, state: document.readyState, origin: performance.timeOrigin })";
        let v = cdp::Cdp::connect(&ws).await?.eval(&target, expr, std::time::Duration::from_secs(5)).await?;
        anyhow::Ok((target, v))
    };
    let (target, v) = look.await.ok()?;
    let url = v["url"].as_str()?;
    // 1 s of slack: performance.timeOrigin and the system clock may differ by a little.
    let fresh = v["origin"].as_f64().is_some_and(|o| o >= started - 1000.0);
    let parsed = matches!(v["state"].as_str(), Some("interactive" | "complete"));
    let page = !url.starts_with("chrome-error:") && !url.starts_with("about:");
    (fresh && parsed && page).then(|| Page { target, url: url.into(), title: v["title"].as_str().unwrap_or_default().into() })
}

/// agent-browser (0.45) failed because the session's pinned tab is gone (closed, or the browser restarted):
/// `✗ tab_gone: bound tab is gone (…)`, or `"code":"tab_gone"` with `--json`.
fn is_tab_gone(text: &str) -> bool {
    text.lines().any(|l| l.trim_start().starts_with("✗ tab_gone:")) || text.replace(' ', "").contains(r#""code":"tab_gone""#)
}

/// agent-browser's global options that take a value (`--help`, 0.45), so their values aren't
/// mistaken for the command word or the URL.
const AB_VALUE_OPTS: [&str; 38] = [
    "-d", "--depth", "-s", "--selector", "--profile", "--restore-save", "--restore-check-url", "--restore-check-text", "--restore-check-fn", "--session-name", "--state", "--headers",
    "--session", "--namespace", "--executable-path", "--extension", "--init-script", "--enable", "--args", "--user-agent", "--proxy", "--proxy-bypass", "--ca-cert", "--hide-scrollbars",
    "-p", "--provider", "--device", "--screenshot-dir", "--screenshot-quality", "--screenshot-format", "--input-mode", "--cdp", "--cdp-headers", "--color-scheme", "--download-path",
    "--max-output", "--idle-timeout", "--engine",
];

/// Indexes of the positional arguments (the command word first), as agent-browser reads them:
/// options and their values skipped, everything after `--` positional.
fn positionals(args: &[String]) -> Vec<usize> {
    let (mut out, mut i) = (vec![], 0);
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            out.extend(i + 1..args.len());
            break;
        }
        if !a.starts_with('-') || a == "-" {
            out.push(i);
        } else if AB_VALUE_OPTS.contains(&a) {
            i += 1;
        }
        i += 1;
    }
    out
}

/// For `open|goto|navigate <url>`: the same command as `tab new <url>`, and the URL.
fn reopen_in_new_tab(args: &[String]) -> Option<(Vec<String>, &str)> {
    let pos = positionals(args);
    let (&cmd, &url) = (pos.first()?, pos.get(1)?);
    if !matches!(args[cmd].as_str(), "open" | "goto" | "navigate") {
        return None;
    }
    let mut retry = args.to_vec();
    retry.splice(cmd..=cmd, ["tab".into(), "new".into()]);
    Some((retry, args[url].as_str()))
}

/// Agents `sleep` after `bx ab` (1,409 times, 1.7 h in three weeks of transcripts), though `open`
/// and a click that loads a page return once it has loaded. Their shell runs the whole tool call as
/// `bash -c <command>`, so the parent's command line shows the sleep: say what to do instead, once
/// per tool call (a chain of `bx ab`s shares the parent).
fn sleep_hint(profile: &str, session: &str) -> Option<String> {
    let ppid = std::os::unix::process::parent_id();
    let cmd = std::fs::read(format!("/proc/{ppid}/cmdline")).ok()?;
    if !sleeps_after_ab(&String::from_utf8_lossy(&cmd)) {
        return None;
    }
    // The parent's start time keeps a reused pid from inheriting an older shell's "said it".
    let stat = std::fs::read_to_string(format!("/proc/{ppid}/stat")).ok()?;
    let start = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?;
    let dir = ab_dir().join("sleep-hints");
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join(format!("{ppid}-{start}"))).ok()?;
    let p = if profile == "default" { String::new() } else { format!(" -p {profile}") };
    Some(format!(
        "bx: no need to `sleep` after `bx ab`: `open`, and a click that loads a page, return once it has loaded, so `snapshot` right away. \
For content that shows up later, `bx ab{p} -s {session} -- wait --text \"...\"` (or `wait <css>`, `wait --fn \"<js>\"`) returns the moment it shows. \
(Pacing requests on purpose? Ignore this.)"
    ))
}

/// Whether a shell command line runs `sleep <seconds>` somewhere after a `bx ab`.
fn sleeps_after_ab(cmd: &str) -> bool {
    let Some(i) = cmd.find("bx ab") else { return false };
    let words: Vec<&str> = cmd[i..].split(|c: char| c.is_whitespace() || c == '\0' || ";&|()`{}".contains(c)).filter(|w| !w.is_empty()).collect();
    words.windows(2).any(|w| w[0] == "sleep" && w[1].starts_with(|c: char| c.is_ascii_digit() || c == '.'))
}

/// agent-browser's session names are global and pin a tab: scope them by profile, so one name
/// used with two profiles gets a tab in each instead of `tab_gone`. The length prefix keeps every
/// (profile, session) pair distinct, since both may contain `-`.
fn ab_session(profile: &str, session: &str) -> String {
    format!("p{}-{profile}-{session}", profile.len())
}

/// The CDP target id of the tab agent-browser session `session` is bound to.
async fn session_tab(profile: &str, session: &str) -> Result<String> {
    touch(profile, session).await;
    // agent-browser saves each session's tab in `<session>.target`. Reading it, rather than asking
    // agent-browser (which waits for the session's running command, and opens a blank tab for an
    // unknown session), also catches a typo.
    let id = sessions::target(&sessions::run_dir(), &ab_session(profile, session))
        .with_context(|| format!("no session `{session}` on profile `{profile}` (typo in the name?); `bx ab -s {session} -- open <url>` first"))?;
    let id = id.as_str();
    // Never starts the browser: a stopped profile has no session tabs.
    // A slot is briefly busy (another handoff starting, a scan): its entry then has no endpoint.
    let mut tries = 0;
    let ws = loop {
        let list = call("GET", "/list", json!({})).await?;
        let live = list["running"].as_array().and_then(|r| r.iter().find(|p| p["profile"] == profile)).with_context(|| {
            format!("profile `{profile}` isn't running, so session `{session}` has no tab; `bx ab -p {profile} -s {session} -- open <url>` first")
        })?;
        match live["ws"].as_str() {
            Some(ws) => break ws.to_string(),
            None if tries < 20 => tries += 1,
            None => bail!("the profile is busy (starting, stopping or a handoff starting); retry in a few seconds"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    let pages = cdp::Cdp::connect(&ws).await?.pages().await?;
    let tab = pages.iter().find(|t| t["targetId"] == id).with_context(|| format!("session `{session}`'s tab was closed; `bx ab -s {session} -- tab new <url>` first"))?;
    if matches!(tab["url"].as_str(), None | Some("" | "about:blank" | "chrome://newtab/" | "chrome://new-tab-page/")) {
        bail!("session `{session}` has no page open; `bx ab -s {session} -- open <url>` first");
    }
    Ok(id.to_string())
}

/// Whether agent-browser's command in `args` (its first word) ends the session: `close` and its
/// aliases. `close --all` too, though only this session's own tab and files are freed.
fn closes(args: &[String]) -> bool {
    args.iter().take_while(|a| *a != "--").find(|a| !a.starts_with('-')).is_some_and(|c| matches!(c.as_str(), "close" | "quit" | "exit"))
}

/// After the session's own successful `close`: agent-browser only detached, leaving its tab
/// rendering and its files behind. Once its daemon is gone, the service closes the tab (unless
/// another session is bound to it, or a live view or handoff shows it), then the files go.
/// Best effort and silent: the agent's `close` already succeeded.
async fn end_session(profile: &str, session: &str) {
    let (dir, name) = (sessions::run_dir(), ab_session(profile, session));
    if !sessions::daemon_gone(&dir, &name, std::time::Duration::from_secs(3)).await {
        return; // a command of the same session started meanwhile: it's in use again
    }
    let gone = match sessions::target(&dir, &name) {
        None => true,
        Some(t) if sessions::shared(&dir, &name, &t) => true, // the other session keeps the tab
        // An older service lacks the route (an error): keep the files, so the tab stays reachable.
        Some(t) => call("POST", "/close-tab", json!({ "profile": profile, "target": t })).await.is_ok_and(|v| v["tab"] != "kept"),
    };
    if gone {
        sessions::forget(&dir, &name);
    }
}

/// One HTTP/1.1 request to the service's unix socket (axum answers JSON with Content-Length).
pub async fn call(method: &str, path: &str, body: Value) -> Result<Value> {
    let sock = daemon::socket_path();
    let mut s = tokio::net::UnixStream::connect(&sock)
        .await
        .with_context(|| format!("service not running at {} (systemctl --user start browserd)", sock.display()))?;
    let body = body.to_string();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: bx\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await?;
    let mut raw = vec![];
    s.read_to_end(&mut raw).await?;
    parse_reply(path, &String::from_utf8_lossy(&raw))
}

const RESTART: &str = "Check the installed bx and restart the service when safe (`systemctl --user restart browserd` closes all its browsers).";

fn parse_reply(path: &str, text: &str) -> Result<Value> {
    let (head, body) = text.split_once("\r\n\r\n").context("bad response from browserd")?;
    let status = head.split_whitespace().nth(1).context("missing HTTP status")?;
    if status == "404" {
        bail!("running browserd does not support {path} (HTTP 404). Compare versions with `bx list`. {RESTART}");
    }
    let v: Value = serde_json::from_str(body).with_context(|| format!("invalid JSON from browserd for {path} (HTTP {status})"))?;
    if let Some(e) = v.get("error") {
        bail!("{}", e.as_str().unwrap_or_default());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output { status: std::process::ExitStatus::from_raw(code << 8), stdout: stdout.into(), stderr: stderr.into() }
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_an_opens_load_timeout_counts() {
        assert!(is_load_timeout("Timed out after 25000ms waiting for load state 'load'"));
        assert!(is_load_timeout("Timed out after 8000ms waiting for load state 'load'\n"));
        assert!(!is_load_timeout("Timed out after ms waiting for load state 'load'"));
        assert!(!is_load_timeout("Timed out after 25000ms waiting for load state 'networkidle'"));
        assert!(!is_load_timeout("Navigation failed: net::ERR_CONNECTION_REFUSED"));
        assert!(!is_load_timeout("x Timed out after 25000ms waiting for load state 'load'"));

        let text = output(1, "", "✗ Timed out after 25000ms waiting for load state 'load'\n");
        let json = output(1, r#"{"success":false,"data":null,"error":"Timed out after 25000ms waiting for load state 'load'"}"#, "");
        let url = "https://www.theverge.com";
        assert_eq!(open_load_timeout(&argv(&["open", url]), &text), Some(false));
        assert_eq!(open_load_timeout(&argv(&["goto", url]), &text), Some(false));
        assert_eq!(open_load_timeout(&argv(&["--json", "navigate", url]), &json), Some(true));
        assert_eq!(open_load_timeout(&argv(&["open", url, "--json"]), &json), Some(true));
        // The agent's own load wait, another failure, success, or a command hidden behind an
        // option's value: left as agent-browser gave it.
        assert_eq!(open_load_timeout(&argv(&["wait", "--load", "load"]), &text), None);
        assert_eq!(open_load_timeout(&argv(&["open", url]), &output(1, "", "✗ Navigation failed: net::ERR_CONNECTION_REFUSED\n")), None);
        assert_eq!(open_load_timeout(&argv(&["open", url]), &output(0, "", "✗ Timed out after 25000ms waiting for load state 'load'\n")), None);
        assert_eq!(open_load_timeout(&argv(&["--headers", "{}", "open", url]), &text), None);
        assert_eq!(open_load_timeout(&argv(&["open", url]), &output(1, r#"{"success":true}"#, "")), None);
    }

    // agent-browser 0.45.0 after `bx stop`, plain and `--json`.
    const GONE: &str = "⚠ cdp: ws://127.0.0.1:44505/devtools/browser/7fae → ws://127.0.0.1:44291/devtools/browser/80f8 (--cdp), relaunched browser\n✗ tab_gone: bound tab is gone (target BAF39A708E8AFEE68C62CBCC0B7D0F57, last url https://example.com/). Run `agent-browser tab new <url>` to bind a new tab, or `agent-browser tab list` to pick an existing one\n";
    const GONE_JSON: &str = r#"{"success":false,"data":{"lastUrl":"https://example.com/","targetId":"BAF39A708E8AFEE68C62CBCC0B7D0F57"},"error":"tab_gone: bound tab is gone (target BAF39A708E8AFEE68C62CBCC0B7D0F57, last url https://example.com/). Run `agent-browser tab new <url>` to bind a new tab, or `agent-browser tab list` to pick an existing one","code":"tab_gone"}"#;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn tab_gone_is_detected_from_agent_browser_output() {
        assert!(is_tab_gone(GONE) && is_tab_gone(GONE_JSON));
        // A page or error that merely mentions it is not the error.
        assert!(!is_tab_gone("✓ Example Domain\n  https://example.com/tab_gone\n"));
        assert!(!is_tab_gone("✗ CDP connection failed: tab is not responding and did not recover after activation\n"));
    }

    #[test]
    fn only_navigations_reopen_in_a_new_tab() {
        let a = args("open https://example.com");
        let (retry, url) = reopen_in_new_tab(&a).unwrap();
        assert_eq!((retry, url), (args("tab new https://example.com"), "https://example.com"));
        let a = args("--json --max-output 500 goto --headers {} example.com");
        let (retry, url) = reopen_in_new_tab(&a).unwrap();
        assert_eq!((retry, url), (args("--json --max-output 500 tab new --headers {} example.com"), "example.com"));
        assert_eq!(reopen_in_new_tab(&args("navigate -- -odd")).map(|(_, u)| u), Some("-odd"));
        for other in ["snapshot -i", "click @e3", "open", "--json get url", "tab list", "fill @e5 -- open"] {
            assert!(reopen_in_new_tab(&args(other)).is_none(), "{other}");
        }
    }

    #[test]
    fn empty_refs_are_refused_but_values_are_not() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(refuse_empty_ref(&a(&["fill", "@", "--", "x"])).is_err());
        assert!(refuse_empty_ref(&a(&["click", "@e"])).is_err());
        assert!(refuse_empty_ref(&a(&["fill", "@e5", "--", "@"])).is_ok());
    }

    #[test]
    fn advice_is_in_bx_terms() {
        let t = "✗ tab_gone: bound tab is gone. Run `agent-browser tab new <url>` to bind a new one\n⚠ Chrome 150 is behind; run `agent-browser install`\n";
        assert_eq!(in_bx_terms(t, "work", "web-1"), "✗ tab_gone: bound tab is gone. Run `bx ab -p work -s web-1 -- tab new <url>` to bind a new one\n");
        assert_eq!(hints("✗ Unknown ref: e32").len(), 1);
    }

    #[test]
    fn sleeps_after_ab_sees_only_a_sleep_that_follows_bx_ab() {
        assert!(sleeps_after_ab("bx ab -s web-1 -- click @e3 && sleep 3 && bx ab -s web-1 -- snapshot -i"));
        assert!(sleeps_after_ab("bash\0-c\0bx ab -s w -- open https://x.test;sleep 2"));
        assert!(sleeps_after_ab("for p in 1 2; do bx ab -s w -- open u$p; sleep 0.5; done"));
        assert!(sleeps_after_ab("bx ab -s w -- open u && (sleep 4)"));
        assert!(!sleeps_after_ab("sleep 5; bx ab -s w -- snapshot -i"));
        assert!(!sleeps_after_ab("bx ab -s w -- fill @e2 \"sleep tight\""));
        assert!(!sleeps_after_ab("bx ab -s w -- open https://x.test && bx check -s w"));
        assert!(!sleeps_after_ab("bx list && sleep 3"));
    }

    #[test]
    fn only_close_and_its_aliases_end_a_session() {
        let a = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        for yes in ["close", "--json close", "quit", "exit", "close --all"] {
            assert!(closes(&a(yes)), "{yes}");
        }
        for no in ["tab close", "open https://x/close", "eval close", "fill @e1 -- close", "-- close"] {
            assert!(!closes(&a(no)), "{no}");
        }
    }

    #[test]
    fn missing_dismiss_route_identifies_the_old_service() {
        let reply = "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n";
        let error = parse_reply("/dismiss", reply).unwrap_err().to_string();
        assert!(error.contains("/dismiss") && error.contains("restart browserd"), "{error}");
    }
}
