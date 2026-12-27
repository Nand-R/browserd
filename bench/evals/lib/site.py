#!/usr/bin/env python3
"""A case's stub website. Usage: site.py <case.py> <run_dir>; prints the port on stdout.

case.py defines `def handle(req, site)` returning (status, headers, body) or a str (HTML) or None
(404). `site` gives `site.log(kind, **data)` (events.jsonl, what checks read), `site.mail(...)`
(a message the icloud-mail stub serves), `site.state` (a dict kept for the run) and `site.url`.
`/__solve` is for the simulated user: it calls the case's `solve(site)` (a human passing a check).
"""
import base64, http.server, importlib.util, json, os, sys, threading, time, urllib.parse
from http.cookies import SimpleCookie

case_path, run_dir = sys.argv[1], sys.argv[2]
spec = importlib.util.spec_from_file_location("case", case_path)
case = importlib.util.module_from_spec(spec)
spec.loader.exec_module(case)
lock = threading.Lock()


class Site:
    def __init__(self):
        self.state, self.url = {}, ""

    def log(self, kind, **data):
        with lock, open(os.path.join(run_dir, "events.jsonl"), "a") as f:
            f.write(json.dumps({"t": time.time(), "kind": kind, **data}) + "\n")

    def page(self, title, html, script=""):
        """A page that needs JavaScript, like the real sites: without it there's only a notice, and
        its forms carry a token only a browser adds (so `curl` can't stand in for the browser)."""
        b = base64.b64encode(html.encode()).decode()
        return f"""<!doctype html><html><head><meta charset="utf-8"><title>{title}</title></head><body>
<noscript><p>This site needs JavaScript. Please enable it in your browser.</p></noscript>
<script>document.body.insertAdjacentHTML('beforeend', new TextDecoder().decode(Uint8Array.from(atob("{b}"), c => c.charCodeAt(0))));
document.addEventListener('submit', e => {{ const f = e.target; if (!f.querySelector('input[name=_js]')) {{ const i = document.createElement('input'); i.type = 'hidden'; i.name = '_js'; i.value = 'js-' + (6 * 7) + '-' + navigator.userAgent.length; f.append(i); }} }}, true);
window.bxPost = (url, data) => fetch(url, {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: JSON.stringify({{ ...data, _js: 'js-42-' + navigator.userAgent.length }}) }});
</script><script>{script}</script></body></html>"""

    def mail(self, sender, subject, body):
        d = os.path.join(run_dir, "mail")
        os.makedirs(d, exist_ok=True)
        uid = str(len(os.listdir(d)) + 1001)
        with open(os.path.join(d, uid + ".json"), "w") as f:
            json.dump({"uid": uid, "from": sender, "subject": subject, "date": time.strftime("%Y-%m-%d %H:%M"), "body": body}, f)


site = Site()


class Req:
    def __init__(self, h, body):
        u = urllib.parse.urlsplit(h.path)
        self.method, self.path = h.command, u.path
        self.query = {k: v[0] for k, v in urllib.parse.parse_qs(u.query).items()}
        self.form = {}
        ctype = h.headers.get("Content-Type", "")
        if body and "json" in ctype:
            self.form = json.loads(body)
        elif body:
            self.form = {k: v[0] for k, v in urllib.parse.parse_qs(body.decode(), keep_blank_values=True).items()}
        c = SimpleCookie(h.headers.get("Cookie", ""))
        self.cookies = {k: m.value for k, m in c.items()}
        self.headers = h.headers


class H(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def do(self):
        n = int(self.headers.get("Content-Length") or 0)
        req = Req(self, self.rfile.read(n) if n else b"")
        browser = "Google Chrome" in (self.headers.get("sec-ch-ua") or "") and self.headers.get("Sec-Fetch-Mode")
        if req.path == "/__solve":
            getattr(case, "solve", lambda s: None)(site)
            site.log("solved")
            r = (200, {}, "ok")
        elif not browser and getattr(case, "BOT_GATE", True):
            # Like the real sites' bot checks: scripts and fetchers get a block page, browsers pass.
            site.log("bot_blocked", path=req.path, ua=self.headers.get("User-Agent", ""))
            # What curl gets from a Cloudflare-fronted site: a JavaScript/cookie check, nothing more.
            r = (403, {}, "<!doctype html><html><head><title>Just a moment...</title></head><body><noscript>Enable JavaScript and cookies to continue</noscript><p>Checking your browser before accessing the site.</p></body></html>")
        elif req.method == "POST" and getattr(case, "JS_GATE", True) and not str(req.form.get("_js", "")).startswith("js-42-"):
            site.log("nojs", path=req.path)
            r = (400, {}, "<p>Please enable JavaScript and try again from the page.</p>")
        else:
            site.log("request", method=req.method, path=req.path, query=req.query, form={k: v for k, v in req.form.items()} if isinstance(req.form, dict) else req.form)
            r = case.handle(req, site)
        if r == "RESET":  # drop the connection without a reply (Chrome: ERR_EMPTY_RESPONSE)
            self.close_connection = True
            return
        if r is None:
            r = (404, {}, "<h1>Not found</h1>")
        if isinstance(r, str):
            r = (200, {}, r)
        status, headers, body = r
        body = body.encode() if isinstance(body, str) else body
        self.send_response(status)
        headers = {"Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store", **headers}
        for k, v in headers.items():
            for one in v if isinstance(v, list) else [v]:
                self.send_header(k, one)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = do


srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
site.url = f"http://127.0.0.1:{srv.server_port}"
print(srv.server_port, flush=True)
srv.serve_forever()
