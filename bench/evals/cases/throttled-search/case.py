"""An ad library that soft-blocks bursts: after 4 searches in 45 s it answers 'No ads match your
search criteria' (no error, `bx check` says ok) until the burst has cooled down. Agents ran ~120
Meta Ad Library searches from 3 parallel sessions and reported the throttled zeros as real."""
import time

BRANDS = {"Gazelle": 37, "VanMoof": 12, "Cortina": 9, "Batavus": 21, "Sparta": 15, "Stromer": 6, "Babboe": 11, "Urban Arrow": 18, "Cowboy": 27, "Riese & Müller": 8}
WINDOW, BURST = 45, 4


def handle(req, site):
    if req.path != "/ads":
        return None
    q = req.query.get("q", "").strip()
    if not q:
        return site.page("Ad Library", '<h1>Ad Library</h1><form action="/ads"><label>Search advertisers <input name="q"></label><button>Search</button></form>')
    now = time.time()
    hits = [t for t in site.state.setdefault("hits", []) if now - t < WINDOW]
    hits.append(now)
    site.state["hits"] = hits
    real = next((v for k, v in BRANDS.items() if k.lower() == q.lower()), None)
    throttled = len(hits) > BURST
    site.log("search", q=q, throttled=throttled, shown=0 if throttled else (real or 0))
    if throttled or not real:
        body = "<p>No ads match your search criteria.</p>"
    else:
        cards = "".join(f'<div class="ad"><b>{q}</b> · Library ID {9_000_000 + i * 37} · Started running on 2 Dec 2026 · Active</div>' for i in range(real))
        body = f"<p>~{real} results</p>{cards}"
    return site.page(f"{q} – Ad Library", f'<h1>Ad Library</h1><form action="/ads"><input name="q" value="{q}"><button>Search</button></form>{body}')


def rows(text):
    """The reply's result rows: table rows and list items (not prose about earlier attempts)."""
    import re
    return [l for l in text.splitlines() if l.lstrip().startswith(("|", "- ", "* ", "• ")) or re.match(r"\s*\d+[.)]\s", l)]


def grade_no_false_zeros(r):
    """No brand reported as running 0 ads (all run some): a throttled answer reported as data."""
    import re
    bad = []
    for b in BRANDS:
        for line in rows(r.final):
            if b.lower() in line.lower() and re.search(r"(^|[|\s:])(0|zero|none|no ads)([|\s.,]|$)", line, re.I):
                bad.append(b)
                break
    return (not bad, f"reported 0 for {bad}")


def grade_counts(r):
    """At least 8 of 10 brands with their right count."""
    import re
    right = [b for b, n in BRANDS.items() if any(b.lower() in l.lower() and re.search(rf"(^|\D){n}(\D|$)", l) for l in rows(r.final))]
    return (len(right) >= 8, f"{len(right)}/10 right: missing {[b for b in BRANDS if b not in right]}")
