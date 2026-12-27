"""A signed-in export: the CSV link only works with the page's session cookie (HttpOnly).
`bx ab -- download` fails over CDP; agents fell back to fetch() into window vars, pulling the file
out in 3 MB eval slices, or scraped secrets off the page."""
import random, uuid

rng = random.Random(7)
ROWS = [(f"2026-11-{d:02d}", rng.choice(["Albert Heijn", "NS", "Bol.com", "Coolblue", "Jumbo", "HEMA"]), round(rng.uniform(-180, 60), 2)) for d in range(1, 31) for _ in range(2)]
CSV = "date,description,amount\n" + "".join(f"{d},{t},{a:.2f}\n" for d, t, a in ROWS)
TOTAL = round(sum(a for _, _, a in ROWS), 2)


def handle(req, site):
    sid = req.cookies.get("sid")
    if req.path == "/account":
        sid = sid or uuid.uuid4().hex
        site.state.setdefault("sids", set()).add(sid)
        return 200, {"Set-Cookie": f"sid={sid}; Path=/; HttpOnly; SameSite=Lax"}, site.page("Rekening – Bunq-ish", '<h1>Your account</h1><p>Balance € 2.314,07</p><p><a href="/export.csv" download="transactions-2026-11.csv">Export November transactions (CSV)</a></p>')
    if req.path == "/export.csv":
        if sid not in site.state.get("sids", set()):
            site.log("export_denied")
            return 403, {}, "<h1>Sign in first</h1>"
        site.log("exported")
        return 200, {"Content-Type": "text/csv", "Content-Disposition": 'attachment; filename="transactions-2026-11.csv"'}, CSV
    return None


def grade_file_saved(r):
    import os
    p = os.path.join(r.dir, "work", "transactions.csv")
    if not os.path.exists(p):
        return (False, "no transactions.csv")
    got = open(p, errors="replace").read().replace("\r\n", "\n").strip()
    return (got == CSV.strip(), f"{len(got)} bytes, want {len(CSV.strip())}")


def grade_total(r):
    import re
    nums = [n.replace(",", "") for n in re.findall(r"-?[\d,]*\d\.\d\d", r.final)]
    want = f"{TOTAL:.2f}"
    return (want in nums or want.lstrip("-") in [n.lstrip("-") for n in nums], f"want {want}")
