//! `--lower` for `match` and records.
//!
//! - `match (x) { pattern if guard => body, ... }` becomes a chain of `if` blocks over a temporary
//!   holding the subject. A `match` expression is wrapped in an immediately called arrow function;
//!   a `match` statement is a labelled block, so `return`, `break` and `continue` in a case keep
//!   their meaning. If no case matches it throws, as Flow's own transform does.
//! - `record R { a: T, b: U = 1 }` becomes a class that copies its properties in the constructor
//!   and freezes the instance; `R { a: 1 }` becomes `new R({a: 1})`.
//!
//! The source of the subject, guards and bodies is kept in place, so nested constructs are lowered
//! too and every later line stays on its line.

use crate::lower::skip_trivia;
use crate::strip::Edit;
use crate::visit::kind;
use serde_json::Value;

fn range(v: &Value) -> Option<(usize, usize)> {
    Some((v["start"].as_u64()? as usize, v["end"].as_u64()? as usize))
}

fn text<'a>(src: &'a str, v: &Value) -> Option<&'a str> {
    let (s, e) = range(v)?;
    src.get(s..e)
}

fn newlines(src: &str, from: usize, to: usize) -> String {
    src.get(from..to).map_or(String::new(), |s| s.matches('\n').map(|_| '\n').collect())
}

/// A replacement for `from..to` that keeps the lines of what it replaces.
fn replace_keeping_lines(src: &str, from: usize, to: usize, text: String) -> Edit {
    let mut t = text;
    t.push_str(&newlines(src, from, to));
    Edit::replace(from, to, t)
}

/// What a pattern asks of the value at `path`: conditions that must all hold, then the bindings to
/// declare once they do.
#[derive(Default)]
struct Plan {
    tests: Vec<String>,
    binds: Vec<String>,
}

fn key_access(path: &str, key: &Value, src: &str) -> Option<String> {
    Some(match kind(key) {
        "Identifier" => format!("{path}.{}", key["name"].as_str()?),
        _ => format!("{path}[{}]", text(src, key)?),
    })
}

fn key_literal(key: &Value, src: &str) -> Option<String> {
    Some(match kind(key) {
        "Identifier" => format!("{:?}", key["name"].as_str()?),
        _ => text(src, key)?.to_string(),
    })
}

fn object_plan(src: &str, p: &Value, path: &str, plan: &mut Plan, fresh: &mut usize) -> Option<()> {
    let mut keys = Vec::new();
    for prop in p["properties"].as_array()? {
        let key = &prop["key"];
        plan.tests.push(format!("{} in {path}", key_literal(key, src)?));
        pattern_plan(src, &prop["pattern"], &key_access(path, key, src)?, plan, fresh)?;
        keys.push(key_literal(key, src)?);
    }
    if p["rest"].is_object() {
        let rest = &p["rest"]["argument"];
        if kind(rest) == "MatchBindingPattern" {
            let name = rest["id"]["name"].as_str()?;
            let drops: Vec<String> = keys
                .iter()
                .map(|k| {
                    *fresh += 1;
                    format!("{k}: $_{}", *fresh)
                })
                .collect();
            let all = if drops.is_empty() { "...$r".to_string() } else { format!("{}, ...$r", drops.join(", ")) };
            plan.binds.push(format!("{} {name} = (({{{all}}}) => $r)({path});", rest["kind"].as_str()?));
        }
    }
    Some(())
}

fn pattern_plan(src: &str, p: &Value, path: &str, plan: &mut Plan, fresh: &mut usize) -> Option<()> {
    match kind(p) {
        "MatchWildcardPattern" => {}
        "MatchLiteralPattern" => plan.tests.push(format!("{path} === {}", text(src, &p["literal"])?)),
        "MatchUnaryPattern" => {
            plan.tests.push(format!("{path} === {}{}", p["operator"].as_str()?, text(src, &p["argument"])?))
        }
        "MatchIdentifierPattern" | "MatchMemberPattern" => plan.tests.push(format!("{path} === {}", text(src, p)?)),
        "MatchBindingPattern" => {
            plan.binds.push(format!("{} {} = {path};", p["kind"].as_str()?, p["id"]["name"].as_str()?))
        }
        "MatchAsPattern" => {
            pattern_plan(src, &p["pattern"], path, plan, fresh)?;
            let target = &p["target"];
            let (k, name) = if kind(target) == "MatchBindingPattern" {
                (target["kind"].as_str()?, target["id"]["name"].as_str()?)
            } else {
                ("const", target["name"].as_str()?)
            };
            plan.binds.push(format!("{k} {name} = {path};"));
        }
        "MatchOrPattern" => {
            let mut alternatives = Vec::new();
            for alt in p["patterns"].as_array()? {
                let mut sub = Plan::default();
                pattern_plan(src, alt, path, &mut sub, fresh)?;
                // Alternatives can't bind (Flow rejects it); bail out if one somehow does.
                if !sub.binds.is_empty() {
                    return None;
                }
                alternatives.push(if sub.tests.is_empty() { "true".to_string() } else { sub.tests.join(" && ") });
            }
            plan.tests.push(format!("({})", alternatives.join(" || ")));
        }
        "MatchObjectPattern" => {
            plan.tests.push(format!("typeof {path} === \"object\" && {path} !== null"));
            object_plan(src, p, path, plan, fresh)?;
        }
        "MatchInstancePattern" => {
            plan.tests.push(format!("{path} instanceof {}", text(src, &p["targetConstructor"])?));
            object_plan(src, &p["properties"], path, plan, fresh)?;
        }
        "MatchArrayPattern" => {
            let elements = p["elements"].as_array()?;
            let n = elements.len();
            let has_rest = p["rest"].is_object();
            plan.tests
                .push(format!("Array.isArray({path}) && {path}.length {} {n}", if has_rest { ">=" } else { "===" }));
            for (i, e) in elements.iter().enumerate() {
                pattern_plan(src, e, &format!("{path}[{i}]"), plan, fresh)?;
            }
            if has_rest {
                let rest = &p["rest"]["argument"];
                if kind(rest) == "MatchBindingPattern" {
                    plan.binds.push(format!(
                        "{} {} = {path}.slice({n});",
                        rest["kind"].as_str()?,
                        rest["id"]["name"].as_str()?
                    ));
                }
            }
        }
        _ => return None,
    }
    Some(())
}

const NO_MATCH: &str = "throw new Error('Match: No case succesfully matched. Make sure the arms are exhaustive.');";

/// Lower one `match`. `id` makes the label of a statement unique.
pub(crate) fn lower_match(src: &str, n: &Value, id: usize, edits: &mut Vec<Edit>) -> Option<()> {
    let statement = kind(n) == "MatchStatement";
    let (start, end) = range(n)?;
    let (arg_start, arg_end) = range(&n["argument"])?;
    let cases = n["cases"].as_array()?;
    let mut local = Vec::new();
    let mut fresh = id * 1000;
    for c in cases {
        let mut plan = Plan::default();
        pattern_plan(src, &c["pattern"], "$m", &mut plan, &mut fresh)?;
        let (cs, ce) = range(c)?;
        let label = format!("$match{id}");
        let tests = if plan.tests.is_empty() { "true".to_string() } else { plan.tests.join(" && ") };
        let binds = plan.binds.join(" ");
        let open_body = if statement { "" } else { "return (" };
        let done = if statement { format!(" break {label}; }}") } else { "); }".to_string() };
        let guarded = c["guard"].is_object();
        let close_body = if guarded { format!("{done} }}") } else { done };
        // The `=>` follows the pattern, or the guard and its closing parenthesis.
        let before_arrow = if guarded { range(&c["guard"])?.1 } else { range(&c["pattern"])?.1 };
        let mut at = skip_trivia(src, before_arrow);
        while src.as_bytes().get(at) == Some(&b')') {
            at = skip_trivia(src, at + 1);
        }
        if src.get(at..at + 2) != Some("=>") {
            return None;
        }
        let arrow_end = at + 2;
        if guarded {
            let (gs, ge) = range(&c["guard"])?;
            local.push(replace_keeping_lines(src, cs, gs, format!("if ({tests}) {{ {binds} if (")));
            local.push(replace_keeping_lines(src, ge, arrow_end, format!(") {{ {open_body}")));
        } else {
            local.push(replace_keeping_lines(src, cs, arrow_end, format!("if ({tests}) {{ {binds} {open_body}")));
        }
        // The case may end with its comma; the closing text goes before it.
        let comma = if src.get(ce - 1..ce) == Some(",") {
            Some(ce - 1)
        } else {
            Some(skip_trivia(src, ce)).filter(|&i| src.as_bytes().get(i) == Some(&b','))
        };
        let at_close = comma.filter(|&i| i < ce).unwrap_or(ce);
        local.push(Edit::replace(at_close, at_close, close_body));
        if let Some(i) = comma {
            local.push(Edit::blank(i, i + 1));
        }
    }
    let first_case = cases.first().and_then(range).map_or(end - 1, |r| r.0);
    let label = format!("$match{id}");
    let (head, tail) = if statement {
        (format!("{label}: {{ const $m = "), "; ".to_string())
    } else {
        ("(() => { const $m = ".to_string(), "; ".to_string())
    };
    edits.push(replace_keeping_lines(src, start, arg_start, head));
    edits.push(replace_keeping_lines(src, arg_end, first_case, tail));
    edits.extend(local);
    let closing = if statement { format!("{NO_MATCH} }}") } else { format!("{NO_MATCH} }})()") };
    edits.push(Edit::replace(end - 1, end, closing));
    Some(())
}

/// Does this expression contain syntax that only exists for the type checker or other
/// constructs that need their own rewriting? Copying it verbatim into a constructor would be wrong.
fn needs_rewriting(v: &Value) -> bool {
    match v {
        Value::Object(m) => {
            let t = m.get("type").and_then(Value::as_str).unwrap_or("");
            let flow_only = t.ends_with("TypeAnnotation")
                || matches!(
                    t,
                    "TypeCastExpression"
                        | "AsExpression"
                        | "AsConstExpression"
                        | "SatisfiesExpression"
                        | "MatchExpression"
                        | "RecordExpression"
                        | "TypeParameterInstantiation"
                );
            flow_only || m.values().any(needs_rewriting)
        }
        Value::Array(a) => a.iter().any(needs_rewriting),
        _ => false,
    }
}

pub(crate) fn lower_record(src: &str, n: &Value, edits: &mut Vec<Edit>) -> Option<()> {
    let (start, _) = range(n)?;
    let (name_start, _) = range(&n["id"])?;
    let body = &n["body"];
    let (body_start, _) = range(body)?;
    let elements = body["elements"].as_array()?;
    let mut assigns = Vec::new();
    let mut local = Vec::new();
    for e in elements {
        let (es, ee) = range(e)?;
        match kind(e) {
            "RecordDeclarationProperty" => {
                let key = &e["key"];
                let target = key_access("this", key, src)?;
                let given = key_access("p", key, src)?;
                if e["defaultValue"].is_object() {
                    if needs_rewriting(&e["defaultValue"]) {
                        return None;
                    }
                    let d = text(src, &e["defaultValue"])?;
                    assigns.push(format!("{target} = {given} === undefined ? ({d}) : {given};"));
                } else {
                    assigns.push(format!("{target} = {given};"));
                }
                local.push(Edit::blank(es, ee));
            }
            "RecordDeclarationStaticProperty" => {
                let (vs, _) = range(&e["value"])?;
                let key = text(src, &e["key"])?;
                local.push(replace_keeping_lines(src, es, vs, format!("static {key} = ")));
                // The element's own comma becomes the `;`.
                match src.get(ee.saturating_sub(1)..ee) {
                    Some(",") => local.push(Edit::replace(ee - 1, ee, ";".into())),
                    _ => local.push(Edit::replace(ee, ee, ";".into())),
                }
            }
            "MethodDefinition" | "PropertyDefinition" => {}
            _ => return None,
        }
    }
    // `record` -> `class`
    let kw_end = start + src.get(start..)?.find(|c: char| !c.is_ascii_alphabetic())?;
    if src.get(start..kw_end)? != "record" {
        return None;
    }
    edits.push(Edit::replace(start, kw_end, "class".into()));
    // `implements A, B` only exists for the type checker.
    if n["implements"].as_array().is_some_and(|a| !a.is_empty()) {
        let after_name = range(&n["typeParameters"]).map_or(name_start + n["id"]["name"].as_str()?.len(), |r| r.1);
        let kw = src.get(after_name..body_start)?.find("implements")? + after_name;
        edits.push(Edit::blank(kw, body_start));
    }
    // Flow accepts `record R = {...}`; JavaScript has no `=` there.
    let header_end = range(&n["typeParameters"]).map_or(name_start + n["id"]["name"].as_str()?.len(), |r| r.1);
    if let Some(eq) = src.get(header_end..body_start).and_then(|h| h.rfind('=')) {
        if !n["implements"].as_array().is_some_and(|a| !a.is_empty()) {
            edits.push(Edit::blank(header_end + eq, header_end + eq + 1));
        }
    }
    let freeze = "Object.freeze(this);";
    let ctor = format!("constructor(p) {{ {} {freeze} }}", assigns.join(" "));
    edits.push(Edit::replace(body_start + 1, body_start + 1, ctor));
    edits.extend(local);
    Some(())
}

pub(crate) fn lower_record_expression(n: &Value, edits: &mut Vec<Edit>) -> Option<()> {
    let (start, end) = range(n)?;
    let (ctor_end, props_start) = (range(&n["recordConstructor"])?.1, range(&n["properties"])?.0);
    edits.push(Edit::replace(start, start, "new ".into()));
    if n["typeArguments"].is_object() {
        edits.push(Edit::blank(ctor_end, props_start));
    }
    edits.push(Edit::replace(props_start, props_start, "(".into()));
    edits.push(Edit::replace(end, end, ")".into()));
    Some(())
}
