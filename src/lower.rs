//! `--lower`: strip types and also rewrite the Flow constructs that exist at run time and have a
//! direct JavaScript form, with a source map back to the original.
//!
//! - `hook useX() {}` becomes `function useX() {}`.
//! - `component C(a: T, 'b-c' as d, ...rest) renders X {}` becomes
//!   `function C({a, 'b-c': d, ...rest}) {}`.
//! - `enum E {A, B}` becomes a `const` built with the `flow-enums-runtime` package, which is what
//!   Flow's Babel transform emits; the output needs that package at run time.
//!
//! - A component taking `ref` becomes `const C = React.forwardRef(function C({...props}, ref) {})`;
//!   `React` has to be in scope. A destructured rest parameter, `...{a, b}: P`, is destructured
//!   from the props object.
//! - `match` and records are rewritten by [`crate::lower_rt`].
//!
//! Lines are never added or removed. Constructs that can't be rewritten (invalid `match` syntax
//! that the parser tolerates, a record default that still contains type syntax) are reported.

use crate::lower_rt;
use crate::strip::{self, Edit, Stripped, Unsupported};
use crate::visit::{kind, walk};
use serde_json::{json, Value};

pub struct Lowered {
    pub code: String,
    pub unsupported: Vec<Unsupported>,
    /// A version 3 source map from `code` back to the input.
    pub source_map: Value,
}

fn range(v: &Value) -> Option<(usize, usize)> {
    Some((v["start"].as_u64()? as usize, v["end"].as_u64()? as usize))
}

/// The first offset at or after `at` that isn't whitespace or part of a comment.
pub(crate) fn skip_trivia(src: &str, mut at: usize) -> usize {
    loop {
        let rest = &src[at.min(src.len())..];
        let trimmed = rest.trim_start();
        at = src.len() - trimmed.len();
        if let Some(body) = trimmed.strip_prefix("//") {
            at += 2 + body.find(['\n', '\r', '\u{2028}', '\u{2029}']).unwrap_or(body.len());
        } else if let Some(body) = trimmed.strip_prefix("/*") {
            at += 2 + body.find("*/").map_or(body.len(), |i| i + 2);
        } else {
            return at;
        }
    }
}

/// The range of the keyword `word` that introduces the declaration spanning from `start` to its
/// name at `name`.
fn keyword(src: &str, start: usize, name: usize, word: &str) -> Option<(usize, usize)> {
    let mut at = skip_trivia(src, start);
    while at < name {
        let len = src[at..].find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(src.len() - at);
        if &src[at..at + len] == word {
            return Some((at, at + len));
        }
        at = skip_trivia(src, at + len.max(1));
    }
    None
}

fn lower_hook(src: &str, n: &Value, edits: &mut Vec<Edit>) -> Option<()> {
    let (start, _) = range(n)?;
    let (name, _) = range(&n["id"])?;
    let (from, to) = keyword(src, start, name, "hook")?;
    edits.push(Edit::replace(from, to, "function".into()));
    Some(())
}

fn is_ref(p: &Value) -> bool {
    kind(p) == "ComponentParameter" && (p["name"]["name"] == "ref" || p["name"]["value"] == "ref")
}

/// `None` leaves the component as it is, to be reported.
///
/// A component taking `ref` becomes `React.forwardRef(function C({...props}, ref) {...})`, which
/// works in every React version that has `forwardRef`; `React` must be in scope, as it is for JSX.
fn lower_component(src: &str, n: &Value, parent: Option<&Value>, edits: &mut Vec<Edit>) -> Option<()> {
    let (start, _) = range(n)?;
    let (name, name_end) = range(&n["id"])?;
    let params = n["params"].as_array()?;
    let ref_at = params.iter().position(is_ref);
    // `...{a, b}: Props`: the props object, destructured.
    let pattern_rest = params.last().filter(|p| kind(p) == "RestElement" && kind(&p["argument"]) != "Identifier");
    let kept = |i: usize| Some(i) != ref_at && !(pattern_rest.is_some() && i + 1 == params.len());
    let others: Vec<&Value> = params.iter().enumerate().filter(|(i, _)| kept(*i)).map(|(_, p)| p).collect();
    let ref_name = match ref_at {
        Some(i) => {
            let local = &params[i]["local"];
            let id = if kind(local) == "Identifier" { local } else { return None };
            Some(id["name"].as_str()?.to_string())
        }
        None => None,
    };
    let (from, to) = keyword(src, start, name, "component")?;
    let after_name = range(&n["typeParameters"]).map_or(name_end, |r| r.1);
    let open = skip_trivia(src, after_name);
    if src.as_bytes().get(open) != Some(&b'(') {
        return None;
    }
    // Walk from the last parameter to the `)`, past a trailing comma.
    let mut close = skip_trivia(src, params.last().and_then(range).map_or(open + 1, |r| r.1));
    let mut trailing_comma = None;
    if src.as_bytes().get(close) == Some(&b',') {
        trailing_comma = Some(close);
        close = skip_trivia(src, close + 1);
    }
    if src.as_bytes().get(close) != Some(&b')') {
        return None;
    }
    let (body, body_end) = range(&n["body"])?;

    let default_export = parent.is_some_and(|p| kind(p) == "ExportDefaultDeclaration");
    let name_text = n["id"]["name"].as_str()?;
    if ref_name.is_some() {
        let head = if default_export {
            "React.forwardRef(function".to_string()
        } else {
            format!("const {name_text} = React.forwardRef(function")
        };
        edits.push(Edit::replace(from, to, head));
        edits.push(Edit::replace(body_end, body_end, ");".into()));
    } else {
        edits.push(Edit::replace(from, to, "function".into()));
    }
    // Take `ref` out of the list; it becomes the second argument.
    if let Some(i) = ref_at {
        let (rs, re) = range(&params[i])?;
        if let Some(next) = params.get(i + 1) {
            edits.push(Edit::blank(rs, range(next)?.0));
        } else if i > 0 {
            edits.push(Edit::blank(range(&params[i - 1])?.1, re));
        } else {
            edits.push(Edit::blank(rs, re));
        }
    }
    let rest_ident_last = others.last().is_some_and(|p| kind(p) == "RestElement");
    // The lone props pattern needs no wrapper: `...{a}: P` is the parameter.
    let direct = others.is_empty() && pattern_rest.is_some();
    let wrapped = !others.is_empty() || (pattern_rest.is_some() && !direct);
    let tail = ref_name.as_ref().map_or(String::new(), |r| format!(", {r}"));
    if direct {
        let rest = pattern_rest?;
        let (rs, _) = range(rest)?;
        edits.push(Edit::blank(rs, rs + 3));
        if !tail.is_empty() {
            edits.push(Edit::replace(close, close, tail.clone()));
        }
    } else if wrapped {
        edits.push(Edit::replace(open + 1, open + 1, "{".into()));
        if let Some(comma) = trailing_comma {
            if rest_ident_last || pattern_rest.is_some() {
                edits.push(Edit::blank(comma, comma + 1));
            }
        }
        if let Some(rest) = pattern_rest {
            // `...{a, b}: P` after other parameters: collect the remainder, destructure in the body.
            let (rs, re) = range(rest)?;
            let arg = &rest["argument"];
            let (a_start, a_end) = range(arg)?;
            let end = range(&arg["typeAnnotation"]).map_or(a_end, |r| r.0);
            let pattern = src.get(a_start..end)?.trim_end();
            edits.push(replace_lines(src, rs, re, "...$rest".into()));
            edits.push(Edit::replace(body + 1, body + 1, format!(" const {pattern} = $rest;")));
        }
        edits.push(Edit::replace(close, close, format!("}}{tail}")));
    } else if !tail.is_empty() {
        edits.push(Edit::replace(open + 1, open + 1, format!("_props{tail}")));
    }
    for p in &others {
        if kind(p) == "RestElement" || p["shorthand"] == true {
            continue;
        }
        // `name as local` is the property `name: local`.
        let (_, key_end) = range(&p["name"])?;
        let (local, _) = range(&p["local"])?;
        let word = keyword(src, key_end, local, "as")?;
        let before = src[key_end..word.0].trim_end().len() + key_end;
        edits.push(Edit::replace(before, word.1, ":".into()));
    }
    if range(&n["rendersType"]).is_some() {
        edits.push(Edit::blank(close + 1, body));
    }
    Some(())
}

fn replace_lines(src: &str, from: usize, to: usize, text: String) -> Edit {
    let mut t = text;
    t.extend(src.get(from..to).unwrap_or("").matches('\n').map(|_| '\n'));
    Edit::replace(from, to, t)
}

/// The `const` an enum stands for, without the trailing `;`.
fn enum_value(src: &str, n: &Value) -> Option<String> {
    let body = &n["body"];
    let members = body["members"].as_array()?;
    let text = |v: &Value| range(v).and_then(|(s, e)| src.get(s..e));
    // A member name as a string literal; it may be written as one already.
    let quoted = |name: &str| {
        if name.starts_with(['\'', '"']) {
            name.to_string()
        } else {
            format!("'{name}'")
        }
    };
    const RUNTIME: &str = "require('flow-enums-runtime')";
    let symbol = body["explicitType"] == "symbol";
    if !symbol && !members.is_empty() && members.iter().all(|m| kind(m) == "EnumDefaultedMember") {
        let names: Option<Vec<String>> = members.iter().map(|m| text(&m["id"]).map(quoted)).collect();
        return Some(format!("{RUNTIME}.Mirrored([{}])", names?.join(", ")));
    }
    let entries: Option<Vec<String>> = members
        .iter()
        .map(|m| {
            let key = text(&m["id"])?;
            let value =
                if m["init"].is_object() { text(&m["init"])?.to_string() } else { format!("Symbol({})", quoted(key)) };
            Some(format!("{key}: {value}"))
        })
        .collect();
    Some(format!("{RUNTIME}({{{}}})", entries?.join(", ")))
}

fn lower_enum(src: &str, n: &Value, parent: Option<&Value>, edits: &mut Vec<Edit>) -> Option<()> {
    let (mut start, end) = range(n)?;
    let name = n["id"]["name"].as_str()?;
    let value = enum_value(src, n)?;
    // `export default const` isn't JavaScript, so the default export is written after.
    let default = parent.filter(|p| kind(p) == "ExportDefaultDeclaration").and_then(range);
    let mut text = format!("const {name} = {value};");
    if let Some((export_start, _)) = default {
        start = export_start;
        text.push_str(&format!(" export default {name};"));
    }
    // Keep every later line where it was.
    text.extend(src.get(start..end)?.matches('\n').map(|_| '\n'));
    edits.push(Edit::replace(start, end, text));
    Some(())
}

/// Strip types and lower what can be lowered. `ast` has byte offsets into `src`.
pub fn lower(src: &str, ast: &Value, source_name: &str) -> Lowered {
    let mut edits = Vec::new();
    let mut lowered = std::collections::HashSet::new();
    let mut matches = 0;
    walk(ast, &mut |n: &Value, ancestors: &[&Value]| {
        let done = match kind(n) {
            "HookDeclaration" => lower_hook(src, n, &mut edits),
            "ComponentDeclaration" => lower_component(src, n, ancestors.last().copied(), &mut edits),
            "MatchExpression" | "MatchStatement" => {
                matches += 1;
                lower_rt::lower_match(src, n, matches, &mut edits)
            }
            "RecordDeclaration" => lower_rt::lower_record(src, n, &mut edits),
            "RecordExpression" => lower_rt::lower_record_expression(n, &mut edits),
            "EnumDeclaration" => lower_enum(src, n, ancestors.last().copied(), &mut edits),
            _ => None,
        };
        if done.is_some() {
            if let Some((start, _)) = range(n) {
                lowered.insert((kind(n).to_string(), start));
            }
        }
    });
    let (Stripped { code, mut unsupported }, segments) = strip::rewrite(src, ast, edits);
    unsupported.retain(|u| !lowered.contains(&(u.kind.clone(), u.start)));
    let source_map = source_map(src, &code, &segments, source_name);
    Lowered { code, unsupported, source_map }
}

/// `segments` are `(offset in code, offset in src)` pairs in ascending order.
fn source_map(src: &str, code: &str, segments: &[(usize, usize)], source_name: &str) -> Value {
    let mut mappings = String::new();
    let (mut line, mut column, mut source_line, mut source_column) = (0i64, 0i64, 0i64, 0i64);
    let mut first_on_line = true;
    let mut generated = Cursor::default();
    let mut original = Cursor::default();
    for &(out, at) in segments {
        let (l, c) = generated.advance(code, out);
        let (sl, sc) = original.advance(src, at);
        while line < l {
            mappings.push(';');
            line += 1;
            column = 0;
            first_on_line = true;
        }
        if !first_on_line {
            mappings.push(',');
        }
        first_on_line = false;
        for delta in [c - column, 0, sl - source_line, sc - source_column] {
            vlq(&mut mappings, delta);
        }
        (column, source_line, source_column) = (c, sl, sc);
    }
    json!({ "version": 3, "sources": [source_name], "sourcesContent": [src], "names": [], "mappings": mappings })
}

/// A forward-only offset to zero-based (line, UTF-16 column) converter.
#[derive(Default)]
struct Cursor {
    at: usize,
    line: i64,
    column: i64,
}

impl Cursor {
    fn advance(&mut self, text: &str, to: usize) -> (i64, i64) {
        for c in text.get(self.at..to).unwrap_or("").chars() {
            if c == '\n' {
                self.line += 1;
                self.column = 0;
            } else {
                self.column += c.len_utf16() as i64;
            }
        }
        self.at = self.at.max(to);
        (self.line, self.column)
    }
}

/// Base64 variable-length quantity, as source maps encode numbers.
fn vlq(out: &mut String, value: i64) {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut v = (value.unsigned_abs() << 1) | u64::from(value < 0);
    loop {
        let mut digit = v & 31;
        v >>= 5;
        if v > 0 {
            digit |= 32;
        }
        out.push(DIGITS[digit as usize] as char);
        if v == 0 {
            break;
        }
    }
}
