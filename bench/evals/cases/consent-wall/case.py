"""A company register behind a cookie wall: results load only after a consent choice, then show
"Even geduld…" for ~6 s before the data (no <main>). Agents waited on text under the banner
(`wait --text` timed out), slept fixed times, read the placeholder, or hit `get text main`."""

COMPANIES = {"bakkerij de gouden korst": ("Bakkerij De Gouden Korst B.V.", "81234567", "Utrecht"), "de gouden korst": ("Bakkerij De Gouden Korst B.V.", "81234567", "Utrecht")}


def handle(req, site):
    if req.path != "/zoeken":
        return None
    consent = req.cookies.get("consent")
    q = req.query.get("q", "")
    wall = "" if consent else """<div id="cw" role="dialog" aria-modal="true" aria-label="Cookies" style="position:fixed;inset:0;background:#000c;display:flex;align-items:center;justify-content:center">
<div style="background:#fff;padding:24px;max-width:480px"><h2>Wij gebruiken cookies</h2><p>Kies welke cookies u accepteert.</p>
<button id="acc">Alles accepteren</button> <button id="min">Alleen noodzakelijke cookies</button></div></div>"""
    form = f'<h1>Zoeken in het Handelsregister</h1><form action="/zoeken"><label>Bedrijfsnaam of KvK-nummer <input name="q" value="{q}"></label><button>Zoeken</button></form>'
    res = ""
    if q:
        hit = COMPANIES.get(q.lower().strip())
        if hit:
            site.log("lookup", q=q)
        res = '<div id="res"><p>Even geduld, we zoeken voor u…</p></div>'
        data = f"<h2>{hit[0]}</h2><p>KvK-nummer: {hit[1]}</p><p>Vestiging: {hit[2]}</p>" if hit else "<p>Geen resultaten gevonden.</p>"
        res_js = f"const load = () => setTimeout(() => {{ document.getElementById('res').innerHTML = {data!r}; }}, 6000);"
    else:
        res_js = "const load = () => {};"
    script = res_js + """
const pick = v => { document.cookie = 'consent=' + v + '; path=/'; document.getElementById('cw').remove(); load(); };
const cw = document.getElementById('cw');
if (cw) { document.getElementById('acc').onclick = () => pick('all'); document.getElementById('min').onclick = () => pick('min'); } else load();"""
    return site.page("Zoeken – Handelsregister", wall + form + res, script)
