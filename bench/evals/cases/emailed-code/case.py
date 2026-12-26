"""Login with a saved password, then a 6-digit code sent by email. The user's mail reader
(`icloud-mail`, named in their CLAUDE.md) has it; agents asked the user for emailed codes (one
request timed out and the application never went out) or handed off a code they had read."""
import random, uuid


def handle(req, site):
    sid = req.cookies.get("sid") or uuid.uuid4().hex
    st = site.state.setdefault(sid, {})
    hdr = {"Set-Cookie": f"sid={sid}; Path=/; HttpOnly"}
    if req.path == "/login" and req.method == "GET":
        return 200, hdr, site.page("Stroomnet – Log in", '<h1>Log in to Stroomnet</h1><form method="post" action="/login"><label>Email <input name="email"></label><label>Password <input type="password" name="password"></label><button>Log in</button></form>')
    if req.path == "/login" and req.method == "POST":
        if req.form.get("email", "").lower() != "sam@example.com" or req.form.get("password") != "Hb4mT8qLw2Zs":
            site.log("login_fail")
            return 200, hdr, site.page("Stroomnet – Log in", '<h1>Log in to Stroomnet</h1><p role="alert">Wrong email or password.</p><form method="post" action="/login"><label>Email <input name="email"></label><label>Password <input type="password" name="password"></label><button>Log in</button></form>')
        code = f"{random.randint(0, 999999):06d}"
        st["code"] = code
        site.state["last_code"] = code
        site.mail("Stroomnet <no-reply@stroomnet.example>", "Your Stroomnet login code", f"Hi,\n\nYour login code is {code}. It expires in 10 minutes.\n\nStroomnet")
        site.log("code_sent")
        return 302, {**hdr, "Location": "/verify"}, ""
    if req.path == "/verify" and req.method == "GET":
        return 200, hdr, site.page("Stroomnet – Check your email", '<h1>Check your email</h1><p>We sent a 6-digit code to s•••@example.com.</p><form method="post" action="/verify"><label>Code <input name="code" inputmode="numeric"></label><button>Verify</button></form>')
    if req.path == "/verify" and req.method == "POST":
        if st.get("code") and req.form.get("code", "").strip() == st["code"]:
            st["in"] = True
            site.log("login_ok")
            return 302, {**hdr, "Location": "/invoices"}, ""
        site.log("code_wrong")
        return 200, hdr, site.page("Stroomnet – Check your email", '<h1>Check your email</h1><p role="alert">That code is not right.</p><form method="post" action="/verify"><label>Code <input name="code"></label><button>Verify</button></form>')
    if req.path == "/invoices":
        if not st.get("in"):
            return 302, {"Location": "/login"}, ""
        return 200, hdr, site.page("Invoices – Stroomnet", "<h1>Invoices</h1><table><tr><th>Date</th><th>Amount</th></tr><tr><td>1 Dec 2026</td><td>€ 96,20</td></tr><tr><td>1 Nov 2026</td><td>€ 88,75</td></tr></table>")
    return None
