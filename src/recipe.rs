//! `bx run`: replay a recipe, the steps an agent worked out once for a repeat task, then extract
//! typed results. bx never decides anything itself: a step that no longer matches the page fails
//! at that step, and the agent repairs it in the file (Stagehand's self-healing act cache, with the
//! agent as the model). Extraction returns JSON checked against the recipe's JSON Schema.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    /// What the recipe does, so an agent can tell whether it fits a task.
    about: String,
    /// `{{name}}` placeholders in steps and `js`, with their defaults. `{{name:url}}` is the value
    /// percent-encoded (inside a URL), `{{name:js}}` a JS string literal (inside `js`).
    #[serde(default)]
    params: BTreeMap<String, String>,
    #[serde(default, rename = "step")]
    steps: Vec<Step>,
    extract: Option<Extract>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    /// The step's intent: what a repairing agent must make it do again.
    what: String,
    /// agent-browser arguments, as after `bx ab -s <session> --`.
    ab: Vec<String>,
    /// A step that may not apply (a cookie banner, a "Show more" button that comes and goes, a
    /// next-page link gone on the last page, a wait that times out at a list's end): its failure is skipped. Any other failure ends the run.
    #[serde(default)]
    optional: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extract {
    /// A JS expression that evaluates to an array of objects, one per item.
    js: String,
    /// JSON Schema every item must match.
    schema: Value,
    /// Field that identifies an item, for dedupe across rounds (else the whole item).
    key: Option<String>,
    /// How to load more items (scroll, next page), repeated until two rounds in a row add none.
    more: Option<More>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct More {
    /// The steps of one round (scroll, click "Show more", next page).
    #[serde(rename = "step")]
    steps: Vec<Step>,
    #[serde(default = "More::default_rounds")]
    rounds: u32,
}

impl More {
    fn default_rounds() -> u32 {
        100
    }
}

pub fn dir() -> PathBuf {
    crate::browser::data_dir().join("recipes")
}

/// A name is a file in `dir()`; anything with a `/` or ending in `.toml` is a path.
fn path_of(name: &str) -> PathBuf {
    if name.contains('/') || name.ends_with(".toml") { PathBuf::from(name) } else { dir().join(format!("{name}.toml")) }
}

/// Saved recipes: name, `about` and params, so an agent can pick one before working a page out.
pub fn list() -> Result<Value> {
    let mut out = vec![];
    if let Ok(entries) = std::fs::read_dir(dir()) {
        for path in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "toml")) {
            let name = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
            out.push(match load(&path) {
                Ok(r) => json!({ "name": name, "about": r.about, "params": r.params }),
                Err(e) => json!({ "name": name, "error": format!("{e:#}") }),
            });
        }
    }
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({ "dir": dir(), "recipes": out }))
}

fn load(path: &Path) -> Result<Recipe> {
    let text = std::fs::read_to_string(path).with_context(|| format!("no recipe at {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("{} is not a valid recipe", path.display()))
}

/// Replaces `{{name}}`, `{{name:url}}` and `{{name:js}}` with the param's value, as it is,
/// percent-encoded or as a JS string. Other `{{…}}` (JS) stays as it is, but `{{name:word}}` on a
/// declared param with an unknown word is an error (a typo).
fn fill(s: &str, params: &BTreeMap<String, String>) -> Result<String> {
    let (mut out, mut rest) = (String::new(), s);
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let placeholder = after.find("}}").and_then(|j| {
            let (name, enc) = after[..j].split_once(':').unwrap_or((&after[..j], ""));
            let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            // `{{name:word}}` with an unknown word is a typo; anything else (`{{q: 0}}`) is JS.
            let word = enc.chars().all(|c| c.is_ascii_lowercase());
            (plain && word && (["", "url", "js"].contains(&enc) || params.contains_key(name))).then_some((name, enc, j))
        });
        match placeholder {
            Some((name, enc, j)) => {
                let v = params.get(name).with_context(|| format!("unknown param {{{{{name}}}}}: declare it under `params`"))?;
                match enc {
                    "url" => v.bytes().for_each(|b| match b {
                        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
                        _ => out.push_str(&format!("%{b:02X}")),
                    }),
                    "js" => out.push_str(&Value::from(v.as_str()).to_string()),
                    "" => out.push_str(v),
                    _ => bail!("{{{{{name}:{enc}}}}}: unknown encoding (use {{{{{name}}}}}, {{{{{name}:url}}}} or {{{{{name}:js}}}})"),
                }
                rest = &after[j + 2..];
            }
            _ => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Refs (`@e3`) are numbered per snapshot, so they mean nothing on the next run. Checked in the
/// recipe's own arguments: a param's value (text to type) may look like one.
fn check_refs(template: &[String], at: &str) -> Result<()> {
    anyhow::ensure!(!template.is_empty(), "{at}: `ab` is empty");
    if let Some(r) = template.iter().find(|a| a.len() > 2 && a.starts_with("@e") && a[2..].chars().all(|c| c.is_ascii_digit())) {
        bail!("{at} uses the ref {r}, which changes on every page load: use a CSS selector or `find role|text|label …`");
    }
    Ok(())
}

pub async fn run(name: &str, profile: &str, session: &str, set: &[String], limit: Option<std::num::NonZeroUsize>) -> Result<Value> {
    let limit = limit.map(std::num::NonZeroUsize::get);
    let path = path_of(name);
    let recipe = load(&path)?;
    let mut params = recipe.params.clone();
    for kv in set {
        let (k, v) = kv.split_once('=').with_context(|| format!("--param {kv}: expected key=value"))?;
        anyhow::ensure!(params.contains_key(k), "--param {k}: the recipe has no such param (it has {:?})", params.keys().collect::<Vec<_>>());
        params.insert(k.into(), v.into());
    }
    // Everything is checked before the browser is touched, so a typo never leaves a half-run page.
    // Checked after filling, so a param's value can't add an option bx owns. bx's messages show the
    // template (what to fix in the file); agent-browser's own error follows as it gave it.
    let render = |args: &[String], at: &str| -> Result<(String, Vec<String>)> {
        check_refs(args, at)?;
        let filled = args.iter().map(|a| fill(a, &params)).collect::<Result<Vec<_>>>()?;
        crate::refuse_owned(&filled)?;
        Ok((args.join(" "), filled))
    };
    let steps = recipe.steps.iter().enumerate().map(|(i, s)| render(&s.ab, &format!("step {}", i + 1))).collect::<Result<Vec<_>>>()?;
    let more_steps = |m: &More| m.steps.iter().enumerate().map(|(i, s)| render(&s.ab, &format!("extract.more step {}", i + 1))).collect::<Result<Vec<_>>>();
    let extract = match &recipe.extract {
        Some(x) => {
            let more = match &x.more {
                Some(m) => Some((more_steps(m)?, m)),
                None => None,
            };
            // Strict: a typo'd format would otherwise check nothing, silently.
            let schema = jsonschema::options().should_validate_formats(true).should_ignore_unknown_formats(false).build(&x.schema).map_err(|e| {
                let m = e.to_string();
                match m.strip_prefix("Unknown format: '").and_then(|r| r.split_once("'. ")) {
                    Some((format, _)) => anyhow::anyhow!("extract.schema: format {format:?} isn't one bx checks; drop or change `format`"),
                    None => anyhow::anyhow!("extract.schema is not a valid JSON Schema: {m}"),
                }
            })?;
            Some((fill(&x.js, &params)?, schema, more))
        }
        None => None,
    };

    let base = crate::ab_base(profile, session).await?;
    let ab = async |args: &[String]| -> Result<Value> {
        let all = [base.as_slice(), &["--json".into()], args].concat();
        let started = crate::now_ms();
        let out = tokio::time::timeout(Duration::from_secs(90), crate::run_ab(&all)).await.context("agent-browser hung for 90 s")?.context("agent-browser did not run")?;
        crate::touch(profile, session).await; // a run takes minutes: each step counts as use
        // An open whose page is parsed but still loading succeeds, as in `bx ab`.
        if crate::open_load_timeout(args, &out).is_some()
            && let Some(page) = crate::still_loading(profile, session, started).await
        {
            return Ok(json!({ "targetId": page.target, "title": page.title, "url": page.url }));
        }
        let v: Value = serde_json::from_slice(&out.stdout).with_context(|| format!("agent-browser gave no JSON: {}", String::from_utf8_lossy(&out.stderr).trim()))?;
        if v["success"] != true {
            bail!("{}", v["error"].as_str().map(String::from).unwrap_or_else(|| v["error"].to_string()));
        }
        Ok(v["data"].clone())
    };
    let repair = |what: &str| {
        format!(
            "Your tab is still on the page: look with `bx ab -p {profile} -s {session} -- snapshot -i`, fix {what} in {} (keep its intent), then run the recipe again.",
            path.display()
        )
    };

    for (i, (step, (template, args))) in recipe.steps.iter().zip(&steps).enumerate() {
        if let Err(e) = ab(args).await
            && !step.optional
        {
            bail!("step {} of {} (\"{}\") failed: `{template}`: {e:#}\n{}", i + 1, steps.len(), step.what, repair(&format!("step {}", i + 1)));
        }
    }
    let Some((js, schema, more)) = extract else {
        return Ok(json!({ "recipe": name, "steps": steps.len() }));
    };
    let key = recipe.extract.as_ref().and_then(|x| x.key.clone());
    let eval = ["eval".to_string(), "-b".into(), base64::engine::general_purpose::STANDARD.encode(&js)];
    let (mut items, mut seen) = (Vec::<Value>::new(), HashSet::<String>::new());
    let (mut round, mut idle, mut skipped) = (0, 0, None);
    let stopped = loop {
        let got = ab(&eval).await.map_err(|e| anyhow::anyhow!("extract failed: {e:#}\n{}", repair("extract.js")))?;
        // Errors name shapes and paths, never values: pages can be signed-in, and errors end up in logs.
        let Value::Array(batch) = got["result"].clone() else {
            bail!("extract.js must evaluate to an array of objects, got {}\n{}", kind(&got["result"]), repair("extract.js"));
        };
        let before = items.len();
        for (n, item) in batch.into_iter().enumerate() {
            // Every read is checked, repeats too: a card that reads differently later is a bug as well.
            anyhow::ensure!(item.is_object(), "extract.js must return objects, got {} at index {n}\n{}", kind(&item), repair("extract.js"));
            // The schema path names the rule and its field (`/properties/started/format`); instance
            // paths and extra keys can come from the page, so they're left out.
            let mut errors: Vec<String> = schema
                .iter_errors(&item)
                .map(|e| match e.kind() {
                    jsonschema::error::ValidationErrorKind::Required { property } => format!("missing required field {property}"),
                    _ => format!("fails {}", e.schema_path()),
                })
                .collect();
            errors.sort();
            errors.dedup(); // without instance paths, two array elements failing one rule read the same
            errors.truncate(5);
            if !errors.is_empty() {
                bail!("item {n} doesn't match extract.schema:\n  {}\n{}", errors.join("\n  "), repair("extract.js (or the schema, if the data really changed shape)"));
            }
            let id = match &key {
                Some(k) => item.get(k).filter(|v| !v.is_null()).map(Value::to_string).with_context(|| format!("item {n} has no `{k}` (extract.key)\n{}", repair("extract.js")))?,
                None => item.to_string(),
            };
            if seen.insert(id) && limit.is_none_or(|l| items.len() < l) {
                items.push(item);
            }
        }
        if items.is_empty() {
            bail!("extract found no items. If the page really has none for these params, that is the answer; otherwise the page changed.\n{}", repair("extract.js"));
        }
        if limit.is_some_and(|l| items.len() >= l) {
            break "limit".to_string();
        }
        let Some((more_steps, m)) = &more else { break "done".into() };
        let rounds = m.rounds;
        // Content loads after the scroll or click; two rounds in a row with nothing new is the end.
        // A skip only explains the end if it happened in those last rounds.
        idle = if items.len() == before { idle + 1 } else { 0 };
        if idle == 0 {
            skipped = None;
        }
        if idle == 2 {
            break match &skipped {
                Some(e) => format!("no new items (last skipped extract.more step: {e})"),
                None => "no new items".into(),
            };
        }
        if round == rounds {
            break format!("rounds ({rounds})");
        }
        round += 1;
        for (i, (step, (template, args))) in m.steps.iter().zip(more_steps).enumerate() {
            if let Err(e) = ab(args).await {
                if !step.optional {
                    bail!("extract.more step {} (\"{}\") failed in round {round}: `{template}`: {e:#}\n{}", i + 1, step.what, repair(&format!("extract.more step {}", i + 1)));
                }
                skipped = Some(format!("`{template}`: {e:#}"));
            }
        }
    };
    Ok(json!({ "recipe": name, "count": items.len(), "rounds": round, "stopped": stopped, "items": items }))
}

/// A value's JSON type, for error messages that must not show the value.
fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_fill_raw_url_encoded_or_as_js_strings() {
        let p = BTreeMap::from([("q".to_string(), "H&M \"C++\"".to_string())]);
        assert_eq!(fill("{{q}}", &p).unwrap(), "H&M \"C++\"");
        assert_eq!(fill("?q={{q:url}}&x=1", &p).unwrap(), "?q=H%26M%20%22C%2B%2B%22&x=1");
        assert_eq!(fill("f({{q:js}})", &p).unwrap(), r#"f("H&M \"C++\"")"#);
        assert_eq!(fill("{{ js }} {{x:sql}}", &p).unwrap(), "{{ js }} {{x:sql}}");
        assert!(fill("{{nope}}", &p).is_err());
        assert!(fill("{{q:ulr}}", &p).is_err());
        assert_eq!(fill("if (x) {{q: 0}}", &p).unwrap(), "if (x) {{q: 0}}");
    }
}
