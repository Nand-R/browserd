# Writing a recipe

A recipe file is `~/.local/share/browserd/recipes/<name>.toml`. Selectors must survive a reload: CSS selectors or `find role|text|label …`, never refs (`@e3`); `bx run` refuses refs.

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
