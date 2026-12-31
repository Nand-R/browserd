//! `bx bench`: every site case in `sites/` through the same launch path the service uses.
//! Fresh cases launch their own browser on a throwaway profile; signed-in cases (`profile = …`)
//! run in the service's browser for that profile, never a second Chrome on it. Cases are driven
//! the way agents drive pages: agent-browser through the relay.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::browser::{Browser, DETECT, Render, data_dir};
use crate::cdp::Cdp;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    url: String,
    /// Regex (case-insensitive) that the page's visible text must match.
    pass: Option<String>,
    /// Or a JS expression that must be truthy.
    pass_js: Option<String>,
    /// Run on this persistent profile (through the service) to check a sign-in still holds.
    profile: Option<String>,
    /// Run in a hidden background tab (another tab in front in the same window), over raw CDP.
    /// Otherwise the case runs as an agent: agent-browser through the relay, in its own window.
    background: Option<bool>,
    #[serde(default)]
    note: String,
    /// Why this case fails today. It still runs and reports, but doesn't fail the bench, so an
    /// open gap doesn't block releases. Remove it once the case passes.
    known_failure: Option<String>,
}

/// `BX_SITES`, else the checkout this binary was built from, else the installed copy (install.sh).
pub fn sites_dir() -> PathBuf {
    if let Ok(d) = std::env::var("BX_SITES") {
        return PathBuf::from(d);
    }
    let built = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/sites"));
    if built.is_dir() {
        return built;
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/browserd/app/sites")
}

pub async fn run(names: Vec<String>, runs: u32, fresh_only: bool, list: bool) -> Result<bool> {
    anyhow::ensure!(runs >= 1, "--runs must be at least 1");
    let dir = sites_dir();
    let mut cases: Vec<(String, Case)> = vec![];
    let mut all = vec![];
    for entry in std::fs::read_dir(&dir).with_context(|| format!("no sites dir {}", dir.display()))? {
        let path = entry?.path();
        let Some(name) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
        if path.extension().is_none_or(|e| e != "toml") {
            continue;
        }
        all.push(name.clone());
        if !names.is_empty() && !names.contains(&name) {
            continue;
        }
        let case: Case = toml::from_str(&std::fs::read_to_string(&path)?).with_context(|| format!("{}", path.display()))?;
        anyhow::ensure!(case.pass.is_some() || case.pass_js.is_some(), "{}: needs `pass` or `pass_js`", path.display());
        if fresh_only && case.profile.is_some() {
            continue;
        }
        cases.push((name, case));
    }
    // A misspelled name must not vanish behind the ones that matched.
    let unknown: Vec<_> = names.iter().filter(|n| !all.contains(n)).collect();
    anyhow::ensure!(unknown.is_empty(), "no such case: {unknown:?} (see `bx bench --list`)");
    cases.sort_by(|a, b| a.0.cmp(&b.0));
    anyhow::ensure!(!cases.is_empty(), "no matching cases in {}", dir.display());
    if list {
        cases.iter().for_each(|(name, _)| println!("{name}"));
        return Ok(true);
    }

    // Results stay out of the repo; copy notable ones into bench/RESULTS.md by hand.
    let results = data_dir().join("bench.jsonl");
    std::fs::create_dir_all(data_dir())?;
    let mut all_pass = true;
    if let Render::Software(why) = Render::detect() {
        println!("WebGL runs in software ({why}): expect the Cloudflare cases to fail");
    }
    println!("{:<22} {:<8} runs (state, seconds)", "case", "result");
    for (name, case) in &cases {
        // A known failure sits out the 45 s poll on every run and can't fail the bench: once is
        // enough to see whether it still fails, unless it was named (someone is working on it).
        let runs = if case.known_failure.is_some() && !names.contains(name) { 1 } else { runs };
        let mut cells = vec![];
        let mut passed = 0;
        for _ in 0..runs {
            let (state, secs, chrome) = match one(case).await {
                Ok(r) => r,
                Err(e) => (format!("error: {e:#}"), 0.0, String::new()),
            };
            passed += (state == "pass") as u32;
            cells.push(format!("{state} {secs:.1}"));
            let row = json!({ "case": name, "state": state, "secs": secs, "chrome": chrome,
                              "fresh": case.profile.is_none(), "tz": crate::browser::timezone(),
                              "ts": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() });
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&results)?;
            writeln!(f, "{row}")?;
        }
        all_pass &= passed == runs || case.known_failure.is_some();
        let mut note = if case.note.is_empty() { String::new() } else { format!("  ({})", case.note) };
        if let Some(why) = &case.known_failure {
            note += &format!("  [known failure: {why}]");
        }
        println!("{:<22} {:<8} {}{note}", name, format!("{passed}/{runs}"), cells.join(", "));
    }
    Ok(all_pass)
}

async fn one(case: &Case) -> Result<(String, f64, String)> {
    if let Some(profile) = &case.profile {
        let v = crate::call("POST", "/start", json!({ "profile": profile })).await?;
        let cdp = Cdp::connect(v["ws"].as_str().context("no ws")?).await?;
        return drive(&cdp, v["agent_ws"].as_str().context("no agent endpoint")?, case).await;
    }
    let dir = std::env::temp_dir().join(format!("bx-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let r = async {
        let browser = Browser::launch("bench", &dir).await?;
        let r = drive(&browser.cdp, &browser.relay.ws_url, case).await;
        browser.close().await;
        r
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    r
}

async fn drive(cdp: &Cdp, agent_ws: &str, case: &Case) -> Result<(String, f64, String)> {
    let chrome = cdp.call("Browser.getVersion", json!({}), None).await?["product"].as_str().unwrap_or_default().to_string();
    let pass = match (&case.pass, &case.pass_js) {
        (_, Some(js)) => js.clone(),
        (Some(_), None) => "PASS_RE.test(document.body ? document.body.innerText : '')".into(),
        (None, None) => unreachable!("checked when loading"),
    };
    // The case's own assertion decides; the detector only explains a failure.
    // `pass_js` may throw while the page loads, so its errors are swallowed; a bad `pass` regex is
    // built outside the `try`, so it fails the probe and the run reports an error.
    let re = serde_json::to_string(case.pass.as_deref().unwrap_or(""))?;
    let probe = format!("(() => {{ const PASS_RE = new RegExp({re}, 'i'); try {{ if ({pass}) return 'pass'; }} catch (e) {{}} const s = {DETECT}; return s === 'ok' ? 'wait' : s; }})()");
    let t0 = Instant::now();
    let state = if case.background == Some(true) { hidden(cdp, case, &probe).await? } else { as_agent(agent_ws, case, &probe).await? };
    Ok((state, t0.elapsed().as_secs_f64(), chrome))
}

/// Probes at once, then every 250 ms for up to 45 s, until it says `pass` (a 1 s poll that slept
/// first added ~1 s to every run's time). A probe that ends in an error reports it (`error: …`), so
/// a run that measured nothing never looks like a site failure.
async fn poll<F: Future<Output = Result<String>>>(mut probe: impl FnMut() -> F) -> String {
    let t0 = Instant::now();
    loop {
        let state = probe().await.unwrap_or_else(|e| format!("error: {e:#}"));
        if state == "pass" || t0.elapsed() >= Duration::from_secs(45) {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The case as an agent meets it: `bx ab`'s agent-browser, through the relay (a window of its own).
/// Raw CDP in a new window passed Turnstile less often (19/27) than agent-browser did (10/10).
async fn as_agent(agent_ws: &str, case: &Case, probe: &str) -> Result<String> {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b)?;
    let session = format!("bench-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>());
    let ab = async |args: &[&str]| -> Result<Value> {
        let all: Vec<String> = ["--cdp", agent_ws, "--session", &session, "--pin-tab", "--idle-timeout", "1m"].iter().chain(args).chain(&["--json"]).map(|a| a.to_string()).collect();
        let run = crate::run_ab(&all);
        let out = tokio::time::timeout(Duration::from_secs(60), run).await.context("agent-browser hung")?.context("cannot run agent-browser (is it on PATH?)")?;
        let v: Value = serde_json::from_slice(&out.stdout).context("agent-browser gave no JSON")?;
        anyhow::ensure!(v["success"] == true, "agent-browser {}: {}", args[0], v["error"]);
        Ok(v["data"].clone())
    };
    let r = async {
        ab(&["open", &case.url]).await?;
        Ok(poll(async || Ok(ab(&["eval", probe]).await?["result"].as_str().context("eval gave no string")?.to_string())).await)
    }
    .await;
    let _ = ab(&["tab", "close"]).await;
    let _ = ab(&["close"]).await;
    // `close` leaves the session's files, which every later agent-browser daemon reads.
    let dir = crate::sessions::run_dir();
    if crate::sessions::daemon_gone(&dir, &session, Duration::from_secs(3)).await {
        crate::sessions::forget(&dir, &session);
    }
    r
}

/// The case in a hidden tab behind another in the same window (a page's or Nand's background tab).
async fn hidden(cdp: &Cdp, case: &Case, probe: &str) -> Result<String> {
    let t = cdp.call("Target.createTarget", json!({ "url": "about:blank", "background": true }), None).await?;
    let id = t["targetId"].as_str().context("no target")?.to_string();
    let a = cdp.call("Target.attachToTarget", json!({ "targetId": id, "flatten": true }), None).await?;
    let session = a["sessionId"].as_str().context("no session")?.to_string();
    let r = async {
        let nav = cdp.call("Page.navigate", json!({ "url": case.url }), Some(&session)).await?;
        if let Some(e) = nav["errorText"].as_str() {
            bail!("navigation failed: {e}");
        }
        let eval = || async {
            let r = tokio::time::timeout(Duration::from_secs(10), cdp.call("Runtime.evaluate", json!({ "expression": probe, "returnByValue": true }), Some(&session))).await;
            Ok(r.context("tab did not answer in 10 s")??["result"]["value"].as_str().context("eval gave no string")?.to_string())
        };
        Ok(poll(eval).await)
    }
    .await;
    let _ = cdp.call("Target.detachFromTarget", json!({ "sessionId": session }), None).await;
    let _ = cdp.call("Target.closeTarget", json!({ "targetId": id }), None).await;
    r
}
