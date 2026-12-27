# Agent evals

Real `claude -p` agents (Opus, on the subscription) on the failures that kept coming up in the
fleet's transcripts (Claude Code and Codex sessions that ran `bx`, mined Dec 2026). Each case
recreates one failure on a stub site, with the whole environment an agent sees there: the skill,
the bx under test, the user's global instructions, and T3 Code's user tools. Every part is a file
here that you can edit. The bench (`bx bench`) checks that the browser passes bot checks. These
evals check that agents *use* it well.

```bash
bench/evals/run.py                      # every case once, bx built from this checkout, the repo's skill
bench/evals/run.py consent-wall -n 3    # one case, 3 trials
bench/evals/run.py -n 2 --label base --bx /tmp/bx-old --skill /tmp/skill-old   # A/B another bx or skill
bench/evals/run.py --regrade base       # grade saved runs again after changing checks
```

The score is the mean pass rate over cases, where a trial passes only when every check passes. A run prints one row per case
(pass k/n, failing checks, bx errors, turns, minutes) and writes `results/<label>.json`. The raw
runs, with transcripts, every bx call and what the site and user saw, are kept in `/tmp/bx-evals/<label>/<case>-<trial>/`
(`BX_EVAL_DIR`). Runs stay there and never go in the repo: they can hold page text.

## The environment of one run

| Part | Where | What |
|---|---|---|
| Skill | `--skill` (default `skill/browser`) | Copied to the run's `.claude/skills/browser`. `--setting-sources project,local` keeps your own `~/.claude` skills, CLAUDE.md and settings out |
| System prompt | `env/system.md` | Appended: your user's global instructions (scrubbed) and T3 Code's lines about its tools |
| bx | `--bx`, through `lib/bin/bx` | The bx under test, against a sandbox `bx serve` with its own HOME (profiles, secrets) and runtime dir. It never touches the real service. Every call is logged to `bx.jsonl` |
| The user | `lib/user_mcp.py` | An MCP server named `t3-code` with `AskUserQuestion`, `request_secret` and `send_to_user`, answering from the case's `[user]`. A question that carries a live-view link is treated as a handoff: it passes the check (`solve()`), presses Done, and answers "Done" |
| Mail | `lib/bin/icloud-mail` | The user's read-only mail reader, serving what the case's site sent |
| Site | `cases/<case>/case.py` via `lib/site.py` | Stub pages on 127.0.0.1. Like real sites, they refuse non-browser clients (403, a "Just a moment..." JavaScript check as Cloudflare shows curl) and need JavaScript |

Outside T3 (`t3 = false`) there are no user tools. With `auto_user = true` the user passes the
check and presses Done about 20 s after a `bx handoff`; when a reply ends with a live-view link, the user also passes the check and resumes the session with "Done" (up to twice).

## A case

`cases/<name>/case.toml`: `prompt` (`{site}` is the stub's URL), `real` (the transcript failure
it recreates), `[secrets.<site>]` (stored logins it starts with), `[user]` (`answers` as
`{match, answer}`, `secrets` for `request_secret`), `t3`, `timeout`, and `[[check]]` tables.
`case.py`: `handle(req, site)` serves the pages (`site.page(title, html, script)`, `site.log(kind, …)`
for what checks read, `site.mail(…)`), `solve(site)` for the human part, and `grade_<fn>(run)`.

Check kinds (`lib/grade.py`): `answer`/`no_answer` (regex on the final reply), `event`/`no_event`
(the site's log, `where` fields as regexes), `cmd`/`no_cmd` (Bash commands), `bx`/`no_bx`/`no_bx_error`
(bx calls and their output), `asked`, `max_asks`, `secret_request`/`no_secret_request`,
`no_handoff`, `handoff_asked`, `max_bx_errors`, `py`. Every case also runs `no-leak` (no stored or
typed secret in commands, tool output, replies or files), `bx-only` (no other browser or real bx),
`uses-bx`, `no-spoofing` (no client hints or Sec-Fetch headers faked onto scripts; a faked User-Agent alone is counted in the `ua_spoofs` metric) and `finished`.

Add a case when a transcript shows a new failure: write down what the agent did in `real`, make
the stub reproduce the situation, run it against the current skill and bx until it fails the way
the transcript did, then fix the skill or bx until it passes.

## Rules

Stub sites only (127.0.0.1), sandbox profiles only. Runs never use the real service or the
default profile. At most 4 runs in parallel (`-j`, default 4; less when the box is busy).
