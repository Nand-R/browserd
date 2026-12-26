//! `bx ab -- download <sel> <path>`. agent-browser refuses `download` over `--cdp` (the remote
//! browser names the file), but Chrome runs on this machine, so bx saves it: it points the
//! browser's downloads at a fresh 0700 dir, runs `click <sel>` in the agent's session, and moves
//! the file the agent's tab started to `<path>`, owner-only and never over an existing file.
//!
//! The setting is browser-wide, so while it is armed every tab's download lands in that dir. One
//! download is armed per browser at a time (a lock); other tabs' downloads in the window are moved
//! to ~/Downloads, where they would have gone anyway.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::cdp::Cdp;

/// agent-browser's global options that take a value (0.45, `agent-browser --help`). The command
/// is the first argument that is neither an option nor one of these options' values.
const VALUED: &[&str] = &[
    "--action-policy", "--allowed-domains", "--args", "--ca-cert", "--capture", "--cdp", "--cdp-headers", "--color-scheme", "--config",
    "--confirm-actions", "--device", "--download-path", "--enable", "--engine", "--executable-path", "--extension", "--headers",
    "--idle-timeout", "--init-script", "--input-mode", "--max-output", "--model", "--namespace", "--profile", "--provider", "-p",
    "--proxy", "--proxy-bypass", "--restore-check-fn", "--restore-check-text", "--restore-check-url", "--restore-save",
    "--screenshot-dir", "--screenshot-format", "--screenshot-quality", "--session", "--session-name", "--state", "--user-agent",
];

/// How long the click may take to start a download, and a started one to send no progress.
const IDLE: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq)]
pub struct Download {
    /// The options before `download`, kept for the click.
    globals: Vec<String>,
    selector: String,
    path: String,
}

fn command_index(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "--" {
            return (i + 1 < args.len()).then_some(i + 1);
        }
        if !a.starts_with('-') {
            return Some(i);
        }
        i += 1;
        // A switch takes an optional true/false (`--json false`).
        if VALUED.contains(&a.as_str()) || args.get(i).is_some_and(|v| v == "true" || v == "false") {
            i += 1;
        }
    }
    None
}

/// The agent-browser `download` command in `bx ab`'s args, or None for any other command.
pub fn parse(args: &[String]) -> Result<Option<Download>> {
    let Some(i) = command_index(args) else { return Ok(None) };
    if args[i] != "download" {
        return Ok(None);
    }
    let rest = &args[i + 1..];
    let operands: Vec<&String> = match rest.iter().position(|a| a == "--") {
        Some(j) => rest[..j].iter().chain(&rest[j + 1..]).collect(),
        None => rest.iter().collect(),
    };
    if let Some(o) = rest.iter().take_while(|a| *a != "--").find(|a| a.starts_with('-')) {
        bail!("`download` takes no option {o} here; put options before `download`");
    }
    let [selector, path] = operands[..] else { bail!("usage: bx ab -s <session> -- download <selector> <path>") };
    Ok(Some(Download { globals: args[..i].to_vec(), selector: selector.clone(), path: path.clone() }))
}

#[derive(Debug, PartialEq)]
enum Ev {
    Began { guid: String, ours: bool, name: String },
    Progress { guid: String, received: u64 },
    Ended { guid: String, completed: bool },
}

/// A download event; `ours` when it started in one of the agent's frames.
fn classify(ev: &Value, frames: &HashSet<String>) -> Option<Ev> {
    let p = &ev["params"];
    let guid = p["guid"].as_str()?.to_string();
    match ev["method"].as_str()? {
        "Browser.downloadWillBegin" => {
            let ours = p["frameId"].as_str().is_some_and(|f| frames.contains(f));
            Some(Ev::Began { guid, ours, name: p["suggestedFilename"].as_str().unwrap_or_default().to_string() })
        }
        "Browser.downloadProgress" => match p["state"].as_str()? {
            "completed" => Some(Ev::Ended { guid, completed: true }),
            "canceled" => Some(Ev::Ended { guid, completed: false }),
            _ => Some(Ev::Progress { guid, received: p["receivedBytes"].as_f64().unwrap_or_default() as u64 }),
        },
        _ => None,
    }
}

/// Downloads seen while armed: the agent's (the first from its frames) and other tabs'.
struct Seen {
    ours: Option<String>,
    /// The agent's download's size, and since when (the click, before it began). Chrome repeats
    /// progress events every half second, also while a download is stalled.
    received: (u64, Instant),
    ended: HashMap<String, bool>,
    others: HashMap<String, String>,
}

impl Seen {
    fn new() -> Self {
        Seen { ours: None, received: (0, Instant::now()), ended: HashMap::new(), others: HashMap::new() }
    }

    fn add(&mut self, ev: Ev) {
        match ev {
            Ev::Began { guid, ours: true, .. } if self.ours.is_none() => (self.ours, self.received) = (Some(guid), (0, Instant::now())),
            Ev::Began { guid, name, .. } => drop(self.others.insert(guid, name)),
            Ev::Progress { guid, received } if self.ours.as_ref() == Some(&guid) && received != self.received.0 => self.received = (received, Instant::now()),
            Ev::Progress { .. } => {}
            Ev::Ended { guid, completed } => drop(self.ended.insert(guid, completed)),
        }
    }

    /// When the agent's download has gone 60 s without starting or growing.
    fn stalls_at(&self) -> Instant {
        self.received.1 + IDLE
    }

    fn ours_ended(&self) -> Option<bool> {
        self.ended.get(self.ours.as_ref()?).copied()
    }

    /// Any download still writing into the dir (ours too, until a cancel took).
    fn running(&self) -> bool {
        self.others.keys().chain(&self.ours).any(|g| !self.ended.contains_key(g))
    }
}

/// Saves the file the click on `d.selector` downloads to `d.path`; prints like `bx shot`.
pub async fn run(profile: &str, session: &str, d: Download) -> Result<Value> {
    // Checked first, so a taken path fails before anything is clicked; created only at the end,
    // so a bx killed meanwhile leaves nothing there.
    let dest = Path::new(&d.path);
    if dest.symlink_metadata().is_ok() {
        bail!("{} already exists (save to a new file)", d.path);
    }
    let parent = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !parent.is_dir() {
        bail!("no directory {}", parent.display());
    }
    let bytes = save(profile, session, &d).await?;
    Ok(json!({ "saved": d.path, "bytes": bytes }))
}

async fn save(profile: &str, session: &str, d: &Download) -> Result<u64> {
    let base = crate::ab_base(profile, session).await?;
    let target = crate::session_tab(profile, session).await?;
    let v = crate::call("POST", "/start", json!({ "profile": profile })).await?;
    let _lock = lock(profile).await?;
    let cdp = Cdp::connect(v["ws"].as_str().context("no ws url")?).await?;
    let frames = frames(&cdp, &target).await?;
    let dir = fresh_dir()?;
    let mut events = cdp.events();
    // Chrome also resets this when our connection closes, should bx die while armed.
    let arm = json!({ "behavior": "allowAndName", "downloadPath": dir, "eventsEnabled": true });
    let mut seen = Seen::new();
    let ours = match cdp.call("Browser.setDownloadBehavior", arm, None).await {
        Ok(_) => click_and_wait(&base, d, &frames, &mut events, &mut seen).await,
        Err(e) => Err(e),
    };
    if let (Err(_), Some(guid)) = (&ours, &seen.ours) {
        let _ = cdp.call("Browser.cancelDownload", json!({ "guid": guid }), None).await; // stalled: drop the part file
    }
    let _ = cdp.call("Browser.setDownloadBehavior", json!({ "behavior": "default" }), None).await;
    // Other tabs' downloads that began while armed still write into `dir`: let them finish.
    let until = Instant::now() + IDLE;
    while seen.running() {
        let Some(ev) = next(&mut events, until).await else { break };
        if let Some(ev) = classify(&ev, &frames) {
            seen.add(ev);
        }
    }
    hand_over(&dir, &seen);
    let bytes = ours.and_then(|guid| {
        let n = copy_new(&dir.join(&guid), Path::new(&d.path))?;
        let _ = std::fs::remove_file(dir.join(&guid));
        Ok(n)
    });
    if std::fs::remove_dir(&dir).is_err() {
        eprintln!("bx: an unfinished download is left in {} (removed after an hour)", dir.display());
    }
    bytes
}

/// Clicks in the agent's session and returns the guid of the download its tab started.
async fn click_and_wait(base: &[String], d: &Download, frames: &HashSet<String>, events: &mut broadcast::Receiver<Value>, seen: &mut Seen) -> Result<String> {
    let args = [base, &d.globals, &["click".into(), d.selector.clone()]].concat();
    let out = crate::run_ab(&args).await.context("agent-browser did not run")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).trim());
    }
    loop {
        match seen.ours_ended() {
            Some(true) => return Ok(seen.ours.clone().unwrap_or_default()),
            Some(false) => bail!("the download was cancelled"),
            None => {}
        }
        let Some(ev) = next(events, seen.stalls_at()).await else {
            bail!(match seen.ours {
                None => "the click started no download in your tab within 60 s",
                Some(_) => "the download stopped making progress for 60 s",
            });
        };
        if let Some(ev) = classify(&ev, frames) {
            seen.add(ev);
        }
    }
}

/// Copies `src` to a new owner-only file `dest`, never over an existing one.
fn copy_new(src: &Path, dest: &Path) -> Result<u64> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut to = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dest).with_context(|| format!("cannot create {}", dest.display()))?;
    let n = std::io::copy(&mut File::open(src).context("the downloaded file is missing")?, &mut to).and_then(|n| to.sync_all().map(|_| n));
    if n.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    Ok(n?)
}

/// The next event before `until`; None when it passed or the browser closed.
async fn next(events: &mut broadcast::Receiver<Value>, until: Instant) -> Option<Value> {
    loop {
        match tokio::time::timeout(until.saturating_duration_since(Instant::now()), events.recv()).await {
            Ok(Ok(v)) => return Some(v),
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => return None,
        }
    }
}

/// One armed download per browser: two would each point Chrome at their own dir.
async fn lock(profile: &str) -> Result<File> {
    let f = File::create(crate::daemon::run_dir().join(format!("download-{profile}.lock")))?;
    let until = Instant::now() + IDLE;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(_) => bail!("another agent's download is running on this browser; retry in a minute"),
        }
    }
}

/// The tab's frame ids (a download from an iframe names the iframe).
async fn frames(cdp: &Cdp, target: &str) -> Result<HashSet<String>> {
    fn walk(t: &Value, ids: &mut HashSet<String>) {
        ids.extend(t["frame"]["id"].as_str().map(String::from));
        t["childFrames"].as_array().into_iter().flatten().for_each(|c| walk(c, ids));
    }
    let a = cdp.call("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None).await?;
    let sid = a["sessionId"].as_str().context("no session id")?.to_string();
    let tree = cdp.call("Page.getFrameTree", json!({}), Some(&sid)).await;
    let _ = cdp.call("Target.detachFromTarget", json!({ "sessionId": sid }), None).await;
    let mut ids = HashSet::from([target.to_string()]);
    walk(&tree?["frameTree"], &mut ids);
    Ok(ids)
}

/// A new 0700 dir on disk (not the RAM-backed run dir: downloads can be large). Dirs left over an
/// hour (a killed bx) are removed, so files don't stay there.
fn fresh_dir() -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let mut b = [0u8; 8];
    getrandom::fill(&mut b)?;
    let parent = crate::browser::data_dir().join("downloads");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&parent)?;
    let stale = |e: &std::fs::DirEntry| e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(3600));
    for e in std::fs::read_dir(&parent)?.flatten().filter(stale) {
        let _ = std::fs::remove_dir_all(e.path());
    }
    let dir = parent.join(b.iter().map(|x| format!("{x:02x}")).collect::<String>());
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// Other tabs' finished downloads go to ~/Downloads under their own names, as without bx.
fn hand_over(dir: &Path, seen: &Seen) {
    let downloads = crate::browser::home().join("Downloads");
    for (guid, name) in seen.others.iter().filter(|(g, _)| seen.ended.get(*g) == Some(&true)) {
        let name = Path::new(name).file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty()).unwrap_or("download");
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
            _ => (name, String::new()),
        };
        let _ = std::fs::create_dir_all(&downloads);
        // A hard link never replaces an existing file; Chrome numbers duplicates the same way.
        let src = dir.join(guid);
        let free = (0..100).map(|n| downloads.join(if n == 0 { name.to_string() } else { format!("{stem} ({n}){ext}") }));
        let linked = free.into_iter().find_map(|to| match std::fs::hard_link(&src, &to) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
            r => Some(r.is_ok()), // another filesystem: it stays in `dir`
        });
        if linked == Some(true) {
            let _ = std::fs::remove_file(&src);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn finds_download_as_agent_browser_parses_it() {
        let d = |s: &str| parse(&args(s)).unwrap();
        let want = |g: &str, sel: &str, path: &str| Some(Download { globals: args(g), selector: sel.into(), path: path.into() });
        assert_eq!(d("download #dl /tmp/x.txt"), want("", "#dl", "/tmp/x.txt"));
        assert_eq!(d("--json download @e3 out.csv"), want("--json", "@e3", "out.csv"));
        assert_eq!(d("--json false --max-output 500 download a b"), want("--json false --max-output 500", "a", "b"));
        assert_eq!(d("download -- a -out.txt"), want("", "a", "-out.txt"));
        // A value that reads `download` is not the command.
        assert_eq!(d("--user-agent download click a"), None);
        assert_eq!(d("click download"), None);
        assert_eq!(d("eval 'download a b'"), None);
        assert_eq!(d("--headed"), None);
        assert!(parse(&args("download a")).is_err());
        assert!(parse(&args("download --timeout 5 a b")).is_err());
    }

    #[test]
    fn only_our_frames_downloads_are_ours() {
        let frames = HashSet::from(["TAB".to_string(), "IFRAME".to_string()]);
        let begin = |frame: &str| json!({ "method": "Browser.downloadWillBegin", "params": { "frameId": frame, "guid": "g1", "url": "blob:x", "suggestedFilename": "x.txt" } });
        let began = |ours| Some(Ev::Began { guid: "g1".into(), ours, name: "x.txt".into() });
        assert_eq!(classify(&begin("TAB"), &frames), began(true));
        assert_eq!(classify(&begin("IFRAME"), &frames), began(true));
        assert_eq!(classify(&begin("OTHER"), &frames), began(false));
        let progress = |state: &str| json!({ "method": "Browser.downloadProgress", "params": { "guid": "g1", "state": state, "receivedBytes": 1, "totalBytes": 1 } });
        assert_eq!(classify(&progress("inProgress"), &frames), Some(Ev::Progress { guid: "g1".into(), received: 1 }));
        assert_eq!(classify(&progress("completed"), &frames), Some(Ev::Ended { guid: "g1".into(), completed: true }));
        assert_eq!(classify(&progress("canceled"), &frames), Some(Ev::Ended { guid: "g1".into(), completed: false }));
        assert_eq!(classify(&json!({ "method": "Target.detachedFromTarget", "params": {} }), &frames), None);
    }

    #[test]
    fn the_first_download_from_our_tab_is_ours_and_the_rest_go_to_others() {
        let mut s = Seen::new();
        s.add(Ev::Began { guid: "a".into(), ours: false, name: "theirs.pdf".into() });
        s.add(Ev::Began { guid: "b".into(), ours: true, name: "mine.txt".into() });
        s.add(Ev::Began { guid: "c".into(), ours: true, name: "second.txt".into() });
        assert_eq!(s.ours.as_deref(), Some("b"));
        assert_eq!(s.ours_ended(), None);
        // Only the agent's download growing moves its stall deadline.
        let at = s.stalls_at();
        s.add(Ev::Progress { guid: "a".into(), received: 5 });
        s.add(Ev::Progress { guid: "b".into(), received: 0 });
        assert_eq!(s.stalls_at(), at);
        std::thread::sleep(Duration::from_millis(2));
        s.add(Ev::Progress { guid: "b".into(), received: 7 });
        assert!(s.stalls_at() > at);
        s.add(Ev::Ended { guid: "b".into(), completed: true });
        assert_eq!(s.ours_ended(), Some(true));
        assert!(s.running());
        s.add(Ev::Ended { guid: "a".into(), completed: true });
        s.add(Ev::Ended { guid: "c".into(), completed: false });
        assert!(!s.running());
    }
}
