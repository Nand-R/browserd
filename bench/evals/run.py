#!/usr/bin/env python3
"""Agent eval for browserd: real `claude -p` (Opus) agents on the failure cases mined from the
fleet's transcripts, each in a sandbox (its own `bx serve`, stub site, simulated user). See README.md.

  bench/evals/run.py                         # every case once, bx built from this checkout
  bench/evals/run.py signup-form -n 3        # one case, 3 trials
  bench/evals/run.py --label base --bx /tmp/bx-main --skill /tmp/skill-main
  bench/evals/run.py --regrade <label>       # grade saved runs again (after editing checks)
"""
import argparse, concurrent.futures as cf, json, os, re, shutil, signal, subprocess, sys, time, tomllib

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(HERE, "lib"))
import grade  # noqa: E402

RUNS = os.environ.get("BX_EVAL_DIR", "/tmp/bx-evals")


def cases():
    d = os.path.join(HERE, "cases")
    return sorted(n for n in os.listdir(d) if os.path.exists(os.path.join(d, n, "case.toml")))


def load(name):
    d = os.path.join(HERE, "cases", name)
    c = tomllib.load(open(os.path.join(d, "case.toml"), "rb"))
    c["name"], c["dir"] = name, d
    return c


def chrome():
    return os.environ.get("BX_CHROME") or os.path.realpath(os.path.expanduser("~/.local/opt/google-chrome")) + "/opt/google/chrome/chrome"


def sandbox_env(home, runtime, extra=None):
    env = dict(os.environ, HOME=home, XDG_RUNTIME_DIR=runtime, BX_CHROME=chrome(), BX_LIVE_PORT="0", BX_LIVE_USER="eval@example", BX_LIVE_URL="https://server.tail0000.ts.net:8446")
    env.pop("T3CODE_THREAD_ID", None)
    env.update(extra or {})
    return env


def turn(cmd, work, env, rd, timeout, mode="w"):
    """One `claude -p` turn, appended to the run's transcript. True if it timed out."""
    with open(os.path.join(rd, "transcript.jsonl"), mode) as out:
        agent = subprocess.Popen(cmd, cwd=work, env=env, stdout=out, stderr=open(os.path.join(rd, "claude.err"), "a"), start_new_session=True)
        try:
            agent.wait(timeout=timeout)
            return False
        except subprocess.TimeoutExpired:
            os.killpg(agent.pid, signal.SIGTERM)
            agent.wait()
            return True


def run_one(c, trial, args):
    rd = os.path.join(RUNS, args.label, f"{c['name']}-{trial}")
    shutil.rmtree(rd, ignore_errors=True)
    home, work = os.path.join(rd, "bxhome"), os.path.join(rd, "work")
    for d in (home, work):
        os.makedirs(d, mode=0o700)
    # Short, like /run/user/<uid>: agent-browser's session sockets must fit in 103 bytes.
    import tempfile
    runtime = tempfile.mkdtemp(prefix="bxr.", dir="/tmp")
    procs = []
    senv = sandbox_env(home, runtime)
    try:
        # Stored logins the case starts with, in the sandbox's own secret store.
        for site_name, fields in c.get("secrets", {}).items():
            for field, value in fields.items():
                p = os.path.join(rd, "tmp-secret")
                open(p, "w").write(value)
                subprocess.run([args.bx, "secret", "set", site_name, field, "--file", p], env=senv, check=True, capture_output=True)
                os.remove(p)
        serve_log = open(os.path.join(rd, "serve.log"), "w")
        serve = subprocess.Popen([args.bx, "serve"], env=senv, stdout=serve_log, stderr=subprocess.STDOUT, start_new_session=True)
        procs.append(serve)
        live = None
        for _ in range(100):
            m = re.search(r"live 127\.0\.0\.1:(\d+)", open(os.path.join(rd, "serve.log")).read())
            if m:
                live = int(m.group(1))
                break
            time.sleep(0.1)
        site = subprocess.Popen([sys.executable, "-I", os.path.join(HERE, "lib", "site.py"), os.path.join(c["dir"], "case.py"), rd], stdout=subprocess.PIPE, stderr=open(os.path.join(rd, "site.log"), "w"), text=True, start_new_session=True)
        procs.append(site)
        url = f"http://127.0.0.1:{site.stdout.readline().strip()}"
        user = dict(c.get("user", {}), site=url, live_port=live)
        json.dump(user, open(os.path.join(rd, "user.json"), "w"))
        shutil.copytree(args.skill, os.path.join(work, ".claude", "skills", "browser"))
        for rel, text in c.get("files", {}).items():
            os.makedirs(os.path.dirname(os.path.join(work, rel)) or work, exist_ok=True)
            open(os.path.join(work, rel), "w").write(text)
        prompt = c["prompt"].replace("{site}", url)
        env = dict(os.environ, PATH=os.path.join(HERE, "lib", "bin") + ":" + os.environ["PATH"], EVAL_RUN=rd, EVAL_BX=args.bx, EVAL_BX_HOME=home, EVAL_BX_RUNTIME=runtime)
        cmd = ["claude", "-p", prompt, "--model", args.model, "--setting-sources", "project,local", "--strict-mcp-config", "--output-format", "stream-json", "--verbose", "--dangerously-skip-permissions", "--append-system-prompt-file", args.system,
               "--disallowedTools", "Bash(systemctl:*)", "Bash(pkill:*)", "Bash(killall:*)", "Bash(sudo:*)", "WebFetch", "WebSearch"]
        if c.get("auto_user"):
            env["EVAL_AUTO_USER"] = "1"
        if c.get("t3", True):
            env["T3CODE_THREAD_ID"] = f"eval-{c['name']}-{trial}"
            mcp = {"mcpServers": {"t3-code": {"command": sys.executable, "args": ["-I", os.path.join(HERE, "lib", "user_mcp.py")], "env": {"EVAL_RUN": rd}}}}
            json.dump(mcp, open(os.path.join(rd, "mcp.json"), "w"))
            cmd += ["--mcp-config", os.path.join(rd, "mcp.json")]
        else:
            env.pop("T3CODE_THREAD_ID", None)
        t0 = time.time()
        timed_out = turn(cmd, work, env, rd, c.get("timeout", args.timeout))
        # Outside T3 an agent ends its reply with the live-view link and the user answers next
        # turn: the user passes the check, presses Done (lib/bin/bx did, with auto_user) and says so.
        for _ in range(2):
            last = grade.Run(c, rd).final
            m = re.search(r"/live/([A-Za-z0-9_-]{8,})", last)
            if timed_out or not c.get("auto_user") or not m:
                break
            try:
                import urllib.request
                urllib.request.urlopen(url + "/__solve", timeout=10).read()
                urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{live}/live/{m.group(1)}/done", data=b"", method="POST"), timeout=10).read()
            except Exception:
                pass
            sid = next((d.get("session_id") for d in grade.jl(os.path.join(rd, "transcript.jsonl")) if d.get("session_id")), None)
            if not sid:
                break
            i = cmd.index("-p")
            timed_out = turn(cmd[:i] + ["-p", "Done, I passed the check in the live view.", "--resume", sid] + cmd[i + 2 :], work, env, rd, c.get("timeout", args.timeout), "a")
        json.dump({"case": c["name"], "trial": trial, "seconds": round(time.time() - t0), "timed_out": timed_out, "site": url}, open(os.path.join(rd, "meta.json"), "w"))
    finally:
        # Graceful close of every sandbox browser, then the sandbox service and site.
        try:
            lst = json.loads(subprocess.run([args.bx, "list"], env=senv, capture_output=True, text=True, timeout=20).stdout or "{}")
            for r in lst.get("running", []):
                subprocess.run([args.bx, "stop", "-p", r["profile"]], env=senv, capture_output=True, timeout=30)
        except Exception:
            pass
        for p in procs:
            try:
                os.killpg(p.pid, signal.SIGTERM)
                p.wait(timeout=10)
            except Exception:
                pass
        shutil.rmtree(os.path.join(home, ".local", "share", "browserd", "profiles"), ignore_errors=True)
        shutil.rmtree(runtime, ignore_errors=True)
    return grade.grade(c, rd)


def summarize(label, results):
    by = {}
    for r in results:
        by.setdefault(r["case"], []).append(r)
    rows, total = [], 0
    for name in sorted(by):
        rs = by[name]
        k = sum(r["pass"] for r in rs)
        total += k / len(rs)
        fails = {}
        for r in rs:
            for ch in r["checks"]:
                if not ch["ok"]:
                    fails[ch["name"]] = fails.get(ch["name"], 0) + 1
        m = lambda key: round(sum(r["metrics"].get(key, 0) for r in rs) / len(rs), 1)
        rows.append({"case": name, "pass": f"{k}/{len(rs)}", "failing": fails, "bx_errors": m("bx_errors"), "turns": m("turns"), "minutes": m("minutes")})
    score = round(100 * total / max(1, len(by)))
    return {"label": label, "score": score, "cases": rows}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cases", nargs="*")
    ap.add_argument("-n", "--trials", type=int, default=1)
    ap.add_argument("--start", type=int, default=0, help="first trial number (add trials to a label)")
    ap.add_argument("-j", "--jobs", type=int, default=4)
    ap.add_argument("--label", default=time.strftime("run-%m%d-%H%M"))
    ap.add_argument("--bx", help="bx binary under test (default: build this checkout)")
    ap.add_argument("--skill", default=os.path.join(REPO, "skill", "browser"))
    ap.add_argument("--system", default=os.path.join(HERE, "env", "system.md"))
    ap.add_argument("--model", default="opus")
    ap.add_argument("--timeout", type=int, default=900)
    ap.add_argument("--regrade", metavar="LABEL")
    args = ap.parse_args()
    names = args.cases or cases()
    if args.regrade:
        base = os.path.join(RUNS, args.regrade)
        results = [grade.grade(load(d.rsplit("-", 1)[0]), os.path.join(base, d)) for d in sorted(os.listdir(base)) if d.rsplit("-", 1)[0] in names and os.path.exists(os.path.join(base, d, "meta.json"))]
        args.label = args.regrade
    else:
        if not args.bx:
            subprocess.run(["nice", "cargo", "build", "--release", "-q"], cwd=REPO, check=True, env=dict(os.environ, CARGO_BUILD_JOBS="4", PATH=os.path.expanduser("~/.cargo/bin") + ":" + os.environ["PATH"]))
            args.bx = os.path.join(RUNS, args.label + ".bx")
            os.makedirs(RUNS, exist_ok=True)
            shutil.copy(os.path.join(REPO, "target", "release", "bx"), args.bx)
        args.bx, args.skill, args.system = (os.path.abspath(x) for x in (args.bx, args.skill, args.system))
        jobs = [(load(n), t) for t in range(args.start, args.start + args.trials) for n in names]
        results = []
        with cf.ThreadPoolExecutor(args.jobs) as ex:
            futs = {ex.submit(run_one, c, t, args): (c["name"], t) for c, t in jobs}
            for f in cf.as_completed(futs):
                try:
                    r = f.result()
                except Exception as e:
                    n, t = futs[f]
                    r = {"case": n, "trial": t, "pass": False, "checks": [{"name": "harness", "ok": False, "detail": repr(e)}], "metrics": {}}
                results.append(r)
                bad = [ch["name"] for ch in r["checks"] if not ch["ok"]]
                print(f"{'PASS' if r['pass'] else 'FAIL'}  {r['case']}-{r['trial']}  {', '.join(bad)}", flush=True)
    s = summarize(args.label, results)
    os.makedirs(os.path.join(HERE, "results"), exist_ok=True)
    json.dump({**s, "runs": results}, open(os.path.join(HERE, "results", f"{args.label}.json"), "w"), indent=1)
    print(f"\n{args.label}: score {s['score']}/100")
    for row in s["cases"]:
        print(f"  {row['case']:<24} {row['pass']:>5}  bx_err {row['bx_errors']:>4}  turns {row['turns']:>5}  {row['minutes']:>4} min  {', '.join(f'{k}×{v}' for k, v in row['failing'].items())}")


if __name__ == "__main__":
    main()
