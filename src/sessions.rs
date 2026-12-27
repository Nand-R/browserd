//! agent-browser's per-session files for `bx`'s sessions (`<session>.target`, `.lock`, `.pid`, …).
//!
//! agent-browser 0.45's `close` only detaches: its daemon exits, but the session's tab stays open
//! (and renders at full rate in its own window) and `<session>.lock`/`.target` stay behind, which
//! every new agent-browser daemon reads. So after a session's own `close`, `bx` closes that tab
//! and forgets the files; an idle detach (`--idle-timeout`) keeps both, so the agent can come back.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Where agent-browser keeps the state of `bx`'s sessions.
pub fn run_dir() -> PathBuf {
    crate::ab_dir().join("namespaces").join(crate::AB_NAMESPACE).join("run")
}

/// The CDP target id `<session>.target` names (the tab the session is bound to).
pub fn target(dir: &Path, name: &str) -> Option<String> {
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(format!("{name}.target"))).ok()?).ok()?;
    saved["targetId"].as_str().map(String::from)
}

/// Whether the session's daemon may still run: its socket is there, or its pid file names a live
/// process. Unsure counts as alive, so a live session's files are never removed.
pub fn daemon_alive(dir: &Path, name: &str) -> bool {
    if dir.join(format!("{name}.sock")).exists() {
        return true;
    }
    match std::fs::read_to_string(dir.join(format!("{name}.pid"))) {
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        Ok(pid) => match pid.trim().parse::<i32>() {
            // kill(pid, 0) only checks: ESRCH means no such process.
            Ok(pid) if pid > 0 => (unsafe { libc::kill(pid, 0) } == 0) || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH),
            _ => true,
        },
    }
}

/// Waits up to `limit` for the session's daemon to exit (`close` returns while it shuts down).
pub async fn daemon_gone(dir: &Path, name: &str, limit: Duration) -> bool {
    let t0 = std::time::Instant::now();
    while daemon_alive(dir, name) {
        if t0.elapsed() > limit {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

/// Session names hold only letters, digits, `-` and `_`, so `<name>.` prefixes no other session's
/// files.
fn session_of(file: &str) -> Option<&str> {
    file.split_once('.').map(|(name, _)| name).filter(|n| !n.is_empty())
}

/// Removes the session's files, only once its daemon is gone. Returns how many it removed.
pub fn forget(dir: &Path, name: &str) -> usize {
    if daemon_alive(dir, name) {
        return 0;
    }
    let mut n = 0;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if session_of(&e.file_name().to_string_lossy()) == Some(name) && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// Whether another session's `.target` names `target` (an agent switched to that tab with
/// `tab <id>`): then it isn't only this session's to close.
pub fn shared(dir: &Path, name: &str, target: &str) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let f = e.file_name().to_string_lossy().to_string();
        f.ends_with(".target") && session_of(&f).is_some_and(|s| s != name && self::target(dir, s).as_deref() == Some(target))
    })
}

/// Removes the files of sessions whose daemon is gone and whose files are all older than `age`
/// (left by older `bx`, by agents that never ran `close`, or by a crash). Returns the sessions
/// removed. Run by the service, which owns every tab they could name: a restart closed those.
pub fn sweep(dir: &Path, age: Duration) -> usize {
    let now = SystemTime::now();
    let mut sessions: std::collections::HashMap<String, bool> = Default::default();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let f = e.file_name().to_string_lossy().to_string();
        let Some(name) = session_of(&f) else { continue };
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| now.duration_since(t).ok()).is_some_and(|d| d > age);
        *sessions.entry(name.to_string()).or_insert(true) &= old;
    }
    sessions.into_iter().filter(|(name, old)| *old && forget(dir, name) > 0).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bx-sessions-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(d: &Path, f: &str, body: &str) {
        std::fs::write(d.join(f), body).unwrap();
    }

    fn age(d: &Path, f: &str, secs: u64) {
        let t = SystemTime::now() - Duration::from_secs(secs);
        std::fs::File::options().write(true).open(d.join(f)).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn forget_removes_only_that_sessions_files_once_its_daemon_is_gone() {
        let d = dir("forget");
        for f in ["a-1.lock", "a-1.target", "a-10.lock", "a-10.target", "a-1x.target"] {
            touch(&d, f, "{}");
        }
        assert_eq!(forget(&d, "a-1"), 2);
        let mut left: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["a-10.lock", "a-10.target", "a-1x.target"]);
        // A live daemon (this test's own pid) keeps its files.
        touch(&d, "b.pid", &std::process::id().to_string());
        touch(&d, "b.target", "{}");
        assert!(daemon_alive(&d, "b"));
        assert_eq!(forget(&d, "b"), 0);
        // A socket keeps them too, whatever the pid file says.
        touch(&d, "c.sock", "");
        assert_eq!(forget(&d, "c"), 0);
        // A dead pid doesn't.
        touch(&d, "e.pid", &i32::MAX.to_string());
        touch(&d, "e.target", "{}");
        assert_eq!(forget(&d, "e"), 2);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn shared_sees_another_session_on_the_same_tab() {
        let d = dir("shared");
        touch(&d, "a.target", r#"{"targetId":"T1"}"#);
        touch(&d, "b.target", r#"{"targetId":"T2"}"#);
        assert!(!shared(&d, "a", "T1"));
        touch(&d, "c.target", r#"{"targetId":"T1"}"#);
        assert!(shared(&d, "a", "T1"));
        assert_eq!(target(&d, "b").as_deref(), Some("T2"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn sweep_takes_only_old_sessions_without_a_daemon() {
        let d = dir("sweep");
        let day = 86_400;
        for f in ["old.lock", "old.target", "new.lock", "new.target", "mixed.lock", "mixed.target", "live.pid", "live.target"] {
            touch(&d, f, if f == "live.pid" { "" } else { "{}" });
        }
        std::fs::write(d.join("live.pid"), std::process::id().to_string()).unwrap();
        for f in ["old.lock", "old.target", "mixed.lock", "live.pid", "live.target"] {
            age(&d, f, 2 * day);
        }
        assert_eq!(sweep(&d, Duration::from_secs(day)), 1);
        let mut left: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["live.pid", "live.target", "mixed.lock", "mixed.target", "new.lock", "new.target"]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
