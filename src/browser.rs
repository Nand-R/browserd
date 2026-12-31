//! One browser: its own Xvfb display, a headful Google Chrome on a persistent profile, and
//! (during a handoff) an x11vnc on that display.
//!
//! The launch is what decides whether bot checks pass (bench/RESULTS.md): headful, no
//! automation flags, and a timezone that matches the exit IP. Agents may then drive it with
//! any CDP client.

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use crate::cdp::Cdp;
use crate::relay::{self, Relay};

pub const SCREEN: (u32, u32) = (1920, 1080);
/// Chrome's window, 2 px narrower than the screen: DataDome blocks a page as wide as the screen or
/// 1 px less, which a full-width window gives (bench/RESULTS.md, 2026-12-31).
const WINDOW: (u32, u32) = (SCREEN.0 - 2, SCREEN.1);

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

pub fn data_dir() -> PathBuf {
    home().join(".local/share/browserd")
}

fn chrome_path() -> String {
    std::env::var("BX_CHROME").unwrap_or_else(|_| {
        let local = home().join(".local/opt/google-chrome/opt/google/chrome/chrome");
        if local.exists() { local.to_string_lossy().into() } else { "google-chrome".into() }
    })
}

/// The timezone Chrome runs in. Must match where the exit IP is (riz-server: home, NL).
pub fn timezone() -> String {
    std::env::var("BX_TZ").unwrap_or_else(|_| "Europe/Amsterdam".into())
}

/// How Chrome draws WebGL. On a GPU this user can open, with a hardware Vulkan driver installed
/// (`mesa-vulkan-drivers`): ANGLE on Vulkan, so WebGL runs on the GPU and Chrome's own compositing
/// stays off Vulkan (Skia on Vulkan fails under Xvfb, which has no DRI3, and retries forever).
/// Otherwise SwiftShader, in software, which Cloudflare's challenge doesn't let through
/// (bench/RESULTS.md, 2026-12-31) and which is slow. `BX_GPU=0` forces software.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Render {
    Gpu,
    /// In software, and why.
    Software(&'static str),
}

impl Render {
    /// Read at every launch: access to the GPU can come and go while the service runs.
    pub fn detect() -> Render {
        if std::env::var("BX_GPU").is_ok_and(|v| v == "0") {
            return Render::Software("BX_GPU=0");
        }
        let nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri").into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("renderD")).map(|e| e.path()).collect();
        if nodes.is_empty() {
            return Render::Software("no GPU: no /dev/dri/renderD*");
        }
        if !nodes.iter().any(|n| std::fs::OpenOptions::new().read(true).write(true).open(n).is_ok()) {
            return Render::Software("no permission to open /dev/dri/renderD* (README, Known limits)");
        }
        // lvp is Mesa's software Vulkan: no better than SwiftShader.
        let vulkan_driver = ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"].iter().flat_map(std::fs::read_dir).flatten().flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.ends_with(".json") && !name.starts_with("lvp")
        });
        if vulkan_driver { Render::Gpu } else { Render::Software("no hardware Vulkan driver (apt install mesa-vulkan-drivers)") }
    }

    fn flags(self) -> &'static [&'static str] {
        match self {
            Render::Gpu => &["--use-angle=vulkan", "--disable-features=Vulkan", "--ignore-gpu-blocklist"],
            Render::Software(_) => &["--enable-unsafe-swiftshader"],
        }
    }
}

/// A tab that holds nothing of anyone's: Chrome's blank and new-tab pages.
pub fn blank_tab(url: &str) -> bool {
    matches!(url, "about:blank" | "chrome://newtab/" | "chrome://new-tab-page/")
}

pub struct Browser {
    pub profile: String,
    pub display: u32,
    pub port: u16,
    pub ws_url: String,
    pub cdp: Arc<Cdp>,
    /// Agents' endpoint (`bx ab`): every tab they create gets its own window.
    pub relay: Relay,
    xvfb: Child,
    chrome: Child,
    vnc: Option<(Child, PathBuf)>,
}

impl Browser {
    /// Starts Xvfb and Chrome on `dir` (created if missing).
    pub async fn launch(profile: &str, dir: &Path) -> Result<Browser> {
        std::fs::create_dir_all(dir.join("Default"))?;
        set_mode(dir, 0o700);
        // New profile: "continue where you left off", so session-only login cookies survive
        // restarts too. (The restored tabs themselves are closed below.)
        let prefs = dir.join("Default/Preferences");
        if !prefs.exists() {
            std::fs::write(&prefs, r#"{"session":{"restore_on_startup":1}}"#)?;
        }
        let listener = relay::bind().await?;
        let (mut xvfb, display) = start_xvfb().await?;
        match start_chrome(profile, dir, display).await {
            Ok((chrome, port, ws_url, cdp)) => {
                let relay = relay::serve(listener, &ws_url);
                let b = Browser { profile: profile.into(), display, port, ws_url, cdp, relay, xvfb, chrome, vnc: None };
                b.close_restored_tabs().await;
                Ok(b)
            }
            Err(e) => {
                terminate(&mut xvfb).await;
                Err(e)
            }
        }
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.chrome.try_wait(), Ok(None)) && matches!(self.xvfb.try_wait(), Ok(None))
    }

    /// Tabs left by earlier sessions would reload under Nand's cookies and pile up: once session
    /// restore settles (`Settle`), keep only one blank tab. Polls every 25 ms, for at most ~2 s.
    async fn close_restored_tabs(&self) {
        let blank = |p: &serde_json::Value| p["url"].as_str().is_some_and(blank_tab);
        let mut pages: Vec<serde_json::Value> = vec![];
        let mut settle = Settle::default();
        for _ in 0..80 {
            let now = self.cdp.pages().await.ok();
            let done = settle.poll(now.as_ref().map(Vec::len));
            pages = now.unwrap_or(pages);
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if pages.len() == 1 && blank(&pages[0]) {
            return;
        }
        let created = self.cdp.call("Target.createTarget", json!({ "url": "about:blank" }), None).await;
        if created.is_err() {
            return; // never close the last tab: Chrome would exit
        }
        for p in pages {
            let _ = self.cdp.call("Target.closeTarget", json!({ "targetId": p["targetId"] }), None).await;
        }
    }

    /// Unix socket of an x11vnc on this display, started on first use.
    pub async fn vnc_socket(&mut self, run_dir: &Path) -> Result<PathBuf> {
        if let Some((child, sock)) = &mut self.vnc
            && matches!(child.try_wait(), Ok(None))
        {
            return Ok(sock.clone());
        }
        let sock = run_dir.join(format!("vnc-{}.sock", self.profile));
        let _ = std::fs::remove_file(&sock);
        let child = Command::new("x11vnc")
            .args(["-display", &format!(":{}", self.display), "-unixsock"])
            .arg(&sock)
            // No TCP port (IPv4: -rfbport 0, IPv6: -rfbportv6 -1): the only way in is the socket in
            // our 0700 run dir. Otherwise x11vnc 0.9.17 listens on [::]:5900 with no password
            // (-no6 and -noipv6 don't stop it).
            // -noshm: x11vnc's SysV segments (62 per run) leak whenever it's killed, and the
            // system-wide limit (4096) once ran out after a day of handoffs, so x11vnc couldn't start.
            .args(["-rfbport", "0", "-rfbportv6", "-1", "-noshm", "-forever", "-shared", "-nopw", "-quiet", "-noxdamage", "-nossl"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("x11vnc did not start")?;
        wait_for(|| sock.exists(), "x11vnc socket").await?;
        self.vnc = Some((child, sock.clone()));
        Ok(sock)
    }

    pub fn stop_vnc(&mut self) {
        if let Some((_, sock)) = self.vnc.take() {
            let _ = std::fs::remove_file(sock); // the child is killed on drop
        }
    }

    /// Closes Chrome gracefully so the profile (cookies, sessions) is flushed, then Xvfb.
    /// Bounded to ~20 s so a service stop fits systemd's deadline.
    pub async fn close(mut self) {
        self.stop_vnc();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.cdp.call("Browser.close", json!({}), None)).await;
        if tokio::time::timeout(Duration::from_secs(12), self.chrome.wait()).await.is_err() {
            terminate(&mut self.chrome).await;
        }
        terminate(&mut self.xvfb).await;
    }
}

/// When Chrome's session restore is done: the same tab count three polls in a row (~50 ms).
/// Chrome's first answer already lists every restored tab (bench/RESULTS.md, 2026-12-26). An
/// empty answer (restore hasn't run yet: a running Chrome always has a tab) or a failed one
/// (`None`) never counts.
#[derive(Default)]
struct Settle {
    count: usize,
    same: u32,
}

impl Settle {
    fn poll(&mut self, count: Option<usize>) -> bool {
        match count {
            Some(n) if n > 0 && n == self.count => self.same += 1,
            _ => *self = Settle { count: count.unwrap_or(0), same: 0 },
        }
        self.same >= 2
    }
}

/// A raw X11 connection to a profile's Xvfb (it runs without auth): just the few requests the
/// handoff and `bx dismiss` need (which window holds the keyboard, raising one, a key press).
struct X(tokio::net::UnixStream);

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

impl X {
    async fn open(display: u32) -> Option<X> {
        let mut s = tokio::net::UnixStream::connect(format!("/tmp/.X11-unix/X{display}")).await.ok()?;
        // Little-endian, protocol 11.0, no auth.
        s.write_all(&[b'l', 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0]).await.ok()?;
        let mut head = [0u8; 8];
        s.read_exact(&mut head).await.ok()?;
        if head[0] != 1 {
            return None;
        }
        let mut setup = vec![0u8; u16::from_le_bytes([head[6], head[7]]) as usize * 4];
        s.read_exact(&mut setup).await.ok()?;
        Some(X(s))
    }

    async fn send(&mut self, op: u8, data: u8, args: &[u32]) -> Option<()> {
        let mut r = vec![op, data];
        r.extend((1 + args.len() as u16).to_le_bytes());
        args.iter().for_each(|a| r.extend(a.to_le_bytes()));
        self.0.write_all(&r).await.ok()
    }

    /// A request with a reply: its 32-byte head and any extra data (an error has none).
    async fn ask(&mut self, op: u8, args: &[u32]) -> Option<([u8; 32], Vec<u8>)> {
        self.send(op, 0, args).await?;
        let mut head = [0u8; 32];
        // Events come to every client unasked (a key press sends MappingNotify): skip them.
        loop {
            self.0.read_exact(&mut head).await.ok()?;
            match head[0] & 0x7f {
                0 => return None, // an error
                1 => break,
                35 => {
                    // GenericEvent: longer than 32 bytes.
                    let mut rest = vec![0u8; u32_at(&head, 4) as usize * 4];
                    self.0.read_exact(&mut rest).await.ok()?;
                }
                _ => {}
            }
        }
        let mut extra = vec![0u8; u32_at(&head, 4) as usize * 4];
        self.0.read_exact(&mut extra).await.ok()?;
        Some((head, extra))
    }
}

/// The keyboard on `display`: (its top-level X window, the window that one belongs to). They
/// differ for a dialog of Chrome's own (file picker, print: `WM_TRANSIENT_FOR`). With no window
/// manager, Chrome gives the keyboard to its active window, so this tells which window he is in
/// when no page has focus (an address bar or a dialog has it).
pub async fn x_focus(display: u32) -> Option<(u32, u32)> {
    let ask = async {
        let mut x = X::open(display).await?;
        let (reply, _) = x.ask(43, &[]).await?; // GetInputFocus
        let mut w = u32_at(&reply, 8);
        // Up to the top-level window (a child of the root): QueryTree gives root and parent.
        for _ in 0..8 {
            let (tree, _) = x.ask(15, &[w]).await?;
            let (root, parent) = (u32_at(&tree, 8), u32_at(&tree, 12));
            if parent == root || parent == 0 {
                break;
            }
            w = parent;
        }
        // GetProperty(w, WM_TRANSIENT_FOR = 68, type WINDOW = 33, offset 0, length 1).
        match x.ask(20, &[w, 68, 33, 0, 1]).await? {
            (prop, data) if prop[1] == 32 && data.len() >= 4 && u32_at(&data, 0) != 0 => Some((w, u32_at(&data, 0))),
            _ => Some((w, w)),
        }
    };
    tokio::time::timeout(Duration::from_millis(300), ask).await.ok().flatten()
}

/// The title Chrome gave top-level `window` (`_NET_WM_NAME`, UTF-8; it sets no `WM_NAME`).
pub async fn x_name(display: u32, window: u32) -> Option<String> {
    let ask = async {
        let mut x = X::open(display).await?;
        let mut atom = async |name: &[u8]| {
            // InternAtom: the name's length, then the name padded to 4 bytes.
            let mut args = vec![name.len() as u32];
            args.extend(name.chunks(4).map(|c| u32_at(&[c, &[0; 4][c.len()..]].concat(), 0)));
            x.ask(16, &args).await.map(|(r, _)| u32_at(&r, 8))
        };
        let (prop, utf8) = (atom(b"_NET_WM_NAME").await?, atom(b"UTF8_STRING").await?);
        let (head, data) = x.ask(20, &[window, prop, utf8, 0, 256]).await?; // GetProperty, up to 1 KiB
        let len = (u32_at(&head, 16) as usize).min(data.len());
        Some(String::from_utf8_lossy(&data[..len]).into_owned())
    };
    tokio::time::timeout(Duration::from_millis(300), ask).await.ok().flatten()
}

/// The topmost shown dialog of Chrome's own (file picker) that belongs to top-level window `owner`.
pub async fn x_dialog_of(display: u32, owner: u32) -> Option<u32> {
    let ask = async {
        let mut x = X::open(display).await?;
        let (tree, _) = x.ask(15, &[owner]).await?;
        let (_, kids) = x.ask(15, &[u32_at(&tree, 8)]).await?; // the root's children, bottom to top
        let mut found = None;
        for w in kids.as_chunks::<4>().0.iter().map(|c| u32_at(c, 0)) {
            let Some((prop, data)) = x.ask(20, &[w, 68, 33, 0, 1]).await else { continue };
            if prop[1] == 32 && data.len() >= 4 && u32_at(&data, 0) == owner {
                // GetWindowAttributes: map state 2 is shown.
                if x.ask(3, &[w]).await.is_some_and(|(attrs, _)| attrs[26] == 2) {
                    found = Some(w);
                }
            }
        }
        found
    };
    tokio::time::timeout(Duration::from_millis(500), ask).await.ok().flatten()
}

/// Puts `window` (his file picker) back on top with the keyboard, after his browser window was
/// raised over another agent's.
pub async fn x_raise(display: u32, window: u32) {
    let go = async {
        let mut x = X::open(display).await?;
        x.send(12, 0, &[window, 0x40, 0]).await?; // ConfigureWindow: stack mode Above
        x.send(42, 2, &[window, 0]).await?; // SetInputFocus, revert to parent, now
        x.ask(43, &[]).await // a reply: both were handled
    };
    let _ = tokio::time::timeout(Duration::from_millis(300), go).await;
}

/// Presses Escape as a real key (XTEST) in whichever window has the keyboard. It closes Chrome's
/// own dialogs, which page-level key presses (CDP) never reach: the passkey / security key prompt.
pub async fn x_escape(display: u32) -> Result<()> {
    let go = async {
        let mut x = X::open(display).await?;
        // QueryExtension("XTEST"): the name's length, then the name padded to 4 bytes.
        let (ext, _) = x.ask(98, &[5, u32::from_le_bytes(*b"XTES"), u32::from_le_bytes(*b"T\0\0\0")]).await?;
        if ext[8] != 1 {
            return None;
        }
        // XTestFakeInput: KeyPress (2) then KeyRelease (3) of keycode 9, Escape in Xvfb's keymap.
        for kind in [2u32, 3] {
            x.send(ext[9], 2, &[kind | 9 << 8, 0, 0, 0, 0, 0, 0, 0]).await?;
        }
        x.ask(43, &[]).await // a reply: the key was handled
    };
    tokio::time::timeout(Duration::from_millis(500), go).await.ok().flatten().map(|_| ()).context("could not press Escape on the browser's screen")
}

/// Xvfb on a display it picks itself (`-displayfd`), so concurrent launches never collide.
async fn start_xvfb() -> Result<(Child, u32)> {
    let (mut reader, writer) = std::io::pipe()?;
    let wfd = writer.as_raw_fd();
    let mut cmd = Command::new("Xvfb");
    cmd.args(["-displayfd", "3", "-screen", "0", &format!("{}x{}x24", SCREEN.0, SCREEN.1), "-nolisten", "tcp", "-dpi", "96"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // SAFETY: dup2 is async-signal-safe; it puts the pipe's write end at fd 3 for Xvfb.
    unsafe {
        cmd.pre_exec(move || {
            // dup2 onto itself keeps CLOEXEC, so clear it explicitly in that case.
            let ok = if wfd == 3 { libc::fcntl(3, libc::F_SETFD, 0) } else { libc::dup2(wfd, 3) };
            if ok < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        });
    }
    let mut child = cmd.spawn().context("Xvfb did not start")?;
    drop(writer);
    let display = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut s = String::new();
        let mut byte = [0u8; 1];
        while reader.read(&mut byte).map(|n| n == 1).unwrap_or(false) && byte[0] != b'\n' {
            s.push(byte[0] as char);
        }
        s.trim().parse::<u32>()
    });
    match tokio::time::timeout(Duration::from_secs(10), display).await {
        Ok(Ok(Ok(n))) => Ok((child, n)),
        _ => {
            terminate(&mut child).await;
            bail!("Xvfb did not report a display")
        }
    }
}

async fn start_chrome(profile: &str, dir: &Path, display: u32) -> Result<(Child, u16, String, Arc<Cdp>)> {
    let port = profile_port(dir)?;
    let logs = data_dir().join("logs");
    std::fs::create_dir_all(&logs)?;
    let log_path = logs.join(format!("{profile}.log"));
    // Appended, so the previous run's crash reason survives a relaunch; restarted past 5 MB.
    let big = std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 5 << 20);
    let mut log = tokio::fs::OpenOptions::new().create(true).append(!big).write(true).truncate(big).open(&log_path).await?;
    let mut chrome = Command::new(chrome_path())
        .args([
            format!("--user-data-dir={}", dir.display()),
            format!("--remote-debugging-port={port}"),
            format!("--window-size={},{}", WINDOW.0, WINDOW.1),
        ])
        .args([
            "--window-position=0,0",
            "--no-first-run",
            "--no-default-browser-check",
            // navigator.webdriver stays false. Never add --enable-automation.
            "--disable-blink-features=AutomationControlled",
            // No keyring on a headless server; without this Chrome waits on one.
            "--password-store=basic",
            "--hide-crash-restore-bubble",
            // Agents share one window: background tabs must keep running (timers, checks).
            "--disable-renderer-backgrounding",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
        ])
        .args(Render::detect().flags())
        .env_clear()
        .envs(["HOME", "PATH", "LANG", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"].into_iter().filter_map(|k| std::env::var(k).ok().map(|v| (k, v))))
        .env("DISPLAY", format!(":{display}"))
        .env("TZ", timezone())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Chrome did not start (set BX_CHROME to its path)")?;

    // This child's own stderr announces its DevTools address (on whichever interface it bound), so
    // we never attach to another process on the port or another launch's line in a shared log.
    // The pipe is copied to the log for Chrome's whole life.
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let mut lines = tokio::io::BufReader::new(chrome.stderr.take().context("no stderr")?).lines();
    tokio::spawn(async move {
        let mut tx = Some(tx);
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(url) = line.strip_prefix("DevTools listening on ") {
                tx.take().map(|t| t.send(url.trim().to_string()));
            }
            let _ = log.write_all(format!("{line}\n").as_bytes()).await;
        }
    });
    let ws_url = match tokio::time::timeout(Duration::from_secs(30), rx).await {
        Ok(Ok(url)) => url,
        Ok(Err(_)) => {
            terminate(&mut chrome).await;
            bail!("Chrome exited before DevTools came up; see {}", log_path.display());
        }
        Err(_) => {
            terminate(&mut chrome).await;
            bail!("Chrome's DevTools did not come up in 30 s (port {port} taken?); see {}", log_path.display());
        }
    };
    let cdp = match Cdp::connect(&ws_url).await {
        Ok(c) => c,
        Err(e) => {
            terminate(&mut chrome).await;
            return Err(e);
        }
    };
    Ok((chrome, port, ws_url, cdp))
}

/// The profile keeps its CDP port across launches, so an agent's `bx port` stays valid after a
/// restart or idle close. A new one is picked only if the saved one is taken.
fn profile_port(dir: &Path) -> Result<u16> {
    let file = dir.join("bx-port");
    if let Some(p) = std::fs::read_to_string(&file).ok().and_then(|s| s.trim().parse::<u16>().ok())
        && std::net::TcpListener::bind(("127.0.0.1", p)).is_ok()
    {
        return Ok(p);
    }
    let p = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    std::fs::write(&file, p.to_string())?;
    Ok(p)
}

/// SIGTERM, then SIGKILL after 3 s. Xvfb removes its lock and socket on SIGTERM.
async fn terminate(child: &mut Child) {
    if let Some(pid) = child.id() {
        // SAFETY: plain kill(2) on our own child's pid.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        if tokio::time::timeout(Duration::from_secs(3), child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
}

/// What a page shows: "error" (Chrome's own error page: the site didn't answer), "challenge" (a
/// human/bot check), "blocked", or "ok". Text-based, so a page
/// that merely mentions these phrases also reads as a challenge: confirm with a snapshot.
pub const DETECT: &str = r#"(() => {
  if (location.protocol === 'chrome-error:') return 'error';
  const t = document.title || '', b = (document.body && document.body.innerText) || '';
  if (/just a moment|even geduld|attention required|een moment/i.test(t) ||
      /verify you are human|controleer of u een mens|performing security verification|beveiligingsverificatie|i'm not a robot|ik ben geen robot|press (and|&) hold/i.test(b) ||
      [...document.querySelectorAll('iframe[src*="challenges.cloudflare.com"], iframe[src*="recaptcha"], iframe[src*="hcaptcha"], #px-captcha, iframe[src*="captcha-delivery"]')]
        .some(f => !/size=invisible/.test(f.src || '') && f.getBoundingClientRect().width > 60 && f.getBoundingClientRect().height > 40))
    return 'challenge';
  if (/access denied|403 forbidden|you have been blocked|unusual traffic|ongebruikelijk verkeer/i.test(t + ' ' + b.slice(0, 1000))) return 'blocked';
  return 'ok';
})()"#;

async fn wait_for(ready: impl Fn() -> bool, what: &str) -> Result<()> {
    // x11vnc's socket appears in ~30-45 ms: a fine poll saves most of a 100 ms step per handoff.
    for _ in 0..1000 {
        if ready() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    bail!("{what} did not appear in 10 s")
}

pub fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(test)]
mod tests {
    use super::Settle;

    fn settles_after(polls: &[Option<usize>]) -> Option<usize> {
        let mut s = Settle::default();
        polls.iter().position(|&p| s.poll(p))
    }

    #[test]
    fn empty_or_failed_answers_never_settle() {
        assert_eq!(settles_after(&[Some(0); 10]), None);
        assert_eq!(settles_after(&[None; 10]), None);
        assert_eq!(settles_after(&[None, Some(0), None, Some(0), None]), None);
    }

    #[test]
    fn settles_on_three_equal_answers() {
        assert_eq!(settles_after(&[Some(4), Some(4), Some(4)]), Some(2));
        assert_eq!(settles_after(&[Some(0), None, Some(4), Some(4), Some(4)]), Some(4));
        // A failed poll in between starts the count again.
        assert_eq!(settles_after(&[Some(4), Some(4), None, Some(4), Some(4), Some(4)]), Some(5));
        assert_eq!(settles_after(&[Some(1), Some(3), Some(3), Some(3)]), Some(3));
    }
}
