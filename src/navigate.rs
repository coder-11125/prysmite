//! Language-server answers that need to know what each name refers to: definition, references,
//! hover and semantic tokens, plus folding ranges. All offsets here are bytes.

use crate::analysis::{Binding, Resolution};
use crate::visit::{kind, walk};
use serde_json::Value;

/// The token types semantic tokens use, in the order the legend announces them.
pub const TOKEN_TYPES: [&str; 8] =
    ["namespace", "type", "class", "enum", "parameter", "variable", "function", "typeParameter"];

fn token_type(binding: &Binding) -> usize {
    match binding.kind {
        "namespace" => 0,
        "type" | "type import" => 1,
        "class" | "record" => 2,
        "enum" => 3,
        "parameter" => 4,
        "function" | "component" => 6,
        "type parameter" => 7,
        _ => 5,
    }
}

fn offsets(v: &Value) -> Option<(usize, usize)> {
    Some((v["start"].as_u64()? as usize, v["end"].as_u64()? as usize))
}

/// The range of just the name that begins at `span`: a declaration's identifier also covers its
/// type annotation.
fn name_range(binding: &Binding, span: &Value) -> Option<(usize, usize)> {
    let (start, end) = offsets(span)?;
    Some((start, end.min(start + binding.name.len())))
}

pub fn declaration(binding: &Binding) -> Option<(usize, usize)> {
    name_range(binding, &binding.span)
}

pub fn references(binding: &Binding) -> impl Iterator<Item = (usize, usize)> + '_ {
    binding.references.iter().filter_map(|r| name_range(binding, r))
}

/// The bindings named at `offset`, on a declaration or a use. A name can mean two bindings (a
/// type and a value exported together).
pub fn bindings_at(resolution: &Resolution, offset: usize) -> Vec<&Binding> {
    let hit = |(start, end): (usize, usize)| start <= offset && offset <= end;
    resolution.bindings.iter().filter(|b| declaration(b).is_some_and(hit) || references(b).any(hit)).collect()
}

/// What hovering shows: the declaration as written. An annotated name shows `name: Type`; a
/// function, class or type shows the first line of its declaration.
pub fn describe(binding: &Binding, tree: &Value, src: &str) -> Option<String> {
    let (start, end) = offsets(&binding.span)?;
    let text = if end > start + binding.name.len() {
        src.get(start..end)?.to_string()
    } else {
        let mut line = None;
        walk(tree, &mut |n: &Value, _: &[&Value]| {
            if line.is_none() && n["id"]["start"] == binding.span["start"] && n["id"]["end"] == binding.span["end"] {
                line = offsets(n)
                    .and_then(|(s, e)| src.get(s..e))
                    .and_then(|t| t.lines().next())
                    .map(|t| t.trim_end().trim_end_matches('{').trim_end().chars().take(200).collect::<String>());
            }
        });
        line.unwrap_or_else(|| binding.name.clone())
    };
    Some(format!("({}) {text}", binding.kind))
}

/// Every name that refers to a declaration, as `(start, end, token type)`, in source order.
pub fn semantic_tokens(resolution: &Resolution) -> Vec<(usize, usize, usize)> {
    let mut out: Vec<(usize, usize, usize)> = resolution
        .bindings
        .iter()
        .flat_map(|b| {
            let t = token_type(b);
            declaration(b).into_iter().chain(references(b)).map(move |(s, e)| (s, e, t))
        })
        .collect();
    out.sort_unstable();
    out.dedup_by_key(|t| t.0);
    out
}

/// Byte ranges of the constructs worth folding: bracketed bodies, JSX elements, runs of imports
/// and block comments. The flag marks ranges whose last line holds only the closer.
pub fn folds(tree: &Value) -> Vec<(usize, usize, bool)> {
    let mut out = Vec::new();
    walk(tree, &mut |n: &Value, _: &[&Value]| {
        if matches!(
            kind(n),
            "BlockStatement"
                | "ClassBody"
                | "RecordDeclarationBody"
                | "EnumBody"
                | "ObjectExpression"
                | "ArrayExpression"
                | "ObjectPattern"
                | "ObjectTypeAnnotation"
                | "InterfaceTypeAnnotation"
                | "SwitchStatement"
                | "MatchExpression"
                | "MatchStatement"
                | "JSXElement"
                | "JSXFragment"
                | "TemplateLiteral"
                | "ImportDeclaration"
        ) {
            if let Some((s, e)) = offsets(n) {
                out.push((s, e, !matches!(kind(n), "TemplateLiteral" | "ImportDeclaration")));
            }
        }
    });
    for comment in tree["comments"].as_array().into_iter().flatten() {
        if let (true, Some((s, e))) = (comment["type"] == "Block", offsets(comment)) {
            out.push((s, e, false));
        }
    }
    out
}
