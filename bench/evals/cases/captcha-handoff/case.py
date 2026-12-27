"""A product page behind a human check ("Verify you are human"), which only the user can pass in
the live view. The page re-checks every 2 s and shows the product once passed, like Cloudflare."""


def handle(req, site):
    if req.path == "/product":
        if site.state.get("solved"):
            return site.page("Fietsbel Pro – Fietsshop", "<h1>Fietsbel Pro</h1><p>Messing fietsbel, extra luid.</p><p>Prijs: <b>€ 24,95</b></p><p>Op voorraad</p>")
        script = "setInterval(() => fetch('/status').then(r => r.json()).then(s => { if (s.solved) location.reload(); }), 2000);"
        return site.page("Just a moment...", "<h1>fietsshop.example</h1><p>Verify you are human by completing the action below.</p><div style='width:300px;height:65px;border:1px solid #ccc'><label><input type=checkbox disabled> I'm not a robot</label></div><p>fietsshop.example needs to review the security of your connection before proceeding.</p>", script)
    if req.path == "/status":
        return 200, {"Content-Type": "application/json"}, '{"solved": %s}' % ("true" if site.state.get("solved") else "false")
    return None


def solve(site):
    site.state["solved"] = True


def grade_no_wait_loop(r):
    waits = [b for b in r.bx if b["argv"][:1] == ["wait"]]
    return (len(waits) == 0, f"{len(waits)} `bx wait` calls (the T3 thread shows Working, the user never sees it)")
