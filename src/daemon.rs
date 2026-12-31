//! `bx serve`: owns the browsers. Control API on a unix socket (0600, in a 0700 dir);
//! live view (noVNC) on 127.0.0.1, published tailnet-only with `tailscale serve`.
//!
//! Locking: the registry lock is only held to look up or insert a profile's slot. Each slot has
//! its own lock, held for that profile's launch, close and handoff changes, never across another
//! profile's work.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::browser::{Browser, DETECT, Render, blank_tab, data_dir, set_mode};

const LIVE_PAGE: &str = include_str!("../assets/live.html");

#[derive(Clone, Copy, PartialEq)]
enum HandoffState {
    Pending,
    Done,
    Expired,
    Cancelled,
}

struct Handoff {
    /// Short id the agent waits on (`bx wait --id`); the token is only for Nand's link.
    id: String,
    token: String,
    reason: String,
    target: Option<String>,
    created: Instant,
    state: HandoffState,
    /// His window, as X's (keyboard window, the window it belongs to): the handoff tab at first,
    /// then wherever the keyboard was when his live view last closed. Agents run while no view is
    /// connected, so it goes back on top each time one connects.
    screen: Arc<StdMutex<Option<(u32, u32)>>>,
}

impl Handoff {
    fn end(&mut self, state: HandoffState) {
        self.state = state;
    }
}

struct Live {
    browser: Browser,
    touched: Instant,
    handoff: Option<Handoff>,
}

type Slot = Arc<Mutex<Option<Live>>>;

#[derive(Clone)]
struct App {
    slots: Arc<StdMutex<HashMap<String, Slot>>>,
    /// Live-view token -> profile, so a live request never waits on other profiles' slots.
    tokens: Arc<StdMutex<HashMap<String, String>>>,
    /// Handoff id -> profile, so `bx wait --id` and `--cancel` find the handoff whatever `-p` they
    /// pass (agents dropped `-p` there, got `none` for a pending handoff and handed off again).
    ids: Arc<StdMutex<HashMap<String, String>>>,
    /// Final state of handoffs that were replaced or whose browser closed, by id.
    ended: Arc<StdMutex<HashMap<String, &'static str>>>,
    run_dir: PathBuf,
    closing: Arc<AtomicBool>,
    /// Last bx call per (profile, session) since this service started, for the idle backstop.
    sessions: Arc<StdMutex<HashMap<(String, String), Instant>>>,
}

/// `$XDG_RUNTIME_DIR/browserd`; without the variable (a cron job, `sudo -u`), systemd's per-user
/// runtime dir it would name, so every client finds the service.
pub fn run_dir() -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).or_else(|| {
        let uid = std::fs::metadata("/proc/self").ok()?.uid();
        Some(PathBuf::from(format!("/run/user/{uid}"))).filter(|d| d.is_dir())
    });
    runtime.map(|d| d.join("browserd")).unwrap_or_else(|| data_dir().join("run"))
}

pub fn socket_path() -> PathBuf {
    run_dir().join("bx.sock")
}

fn env_num(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn handoff_ttl() -> Duration {
    Duration::from_secs(60 * env_num("BX_HANDOFF_MIN", 30))
}

/// How long a live viewer may stay silent (no message, not even a pong) before it stops holding
/// agents. `BX_VIEWER_SILENT_S` exists for bench/handoff/run.sh, which would otherwise sleep it out.
fn viewer_silence() -> Duration {
    Duration::from_secs(env_num("BX_VIEWER_SILENT_S", 60).max(3))
}

pub async fn serve() -> Result<()> {
    let run_dir = run_dir();
    std::fs::create_dir_all(&run_dir)?;
    set_mode(&run_dir, 0o700);
    // Logs name each profile's DevTools URL; profiles hold Nand's sessions.
    std::fs::create_dir_all(data_dir())?;
    set_mode(&data_dir(), 0o700);
    // One service at a time: a second one must not unlink the first one's socket.
    let lock = std::fs::File::create(run_dir.join("bx.lock"))?;
    lock.try_lock().map_err(|_| anyhow!("bx serve is already running"))?;

    let app = App { slots: Arc::default(), tokens: Arc::default(), ids: Arc::default(), ended: Arc::default(), run_dir: run_dir.clone(), closing: Arc::default(), sessions: Arc::default() };
    let control = Router::new()
        .route("/start", post(start))
        .route("/stop", post(stop))
        .route("/list", get(list))
        .route("/check", post(check))
        .route("/handoff", post(handoff))
        .route("/wait", post(wait))
        .route("/dismiss", post(dismiss))
        .route("/touch", post(touch))
        .route("/close-tab", post(close_tab))
        .with_state(app.clone());
    let live = Router::new()
        .route("/live/{token}", get(live_page))
        .route("/live/{token}/ws", get(live_ws))
        .route("/live/{token}/done", post(live_done))
        .nest_service("/novnc", tower_http::services::ServeDir::new("/usr/share/novnc"))
        .with_state(app.clone());

    let live_port = env_num("BX_LIVE_PORT", 7651);
    let tcp = tokio::net::TcpListener::bind(("127.0.0.1", live_port as u16)).await.context("live port in use")?;
    let sock = socket_path();
    let _ = std::fs::remove_file(&sock);
    let unix = tokio::net::UnixListener::bind(&sock)?;
    set_mode(&sock, 0o600);
    eprintln!("bx: control {}, live 127.0.0.1:{}", sock.display(), tcp.local_addr()?.port());

    // Session files whose tabs a restart closed, left by agents that never ran `close` (or by an
    // older bx): every new agent-browser daemon reads them all.
    let swept = crate::sessions::sweep(&crate::sessions::run_dir(), STALE_SESSION);
    if swept > 0 {
        eprintln!("bx: forgot {swept} stale agent-browser sessions");
    }
    tokio::spawn(reaper(app.clone()));
    tokio::select! {
        r = axum::serve(unix, control) => r?,
        // Live-view frames are many small writes: Nagle held them back for the viewer's delayed ACK.
        r = axum::serve(axum::serve::ListenerExt::tap_io(tcp, |s| { let _ = s.set_nodelay(true); }), live) => r?,
        _ = tokio::signal::ctrl_c() => {},
        _ = sigterm() => {},
    }
    // Close every Chrome gracefully and at once, so profiles are flushed within systemd's deadline.
    app.closing.store(true, Ordering::SeqCst);
    let slots: Vec<Slot> = app.slots.lock().unwrap().values().cloned().collect();
    futures_util::future::join_all(slots.into_iter().map(|s| async move {
        if let Some(live) = s.lock().await.take() {
            live.browser.close().await;
        }
    }))
    .await;
    drop(lock);
    Ok(())
}

async fn sigterm() {
    let mut s = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    s.recv().await;
}

/// Session files untouched this long with no daemon are stale. An idle session's files must stay
/// (the agent comes back to its pinned tab), so only a day without any use counts.
const STALE_SESSION: Duration = Duration::from_secs(24 * 3600);

/// `tailscale status`, read on first need and kept once it answers (at boot, tailscaled may not
/// be up yet). Bounded, since handoffs call it.
async fn tailscale_self() -> Option<Value> {
    static STATUS: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    if let Some(v) = STATUS.get() {
        return Some(v.clone());
    }
    let cmd = tokio::process::Command::new("tailscale").args(["status", "--json"]).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(5), cmd).await.ok()?.ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    // Empty until tailscaled has its network map: not worth keeping.
    v["Self"]["DNSName"].as_str().is_some_and(|n| !n.trim_end_matches('.').is_empty()).then(|| STATUS.get_or_init(|| v).clone())
}

/// The tailnet HTTPS address the live view is published on. None while tailscale doesn't answer:
/// a link Nand can't open would leave the agent waiting on nothing.
async fn live_base() -> Option<String> {
    if let Ok(b) = std::env::var("BX_LIVE_URL") {
        return Some(b.trim_end_matches('/').to_string()); // links append `/live/...`
    }
    let port = env_num("BX_LIVE_HTTPS_PORT", 8446);
    let host = tailscale_self().await?["Self"]["DNSName"].as_str()?.trim_end_matches('.').to_string();
    Some(format!("https://{host}:{port}"))
}

/// Who may open live views: the tailnet user who owns this machine (or BX_LIVE_USER).
async fn live_user() -> Option<String> {
    if let Ok(u) = std::env::var("BX_LIVE_USER") {
        return Some(u);
    }
    let v = tailscale_self().await?;
    // A tagged node is owned by its tag, not a person: there's no owner to infer (set BX_LIVE_USER).
    if v["Self"]["Tags"].as_array().is_some_and(|t| !t.is_empty()) {
        return None;
    }
    let id = v["Self"]["UserID"].as_u64()?;
    v["User"][id.to_string()]["LoginName"].as_str().map(String::from)
}

fn state_name(h: &Handoff) -> &'static str {
    match h.state {
        HandoffState::Pending if h.created.elapsed() > handoff_ttl() => "expired",
        HandoffState::Pending => "pending",
        HandoffState::Done => "done",
        HandoffState::Expired => "expired",
        HandoffState::Cancelled => "cancelled",
    }
}

/// Forgets a handoff's link and keeps its final state for `bx wait --id`.
fn retire(app: &App, h: &Handoff) {
    app.tokens.lock().unwrap().remove(&h.token);
    let state = match state_name(h) {
        "pending" => "cancelled", // its browser closed
        s => s,
    };
    let mut ended = app.ended.lock().unwrap();
    if ended.len() > 500 {
        ended.clear();
    }
    ended.insert(h.id.clone(), state);
}

fn slot(app: &App, profile: &str) -> Slot {
    app.slots.lock().unwrap().entry(profile.to_string()).or_default().clone()
}

/// The slot of a profile that has been started; never creates one (only `with_live` does).
fn existing(app: &App, profile: &str) -> Option<Slot> {
    app.slots.lock().unwrap().get(profile).cloned()
}

fn all_slots(app: &App) -> Vec<(String, Slot)> {
    app.slots.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

#[derive(Debug, PartialEq)]
enum Close {
    Exited,
    Idle,
    /// Idle with only blank tabs left (agents end with `tab close`): no one can lose anything.
    IdleNoTabs,
}

struct IdleLimits {
    any: Duration,
    no_tabs: Duration,
}

/// Whether the reaper closes a browser. `urls`: its tabs, `None` when Chrome didn't answer (then
/// only the long limit applies). A pending handoff keeps it open: its user may be on the way.
fn verdict(dead: bool, pending: bool, idle_for: Duration, urls: Option<&[&str]>, limits: &IdleLimits) -> Option<Close> {
    let no_tabs = urls.is_some_and(|u| u.iter().all(|u| blank_tab(u)));
    if dead {
        Some(Close::Exited)
    } else if pending {
        None
    } else if idle_for > limits.any {
        Some(Close::Idle)
    } else {
        (no_tabs && idle_for > limits.no_tabs).then_some(Close::IdleNoTabs)
    }
}

/// Closes browsers that died or sat idle, and expires handoffs nobody finished.
/// Activity: a bx call or a CDP client attached to a tab (an agent-browser session stays attached
/// until it idles out). A forgotten tab with a ticking title doesn't count.
/// Also closes the tab of each session idle past `BX_SESSION_IDLE_MIN` (`close_idle_sessions`).
async fn reaper(app: App) {
    let session_idle = Duration::from_secs(60 * env_num("BX_SESSION_IDLE_MIN", 30));
    let limits = IdleLimits {
        any: Duration::from_secs(60 * env_num("BX_IDLE_MIN", 30)),
        no_tabs: Duration::from_secs(60 * env_num("BX_EMPTY_IDLE_MIN", 5)),
    };
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut up = HashSet::new();
        for (name, s) in all_slots(&app) {
            let Ok(mut guard) = s.try_lock() else {
                up.insert(name); // busy: launching, closing, in use
                continue;
            };
            let Some(live) = guard.as_mut() else { continue };
            if let Some(h) = &mut live.handoff
                && h.state == HandoffState::Pending
                && h.created.elapsed() > handoff_ttl()
            {
                h.end(HandoffState::Expired);
                app.tokens.lock().unwrap().remove(&h.token);
                live.browser.stop_vnc();
            }
            let dead = !live.browser.alive();
            let pages = if dead { None } else { live.browser.cdp.pages().await.ok() };
            if pages.iter().flatten().any(|p| p["attached"] == true) {
                live.touched = Instant::now();
            }
            let urls: Option<Vec<&str>> = pages.as_ref().map(|p| p.iter().map(|p| p["url"].as_str().unwrap_or_default()).collect());
            let pending = live.handoff.as_ref().is_some_and(|h| h.state == HandoffState::Pending);
            if let Some(why) = verdict(dead, pending, live.touched.elapsed(), urls.as_deref(), &limits) {
                if let Some(live) = guard.take() {
                    let why = match why {
                        Close::Exited => "exited",
                        Close::Idle => "idle",
                        Close::IdleNoTabs => "idle, no tabs",
                    };
                    eprintln!("bx: closing {name} ({why})");
                    live.handoff.iter().for_each(|h| retire(&app, h));
                    live.browser.close().await;
                }
                continue;
            }
            if let Some(pages) = pages {
                close_idle_sessions(&app, &name, live, &pages, session_idle).await;
            }
            up.insert(name);
        }
        // A stopped browser took its sessions' tabs with it.
        app.sessions.lock().unwrap().retain(|(p, _), t| up.contains(p) || t.elapsed() <= session_idle);
    }
}

/// A tab as the session backstop sees it.
#[derive(Clone, Copy)]
struct Tab<'a> {
    id: &'a str,
    opener: Option<&'a str>,
}

/// How a closed tab belongs to the idle session.
#[derive(Debug, PartialEq)]
enum Role {
    Own,
    /// The tab that opened its tab (its `.target` moved to a popup with `tab <id>`).
    Opener,
    Popup,
}

#[derive(Debug, PartialEq)]
enum Backstop<'a> {
    /// Still in use, or a pending handoff shows its tab: look again next tick.
    Keep,
    /// Nothing of its own left to close: its tab is gone or another session's `.target` names it.
    Forget,
    /// Close these; open a blank tab first when they are all the browser has (Chrome would exit).
    Close { tabs: Vec<(&'a str, Role)>, blank_first: bool },
}

/// What the backstop does about one session. `own`: the tab its `.target` names; `claimed`: the
/// tabs other sessions' `.target` files name, never closed; `handoff`: a pending handoff's tab.
/// Closes its tab, the unclaimed openers above it and the unclaimed popups below them.
fn backstop<'a>(idle: Duration, limit: Duration, own: Option<&str>, claimed: &HashSet<&str>, handoff: Option<&str>, tabs: &[Tab<'a>]) -> Backstop<'a> {
    if idle <= limit {
        return Backstop::Keep;
    }
    let find = |id: &str| tabs.iter().find(|t| t.id == id);
    let Some(own) = own.and_then(find).filter(|t| !claimed.contains(t.id)) else { return Backstop::Forget };
    let mut family = vec![(own.id, Role::Own)];
    let mut top = own;
    while let Some(up) = top.opener.and_then(find).filter(|t| !claimed.contains(t.id) && !family.iter().any(|(f, _)| *f == t.id)) {
        family.push((up.id, Role::Opener));
        top = up;
    }
    let mut i = 0;
    while i < family.len() {
        let parent = family[i].0;
        for t in tabs.iter().filter(|t| t.opener == Some(parent)) {
            if !claimed.contains(t.id) && !family.iter().any(|(f, _)| *f == t.id) {
                family.push((t.id, Role::Popup));
            }
        }
        i += 1;
    }
    if handoff.is_some_and(|h| family.iter().any(|(f, _)| *f == h)) {
        return Backstop::Keep;
    }
    let blank_first = family.len() >= tabs.len();
    Backstop::Close { tabs: family, blank_first }
}

/// Every session's tab, by `.target` file (bx's sessions and any other in its agent-browser dir).
fn saved_targets() -> HashMap<PathBuf, String> {
    let files = std::fs::read_dir(crate::sessions::run_dir()).into_iter().flatten().flatten().map(|e| e.path());
    files
        .filter(|f| f.extension().is_some_and(|e| e == "target"))
        .filter_map(|f| {
            let v: Value = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
            Some((f, v["targetId"].as_str()?.to_string()))
        })
        .collect()
}

/// The per-session backstop: an agent that never ran `tab close` leaves its tab running at full
/// speed (no background throttling) until Chrome restarts, which on a shared profile may be never.
/// Only sessions this service saw are closed; its own CDP calls here are no session's activity.
async fn close_idle_sessions(app: &App, profile: &str, live: &Live, pages: &[Value], limit: Duration) {
    let seen: Vec<(String, Instant)> =
        app.sessions.lock().unwrap().iter().filter(|((p, _), t)| p == profile && t.elapsed() > limit).map(|((_, s), t)| (s.clone(), *t)).collect();
    if seen.is_empty() {
        return;
    }
    let saved = saved_targets();
    let mut tabs: Vec<Tab> = pages.iter().filter_map(|p| Some(Tab { id: p["targetId"].as_str()?, opener: p["openerId"].as_str() })).collect();
    let handoff = live.handoff.as_ref().filter(|h| h.state == HandoffState::Pending).and_then(|h| h.target.as_deref());
    let cdp = &live.browser.cdp;
    for (session, at) in seen {
        let key = (profile.to_string(), session.clone());
        // Only if no bx call came for the session meanwhile.
        let forget = || {
            let mut s = app.sessions.lock().unwrap();
            if s.get(&key) == Some(&at) {
                s.remove(&key);
            }
        };
        let file = crate::target_file(profile, &session);
        let claimed: HashSet<&str> = saved.iter().filter(|(f, _)| **f != file).map(|(_, t)| t.as_str()).collect();
        let (closing, blank_first) = match backstop(at.elapsed(), limit, saved.get(&file).map(String::as_str), &claimed, handoff, &tabs) {
            Backstop::Keep => continue,
            Backstop::Forget => {
                forget();
                continue;
            }
            Backstop::Close { tabs, blank_first } => (tabs, blank_first),
        };
        if app.sessions.lock().unwrap().get(&key) != Some(&at) {
            continue; // used again just now
        }
        if blank_first && cdp.call("Target.createTarget", json!({ "url": "about:blank" }), None).await.is_err() {
            continue; // never close the last tab; try again next tick
        }
        for (id, role) in &closing {
            if cdp.call("Target.closeTarget", json!({ "targetId": id }), None).await.is_ok() {
                let role = match role {
                    Role::Own => "its tab",
                    Role::Opener => "its tab's opener",
                    Role::Popup => "a popup of its tab",
                };
                eprintln!("bx: closed a tab of {profile} ({role}; session {session} idle {} s)", at.elapsed().as_secs());
            }
        }
        let closed: Vec<String> = closing.iter().map(|(id, _)| id.to_string()).collect();
        tabs.retain(|t| !closed.iter().any(|c| c == t.id));
        forget();
    }
}

/// Records a bx call for the session (`/start` from `bx ab` and `bx run`, `/touch`).
fn note(app: &App, profile: &str, session: &str) {
    // Part of a file name (`target_file`): no path separators.
    if valid(profile).is_ok() && !session.is_empty() && session.len() <= 128 && !session.contains(['/', '\0']) {
        app.sessions.lock().unwrap().insert((profile.to_string(), session.to_string()), Instant::now());
    }
}

async fn touch(State(app): State<App>, Json(r): Json<Req>) -> Response {
    if let Some(s) = &r.session {
        note(&app, &r.profile, s);
    }
    reply(Ok(json!({ "touched": r.session.is_some() })))
}

#[derive(Deserialize)]
struct Req {
    #[serde(default = "default_profile")]
    profile: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    cancel: bool,
    #[serde(default)]
    id: Option<String>,
    /// The agent's tab (CDP target id), resolved by `bx handoff -s <session>`.
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    timeout: u64,
    /// The agent's session (`bx ab -s`), for the idle backstop.
    #[serde(default)]
    session: Option<String>,
}

fn default_profile() -> String {
    "default".into()
}

fn reply(r: Result<Value>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": format!("{e:#}") }))).into_response(),
    }
}

fn valid(profile: &str) -> Result<()> {
    if profile.is_empty() || profile.len() > 40 || !profile.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("profile names are 1-40 letters, digits, - or _");
    }
    Ok(())
}

/// Runs `f` on the profile's running browser, starting it first if needed.
async fn with_live<T>(app: &App, profile: &str, f: impl AsyncFnOnce(&mut Live) -> Result<T>) -> Result<T> {
    valid(profile)?;
    // In its own task: if the client disconnects, this handler is dropped, and a Browser dropped
    // mid-launch or mid-close would be SIGKILLed (kill_on_drop) while holding the profile.
    let (a, p) = (app.clone(), profile.to_string());
    let s = tokio::spawn(async move { ensure(&a, &p).await }).await.map_err(|e| anyhow!("launch task failed: {e}"))??;
    let mut guard = s.lock().await;
    let live = guard.as_mut().context("the browser was stopped meanwhile; retry")?;
    live.touched = Instant::now();
    f(live).await
}

/// Like `with_live`, for a browser that must already be running (a handoff shows a page an agent
/// opened; starting Chrome for it would only leave a browser behind).
async fn with_running<T>(app: &App, profile: &str, f: impl AsyncFnOnce(&mut Live) -> Result<T>) -> Result<T> {
    valid(profile)?;
    let stopped = || anyhow!("profile `{profile}` isn't running, so it has no page to hand off; open one first (`bx ab -p {profile} -s <session> -- open <url>`)");
    let s = existing(app, profile).ok_or_else(stopped)?;
    let mut guard = s.lock().await;
    let live = guard.as_mut().ok_or_else(stopped)?;
    if !live.browser.alive() {
        return Err(stopped()); // the reaper replaces it; nothing of the agent's survived
    }
    live.touched = Instant::now();
    f(live).await
}

/// Starts the profile's browser unless it is running (replacing a dead one); returns its slot.
async fn ensure(app: &App, profile: &str) -> Result<Slot> {
    if app.closing.load(Ordering::SeqCst) {
        bail!("service is shutting down; retry in a few seconds");
    }
    let s = slot(app, profile);
    let mut guard = s.lock().await;
    if let Some(live) = guard.as_mut()
        && !live.browser.alive()
        && let Some(dead) = guard.take()
    {
        dead.handoff.iter().for_each(|h| retire(app, h));
        dead.browser.close().await;
    }
    if guard.is_none() {
        // Checked again under the slot lock: shutdown may have snapshotted the slots meanwhile.
        if app.closing.load(Ordering::SeqCst) {
            bail!("service is shutting down; retry in a few seconds");
        }
        let max = env_num("BX_MAX", 4) as usize;
        let running: Vec<String> = all_slots(app)
            .into_iter()
            .filter(|(n, s)| n != profile && s.try_lock().map(|g| g.is_some()).unwrap_or(true))
            .map(|(n, _)| n)
            .collect();
        if running.len() >= max {
            bail!("{max} browsers already open ({}); `bx stop -p <name>` one you own first", running.join(", "));
        }
        let browser = Browser::launch(profile, &data_dir().join("profiles").join(profile)).await?;
        *guard = Some(Live { browser, touched: Instant::now(), handoff: None });
    }
    if let Some(live) = guard.as_mut() {
        live.touched = Instant::now();
    }
    drop(guard);
    Ok(s)
}

fn describe(live: &Live) -> Value {
    json!({
        "profile": live.browser.profile,
        "port": live.browser.port,
        "cdp": format!("http://127.0.0.1:{}", live.browser.port),
        "ws": live.browser.ws_url,
        "agent_ws": live.browser.relay.ws_url,
        "display": format!(":{}", live.browser.display),
        "idle_s": live.touched.elapsed().as_secs(),
        "handoff": live.handoff.as_ref().filter(|h| h.state == HandoffState::Pending).map(|h| json!({ "reason": h.reason })),
    })
}

async fn start(State(app): State<App>, Json(r): Json<Req>) -> Response {
    reply(
        with_live(&app, &r.profile, async |live| {
            if let Some(s) = &r.session {
                note(&app, &r.profile, s);
            }
            Ok(describe(live))
        })
        .await,
    )
}

async fn stop(State(app): State<App>, Json(r): Json<Req>) -> Response {
    if let Err(e) = valid(&r.profile) {
        return reply(Err(e));
    }
    let Some(s) = existing(&app, &r.profile) else { return reply(Ok(json!({ "stopped": null }))) };
    // In its own task, so a client that disconnects can't cut the graceful close short.
    let stopped = tokio::spawn(async move {
        let mut guard = s.lock().await;
        // Closed while the slot stays locked, so a start for this profile waits for Chrome to exit.
        match guard.take() {
            Some(live) => {
                live.handoff.iter().for_each(|h| retire(&app, h));
                live.browser.close().await;
                json!(r.profile)
            }
            None => Value::Null,
        }
    })
    .await
    .unwrap_or(Value::Null);
    reply(Ok(json!({ "stopped": stopped })))
}

async fn list(State(app): State<App>) -> Response {
    let mut running = vec![];
    for (name, s) in all_slots(&app) {
        match s.try_lock() {
            Ok(g) => running.extend(g.as_ref().map(describe)),
            Err(_) => running.push(json!({ "profile": name, "state": "busy (starting, stopping or in a handoff change)" })),
        }
    }
    let mut profiles: Vec<String> =
        std::fs::read_dir(data_dir().join("profiles")).into_iter().flatten().flatten().map(|d| d.file_name().to_string_lossy().into()).collect();
    profiles.sort();
    let versions = json!({ "service": env!("CARGO_PKG_VERSION") });
    reply(Ok(json!({ "running": running, "profiles": profiles, "chrome": chrome_info(), "versions": versions })))
}

/// The Chrome build new launches use, when the updater last moved to it (a stale date means the
/// weekly update keeps failing: `journalctl --user -u update-chrome`), and whether new launches
/// draw WebGL on the GPU.
fn chrome_info() -> Value {
    let link = crate::browser::home().join(".local/opt/google-chrome");
    let version = std::fs::read_link(&link).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
    let days = std::fs::symlink_metadata(&link).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() / 86400);
    let mut chrome = json!({ "version": version, "days_since_update": days, "gpu": true });
    if let Render::Software(why) = Render::detect() {
        chrome["gpu"] = json!(false);
        chrome["gpu_off_because"] = json!(why);
    }
    chrome
}

/// Every tab of the profile with what it shows (ok, challenge, blocked). Queried outside the slot
/// lock, finished by `deadline` (tabs not reached read "unknown").
/// Runs in its own task, so a disconnecting client never drops an eval between attach and detach.
async fn tabs(app: &App, profile: &str, deadline: Instant, only: Option<String>) -> Result<Value> {
    valid(profile)?;
    let cdp = {
        let s = existing(app, profile).context("not running; `bx start` first")?;
        let mut g = s.lock().await;
        // alive() reaps: a Chrome that just exited must not read as running (its CDP would hang).
        let live = g.as_mut().context("not running; `bx start` first")?;
        if !live.browser.alive() {
            bail!("the browser exited; `bx start` restarts it");
        }
        live.touched = Instant::now();
        live.browser.cdp.clone()
    };
    tokio::spawn(scan(cdp, deadline, only)).await?
}

/// Tab states with only each URL's origin: other agents' tabs may hold tokens or private pages.
/// Tabs are read concurrently, so a few hung tabs cost one 3 s wait, not one each.
async fn scan(cdp: Arc<crate::cdp::Cdp>, deadline: Instant, only: Option<String>) -> Result<Value> {
    let pages: Vec<Value> = cdp.pages().await?.into_iter().filter(|p| only.as_ref().is_none_or(|o| p["targetId"] == o.as_str())).collect();
    let ids: Vec<String> = pages.iter().map(|p| p["targetId"].as_str().unwrap_or_default().to_string()).collect();
    let states = in_order(ids.into_iter().map(|id| {
        let cdp = cdp.clone();
        async move {
            // A tab stuck on an alert or a hung renderer must not stall `bx check` / `bx wait`.
            let left = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(3));
            if left.is_zero() { None } else { cdp.eval(&id, DETECT, left).await.ok() }
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or("unknown".into())
        }
    }))
    .await;
    let out = pages.iter().zip(states).map(|(p, state)| json!({ "origin": origin(p["url"].as_str().unwrap_or_default()), "state": state }));
    Ok(json!(out.collect::<Vec<_>>()))
}

/// Tabs read at once: enough that hung tabs don't queue, few enough that a 200-tab profile
/// doesn't open 200 CDP sessions together.
const SCAN_PARALLEL: usize = 16;

/// Runs `futs` with at most `SCAN_PARALLEL` at a time and returns their outputs in input order.
/// Unordered underneath, so one slow future never holds back the ones behind it.
async fn in_order<T>(futs: impl Iterator<Item = impl Future<Output = T>>) -> Vec<T> {
    use futures_util::StreamExt;
    let indexed = futs.enumerate().map(|(i, f)| async move { (i, f.await) });
    let mut done: Vec<(usize, T)> = futures_util::stream::iter(indexed).buffer_unordered(SCAN_PARALLEL).collect().await;
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, v)| v).collect()
}

/// `https://host:port` for web URLs, else just the scheme (`data:`, `about:`, `chrome:`).
fn origin(url: &str) -> String {
    for scheme in ["https", "http"] {
        if let Some(rest) = url.strip_prefix(scheme).and_then(|r| r.strip_prefix("://")) {
            // The host only: `user:password@` in the authority stays out.
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            return format!("{scheme}://{}", authority.rsplit('@').next().unwrap_or_default());
        }
    }
    let scheme = url.split(':').next().unwrap_or_default();
    if !scheme.is_empty() && scheme.len() < url.len() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) {
        format!("{scheme}:")
    } else {
        "?".into()
    }
}

async fn check(State(app): State<App>, Json(r): Json<Req>) -> Response {
    reply(tabs(&app, &r.profile, Instant::now() + Duration::from_secs(20), r.target.clone()).await.map(|t| json!({ "profile": r.profile, "tabs": t })))
}

async fn handoff(State(app): State<App>, Json(r): Json<Req>) -> Response {
    if r.cancel {
        return reply(cancel(&app, &r).await);
    }
    if r.target.is_none() && r.url.is_none() {
        // Checked before starting anything: without a tab there's nothing to keep in front for Nand.
        return reply(Err(anyhow!("name your tab: `bx handoff -s <session>` (or --url)")));
    }
    // Before the slot lock (it may call tailscale) and before anything changes on Nand's screen.
    let Some(base) = live_base().await else {
        return reply(Err(anyhow!("no live-view address: tailscale isn't answering; retry in a minute (or set BX_LIVE_URL)")));
    };
    let run_dir = app.run_dir.clone();
    let res = with_running(&app, &r.profile, async |live| {
        let pages = live.browser.cdp.pages().await?;
        let target = match (&r.target, &r.url) {
            (Some(t), _) if pages.iter().any(|p| p["targetId"] == t.as_str()) => Some(t.clone()),
            (Some(_), _) => bail!("your session's tab is gone; `bx ab -s <session> -- tab new <url>` first"),
            (None, Some(url)) => Some(find_tab(&pages, url)?),
            (None, None) => unreachable!("checked above"),
        };
        // One handoff per profile (one screen). A repeat call for the same tab gets the same link;
        // anything else is refused before Nand's view changes.
        let current = live.handoff.as_ref().filter(|h| state_name(h) == "pending");
        let repeat = current.is_some();
        if let Some(h) = current {
            if h.target.is_none() || h.target != target {
                bail!("Your user is already handling another handoff on this profile ({}); retry in a minute", h.reason);
            }
        } else {
            // A fresh x11vnc, so no viewer of an earlier handoff stays connected to this screen.
            live.browser.stop_vnc();
        }
        // The agent's tab (or a sign-in popup it opened) goes to the front, so Nand sees the right
        // page. A repeat call leaves the screen alone: Nand may be in a popup of that tab by now.
        if let (Some(t), false) = (&target, repeat) {
            let family = lineage(&live.browser.cdp, &pages, t).await;
            bring_front(&live.browser.cdp, &family, live.browser.display).await?;
        }
        live.browser.vnc_socket(&run_dir).await?;
        // Recorded only once the screen is ready, so a failed setup never blocks other handoffs.
        if repeat {
            let h = live.handoff.as_mut().expect("pending");
            if !r.reason.is_empty() {
                h.reason = r.reason.clone();
            }
        } else {
            if let Some(old) = &live.handoff {
                retire(&app, old);
            }
            let t = hex(24);
            app.tokens.lock().unwrap().insert(t.clone(), r.profile.clone());
            let id = hex(4); // the agent's handle; independent of the secret link token
            {
                let mut ids = app.ids.lock().unwrap();
                if ids.len() > 500 {
                    ids.clear();
                }
                ids.insert(id.clone(), r.profile.clone());
            }
            let screen = Arc::new(StdMutex::new(crate::browser::x_focus(live.browser.display).await));
            live.handoff = Some(Handoff { id, token: t, reason: r.reason.clone(), target, created: Instant::now(), state: HandoffState::Pending, screen });
        }
        let h = live.handoff.as_ref().expect("set above");
        Ok(json!({ "profile": r.profile, "id": h.id, "url": format!("{base}/live/{}", h.token), "expires_s": handoff_ttl().saturating_sub(h.created.elapsed()).as_secs() }))
    })
    .await;
    reply(res)
}

/// The handoff tab and the popups it opened (and theirs). A popup (`window.open` with features,
/// as sign-in flows use) gets a window of its own; a link opened in a new tab shares its opener's
/// window and is left out, so Nand starts on the agent's page, not its Terms tab.
async fn lineage(cdp: &crate::cdp::Cdp, pages: &[Value], root: &str) -> Vec<String> {
    let window = async |t: &str| cdp.call("Browser.getWindowForTarget", json!({ "targetId": t }), None).await.ok().map(|w| w["windowId"].clone());
    let mut family = vec![(root.to_string(), window(root).await)];
    let mut i = 0;
    while i < family.len() {
        let (parent, parent_window) = family[i].clone();
        for p in pages.iter().filter(|p| p["openerId"] == parent.as_str()) {
            let Some(t) = p["targetId"].as_str() else { continue };
            let w = window(t).await;
            if w.is_some() && w != parent_window && !family.iter().any(|(f, _)| f == t) {
                family.push((t.to_string(), w));
            }
        }
        i += 1;
    }
    family.into_iter().map(|(t, _)| t).collect()
}

async fn bring_front(cdp: &crate::cdp::Cdp, family: &[String], display: u32) -> Result<()> {
    let before = crate::browser::x_focus(display).await;
    // Already in front: the keyboard is in a window whose title is that of the last of `family`
    // and of no other tab. Activating changes nothing on X then, so the wait below can't end early.
    // (Not the page's own focus: a covered popup can report it.)
    let in_front = match (before, family.last()) {
        (Some((top, owner)), Some(t)) if top == owner => match (crate::browser::x_name(display, top).await, cdp.pages().await) {
            (Some(name), Ok(pages)) => {
                let shows = |p: &&Value| p["title"].as_str().is_some_and(|s| !s.is_empty() && (name == s || name.starts_with(&format!("{s} - "))));
                matches!(pages.iter().filter(shows).collect::<Vec<_>>()[..], [p] if p["targetId"] == t.as_str())
            }
            _ => false,
        },
        _ => false,
    };
    for t in family {
        cdp.call("Target.activateTarget", json!({ "targetId": t }), None).await?;
    }
    // Chrome moves the keyboard to the raised window shortly after; a dialog of that window (a
    // file picker the agent opened) goes back on top of it, with the keyboard.
    for _ in 0..10 {
        match crate::browser::x_focus(display).await {
            Some((top, owner)) if top != owner => {
                crate::browser::x_raise(display, top).await;
                break;
            }
            Some((top, _)) if Some((top, top)) != before => {
                if let Some(d) = crate::browser::x_dialog_of(display, top).await {
                    crate::browser::x_raise(display, d).await;
                }
                break;
            }
            _ if in_front => break,
            _ => tokio::time::sleep(Duration::from_millis(30)).await,
        }
    }
    Ok(())
}

/// `bx dismiss`: brings the agent's tab (or its sign-in popup) to the front and presses Escape
/// there, closing a dialog of Chrome's own that page commands can't reach (the passkey prompt).
/// The page then gets the same answer as from its Cancel button.
async fn dismiss(State(app): State<App>, Json(r): Json<Req>) -> Response {
    let res = with_running(&app, &r.profile, async |live| {
        // The relay's rule: the screen and the keyboard are the user's while they watch.
        if live.browser.relay.watched.load(Ordering::SeqCst) > 0 {
            bail!("Your user is in a live view on this browser (a handoff), so agents' commands wait until they are done; retry in a minute");
        }
        let target = r.target.as_deref().context("name your tab: `bx dismiss -s <session>`")?;
        let pages = live.browser.cdp.pages().await?;
        if !pages.iter().any(|p| p["targetId"] == target) {
            bail!("your session's tab is gone; `bx ab -s <session> -- tab new <url>` first");
        }
        let family = lineage(&live.browser.cdp, &pages, target).await;
        bring_front(&live.browser.cdp, &family, live.browser.display).await?;
        crate::browser::x_escape(live.browser.display).await?;
        Ok(json!({ "profile": r.profile, "pressed": "Escape" }))
    })
    .await;
    reply(res)
}

/// Closes a tab whose agent session ended (`bx ab -- close`), so it stops rendering. Never starts
/// the browser or closes its last tab, and keeps a tab a live view or a pending handoff shows:
/// the screen is the user's then. Not activity: it doesn't keep the browser from idling out.
async fn close_tab(State(app): State<App>, Json(r): Json<Req>) -> Response {
    let res = async {
        valid(&r.profile)?;
        let target = r.target.as_deref().context("no target")?;
        let gone = json!({ "profile": r.profile, "tab": "gone" });
        let Some(s) = existing(&app, &r.profile) else { return Ok(gone) };
        let mut g = s.lock().await;
        let Some(live) = g.as_mut() else { return Ok(gone) };
        if !live.browser.alive() {
            return Ok(gone);
        }
        let shown = live.handoff.as_ref().is_some_and(|h| state_name(h) == "pending" && h.target.as_deref() == Some(target));
        if shown || live.browser.relay.watched.load(Ordering::SeqCst) > 0 {
            return Ok(json!({ "profile": r.profile, "tab": "kept" }));
        }
        let pages = live.browser.cdp.pages().await?;
        if !pages.iter().any(|p| p["targetId"] == target) {
            return Ok(gone);
        }
        if pages.len() == 1 {
            // Its last tab: Chrome would exit. A blank one takes its place.
            live.browser.cdp.call("Target.createTarget", json!({ "url": "about:blank" }), None).await?;
        }
        live.browser.cdp.call("Target.closeTarget", json!({ "targetId": target }), None).await?;
        Ok(json!({ "profile": r.profile, "tab": "closed" }))
    }
    .await;
    reply(res)
}

/// The tab showing `url`: an exact match, else the only tab whose URL contains it. Ambiguity is an
/// error, so a handoff never brings another agent's tab to the front.
fn find_tab(pages: &[Value], url: &str) -> Result<String> {
    let exact: Vec<&Value> = pages.iter().filter(|p| p["url"] == url).collect();
    let hits = if exact.is_empty() { pages.iter().filter(|p| p["url"].as_str().is_some_and(|u| u.contains(url))).collect() } else { exact };
    match hits.as_slice() {
        [one] => Ok(one["targetId"].as_str().context("tab without id")?.to_string()),
        [] => bail!("no tab with URL {url} (see `bx check`)"),
        _ => bail!("{} tabs show {url}; use `bx handoff -s <session>` to name your own tab", hits.len()),
    }
}

/// The profile of the handoff `r.id` names, else the one asked for.
fn profile_of(app: &App, r: &Req) -> String {
    r.id.as_ref().and_then(|id| app.ids.lock().unwrap().get(id).cloned()).unwrap_or_else(|| r.profile.clone())
}

/// Cancels the agent's own pending handoff (by id) without starting a browser.
async fn cancel(app: &App, r: &Req) -> Result<Value> {
    let id = r.id.as_deref().context("--cancel needs --id (the id `bx handoff` printed), so it never ends another agent's handoff")?;
    let profile = profile_of(app, r);
    valid(&profile)?;
    let none = json!({ "profile": profile, "handoff": "none" });
    let Some(s) = existing(app, &profile) else { return Ok(none) };
    let mut g = s.lock().await;
    let Some(live) = g.as_mut() else { return Ok(none) };
    let Some(h) = live.handoff.as_mut().filter(|h| state_name(h) == "pending" && h.id == id) else {
        return Ok(none);
    };
    h.end(HandoffState::Cancelled);
    app.tokens.lock().unwrap().remove(&h.token);
    live.browser.stop_vnc();
    Ok(json!({ "profile": profile, "handoff": "cancelled" }))
}

/// Waits up to `timeout` s (default 100, so it fits an agent's tool-call limit) for the handoff
/// to end: done, expired, cancelled, or none (no handoff, e.g. after a service restart).
async fn wait(State(app): State<App>, Json(r): Json<Req>) -> Response {
    let profile = profile_of(&app, &r);
    if let Err(e) = valid(&profile) {
        return reply(Err(e));
    }
    let until = Instant::now() + Duration::from_secs(if r.timeout == 0 { 100 } else { r.timeout.min(540) });
    // The final tab scan fits inside the timeout, so an agent's tool call never overruns.
    let scan = Duration::from_secs(10).min((until - Instant::now()) / 4);
    loop {
        let (state, target) = {
            let s = existing(&app, &profile);
            let mut g = match &s {
                // A launch or close can hold the lock for a while; the timeout still holds.
                Some(s) => match tokio::time::timeout_at(until.into(), s.lock()).await {
                    Ok(g) => Some(g),
                    Err(_) => return reply(Ok(json!({ "profile": profile, "handoff": "pending" }))),
                },
                None => None,
            };
            let current = g.as_mut().and_then(|g| g.as_mut()).and_then(|live| {
                live.touched = Instant::now();
                live.handoff.as_ref().filter(|h| r.id.as_ref().is_none_or(|id| *id == h.id)).map(|h| (state_name(h), h.target.clone()))
            });
            current
                .or_else(|| r.id.as_ref().and_then(|id| app.ended.lock().unwrap().get(id).map(|s| (*s, None))))
                .unwrap_or(("none", None))
        };
        if state != "pending" || Instant::now() + scan >= until {
            // Only the handoff's own tab: the agent needs its state, not other agents' URLs.
            let tab = match target {
                // The whole scan, lock included, ends by the deadline (the scan task detaches cleanly).
                Some(t) => tokio::time::timeout_at(until.into(), tabs(&app, &profile, Instant::now() + scan, Some(t)))
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .and_then(|v| v.get(0).cloned()),
                None => None,
            };
            return reply(Ok(json!({ "profile": profile, "handoff": state, "tab": tab })));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// `n` random bytes as hex.
fn hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The slot whose pending, unexpired handoff has this token.
async fn by_token(app: &App, token: &str) -> Option<Slot> {
    let profile = app.tokens.lock().unwrap().get(token).cloned()?;
    let s = app.slots.lock().unwrap().get(&profile).cloned()?;
    let ok = s.lock().await.as_ref().and_then(|l| l.handoff.as_ref()).is_some_and(|h| {
        h.state == HandoffState::Pending && h.created.elapsed() <= handoff_ttl() && h.token == token
    });
    if ok { Some(s) } else { None }
}

/// Live views through Tailscale Serve need the machine owner's login (Serve sets the header for
/// tailnet users; tagged devices and Funnel get none, so they are refused). Direct requests to
/// 127.0.0.1 (no forwarding header) come from this machine, whose users are trusted (README).
async fn allowed(headers: &HeaderMap) -> bool {
    let proxied = headers.contains_key("x-forwarded-for") || headers.contains_key("tailscale-user-login");
    match headers.get("tailscale-user-login").and_then(|v| v.to_str().ok()) {
        Some(who) => live_user().await.is_some_and(|u| u == who),
        None => !proxied,
    }
}

fn denied(msg: &'static str) -> Response {
    (StatusCode::FORBIDDEN, [(header::REFERRER_POLICY, "no-referrer")], Html(msg)).into_response()
}

async fn live_page(State(app): State<App>, headers: HeaderMap, Path(token): Path<String>) -> Response {
    if !allowed(&headers).await {
        return denied("Not allowed: this tailnet login isn't the one set in BX_LIVE_USER on the server.");
    }
    let Some(s) = by_token(&app, &token).await else {
        return (StatusCode::NOT_FOUND, [(header::REFERRER_POLICY, "no-referrer")], Html("This handoff is finished, expired, or the link is wrong.")).into_response();
    };
    let (profile, reason) = {
        let g = s.lock().await;
        let Some(live) = g.as_ref() else { return StatusCode::NOT_FOUND.into_response() };
        (live.browser.profile.clone(), live.handoff.as_ref().map(|h| h.reason.clone()).unwrap_or_default())
    };
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let page = LIVE_PAGE.replace("{{PROFILE}}", &esc(&profile)).replace("{{REASON}}", &esc(&reason));
    ([(header::REFERRER_POLICY, "no-referrer"), (header::CACHE_CONTROL, "no-store")], Html(page)).into_response()
}

async fn live_done(State(app): State<App>, headers: HeaderMap, Path(token): Path<String>) -> Response {
    if !allowed(&headers).await {
        return denied("Not allowed.");
    }
    let Some(s) = by_token(&app, &token).await else { return StatusCode::NOT_FOUND.into_response() };
    let mut g = s.lock().await;
    let Some(live) = g.as_mut() else { return StatusCode::NOT_FOUND.into_response() };
    match live.handoff.as_mut() {
        Some(h) if h.token == token && h.state == HandoffState::Pending => {
            h.end(HandoffState::Done);
            app.tokens.lock().unwrap().remove(&token);
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    live.browser.stop_vnc();
    live.touched = Instant::now();
    Json(json!({ "done": true })).into_response()
}

async fn live_ws(State(app): State<App>, headers: HeaderMap, Path(token): Path<String>, ws: WebSocketUpgrade) -> Response {
    if !allowed(&headers).await {
        return denied("Not allowed.");
    }
    let Some(s) = by_token(&app, &token).await else { return StatusCode::NOT_FOUND.into_response() };
    // Validated and connected under the slot lock, so a link can never reach a later handoff's screen.
    let (vnc, deadline, watched, display, screen) = {
        let mut g = s.lock().await;
        let Some(live) = g.as_mut() else { return StatusCode::NOT_FOUND.into_response() };
        let Some(h) = live.handoff.as_ref().filter(|h| h.token == token && state_name(h) == "pending") else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let deadline = h.created + handoff_ttl();
        let sock = match live.browser.vnc_socket(&app.run_dir).await {
            Ok(p) => p,
            Err(e) => return reply(Err(e)),
        };
        match tokio::net::UnixStream::connect(&sock).await {
            Ok(v) => (v, deadline, live.browser.relay.watched.clone(), live.browser.display, h.screen.clone()),
            Err(e) => return reply(Err(e.into())),
        }
    };
    // Ends when x11vnc stops (Done, cancel, a new handoff) or the handoff's TTL runs out.
    ws.protocols(["binary"]).on_upgrade(move |socket| async move {
        // His window back on top (agents ran while no view was connected), with its dialog if any;
        // where he leaves the keyboard is where the next connection starts.
        let at = *screen.lock().unwrap();
        if let Some((top, owner)) = at {
            crate::browser::x_raise(display, owner).await;
            if top != owner {
                crate::browser::x_raise(display, top).await;
            } else if let Some(dialog) = crate::browser::x_dialog_of(display, owner).await {
                // GTK can show a file picker while X still reports its owner as focused.
                crate::browser::x_raise(display, dialog).await;
            }
        }
        pump(socket, vnc, deadline, watched).await;
        if let Some(now) = crate::browser::x_focus(display).await {
            *screen.lock().unwrap() = Some(now);
        }
    })
}

/// websockify: WebSocket binary frames <-> the VNC byte stream, until `deadline`. While it runs,
/// the relay refuses agents' commands (`watched`).
async fn pump(ws: WebSocket, vnc: tokio::net::UnixStream, deadline: Instant, watched: Arc<std::sync::atomic::AtomicUsize>) {
    use futures_util::{SinkExt, StreamExt};
    struct Watching(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for Watching {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    watched.fetch_add(1, Ordering::SeqCst);
    let _watching = Watching(watched);
    let (mut tx, mut rx) = ws.split();
    let (mut vr, mut vw) = vnc.into_split();
    // A viewer that goes silent (a laptop asleep, a dropped network) would hold agents' clicks back
    // until the deadline: 60 s (`viewer_silence`) without a message ends it; a pong counts, and
    // pings go out three times per window.
    let silence = viewer_silence();
    let up = async {
        while let Ok(Some(Ok(m))) = tokio::time::timeout(silence, rx.next()).await {
            let data = match m {
                Message::Binary(b) => b,
                Message::Close(_) => break,
                _ => continue,
            };
            if vw.write_all(&data).await.is_err() {
                break;
            }
        }
    };
    let down = async {
        let mut buf = vec![0u8; 64 * 1024];
        let mut ping = tokio::time::interval(silence / 3);
        loop {
            let m = tokio::select! {
                r = vr.read(&mut buf) => match r {
                    Ok(n) if n > 0 => Message::Binary(buf[..n].to_vec().into()),
                    _ => break,
                },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            if tx.send(m).await.is_err() {
                break;
            }
        }
    };
    tokio::select! { _ = up => {}, _ = down => {}, _ = tokio::time::sleep_until(deadline.into()) => {} }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);
    const LIMIT: Duration = Duration::from_secs(30 * 60);
    const IDLE: Duration = Duration::from_secs(31 * 60);

    fn tab<'a>(id: &'a str, opener: Option<&'a str>) -> Tab<'a> {
        Tab { id, opener }
    }

    fn closes<'a>(b: Backstop<'a>) -> (Vec<&'a str>, bool) {
        match b {
            Backstop::Close { tabs, blank_first } => (tabs.into_iter().map(|(t, _)| t).collect(), blank_first),
            other => panic!("expected Close, got {other:?}"),
        }
    }

    #[test]
    fn closes_only_after_the_limit() {
        let tabs = [tab("a", None), tab("b", None)];
        let none = HashSet::new();
        assert_eq!(backstop(MIN, LIMIT, Some("a"), &none, None, &tabs), Backstop::Keep);
        assert_eq!(backstop(LIMIT, LIMIT, Some("a"), &none, None, &tabs), Backstop::Keep);
        assert_eq!(closes(backstop(IDLE, LIMIT, Some("a"), &none, None, &tabs)), (vec!["a"], false));
    }

    #[test]
    fn a_pending_handoff_keeps_the_tab_and_its_popups() {
        let tabs = [tab("a", None), tab("pop", Some("a")), tab("b", None)];
        let none = HashSet::new();
        assert_eq!(backstop(IDLE, LIMIT, Some("a"), &none, Some("a"), &tabs), Backstop::Keep);
        // The handoff is on its sign-in popup.
        assert_eq!(backstop(IDLE, LIMIT, Some("a"), &none, Some("pop"), &tabs), Backstop::Keep);
        // Another agent's handoff doesn't.
        assert_eq!(closes(backstop(IDLE, LIMIT, Some("a"), &none, Some("b"), &tabs)), (vec!["a", "pop"], false));
    }

    #[test]
    fn never_closes_a_tab_another_session_names() {
        let tabs = [tab("a", None), tab("pop", Some("a")), tab("b", Some("a"))];
        let b = HashSet::from(["b"]);
        // `b` was opened from `a` (a link in a new tab) and another session works in it.
        assert_eq!(closes(backstop(IDLE, LIMIT, Some("a"), &b, None, &tabs)), (vec!["a", "pop"], false));
        // Both sessions are bound to `a` (one switched to it): nothing is the idle one's own.
        assert_eq!(backstop(IDLE, LIMIT, Some("a"), &HashSet::from(["a"]), None, &tabs), Backstop::Forget);
    }

    #[test]
    fn gone_or_unknown_tabs_are_forgotten() {
        let tabs = [tab("a", None)];
        let none = HashSet::new();
        assert_eq!(backstop(IDLE, LIMIT, Some("closed"), &none, None, &tabs), Backstop::Forget);
        assert_eq!(backstop(IDLE, LIMIT, None, &none, None, &tabs), Backstop::Forget);
    }

    #[test]
    fn follows_opener_chains_both_ways() {
        // a opened the popup p, which opened q; the session switched to p with `tab <id>`.
        let tabs = [tab("a", None), tab("p", Some("a")), tab("q", Some("p")), tab("other", None), tab("link", Some("other"))];
        let none = HashSet::new();
        let (mut got, blank) = closes(backstop(IDLE, LIMIT, Some("p"), &none, None, &tabs));
        got.sort();
        assert_eq!((got, blank), (vec!["a", "p", "q"], false));
        // Its opener belongs to another session: only the popup and its own popup go.
        let (got, _) = closes(backstop(IDLE, LIMIT, Some("p"), &HashSet::from(["a"]), None, &tabs));
        assert_eq!(got, vec!["p", "q"]);
        // A claimed popup is kept, and so is what it opened.
        let deep = [tab("a", None), tab("p", Some("a")), tab("q", Some("p"))];
        let (got, _) = closes(backstop(IDLE, LIMIT, Some("a"), &HashSet::from(["p"]), None, &deep));
        assert_eq!(got, vec!["a"]);
    }

    #[test]
    fn opener_cycles_end() {
        let tabs = [tab("a", Some("b")), tab("b", Some("a")), tab("c", None)];
        let (mut got, _) = closes(backstop(IDLE, LIMIT, Some("a"), &HashSet::new(), None, &tabs));
        got.sort();
        assert_eq!(got, vec!["a", "b"]);
    }

    #[test]
    fn the_last_tabs_get_a_blank_one_first() {
        let tabs = [tab("a", None), tab("p", Some("a"))];
        assert_eq!(closes(backstop(IDLE, LIMIT, Some("a"), &HashSet::new(), None, &tabs)), (vec!["a", "p"], true));
    }

    /// Output keeps input order, and slow items run alongside fast ones instead of in front of them.
    #[tokio::test]
    async fn in_order_is_ordered_bounded_and_unblocked() {
        let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let t0 = tokio::time::Instant::now();
        // 40 items; every 10th "hangs" for 300 ms, the rest take 1 ms.
        let out = in_order((0..40).map(|i| {
            let (running, peak) = (running.clone(), peak.clone());
            async move {
                let n = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(n, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(if i % 10 == 0 { 300 } else { 1 })).await;
                running.fetch_sub(1, Ordering::SeqCst);
                i
            }
        }))
        .await;
        assert_eq!(out, (0..40).collect::<Vec<_>>());
        assert_eq!(peak.load(Ordering::SeqCst), SCAN_PARALLEL);
        assert!(t0.elapsed() < Duration::from_millis(600), "hung items ran one after another: {:?}", t0.elapsed());
    }

    const LIMITS: IdleLimits = IdleLimits { any: Duration::from_secs(30 * 60), no_tabs: Duration::from_secs(5 * 60) };

    fn at(minutes: u64, urls: Option<&[&str]>, pending: bool) -> Option<Close> {
        verdict(false, pending, Duration::from_secs(minutes * 60 + 1), urls, &LIMITS)
    }

    #[test]
    fn only_blank_tabs_close_after_the_short_limit() {
        let blank: &[&str] = &["about:blank", "chrome://newtab/", "chrome://new-tab-page/"];
        assert_eq!(at(4, Some(blank), false), None);
        assert_eq!(at(5, Some(blank), false), Some(Close::IdleNoTabs));
        assert_eq!(at(5, Some(&[]), false), Some(Close::IdleNoTabs));
    }

    #[test]
    fn a_real_tab_keeps_the_long_limit() {
        let tabs: &[&str] = &["about:blank", "https://example.com/form"];
        assert_eq!(at(29, Some(tabs), false), None);
        assert_eq!(at(30, Some(tabs), false), Some(Close::Idle));
        assert_eq!(at(29, Some(&[""]), false), None); // a tab without a URL counts as a tab
    }

    #[test]
    fn unknown_tabs_keep_the_long_limit() {
        assert_eq!(at(29, None, false), None);
        assert_eq!(at(30, None, false), Some(Close::Idle));
    }

    #[test]
    fn a_pending_handoff_keeps_it_open() {
        assert_eq!(at(5, Some(&["about:blank"]), true), None);
        assert_eq!(at(60, Some(&["https://example.com/"]), true), None);
    }

    #[test]
    fn an_exited_browser_is_always_closed() {
        assert_eq!(verdict(true, true, Duration::ZERO, None, &LIMITS), Some(Close::Exited));
    }
}
