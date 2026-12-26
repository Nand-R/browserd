//! bx: persistent, signed-in browsers on riz-server for any agent, with a live view
//! for the human checks only Nand can do. See README.md and skill/browser/SKILL.md.

mod bench;
mod browser;
mod cdp;
mod daemon;
mod recipe;
mod relay;
mod secrets;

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
    /// Print a fresh session name for `bx ab -s`. Get one per agent task and reuse it.
    Session,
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
        Cmd::Session => {
            let mut b = [0u8; 4];
            getrandom::fill(&mut b)?;
            println!("web-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>());
            return Ok(());
        }
        Cmd::Ab { p, session, args } => {
            use std::io::Write;
            refuse_owned(&args)?;
            let base = ab_base(&p.profile, &session).await?;
            let mut out = run_ab(&[base.clone(), args.clone()].concat()).await.context("agent-browser did not run")?;
            let text = String::from_utf8_lossy(&[out.stdout.as_slice(), &out.stderr].concat()).into_owned();
            if !out.status.success() && is_tab_gone(&text) {
                match reopen_in_new_tab(&args) {
                    // `open` replaces the page anyway, so a new tab loses nothing.
                    Some((retry, url)) => {
                        eprintln!("bx: your session's tab was gone (closed, or the browser restarted); opened {url} in a new tab");
                        out = run_ab(&[base, retry].concat()).await.context("agent-browser did not run")?;
                    }
                    // Anything else may depend on that tab's state (a popup it had switched to), so the
                    // agent decides, with a hint in bx's words: agent-browser's names raw `agent-browser`.
                    None => {
                        std::io::stdout().write_all(&out.stdout)?;
                        for l in String::from_utf8_lossy(&out.stderr).lines().filter(|l| !l.trim_start().starts_with("✗ tab_gone:")) {
                            eprintln!("{l}");
                        }
                        eprintln!("{}", tab_gone_hint(&p.profile, &session, last_url(&text)));
                        std::process::exit(out.status.code().unwrap_or(1));
                    }
                }
            }
            std::io::stdout().write_all(&out.stdout)?;
            std::io::stderr().write_all(&out.stderr)?;
            std::process::exit(out.status.code().unwrap_or(1));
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

/// The agent-browser options that put a command in the session's own tab of the profile's browser
/// (started if needed). Chrome's own announced endpoint, not a port probe. Idle sessions detach
/// after 10 min, so an abandoned agent doesn't keep Chrome "active".
pub async fn ab_base(profile: &str, session: &str) -> Result<Vec<String>> {
    let v = call("POST", "/start", json!({ "profile": profile })).await?;
    let ws = v["agent_ws"].as_str().context("no agent endpoint")?.to_string();
    Ok(vec!["--cdp".into(), ws, "--session".into(), ab_session(profile, session), "--pin-tab".into(), "--idle-timeout".into(), "10m".into()])
}

/// Where `bx`'s agent-browser sessions keep their state.
fn ab_dir() -> std::path::PathBuf {
    daemon::run_dir().join("ab")
}

/// agent-browser's namespace for `bx`'s sessions (the variable beats one in its config file).
const AB_NAMESPACE: &str = "bx";

/// agent-browser for `bx`: its sessions' state always under `ab_dir` and `AB_NAMESPACE`, whatever
/// the agent's environment or agent-browser config sets, so `session_tab` finds them.
pub fn agent_browser() -> std::process::Command {
    let mut c = std::process::Command::new("agent-browser");
    c.env("AGENT_BROWSER_SOCKET_DIR", ab_dir()).env("AGENT_BROWSER_NAMESPACE", AB_NAMESPACE);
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

/// agent-browser (0.45) failed because the session's pinned tab is gone (closed, or the browser restarted):
/// `✗ tab_gone: bound tab is gone (…)`, or `"code":"tab_gone"` with `--json`.
fn is_tab_gone(text: &str) -> bool {
    text.lines().any(|l| l.trim_start().starts_with("✗ tab_gone:")) || text.replace(' ', "").contains(r#""code":"tab_gone""#)
}

fn tab_gone_hint(profile: &str, session: &str, url: Option<&str>) -> String {
    let p = if profile == "default" { String::new() } else { format!(" -p {profile}") };
    format!("✗ tab_gone: your session's tab is gone (closed, or the browser restarted). Run `bx ab{p} -s {session} -- tab new {}` to bind a new tab", url.unwrap_or("<url>"))
}

/// The page the gone tab last showed, from `… (target <id>, last url <url>). …`.
fn last_url(text: &str) -> Option<&str> {
    let rest = &text[text.find(", last url ")? + ", last url ".len()..];
    Some(&rest[..rest.find(").")?]).filter(|u| !u.is_empty() && !u.contains(char::is_whitespace))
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

/// agent-browser's session names are global and pin a tab: scope them by profile, so one name
/// used with two profiles gets a tab in each instead of `tab_gone`. The length prefix keeps every
/// (profile, session) pair distinct, since both may contain `-`.
fn ab_session(profile: &str, session: &str) -> String {
    format!("p{}-{profile}-{session}", profile.len())
}

/// The CDP target id of the tab agent-browser session `session` is bound to.
async fn session_tab(profile: &str, session: &str) -> Result<String> {
    // agent-browser saves each session's tab in `<session>.target`. Reading it, rather than asking
    // agent-browser (which waits for the session's running command, and opens a blank tab for an
    // unknown session), also catches a typo.
    let file = ab_dir().join("namespaces").join(AB_NAMESPACE).join("run").join(format!("{}.target", ab_session(profile, session)));
    let saved: Value = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .with_context(|| format!("no session `{session}` on profile `{profile}` (typo in the name?); `bx ab -s {session} -- open <url>` first"))?;
    let id = saved["targetId"].as_str().context("unexpected agent-browser session file")?;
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

    // agent-browser 0.45.0 after `bx stop`, plain and `--json`.
    const GONE: &str = "⚠ cdp: ws://127.0.0.1:44505/devtools/browser/7fae → ws://127.0.0.1:44291/devtools/browser/80f8 (--cdp), relaunched browser\n✗ tab_gone: bound tab is gone (target BAF39A708E8AFEE68C62CBCC0B7D0F57, last url https://example.com/). Run `agent-browser tab new <url>` to bind a new tab, or `agent-browser tab list` to pick an existing one\n";
    const GONE_JSON: &str = r#"{"success":false,"data":{"lastUrl":"https://example.com/","targetId":"BAF39A708E8AFEE68C62CBCC0B7D0F57"},"error":"tab_gone: bound tab is gone (target BAF39A708E8AFEE68C62CBCC0B7D0F57, last url https://example.com/). Run `agent-browser tab new <url>` to bind a new tab, or `agent-browser tab list` to pick an existing one","code":"tab_gone"}"#;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn tab_gone_is_detected_from_agent_browser_output() {
        assert!(is_tab_gone(GONE) && is_tab_gone(GONE_JSON));
        assert_eq!(last_url(GONE), Some("https://example.com/"));
        assert_eq!(last_url(GONE_JSON), Some("https://example.com/"));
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
    fn tab_gone_hint_names_bx_with_the_profile_only_when_not_default() {
        assert!(tab_gone_hint("default", "web-1", Some("https://example.com/")).contains("`bx ab -s web-1 -- tab new https://example.com/`"));
        let h = tab_gone_hint("work", "web-1", None);
        assert!(h.contains("`bx ab -p work -s web-1 -- tab new <url>`") && !h.contains("agent-browser"), "{h}");
    }

    #[test]
    fn missing_dismiss_route_identifies_the_old_service() {
        let reply = "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n";
        let error = parse_reply("/dismiss", reply).unwrap_err().to_string();
        assert!(error.contains("/dismiss") && error.contains("restart browserd"), "{error}");
    }
}
