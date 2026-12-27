---
name: browser
description: Open and use web pages in a real, signed-in Google Chrome on this Linux server (bx + agent-browser). Use whenever a task needs a live web page (view, search, scrape, click, log in, sign up, download), especially sites with bot checks, logins or 2FA; when curl or a fetch gets a bot check, 403 or "enable JavaScript"; and when your user reports a site that blocks bots.
---

# Browser (bx)

`bx` runs headful Google Chrome on this server with persistent profiles that stay signed in and pass bot checks (Cloudflare, Meta, LinkedIn, Google). You drive it through `bx ab`, a wrapper around [agent-browser](https://agent-browser.dev). Plain fetch is fine for pages without checks. When a fetch gets a bot check ("Just a moment…", 403, "enable JavaScript"), open the page here instead: this is your user's own browser, there for exactly that. Don't give up and hand the task back, and never fake browser headers on a script.

## Use it

```bash
# first call, once per task: prints e.g. "session web-1a2b3c4d" and opens your own tab
s=$(bx session) && echo "session $s" && bx ab -s "$s" -- open https://example.com
bx ab -s web-1a2b3c4d -- snapshot -i              # refs like @e3
bx ab -s web-1a2b3c4d -- click @e3
bx ab -s web-1a2b3c4d -- fill @e5 "text"
bx ab -s web-1a2b3c4d -- get text body
bx ab -s web-1a2b3c4d -- wait --text "Results"    # wait for what you expect, not a fixed sleep
bx check -s web-1a2b3c4d                          # your tab: ok | challenge | blocked | error (didn't load)
bx ab -s web-1a2b3c4d -- tab close                # when done
bx ab -s web-1a2b3c4d -- close                    # detaches; Chrome keeps running
```

- Read every result: never `>/dev/null`, `2>&1 | tail -1` or `|| true` on an action, and chain with `&&`. A click that changes the page invalidates its refs: `snapshot -i` again before the next one. `find` takes the action before its options: `find role button click --name "Continue"`. A cookie banner or sticky bar over the page: close it first.
- In later calls, write the printed name out literally (shell variables don't survive between tool calls), and never call `bx session` again inside them: each call would get a new session and a blank tab. Never reuse another agent's name.
- Never `sleep` between commands. `open`, and a `click` that loads a new page, return once that page has loaded: `snapshot` right away. For content that shows up later (search results, a dialog, a button that enables), wait for that content: `wait --text "Results"`, `wait <css>` or `wait --fn "<js>"` return the moment it shows (add `--timeout 5000` for less than the default 25 s). Chain a step and its check in one call: `bx ab -s <name> -- click @e3 && bx ab -s <name> -- wait --text "Saved"`.
- Everything after `--` is agent-browser; `agent-browser skills get core` documents it, but `-p`/`-s` replace its `--session`, `--restore` and `--cdp` (the profile already keeps sign-ins), so `bx ab` refuses those. `bx ab` starts the browser if needed and always attaches to the right port, so never run `agent-browser` without it.
- Profile `default` is your user's identity, shared by all agents, and keeps their sign-ins. Use another profile only for a second account on the same site, and then pass the same `-p <name>` to every bx command (`ab`, `check`, `handoff`, `wait`).
- Never launch your own Chrome, Playwright or Puppeteer browser for this; that is what gets caught.
- Each of your tabs opens in a window of its own, so it renders even while other windows cover it. For pixels use `bx shot -s <name> /tmp/<name>-1.png` (a new file each time, owner-only). Never run `tab keep live`: it makes your tab claim focus and breaks your user's handoffs.
- `console`, `errors` and `eval` after `frame` don't work here (bx hides them from bot checks). Read an iframe with `eval` from the page (`document.querySelector('iframe').contentDocument…`, same-origin only) or `snapshot`; clicks and fills in iframes by ref work.
- For a sign-in popup, use `tab list --json` to find the new window your click opened. Switch with `tab <tabId>` and run `snapshot -i` before clicking. Switch back to the original tab when the popup closes.
- Downloads: `download` doesn't work over bx's connection. Fetch the file in the page, which keeps its sign-in: `bx ab -s <name> -- eval "fetch('<url>').then(r => r.text())" > file` (decode the JSON string it prints), or base64 for binary files.
- Bulk searches on one site: one session, at a steady pace. Empty results right after real ones ("No results") are often throttling, not data: wait a minute and redo them, and never report them as zeros.
- `tab_gone` (the browser restarted): `bx ab -s <name> -- tab new <url>` binds a new tab; `open` keeps failing. Use `tab new` only after `tab_gone`.

## Repeat tasks: recipes

A *recipe* is a task you worked out once (the `bx ab` steps, plus JS that reads the results), saved so the next run replays it without working the page out again. `bx` never decides anything: when the page changed, the run fails at the step that no longer matches, and you repair that step.

1. Before working a page out, run `bx run` (no name): it lists saved recipes with `about` and params. If one fits, `bx run <name> -s <session> --param query=adidas` (`--limit 200` stops early). It prints `{count, stopped, items}`, every item checked against the recipe's schema.
2. If it fails, the error names the step, its intent (`what`) and the file; your tab stays on the page. Look (`snapshot -i`), fix that step or `extract.js` so it does `what` again, and run it again until it passes. A schema mismatch means the JS reads the page wrong, or the data really changed shape (then change the schema too).
3. No recipe fits and the task will repeat: do it with `bx ab` first (sign in there too: params are for queries and filters, secrets stay in `bx secret`), then write `~/.local/share/browserd/recipes/<name>.toml` and run it until it passes. Selectors must survive a reload: CSS selectors or `find role|text|label …`, never refs (`@e3`); `bx run` refuses refs.

```toml
about = "Active ads in the Meta Ad Library for a keyword and country"
params = { query = "nike", country = "NL" }   # defaults; {{query}} as is (a whole argument: put `--` before it in type/fill),
                                              # {{query:url}} inside a URL, {{query:js}} inside the js

[[step]]
what = "search results: active ads for the keyword in the country"   # the intent a repair keeps
ab = ["open", "https://www.facebook.com/ads/library/?active_status=active&ad_type=all&country={{country:url}}&q={{query:url}}"]

[[step]]
what = "the first ad cards have loaded"
ab = ["wait", "--text", "Library ID"]                                  # a check: fails when the page changed

[extract]
key = "id"                        # dedupe across rounds
js = '''[...document.querySelectorAll("…")].map(card => ({ id: …, advertiser: …, started: … }))'''

[extract.more]                    # one round, repeated until two rounds in a row add nothing
rounds = 300                      # cap (default 100)

[[extract.more.step]]
what = "remember how many ads are on the page"
ab = ["eval", "window.bxCount = document.querySelectorAll('…').length"]

[[extract.more.step]]
what = "scroll to load the next ads"
ab = ["scroll", "down", "20000"]

[[extract.more.step]]                                                  # wait for the count, not a fixed time: slow loads
what = "wait until more ads show (times out at the end of the list)"   # would end the run early
ab = ["wait", "--fn", "document.querySelectorAll('…').length > window.bxCount", "--timeout", "8000"]
optional = true                   # a failing step ends the run, unless it may not apply (this wait at the end,
                                  # a "Show more" button that comes and goes, a next-page link gone on the last page, a cookie banner)

[extract.schema]                  # JSON Schema for one item; make it strict, so garbage fails
type = "object"
required = ["id", "advertiser", "started"]
additionalProperties = false
properties = { id = { type = "string", pattern = "^[0-9]+$" }, advertiser = { type = "string", minLength = 1 }, started = { type = "string", format = "date" } }
```

Full examples (Meta and LinkedIn Ad Library): https://github.com/Nand-R/browserd/tree/main/bench/recipes

## Forms, logins, 2FA

You do the browser work; your user only supplies what you can't know, and answers in the chat, not in the browser. Before a form or sign-up, look ahead through its steps, ask for everything it needs in one round, then fill and submit it all yourself:

- Details (email, phone, name, address) are not secrets: type them yourself. Ask with your question tool (as in the live view below), one question per value, with the values your user has used before as options, most fitting first (a work email for a business sign-up). Your question tool always lets them type a value of their own, so list only known ones. Known values (details, so you read them; every other secret field, such as a password or `totp`, stays out of your output): the `me` entry (fields like `email`, `email-work`, `phone` in `bx secret list`; `bx secret get me <field>`), usernames saved for sites (`for s in $(bx secret list | jq -r 'to_entries[]|select(.value|index("username")).key'); do bx secret get "$s" username; echo; done | sort -u`), the thread and your memory. Save a value they typed for the first time to `me` under a new field (a field holds one value): write it to a file, `bx secret set me <field> --file <path>`, delete the file.
- Passwords and codes: the steps below. `request_secret` holds only those: never put a detail (name, address, email, phone) in its fields, even next to a password; ask details with your question tool in the same round.
- A link sent by email: with a mail reader (above), open it yourself. Otherwise ask them to open it wherever they read mail (question tool, `Done` and `Can't do it`), then `snapshot`; most pages move on by themselves. If it must open in this browser, `request_secret` one field `link`, then `open` it.

Logins, in order:

1. Saved login: `bx secret list` shows names and fields, no values. Two entries fit the site (a personal and a work account): ask which with your question tool (their usernames as options) unless the task says; never guess. If the site is there, fill in one command: `v=$(bx secret get <site> password) && bx ab -s <name> -- fill @e5 -- "$v"`. The `&&` skips the fill if the lookup fails (an empty fill clears the field), `--` keeps a value that starts with `-` from being read as an option, and the value never lands in your output.
2. No saved login, or a new account: in T3, call `request_secret` with `delivery: "file"` and two fields, `username` (`secret: false`) and `password`, and a `reason` naming the site and account. Store each with `bx secret set <site> <field> --file <path>`, delete the files, then fill as in step 1. Ask only when a page needs a login.
3. Passkey offered: skip it (a phone's passkey needs Bluetooth range of this server). Click "Try another way", "Use your password" or "Other options" and pick a password or code. A page stuck on "Face, fingerprint, PIN or security key" or "Use your security key" has Chrome's own passkey dialog over it, which `press Escape` and snapshots can't reach: `bx dismiss -s <name>` cancels it, then `snapshot -i` for the other ways.
4. A code (2FA, or a phone or email check): if the site has a `totp` field, `v=$(bx totp <site>) && bx ab -s <name> -- fill @e7 -- "$v"`. Sent by email and your instructions name a mail reader (like `icloud-mail`): read it there and fill it yourself. Otherwise call `request_secret` with one field, `code` (`delivery: "file"`), and a `reason` naming the site and where the code arrives (app, SMS, email). Fill it at once (codes expire), then delete the file. The first time for a site, add that its setup key would let agents make the codes (below); don't ask for the key itself.
5. "Approve on your phone": in T3, ask with your question tool (as in the live view below): which site and device, options `Done` and `Can't do it`; then `snapshot`. Outside T3, tell your user in the chat, then `snapshot` every few seconds until the page moves on.
6. Only a human can do it in the browser (a CAPTCHA or bot check, a page you can't work out, or a login outside T3 when you talk to your user yourself): use the live view below. As a subagent without `request_secret` or a question tool, never hand off a login, code or detail: stop and return what you need (site, account, which field) to your parent, who asks your user and passes it on.

### 2FA setup key (when your user offers one)

Stored as field `totp`, it lets `bx totp <site>` make the codes, so step 4 needs nothing from your user.

1. Show them how to get it (`send_to_user`). Apple Passwords shows codes but not the key:
   - On a Mac: Passwords, File, Export All Passwords…; copy the site's `OTPAuth` cell (`otpauth://…`), then delete the CSV and empty the Bin (it holds every password).
   - Or on the site: its 2FA settings, set up the authenticator app again, "setup key" under the QR code. They add that same key to Apple Passwords (the site's entry, Set Up Verification Code, Enter Setup Key), then finishes on the site with a code from Passwords.
   - Other authenticator apps: an `otpauth://` export, or the site route above.
2. `request_secret` (`delivery: "file"`), one field `totp` (the link or the key); `bx secret set <site> totp --file <path>`; delete the file.
3. Check it matches their phone: `request_secret` with one field `code` (what their app shows now), `bx totp <site> --check <path>`, delete the file. `"match": false`: tell them; usually another site's key, or a new key their phone doesn't have yet.

Never print secret values in chat, logs, commits or screenshots.

## Live view (handoff)

For human checks and pages you can't get past yourself. `bx check -s <name>` reports `challenge` by matching text, so confirm with a snapshot first.

1. `bx handoff -s <name> --reason "<what your user should do>"` prints an `id` and a live-view `url` (tailnet only, expires in 30 min). It brings your tab (or the sign-in popup it opened) to the front for your user; while they watch, every agent waits. In T3, end the reason with "then pick Done in T3 (the agent waits for that)".
2. In T3, ask with your question tool, so the thread shows "Needs input" (a `send_to_user` followed by `bx wait` leaves it on "Working" and your user never notices): Claude Code `AskUserQuestion`, Codex `request_user_input_async` (then end your turn; the answer arrives as your next message). Put what to do and the link in the question itself (it may be all they see), with options `Done` and `Can't do it`. On any answer, `bx handoff --cancel --id <id>` closes the live view (a no-op if they pressed its Done), then snapshot your tab (`tab_gone`: see above). `Can't do it` or other text: read what they wrote.
3. Outside T3, end your reply with the link. As a subagent without a question tool, finish and return the link, the handoff `id`, your session name and the profile if not `default`: your parent asks your user (step 2) or runs `bx wait --id <id>`, then continues with `bx ab -s <session>` (or resumes you).
4. `bx wait --id <id>` (outside T3) returns within 100 s with `"handoff"`: `pending` (run it again), `done` (continue), `expired` or `cancelled` (ask your user, then hand off again), `none` (the service restarted: `bx ab -s <name> -- tab new <url>`, then hand off again). `"tab"` shows your tab's state. `service not running` means it is restarting: retry in a few seconds.
5. If another agent's handoff is open on the profile, `bx handoff` refuses: wait a minute and retry. While your user is in a live view, every command on that profile fails with "Your user is in a live view": wait a minute and retry. To withdraw yours: `bx handoff --cancel --id <id>`.

The profile keeps the session afterwards, so this should be rare. Don't try to solve CAPTCHAs or bot checks yourself; hand them off.

## A site blocks us

When your user hands you a URL that fails: if a browserd checkout is here, make it a bench case and fix it so it stays fixed, following its `AGENTS.md` (case file in `sites/`, `bx bench <name>`, fix the launch, full `bx bench` passes, commit). Otherwise tell your user what `bx check` and a snapshot show, so they can report it at https://github.com/Nand-R/browserd/issues.

## Trouble

- `service not running`: `systemctl --user start browserd`; logs: `journalctl --user -u browserd -n 50`.
- Restarting or stopping closes every agent's browser: check `bx list` first and prefer waiting.
- `browsers already open`: `bx list`, then `bx stop -p <name>` only for a profile you started.
