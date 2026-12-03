//! Analyses over the serialized tree: imports, declared types, syntax features, queries and a scope
//! check. They work on the JSON from `to_json` (byte offsets) and return JSON.

use crate::visit::{kind, walk};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

fn span(v: &Value) -> Value {
    json!({ "start": v["start"], "end": v["end"] })
}

fn name_of(v: &Value) -> Option<&str> {
    match kind(v) {
        "Identifier" | "JSXIdentifier" => v.get("name").and_then(Value::as_str),
        _ => None,
    }
}

fn string_value(v: &Value) -> Option<&str> {
    (kind(v) == "Literal").then(|| v.get("value").and_then(Value::as_str)).flatten()
}

// ───────────────────────────── imports ─────────────────────────────

/// Every dependency: `import`, `export … from`, `import()` with a literal, and `require("x")`.
pub fn imports(ast: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    walk(ast, &mut |n: &Value, _: &[&Value]| match kind(n) {
        "ImportDeclaration" => {
            let specifiers: Vec<Value> = n["specifiers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|s| {
                            let local = name_of(&s["local"]).unwrap_or("");
                            let (what, imported) = match kind(s) {
                                "ImportDefaultSpecifier" => ("default", Value::String("default".into())),
                                "ImportNamespaceSpecifier" => ("namespace", Value::String("*".into())),
                                _ => ("named", s["imported"]["name"].clone()),
                            };
                            json!({ "kind": what, "imported": imported, "local": local, "importKind": s.get("importKind").cloned().unwrap_or(Value::Null) })
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.push(json!({
                "kind": "import", "source": n["source"]["value"], "importKind": n["importKind"],
                "specifiers": specifiers, "start": n["start"], "end": n["end"]
            }));
        }
        "ExportNamedDeclaration" | "ExportAllDeclaration" | "DeclareExportAllDeclaration"
            if n["source"].is_object() =>
        {
            out.push(json!({
                "kind": "export-from", "source": n["source"]["value"], "exportKind": n["exportKind"],
                "start": n["start"], "end": n["end"]
            }));
        }
        "ImportExpression" => {
            if let Some(s) = string_value(&n["source"]) {
                out.push(json!({ "kind": "dynamic-import", "source": s, "start": n["start"], "end": n["end"] }));
            }
        }
        "CallExpression" if name_of(&n["callee"]) == Some("require") => {
            if let Some(s) = n["arguments"].as_array().and_then(|a| a.first()).and_then(string_value) {
                out.push(json!({ "kind": "require", "source": s, "start": n["start"], "end": n["end"] }));
            }
        }
        _ => {}
    });
    out
}

// ───────────────────────────── declared types ─────────────────────────────

/// Declared types, components, hooks and enums with their names and locations.
pub fn types(ast: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    walk(ast, &mut |n: &Value, anc: &[&Value]| {
        let (what, id): (&str, Option<&Value>) = match kind(n) {
            "TypeAlias" => ("type", n.get("id")),
            "DeclareTypeAlias" => ("declare type", n.get("id")),
            "OpaqueType" => ("opaque type", n.get("id")),
            "DeclareOpaqueType" => ("declare opaque type", n.get("id")),
            "InterfaceDeclaration" => ("interface", n.get("id")),
            "DeclareInterface" => ("declare interface", n.get("id")),
            "EnumDeclaration" => ("enum", n.get("id")),
            "DeclareEnum" => ("declare enum", n.get("id")),
            "ComponentDeclaration" => ("component", n.get("id")),
            "DeclareComponent" => ("declare component", n.get("id")),
            "HookDeclaration" => ("hook", n.get("id")),
            "DeclareHook" => ("declare hook", n.get("id")),
            "RecordDeclaration" => ("record", n.get("id")),
            "DeclareClass" => ("declare class", n.get("id")),
            _ => return,
        };
        let exported = anc.last().is_some_and(|p| {
            matches!(kind(p), "ExportNamedDeclaration" | "ExportDefaultDeclaration" | "DeclareExportDeclaration")
        });
        out.push(json!({
            "kind": what, "name": id.and_then(name_of), "exported": exported,
            "start": n["start"], "end": n["end"]
        }));
    });
    out
}

// ───────────────────────────── syntax features ─────────────────────────────

/// Count the language features a file uses (Flow and modern JavaScript).
pub fn features(ast: &Value) -> BTreeMap<&'static str, usize> {
    let mut c: BTreeMap<&'static str, usize> = BTreeMap::new();
    walk(ast, &mut |n: &Value, _: &[&Value]| {
        let f: &[&'static str] = match kind(n) {
            "TypeAnnotation" => &["type annotations"],
            "TypeAlias" | "DeclareTypeAlias" => &["type aliases"],
            "OpaqueType" | "DeclareOpaqueType" => &["opaque types"],
            "InterfaceDeclaration" | "DeclareInterface" => &["interfaces"],
            "EnumDeclaration" | "DeclareEnum" => &["enums"],
            "ComponentDeclaration" | "DeclareComponent" | "ComponentTypeAnnotation" => &["components"],
            "HookDeclaration" | "DeclareHook" | "HookTypeAnnotation" => &["hooks"],
            "MatchExpression" | "MatchStatement" => &["match"],
            "RecordDeclaration" | "RecordExpression" => &["records"],
            "TypeCastExpression" | "AsExpression" | "AsConstExpression" | "SatisfiesExpression" => &["type casts"],
            "TypeParameterDeclaration" => &["generics"],
            "ConditionalTypeAnnotation" | "InferTypeAnnotation" => &["conditional types"],
            "MappedTypeAnnotation" | "ObjectTypeMappedTypeProperty" => &["mapped types"],
            "KeyofTypeAnnotation" => &["keyof"],
            "TypeGuard" | "TypePredicate" => &["type guards"],
            "DeclareModule" | "DeclareFunction" | "DeclareClass" | "DeclareVariable" | "DeclareExportDeclaration" => {
                &["declarations"]
            }
            "JSXElement" | "JSXFragment" => &["jsx"],
            "ClassDeclaration" | "ClassExpression" => &["classes"],
            "Decorator" => &["decorators"],
            "ArrowFunctionExpression" => &["arrow functions"],
            "ChainExpression" => &["optional chaining"],
            "TemplateLiteral" => &["template literals"],
            "AwaitExpression" => &["async/await"],
            "YieldExpression" => &["generators"],
            "ImportDeclaration" | "ExportNamedDeclaration" | "ExportDefaultDeclaration" | "ExportAllDeclaration" => {
                &["es modules"]
            }
            "ImportExpression" => &["dynamic import"],
            "SpreadElement" | "RestElement" => &["spread/rest"],
            "ObjectPattern" | "ArrayPattern" => &["destructuring"],
            "PrivateIdentifier" => &["private fields"],
            "StaticBlock" => &["static blocks"],
            "BigIntLiteral" => &["bigint"],
            "LogicalExpression" if matches!(n["operator"].as_str(), Some("??")) => &["nullish coalescing"],
            "AssignmentExpression" if matches!(n["operator"].as_str(), Some("??=" | "||=" | "&&=")) => {
                &["logical assignment"]
            }
            "Literal" if n["literalType"] == "bigint" => &["bigint"],
            _ => &[],
        };
        for name in f {
            *c.entry(name).or_default() += 1;
        }
    });
    c
}

// ───────────────────────────── queries ─────────────────────────────

/// One compound selector: `A,B[field=value]`. No types means any type.
struct Step {
    types: Vec<String>,
    /// `(field, Some(value))` compares the field; `(field, None)` only asks that it is there.
    filters: Vec<(String, Option<String>)>,
    /// How this step relates to the one before it: `A > B` (true) or `A B` (false).
    child: bool,
}

/// Parse one `[field]` or `[field=value]` filter, given the text after its `[`. Returns the filter
/// and the rest.
fn parse_filter(s: &str) -> Option<((String, Option<String>), &str)> {
    let end = s.find(['=', ']'])?;
    let field = s[..end].trim();
    if field.is_empty() || !field.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let rest = &s[end + 1..];
    if s.as_bytes()[end] == b']' {
        return Some(((field.to_string(), None), rest));
    }
    let rest = rest.trim_start();
    let (value, rest) = match rest.chars().next() {
        // A quoted value may contain `]`, `>` and spaces.
        Some(q @ ('"' | '\'')) => {
            let (value, rest) = rest[1..].split_once(q)?;
            (value, rest.trim_start().strip_prefix(']')?)
        }
        _ => {
            let (value, rest) = rest.split_once(']')?;
            (value.trim_end(), rest)
        }
    };
    Some(((field.to_string(), Some(value.to_string())), rest))
}

fn parse_selector(selector: &str) -> Result<Vec<Step>, String> {
    let error = || format!("cannot parse selector `{selector}`");
    let mut steps = Vec::new();
    let mut rest = selector.trim();
    let mut child = false;
    loop {
        // Type names: `*`, or one or more names separated by `,`.
        let mut types = Vec::new();
        let mut any = false;
        loop {
            if let Some(r) = rest.strip_prefix('*') {
                any = true;
                rest = r;
            } else {
                let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
                if end > 0 {
                    types.push(rest[..end].to_string());
                    rest = &rest[end..];
                } else if !types.is_empty() || !rest.starts_with('[') {
                    return Err(error());
                }
            }
            match rest.trim_start().strip_prefix(',') {
                Some(r) => rest = r.trim_start(),
                None => break,
            }
        }
        if any {
            types.clear();
        }
        let mut filters = Vec::new();
        while let Some(r) = rest.strip_prefix('[') {
            let (filter, r) =
                parse_filter(r).ok_or_else(|| format!("expected `[field]` or `[field=value]` in `{selector}`"))?;
            filters.push(filter);
            rest = r;
        }
        steps.push(Step { types, filters, child });
        if rest.is_empty() {
            return Ok(steps);
        }
        let next = rest.trim_start();
        (child, rest) = match next.strip_prefix('>') {
            Some(r) => (true, r.trim_start()),
            // Whitespace alone is the descendant combinator.
            None if next.len() < rest.len() => (false, next),
            None => return Err(error()),
        };
    }
}

impl Step {
    fn matches(&self, n: &Value) -> bool {
        (self.types.is_empty() || self.types.iter().any(|t| t == kind(n)))
            && self.filters.iter().all(|(field, wanted)| {
                let found = n.get(field);
                match wanted {
                    // Present means it holds something: not `null`, `false` or an empty list.
                    None => match found {
                        None | Some(Value::Null | Value::Bool(false)) => false,
                        Some(Value::Array(a)) => !a.is_empty(),
                        Some(_) => true,
                    },
                    Some(v) => match found {
                        Some(Value::String(s)) => s == v,
                        Some(Value::Number(x)) => x.to_string() == *v,
                        Some(Value::Bool(b)) => b.to_string() == *v,
                        Some(Value::Null) => v == "null",
                        _ => false,
                    },
                }
            })
    }
}

/// Whether `ancestors` (root first) satisfy every step before the last one.
fn ancestors_match(steps: &[Step], ancestors: &[&Value]) -> bool {
    // `at[i]`: the steps matched so far can end with the leftmost of them at ancestor depth `i`.
    // Tracking every such depth avoids backtracking, so deep trees stay linear per step.
    let mut at = vec![false; ancestors.len() + 1];
    at[ancestors.len()] = true;
    for pair in steps.windows(2).rev() {
        let (step, child) = (&pair[0], pair[1].child);
        let mut next = vec![false; at.len()];
        let mut below = false;
        for i in (0..ancestors.len()).rev() {
            below |= at[i + 1];
            next[i] = (if child { at[i + 1] } else { below }) && step.matches(ancestors[i]);
        }
        if !next.contains(&true) {
            return false;
        }
        at = next;
    }
    true
}

/// Find nodes by selector: `Type`, `A,B` (either), `*` (any), `Type[field]` (a field that holds
/// something), `Type[field=value]` (a field equal to a string, number or boolean), `A > B`
/// (B directly inside A) and `A B` (B anywhere inside A). Returns `{type, start, end}` per match.
pub fn query(ast: &Value, selector: &str) -> Result<Vec<Value>, String> {
    select(ast, selector, |n| json!({ "type": kind(n), "start": n["start"], "end": n["end"] }))
}

/// Like [`query`], but each match is the whole node with everything below it.
pub fn query_nodes(ast: &Value, selector: &str) -> Result<Vec<Value>, String> {
    select(ast, selector, Value::clone)
}

/// Like [`query`], with the text of each match as `source`. `src` is what the tree was parsed from.
pub fn query_source(ast: &Value, src: &str, selector: &str) -> Result<Vec<Value>, String> {
    select(ast, selector, |n| {
        let offset = |key: &str| n[key].as_u64().map(|v| v as usize);
        let text = offset("start").zip(offset("end")).and_then(|(s, e)| src.get(s..e));
        json!({ "type": kind(n), "start": n["start"], "end": n["end"], "source": text })
    })
}

fn select(ast: &Value, selector: &str, mut result: impl FnMut(&Value) -> Value) -> Result<Vec<Value>, String> {
    let steps = parse_selector(selector)?;
    let (last, _) = steps.split_last().ok_or("empty selector")?;
    let mut out = Vec::new();
    walk(ast, &mut |n: &Value, anc: &[&Value]| {
        if last.matches(n) && ancestors_match(&steps, anc) {
            out.push(result(n));
        }
    });
    Ok(out)
}

// ───────────────────────────── scope check ─────────────────────────────

/// The two worlds a Flow name can live in. A class, an enum or a value import is in both; a type
/// alias only in types; a `const` only in values (`typeof x` is how a type reaches it).
const VALUE: u8 = 1;
const TYPE: u8 = 2;
const BOTH: u8 = VALUE | TYPE;
const NAMESPACES: [u8; 2] = [VALUE, TYPE];

/// A declared name and every place that refers to it. Spans are `{start, end}` byte offsets.
pub struct Binding {
    pub name: String,
    /// `const`, `let`, `var`, `function`, `parameter`, `class`, `import`, `type import`, `type`,
    /// `type parameter`, `enum`, ...
    pub kind: &'static str,
    pub span: Value,
    /// Where it can be referred to: [`VALUE`], [`TYPE`] or both.
    namespaces: u8,
    pub references: Vec<Value>,
    /// Visible outside the file, or not something to report when unused.
    pub exported: bool,
    used: bool,
}

impl Binding {
    pub fn is_type(&self) -> bool {
        self.namespaces & TYPE != 0
    }

    pub fn is_value(&self) -> bool {
        self.namespaces & VALUE != 0
    }
}

/// Which declaration every name in a file refers to.
pub struct Resolution {
    pub bindings: Vec<Binding>,
    /// Names with no declaration in the file, with their uses (globals included).
    pub undeclared: BTreeMap<String, Vec<Value>>,
}

/// An approximate scope analysis, with separate namespaces for types and values. Reports bindings
/// that are never used and names that are used but never declared (globals). A direct `eval` makes
/// everything it can see count as used, and unknown names inside `with` are not reported. It is
/// still a lint, not a proof.
pub fn resolve(ast: &Value) -> Resolution {
    #[derive(Default)]
    struct Scope {
        parent: Option<usize>,
        function: bool,
        /// Value names and type names.
        names: [HashMap<String, usize>; 2],
    }
    struct Use {
        scope: usize,
        name: String,
        span: Value,
        /// The namespaces to search; a binding in either satisfies it.
        namespaces: u8,
        in_with: bool,
    }
    struct Ctx {
        scopes: Vec<Scope>,
        bindings: Vec<Binding>,
        /// Uses to resolve once everything is declared.
        uses: Vec<Use>,
        /// Identifiers that name a declaration, which are not references.
        declarations: HashSet<(u64, u64)>,
        evals: Vec<usize>,
        with_depth: usize,
    }
    impl Ctx {
        fn push(&mut self, parent: usize, function: bool) -> usize {
            self.scopes.push(Scope { parent: Some(parent), function, ..Scope::default() });
            self.scopes.len() - 1
        }
        fn function_scope(&self, mut s: usize) -> usize {
            while !self.scopes[s].function {
                match self.scopes[s].parent {
                    Some(p) => s = p,
                    None => break,
                }
            }
            s
        }
        fn declare(&mut self, scope: usize, name: &str, kind: &'static str, sp: Value, exported: bool) {
            let target = if kind == "var" { self.function_scope(scope) } else { scope };
            self.declarations.insert(key(&sp));
            let wanted = namespaces_of(kind);
            let free = NAMESPACES
                .iter()
                .enumerate()
                .filter(|(i, bit)| wanted & *bit != 0 && !self.scopes[target].names[*i].contains_key(name))
                .fold(0, |mask, (_, bit)| mask | bit);
            if free == 0 {
                return;
            }
            self.bindings.push(Binding {
                name: name.into(),
                kind,
                span: sp,
                namespaces: free,
                references: Vec::new(),
                exported,
                used: false,
            });
            let id = self.bindings.len() - 1;
            for (i, bit) in NAMESPACES.iter().enumerate() {
                if free & bit != 0 {
                    self.scopes[target].names[i].insert(name.into(), id);
                }
            }
        }
        fn reference(&mut self, scope: usize, name: &str, sp: Value, namespaces: u8) {
            let in_with = self.with_depth > 0;
            self.uses.push(Use { scope, name: name.into(), span: sp, namespaces, in_with });
        }
        /// The name in a type position: `T`, or the leftmost part of `ns.T`, which may be a
        /// namespace imported either way.
        fn type_reference(&mut self, scope: usize, id: &Value) {
            let mut leftmost = id;
            while kind(leftmost) == "QualifiedTypeIdentifier" {
                leftmost = &leftmost["qualification"];
            }
            let namespaces = if kind(id) == "QualifiedTypeIdentifier" { BOTH } else { TYPE };
            if let Some(n) = name_of(leftmost) {
                self.reference(scope, n, span(leftmost), namespaces);
            }
        }
    }
    fn key(sp: &Value) -> (u64, u64) {
        (sp["start"].as_u64().unwrap_or(0), sp["end"].as_u64().unwrap_or(0))
    }
    fn namespaces_of(kind: &str) -> u8 {
        match kind {
            "type" | "type import" | "type parameter" => TYPE,
            "class" | "enum" | "record" | "component" | "namespace" | "import" => BOTH,
            _ => VALUE,
        }
    }
    /// Names bound by a pattern.
    fn pattern_names(p: &Value, out: &mut Vec<(String, Value)>) {
        match kind(p) {
            "Identifier" => out.push((p["name"].as_str().unwrap_or("").into(), span(p))),
            "ObjectPattern" => {
                for prop in p["properties"].as_array().into_iter().flatten() {
                    match kind(prop) {
                        "RestElement" => pattern_names(&prop["argument"], out),
                        _ => pattern_names(&prop["value"], out),
                    }
                }
            }
            "ArrayPattern" => p["elements"].as_array().into_iter().flatten().for_each(|e| pattern_names(e, out)),
            "RestElement" => pattern_names(&p["argument"], out),
            "AssignmentPattern" => pattern_names(&p["left"], out),
            "TSParameterProperty" => pattern_names(&p["parameter"], out),
            _ => {}
        }
    }

    fn visit(v: &Value, scope: usize, cx: &mut Ctx) {
        match v {
            Value::Array(a) => a.iter().for_each(|c| visit(c, scope, cx)),
            Value::Object(m) => {
                if !v.get("type").is_some_and(Value::is_string) {
                    m.values().for_each(|c| visit(c, scope, cx));
                    return;
                }
                let t = kind(v);
                match t {
                    "GenericTypeAnnotation" | "InterfaceExtends" | "ClassImplements" => {
                        cx.type_reference(scope, &v["id"]);
                        for (k, c) in m {
                            if k != "id" {
                                visit(c, scope, cx);
                            }
                        }
                    }
                    // `infer U` and the `K` of a mapped type declare names for the type around them.
                    "InferTypeAnnotation" | "ObjectTypeMappedTypeProperty" => {
                        let field = if t == "InferTypeAnnotation" { "typeParameter" } else { "keyTparam" };
                        let parameter = &v[field];
                        if let Some(n) = parameter["name"].as_str() {
                            cx.declare(scope, n, "type parameter", span(parameter), true);
                        }
                        m.values().for_each(|c| visit(c, scope, cx));
                    }
                    // Member names, not references.
                    "MetaProperty" => {}
                    "EnumDefaultedMember"
                    | "EnumStringMember"
                    | "EnumNumberMember"
                    | "EnumBooleanMember"
                    | "EnumBigIntMember" => {}
                    "JSXMemberExpression" => visit(&v["object"], scope, cx),
                    "CallExpression" => {
                        if name_of(&v["callee"]) == Some("eval") {
                            cx.evals.push(scope);
                        }
                        m.values().for_each(|c| visit(c, scope, cx));
                    }
                    "WithStatement" => {
                        visit(&v["object"], scope, cx);
                        cx.with_depth += 1;
                        visit(&v["body"], scope, cx);
                        cx.with_depth -= 1;
                    }
                    "DeclareModule" | "DeclareNamespace" => {
                        // The body keeps its own `var`s, and everything in it is for other files.
                        let s = cx.push(scope, true);
                        hoist(&v["body"]["body"], s, cx);
                        let ambient: Vec<usize> =
                            cx.scopes[s].names.iter().flat_map(|names| names.values().copied()).collect();
                        for b in ambient {
                            cx.bindings[b].exported = true;
                        }
                        visit(&v["body"]["body"], s, cx);
                    }
                    "Program" => {
                        hoist(&v["body"], scope, cx);
                        visit(&v["body"], scope, cx);
                    }
                    "BlockStatement" | "StaticBlock" => {
                        let s = cx.push(scope, t == "StaticBlock");
                        hoist(&v["body"], s, cx);
                        visit(&v["body"], s, cx);
                    }
                    "FunctionDeclaration"
                    | "FunctionExpression"
                    | "ArrowFunctionExpression"
                    | "ComponentDeclaration"
                    | "HookDeclaration" => {
                        let s = cx.push(scope, true);
                        if t == "FunctionExpression" {
                            if let Some(n) = name_of(&v["id"]) {
                                cx.declare(s, n, "function", span(&v["id"]), false);
                            }
                        }
                        let mut names = Vec::new();
                        for p in v["params"].as_array().into_iter().flatten() {
                            // Component parameters bind their `local` pattern.
                            let target = if kind(p) == "ComponentParameter" { &p["local"] } else { p };
                            pattern_names(target, &mut names);
                            // Defaults and annotations may reference names.
                            visit(target, s, cx);
                        }
                        if let Some(r) = v.get("rest") {
                            pattern_names(r, &mut names);
                        }
                        for (n, sp) in names {
                            // Parameters are never reported as unused.
                            cx.declare(s, &n, "parameter", sp, true);
                        }
                        for k in ["typeParameters", "returnType", "predicate", "rendersType"] {
                            if let Some(x) = v.get(k) {
                                visit(x, s, cx);
                            }
                        }
                        let body = &v["body"];
                        if kind(body) == "BlockStatement" {
                            hoist(&body["body"], s, cx);
                            visit(&body["body"], s, cx);
                        } else {
                            visit(body, s, cx);
                        }
                    }
                    "ClassDeclaration" | "ClassExpression" => {
                        let s = cx.push(scope, false);
                        if t == "ClassExpression" {
                            if let Some(n) = name_of(&v["id"]) {
                                cx.declare(s, n, "class", span(&v["id"]), false);
                            }
                        }
                        for k in
                            ["decorators", "typeParameters", "superClass", "superTypeParameters", "implements", "body"]
                        {
                            if let Some(x) = v.get(k) {
                                visit(x, s, cx);
                            }
                        }
                    }
                    "CatchClause" => {
                        let s = cx.push(scope, false);
                        let mut names = Vec::new();
                        pattern_names(&v["param"], &mut names);
                        for (n, sp) in names {
                            cx.declare(s, &n, "catch", sp, false);
                        }
                        visit(&v["body"], s, cx);
                    }
                    "ForStatement" | "ForInStatement" | "ForOfStatement" => {
                        let s = cx.push(scope, false);
                        for k in ["init", "left"] {
                            if let Some(x) = v.get(k) {
                                if kind(x) == "VariableDeclaration" {
                                    hoist(&Value::Array(vec![x.clone()]), s, cx);
                                }
                            }
                        }
                        m.values().for_each(|c| visit(c, s, cx));
                    }
                    "VariableDeclaration" => {
                        for d in v["declarations"].as_array().into_iter().flatten() {
                            visit(&d["id"], scope, cx); // annotations and defaults
                            visit(&d["init"], scope, cx);
                        }
                    }
                    "MemberExpression" => {
                        visit(&v["object"], scope, cx);
                        if v["computed"] == true {
                            visit(&v["property"], scope, cx);
                        }
                    }
                    "Property"
                    | "ObjectTypeProperty"
                    | "PropertyDefinition"
                    | "MethodDefinition"
                    | "ObjectTypeInternalSlot" => {
                        if v.get("computed") == Some(&Value::Bool(true)) {
                            visit(&v["key"], scope, cx);
                        }
                        for (k, c) in m {
                            if k != "key" {
                                visit(c, scope, cx);
                            }
                        }
                        // `{ a }` shorthand uses the name.
                        if t == "Property" && v["shorthand"] == true {
                            visit(&v["value"], scope, cx);
                        }
                    }
                    "FunctionTypeParam" | "ComponentTypeParameter" => {
                        // The name is a label, not a reference.
                        visit(&v["typeAnnotation"], scope, cx);
                    }
                    "ObjectTypeIndexer" => {
                        // `[k]: T` may be an indexer by the type `k` or a property keyed by the value `k`.
                        let ambiguous = v["id"].is_null()
                            && kind(&v["key"]) == "GenericTypeAnnotation"
                            && v["key"]["typeParameters"].is_null()
                            && name_of(&v["key"]["id"]).is_some();
                        if ambiguous {
                            let id = &v["key"]["id"];
                            if let Some(n) = name_of(id) {
                                cx.reference(scope, n, span(id), BOTH);
                            }
                        }
                        for k in &["key", "value", "variance"][usize::from(ambiguous)..] {
                            let k = *k;
                            visit(&v[k], scope, cx);
                        }
                    }
                    "TypeParameterDeclaration" => {
                        for p in v["params"].as_array().into_iter().flatten() {
                            if let Some(n) = p["name"].as_str() {
                                cx.declare(scope, n, "type parameter", span(p), false);
                            }
                            for k in ["bound", "default"] {
                                visit(&p[k], scope, cx);
                            }
                        }
                    }
                    "TypeAlias"
                    | "OpaqueType"
                    | "InterfaceDeclaration"
                    | "DeclareTypeAlias"
                    | "DeclareOpaqueType"
                    | "DeclareInterface"
                    | "DeclareClass"
                    | "FunctionTypeAnnotation"
                        if v.get("typeParameters").is_some_and(|t| kind(t) == "TypeParameterDeclaration")
                            || v.get("type_parameters").is_some() =>
                    {
                        // Type parameters scope over the whole declaration.
                        let s = cx.push(scope, false);
                        for (k, c) in m {
                            if matches!(k.as_str(), "comments" | "leadingComments" | "trailingComments" | "tokens") {
                                continue;
                            }
                            visit(c, s, cx);
                        }
                    }
                    "LabeledStatement" => visit(&v["body"], scope, cx),
                    "BreakStatement" | "ContinueStatement" => {}
                    "ImportDeclaration" | "ImportSpecifier" | "ImportDefaultSpecifier" | "ImportNamespaceSpecifier" => {
                        // Imports are declared by `hoist`; nothing to reference here.
                    }
                    "ExportSpecifier" => {
                        if let Some(n) = name_of(&v["local"]) {
                            let namespaces = if v["exportKind"] == "type" { TYPE } else { BOTH };
                            cx.reference(scope, n, span(&v["local"]), namespaces);
                        }
                    }
                    "QualifiedTypeIdentifier" | "QualifiedTypeofIdentifier" => {
                        // Only the leftmost name is a reference.
                        let mut q = &v["qualification"];
                        while matches!(kind(q), "QualifiedTypeIdentifier" | "QualifiedTypeofIdentifier") {
                            q = &q["qualification"];
                        }
                        visit(q, scope, cx);
                    }
                    "Identifier" => {
                        if let Some(n) = v["name"].as_str() {
                            cx.reference(scope, n, span(v), VALUE);
                        }
                        // Annotations are children of the identifier node.
                        if let Some(a) = v.get("typeAnnotation") {
                            visit(a, scope, cx);
                        }
                    }
                    "JSXIdentifier" => {
                        // Lowercase JSX names are intrinsic elements, not references.
                        if let Some(n) = v["name"].as_str() {
                            if n.chars().next().is_some_and(|c| c.is_uppercase()) {
                                cx.reference(scope, n, span(v), VALUE);
                            }
                        }
                    }
                    "JSXAttribute" => visit(&v["value"], scope, cx),
                    "ExportNamedDeclaration" | "ExportDefaultDeclaration" | "DeclareExportDeclaration" => {
                        if v.get("declaration").is_some_and(Value::is_object) {
                            // Mark what is declared inside as exported.
                            let decl = &v["declaration"];
                            let mut names = Vec::new();
                            declared_names(decl, &mut names);
                            for (n, _) in names {
                                for i in 0..NAMESPACES.len() {
                                    if let Some(&b) = cx.scopes[scope].names[i].get(&n) {
                                        cx.bindings[b].exported = true;
                                    }
                                }
                            }
                            visit(decl, scope, cx);
                        }
                        // `export { a } from "m"` names things in the other module.
                        if !v["source"].is_object() {
                            for s in v["specifiers"].as_array().into_iter().flatten() {
                                visit(s, scope, cx);
                            }
                        }
                    }
                    _ => {
                        for (k, c) in m {
                            if matches!(k.as_str(), "comments" | "leadingComments" | "trailingComments" | "tokens") {
                                continue;
                            }
                            visit(c, scope, cx);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Declare the names a statement list introduces in `scope`.
    fn declared_names(s: &Value, out: &mut Vec<(String, Value)>) {
        match kind(s) {
            "VariableDeclaration" | "DeclareVariable" => {
                for d in s["declarations"].as_array().into_iter().flatten() {
                    pattern_names(&d["id"], out);
                }
            }
            "FunctionDeclaration"
            | "ClassDeclaration"
            | "TypeAlias"
            | "OpaqueType"
            | "InterfaceDeclaration"
            | "EnumDeclaration"
            | "ComponentDeclaration"
            | "HookDeclaration"
            | "DeclareFunction"
            | "DeclareClass"
            | "DeclareTypeAlias"
            | "DeclareOpaqueType"
            | "DeclareInterface"
            | "DeclareEnum"
            | "DeclareComponent"
            | "DeclareHook"
            | "RecordDeclaration"
            | "DeclareNamespace"
            | "ImportEqualsDeclaration" => {
                if let Some(n) = name_of(&s["id"]) {
                    out.push((n.into(), span(&s["id"])));
                }
            }
            "ExportNamedDeclaration" | "ExportDefaultDeclaration" | "DeclareExportDeclaration"
                if s.get("declaration").is_some_and(Value::is_object) =>
            {
                declared_names(&s["declaration"], out);
            }
            _ => {}
        }
    }

    fn hoist(body: &Value, scope: usize, cx: &mut Ctx) {
        for st in body.as_array().into_iter().flatten() {
            if kind(st) == "ImportDeclaration" {
                for sp in st["specifiers"].as_array().into_iter().flatten() {
                    if let Some(n) = name_of(&sp["local"]) {
                        let is_type = |k: &Value| matches!(k.as_str(), Some("type" | "typeof"));
                        let what = if is_type(&st["importKind"]) || is_type(&sp["importKind"]) {
                            "type import"
                        } else {
                            "import"
                        };
                        cx.declare(scope, n, what, span(&sp["local"]), false);
                    }
                }
                continue;
            }
            // `var` inside nested blocks hoists to the function scope.
            let mut vars = Vec::new();
            collect_vars(st, &mut vars);
            for (n, sp) in vars {
                cx.declare(scope, &n, "var", sp, false);
            }
            let mut names = Vec::new();
            declared_names(st, &mut names);
            // `export const a = 1` declares what its declaration declares.
            let declaration = if st["declaration"].is_object() { &st["declaration"] } else { st };
            let kind_name: &'static str = match kind(declaration) {
                "VariableDeclaration" | "DeclareVariable" => match declaration["kind"].as_str() {
                    Some("const") => "const",
                    Some("let") => "let",
                    _ => "var",
                },
                "FunctionDeclaration" | "DeclareFunction" | "HookDeclaration" | "DeclareHook" => "function",
                "ClassDeclaration" | "DeclareClass" => "class",
                "EnumDeclaration" | "DeclareEnum" => "enum",
                "ComponentDeclaration" | "DeclareComponent" => "component",
                "RecordDeclaration" => "record",
                "DeclareNamespace" => "namespace",
                "ImportEqualsDeclaration" => "import",
                _ => "type",
            };
            if kind_name != "var" {
                for (n, sp) in names {
                    cx.declare(scope, &n, kind_name, sp, false);
                }
            }
        }
    }

    fn collect_vars(s: &Value, out: &mut Vec<(String, Value)>) {
        match s {
            Value::Array(a) => a.iter().for_each(|c| collect_vars(c, out)),
            Value::Object(m) => {
                let t = kind(s);
                if matches!(t, "VariableDeclaration" | "DeclareVariable") && s["kind"] == "var" {
                    for d in s["declarations"].as_array().into_iter().flatten() {
                        pattern_names(&d["id"], out);
                    }
                }
                // Do not cross function boundaries.
                if matches!(
                    t,
                    "FunctionDeclaration"
                        | "FunctionExpression"
                        | "ArrowFunctionExpression"
                        | "ClassDeclaration"
                        | "ClassExpression"
                        | "DeclareModule"
                        | "DeclareNamespace"
                ) {
                    return;
                }
                m.values().for_each(|c| collect_vars(c, out));
            }
            _ => {}
        }
    }

    let mut cx = Ctx {
        scopes: vec![Scope { function: true, ..Scope::default() }],
        bindings: Vec::new(),
        uses: Vec::new(),
        declarations: HashSet::new(),
        evals: Vec::new(),
        with_depth: 0,
    };
    visit(ast, 0, &mut cx);

    let mut undeclared: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for u in std::mem::take(&mut cx.uses) {
        // A declaration's own identifier is visited like any other and is not a reference.
        if cx.declarations.contains(&key(&u.span)) {
            continue;
        }
        let mut scope = Some(u.scope);
        let mut found = Vec::new();
        while let Some(i) = scope {
            for (n, bit) in NAMESPACES.iter().enumerate() {
                if u.namespaces & bit != 0 {
                    if let Some(&b) = cx.scopes[i].names[n].get(&u.name) {
                        if !found.contains(&b) {
                            found.push(b);
                        }
                    }
                }
            }
            if !found.is_empty() {
                break;
            }
            scope = cx.scopes[i].parent;
        }
        if found.is_empty() {
            if !u.in_with {
                undeclared.entry(u.name).or_default().push(u.span);
            }
            continue;
        }
        for b in found {
            cx.bindings[b].used = true;
            cx.bindings[b].references.push(u.span.clone());
        }
    }
    for &eval in &cx.evals {
        let mut scope = Some(eval);
        while let Some(i) = scope {
            for &b in cx.scopes[i].names.iter().flat_map(HashMap::values) {
                cx.bindings[b].used = true;
            }
            scope = cx.scopes[i].parent;
        }
    }
    Resolution { bindings: cx.bindings, undeclared }
}

/// What `--scope` prints: how many names are declared, those never used (`namespace` says whether
/// they are types, values or both) and those never declared.
pub fn scope(ast: &Value) -> Value {
    let resolution = resolve(ast);
    let known_globals: HashSet<&str> = [
        "undefined",
        "NaN",
        "Infinity",
        "globalThis",
        "arguments",
        "eval",
        "console",
        "Object",
        "Array",
        "String",
        "Number",
        "Boolean",
        "Symbol",
        "BigInt",
        "Math",
        "JSON",
        "Date",
        "RegExp",
        "Error",
        "TypeError",
        "RangeError",
        "SyntaxError",
        "Promise",
        "Map",
        "Set",
        "WeakMap",
        "WeakSet",
        "Proxy",
        "Reflect",
        "parseInt",
        "parseFloat",
        "isNaN",
        "isFinite",
        "require",
        "module",
        "exports",
        "process",
        "Buffer",
        "setTimeout",
        "clearTimeout",
        "setInterval",
        "clearInterval",
        "window",
        "document",
        "fetch",
        "URL",
        "Intl",
        "Function",
        "Uint8Array",
        "ArrayBuffer",
        "DataView",
        "Float64Array",
        "Int32Array",
        "Uint32Array",
        "$Keys",
        "$Values",
        "$ReadOnly",
        "$Exact",
        "$Diff",
        "$Rest",
        "$ElementType",
        "$NonMaybeType",
        "$ReadOnlyArray",
        "$Shape",
        "mixed",
        "empty",
        "test",
        "expect",
        "describe",
        "it",
        "jest",
        "beforeEach",
        "afterEach",
        "beforeAll",
        "afterAll",
        "setImmediate",
        "clearImmediate",
        "URLSearchParams",
        "IteratorObject",
        "hasOwnProperty",
        "__DEV__",
        "Partial",
        "Readonly",
        "Required",
        "Record",
        "Pick",
        "Omit",
        "Exclude",
        "Extract",
        "NonNullable",
        "ReturnType",
        "Parameters",
        "InstanceType",
        "decodeURIComponent",
        "encodeURIComponent",
        "decodeURI",
        "encodeURI",
        "escape",
        "unescape",
        "structuredClone",
        "queueMicrotask",
        "TextEncoder",
        "TextDecoder",
        "AbortController",
        "AbortSignal",
        "Event",
        "EventTarget",
        "Blob",
        "Headers",
        "Request",
        "Response",
        "FormData",
        "WebSocket",
        "Worker",
        "performance",
        "navigator",
        "location",
        "global",
        "__dirname",
        "__filename",
        "$FlowFixMe",
        "$Call",
        "$ObjMap",
        "Class",
        "Int8Array",
        "Uint8ClampedArray",
        "Int16Array",
        "Uint16Array",
        "Float32Array",
        "BigInt64Array",
        "WeakRef",
        "AggregateError",
        "EvalError",
        "ReferenceError",
        "URIError",
        "Atomics",
        "SharedArrayBuffer",
        "ReadonlyArray",
        "ReadonlyMap",
        "ReadonlySet",
        "$ReadOnlyMap",
        "$ReadOnlySet",
        "$Partial",
        "Node",
        "Element",
        "HTMLElement",
        "Iterable",
        "Iterator",
        "AsyncIterator",
        "Generator",
        "Function",
        "React",
    ]
    .into_iter()
    .collect();
    let unused: Vec<Value> = resolution
        .bindings
        .iter()
        .filter(|b| !b.used && !b.exported && !b.name.starts_with('_'))
        .map(|b| {
            let namespace = match b.namespaces {
                TYPE => "type",
                VALUE => "value",
                _ => "both",
            };
            json!({ "name": b.name, "kind": b.kind, "namespace": namespace,
                    "start": b.span["start"], "end": b.span["end"] })
        })
        .collect();
    let undeclared: Vec<Value> = resolution
        .undeclared
        .iter()
        .filter(|(n, _)| !known_globals.contains(n.as_str()))
        .map(|(n, spans)| json!({ "name": n, "uses": spans }))
        .collect();
    json!({
        "bindings": resolution.bindings.len(),
        "unused": unused,
        "undeclared": undeclared,
    })
}
