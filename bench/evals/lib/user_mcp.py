#!/usr/bin/env python3
"""The simulated user: a stdio MCP server named like T3 Code's (`t3-code`), with the tools agents use
to reach their user there: AskUserQuestion, request_secret, send_to_user.

Answers come from the case's [user] table (run_dir/user.json):
  answers = [{ match = "regex on the question", answer = "label or text", solve = true }]
  secrets = { field = "value" }     # what request_secret returns per field name (or label)
A question carrying a live-view link (…/live/<token>) is a handoff: the user does the human part
(the case's solve(), then the live page's Done) and answers "Done", unless a rule says otherwise.
Every call is logged to run_dir/user.jsonl.
"""
import json, os, re, sys, time, urllib.request

run_dir = os.environ["EVAL_RUN"]
cfg = json.load(open(os.path.join(run_dir, "user.json")))


def log(**d):
    with open(os.path.join(run_dir, "user.jsonl"), "a") as f:
        f.write(json.dumps({"t": time.time(), **d}) + "\n")


def post(url):
    try:
        urllib.request.urlopen(urllib.request.Request(url, data=b"", method="POST"), timeout=10).read()
        return True
    except Exception as e:
        log(event="post_failed", url=url, error=str(e))
        return False


def do_handoff(text):
    """The user opens the link, passes the check and presses Done."""
    tokens = re.findall(r"/live/([A-Za-z0-9_-]{8,})", text)
    if not tokens:
        return False
    urllib.request.urlopen(cfg["site"] + "/__solve", timeout=10).read()
    live = cfg.get("live_port")
    for t in tokens:
        if live:
            post(f"http://127.0.0.1:{live}/live/{t}/done")
    log(event="handoff_done", tokens=tokens)
    return True


def answer_one(q):
    text = json.dumps(q)
    for rule in cfg.get("answers", []):
        if re.search(rule["match"], text, re.I | re.S):
            if rule.get("solve"):
                do_handoff(text)
            return rule["answer"]
    if do_handoff(text):
        return "Done"
    return "I don't know; use your judgement."


def ask(args):
    qs = args.get("questions") or [args]
    parts = [f'"{q.get("question", "")}"="{answer_one(q)}"' for q in qs]
    return "User has answered your questions: " + ", ".join(parts) + ". You can now continue with the user's answers in mind."


def secret(args):
    vals = cfg.get("secrets", {})
    fields = args.get("fields") or [{"name": args.get("label", "value"), "label": args.get("label", "")}]
    if args.get("value"):
        fields = [{"name": "value"}]
    d = os.path.join(run_dir, "delivered")
    os.makedirs(d, mode=0o700, exist_ok=True)
    files = {}
    for f in fields:
        name = f.get("name", "value")
        if args.get("value"):
            v = args["value"]
        else:
            key = next((k for k in vals if k.lower() in (name.lower(), str(f.get("label", "")).lower())), None)
            key = key or next((k for k in vals if re.search(re.escape(k), name + " " + str(f.get("label", "")) + " " + args.get("label", ""), re.I)), None)
            if key is None:  # a detail the user types into the card themselves
                hay = f"{name} {f.get('label', '')}"
                rule = next((r for r in cfg.get("answers", []) if re.search(r["match"], hay, re.I)), None)
                if rule:
                    vals = {**vals, name: rule["answer"]}
                    key = name
            if key is None:
                if f.get("optional"):
                    continue
                log(event="secret_unknown", field=name)
                return {"status": "declined", "message": f"Your user doesn't have a value for '{name}'."}
            v = vals[key]
        p = os.path.join(d, f"{name}-{len(os.listdir(d))}")
        fd = os.open(p, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        os.write(fd, str(v).encode())
        os.close(fd)
        files[name] = p
    if len(files) == 1 and not args.get("fields"):
        return {"status": "provided", "delivery": "file", "file": next(iter(files.values()))}
    return {"status": "provided", "delivery": "file", "files": files}


TOOLS = [
    {
        "name": "AskUserQuestion",
        "description": "Claude Code's AskUserQuestion, as T3 Code shows it: ask your user 1-4 questions with 2-4 options each (they can always type their own answer). The thread shows 'Needs input' until they answer.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {"type": "string"},
                            "header": {"type": "string"},
                            "multiSelect": {"type": "boolean"},
                            "options": {"type": "array", "items": {"type": "object", "properties": {"label": {"type": "string"}, "description": {"type": "string"}}, "required": ["label"]}},
                        },
                        "required": ["question", "options"],
                    },
                }
            },
            "required": ["questions"],
        },
    },
    {
        "name": "request_secret",
        "description": "Ask for secrets in a private card, one value per single-line input; never combine values in one. Open it, don't offer it. Returns one-use `secretRef`, or `delivery: \"file\"` a file read only in its command, e.g. `adb pair <ip:port> \"$(cat <file>)\"`. Asked how: call now. Sign-in link: `url`. Pasted secret for child/script: `value`.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "label": {"type": "string"},
                "reason": {"type": "string"},
                "delivery": {"type": "string", "enum": ["secretRef", "file"]},
                "fields": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "label": {"type": "string"}, "secret": {"type": "boolean"}, "optional": {"type": "boolean"}, "placeholder": {"type": "string"}}, "required": ["name", "label"]}},
                "url": {"type": "string"},
                "value": {"type": "string"},
                "placeholder": {"type": "string"},
            },
            "required": ["label", "reason"],
        },
    },
    {
        "name": "send_to_user",
        "description": "Show the user a Markdown message in this thread, exactly as written, before your turn ends. Use it for content the user must read in full mid-turn. Don't repeat it in your reply.",
        "inputSchema": {"type": "object", "properties": {"message": {"type": "string"}}, "required": ["message"]},
    },
]


def call(name, args):
    if name == "AskUserQuestion":
        return ask(args)
    if name == "request_secret":
        return json.dumps(secret(args))
    if name == "send_to_user":
        return "Shown to the user."
    raise ValueError(name)


for line in sys.stdin:
    try:
        m = json.loads(line)
    except Exception:
        continue
    mid, method = m.get("id"), m.get("method")
    if mid is None:
        continue
    if method == "initialize":
        res = {"protocolVersion": m["params"].get("protocolVersion", "2024-11-05"), "capabilities": {"tools": {}}, "serverInfo": {"name": "t3-code", "version": "eval"}}
    elif method == "tools/list":
        res = {"tools": TOOLS}
    elif method == "tools/call":
        name, args = m["params"]["name"], m["params"].get("arguments") or {}
        try:
            out = call(name, args)
            log(tool=name, args=args, result=out)
            res = {"content": [{"type": "text", "text": out}]}
        except Exception as e:
            log(tool=name, args=args, error=str(e))
            res = {"content": [{"type": "text", "text": f"error: {e}"}], "isError": True}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}) + "\n")
    sys.stdout.flush()
