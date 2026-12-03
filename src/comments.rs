//! Comment interning: attach comments to nodes as `leadingComments` / `trailingComments`, the way
//! Flow's own parser does (opt-in, `--intern-comments`).
//!
//! The pass runs over the serialized tree and works gap by gap: the comments between one token and
//! the next. Flow's parser lets the innermost node ending at the first token take every comment up to
//! the next token as trailing comments; statements and declarations then take back what lies beyond
//! their own line (it becomes the leading comments of what follows). Comments that no node ends in
//! front of go to the outermost node that starts at the next token, unless that node is
//! left-recursive (a binary expression, a call, ...), in which case its leftmost child takes them.

use serde_json::Value;
use std::collections::BTreeMap;

struct N {
    kind: String,
    start: usize,
    end: usize,
    depth: usize,
    lr: bool,
    parent: Option<usize>,
}

fn num(v: &Value, k: &str) -> Option<usize> {
    v.get(k).and_then(Value::as_u64).map(|n| n as usize)
}

fn is_node(m: &serde_json::Map<String, Value>) -> bool {
    matches!(m.get("type"), Some(Value::String(_)))
        && m.get("start").is_some_and(Value::is_u64)
        && m.get("end").is_some_and(Value::is_u64)
}

fn collect(v: &Value, depth: usize, out: &mut Vec<N>, is_root: bool, parent: Option<usize>, src: &str) {
    match v {
        Value::Object(m) => {
            let mut d = depth;
            let mut me = parent;
            if !is_root && is_node(m) {
                let kind = m["type"].as_str().unwrap().to_string();
                let start = m["start"].as_u64().unwrap() as usize;
                let rest = src.get(start..).unwrap_or("");
                let own_keyword = rest.starts_with("function") || rest.starts_with("async");
                // A getter, setter or `async` method starts at its keyword, not at its key.
                let keyword_property = kind == "Property"
                    && m.get("key").and_then(|k| num(k, "start")).is_some_and(|k| k != start)
                    && m.get("computed") != Some(&Value::Bool(true));
                let lr = (left_recursive(&kind) && !keyword_property)
                    || (kind == "UpdateExpression" && m.get("prefix") == Some(&Value::Bool(false)))
                    // `x => y`: the parameter comes first; a method's function starts at `(` or `<`.
                    || (kind == "ArrowFunctionExpression"
                        && rest.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
                        && !rest.starts_with("async"))
                    || (kind == "FunctionExpression" && !own_keyword)
                    // Flow starts a private method's name at its `async`/`get`/`*`: the method owns the comment.
                    || (kind == "PrivateIdentifier" && !rest.starts_with('#'));
                me = Some(out.len());
                out.push(N {
                    lr,
                    parent,
                    kind,
                    start: m["start"].as_u64().unwrap() as usize,
                    end: m["end"].as_u64().unwrap() as usize,
                    depth,
                });
                d = depth + 1;
            }
            for (k, c) in m {
                if is_root && k == "comments" {
                    continue;
                }
                collect(c, d, out, false, me, src);
            }
        }
        Value::Array(a) => a.iter().for_each(|c| collect(c, depth, out, false, parent, src)),
        _ => {}
    }
}

fn assign(v: &mut Value, counter: &mut usize, lead: &[Vec<Value>], trail: &[Vec<Value>], is_root: bool) {
    match v {
        Value::Object(m) => {
            if !is_root && is_node(m) {
                let id = *counter;
                *counter += 1;
                if !trail[id].is_empty() {
                    m.insert("trailingComments".into(), Value::Array(trail[id].clone()));
                }
                if !lead[id].is_empty() {
                    m.insert("leadingComments".into(), Value::Array(lead[id].clone()));
                }
            }
            for (k, c) in m.iter_mut() {
                if (is_root && k == "comments") || k == "leadingComments" || k == "trailingComments" {
                    continue;
                }
                assign(c, counter, lead, trail, false);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|c| assign(c, counter, lead, trail, false)),
        _ => {}
    }
}

/// Nodes whose first token is their first child's: a leading comment belongs to the child.
fn left_recursive(kind: &str) -> bool {
    matches!(
        kind,
        "ExpressionStatement"
            | "BinaryExpression"
            | "LogicalExpression"
            | "AssignmentExpression"
            | "ConditionalExpression"
            | "SequenceExpression"
            | "CallExpression"
            | "MemberExpression"
            | "ChainExpression"
            | "TaggedTemplateExpression"
            | "NonNullExpression"
            | "AsExpression"
            | "AsConstExpression"
            | "SatisfiesExpression"
            | "VariableDeclarator"
            | "MethodDefinition"
            | "Property"
            | "TypeAnnotation"
            | "JSXAttribute"
            | "GenericTypeAnnotation"
            | "TemplateElement"
            | "PropertyDefinition"
            | "LabeledStatement"
            | "MetaProperty"
            | "ObjectTypeProperty"
            | "OptionalIndexedAccessType"
            | "InterfaceExtends"
            | "ClassImplements"
            | "DeclareClassExtends"
            | "EnumDefaultedMember"
            | "IndexedAccessType"
            | "ArrayTypeAnnotation"
            | "FunctionTypeParam"
            | "AssignmentPattern"
            | "ImportSpecifier"
            | "EnumNumberMember"
            | "EnumBooleanMember"
    )
}

/// Nodes that keep comments found inside them with no child to attach to (`f(/* c */)`, `{ /* c */ }`).
fn takes_internal(kind: &str) -> bool {
    matches!(
        kind,
        "ArrayExpression"
            | "ArrayPattern"
            | "BlockStatement"
            | "CallExpression"
            | "NewExpression"
            | "FunctionDeclaration"
            | "FunctionExpression"
            | "ArrowFunctionExpression"
            | "FunctionTypeAnnotation"
            | "JSXExpressionContainer"
            | "ObjectExpression"
            | "ObjectPattern"
            | "ObjectTypeAnnotation"
            | "TypeParameterDeclaration"
            | "TypeParameterInstantiation"
            | "TupleTypeAnnotation"
            | "SwitchStatement"
    )
}

/// The statement ending right after the `;` at `semi` (comments before the `;` trail it), except
/// `break`/`continue`, whose inner comments Flow drops.
fn stmt_before_semicolon(nodes: &[N], by_end: &BTreeMap<usize, Vec<usize>>, semi: usize) -> Option<usize> {
    by_end.get(&(semi + 1))?.iter().copied().find(|&i| {
        statement_like(&nodes[i].kind)
            && nodes[i].start < semi
            && !matches!(nodes[i].kind.as_str(), "BreakStatement" | "ContinueStatement")
    })
}

/// The node whose header (the tokens before its first child) contains the comment: it takes the
/// comment as a leading comment (`async /* c */ function f() {}`).
fn header_owner(nodes: &[N], c: (usize, usize)) -> Option<usize> {
    let e = (0..nodes.len())
        .filter(|&i| nodes[i].start < c.0 && c.1 < nodes[i].end)
        .max_by_key(|&i| (nodes[i].depth, i))?;
    let first_child = (0..nodes.len()).filter(|&i| nodes[i].parent == Some(e)).map(|i| nodes[i].start).min()?;
    (first_child >= c.1).then_some(e)
}

/// Statements whose head is `keyword (expr)` followed by a body.
fn is_header_statement(kind: &str) -> bool {
    matches!(
        kind,
        "WhileStatement"
            | "WithStatement"
            | "IfStatement"
            | "SwitchStatement"
            | "ForStatement"
            | "ForInStatement"
            | "ForOfStatement"
    )
}

/// Statements and declarations take back the comments beyond their own line.
fn statement_like(kind: &str) -> bool {
    (kind.ends_with("Statement") && !matches!(kind, "BlockStatement" | "MatchStatement"))
        || (kind.ends_with("Declaration") && kind != "TypeParameterDeclaration")
        || matches!(kind, "TypeAlias" | "OpaqueType" | "InterfaceDeclaration" | "SwitchCase")
}

/// Attach `Program.comments` to nodes. `json` must carry byte offsets (call before UTF-16 mapping).
pub fn intern_comments(json: &mut Value, src: &str) {
    let comments: Vec<Value> = match json.get("comments") {
        Some(Value::Array(a)) => a.clone(),
        _ => return,
    };
    let ranges: Vec<(usize, usize)> =
        comments.iter().filter_map(|c| Some((num(c, "start")?, num(c, "end")?))).collect();
    if ranges.len() != comments.len() {
        return;
    }
    let mut nodes = Vec::new();
    collect(json, 0, &mut nodes, true, None, src);
    let b = src.as_bytes();
    let by_end: BTreeMap<usize, Vec<usize>> = nodes.iter().enumerate().fold(BTreeMap::new(), |mut m, (i, n)| {
        m.entry(n.end).or_default().push(i);
        m
    });
    let by_start: BTreeMap<usize, Vec<usize>> = nodes.iter().enumerate().fold(BTreeMap::new(), |mut m, (i, n)| {
        m.entry(n.start).or_default().push(i);
        m
    });
    let c_by_start: std::collections::HashMap<usize, usize> = ranges.iter().map(|r| (r.0, r.1)).collect();
    let c_by_end: std::collections::HashMap<usize, usize> = ranges.iter().map(|r| (r.1, r.0)).collect();
    let ws = |c: u8| (c as char).is_whitespace();
    let skip_fwd = |mut p: usize| -> usize {
        loop {
            while p < b.len() && ws(b[p]) {
                p += 1;
            }
            match c_by_start.get(&p) {
                Some(&e) => p = e,
                None => return p,
            }
        }
    };
    let skip_back = |mut p: usize| -> usize {
        loop {
            while p > 0 && ws(b[p - 1]) {
                p -= 1;
            }
            match c_by_end.get(&p) {
                Some(&st) => p = st,
                None => return p,
            }
        }
    };
    let line_of = |p: usize| b[..p.min(b.len())].iter().filter(|&&c| c == b'\n').count();
    let next_line_start = |p: usize| -> usize {
        let mut i = p;
        while i < b.len() && b[i] != b'\n' {
            i += 1;
        }
        (i + 1).min(b.len() + 1)
    };

    // Group comments into gaps: (previous token end, next token start).
    let mut gaps: Vec<(usize, usize, Vec<usize>)> = Vec::new();
    for (ci, &(cs, ce)) in ranges.iter().enumerate() {
        let a = skip_back(cs);
        let nx = skip_fwd(ce);
        match gaps.last_mut() {
            Some(g) if g.0 == a && g.1 == nx => g.2.push(ci),
            _ => gaps.push((a, nx, vec![ci])),
        }
    }

    // Function types that are really a signature (`declare function f(): T`, `m(): T` in an object type).
    for i in 0..nodes.len() {
        if nodes[i].kind == "FunctionTypeAnnotation" {
            let p1 = nodes[i].parent.map(|p| nodes[p].kind.as_str());
            let p2 = nodes[i].parent.and_then(|p| nodes[p].parent).map(|p| nodes[p].kind.as_str());
            if matches!(p1, Some("ObjectTypeProperty" | "DeclareFunction"))
                || (p1 == Some("TypeAnnotation") && p2 == Some("Identifier"))
            {
                nodes[i].lr = true;
            }
        }
    }
    let mut lead: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut program_lead: Vec<usize> = Vec::new();
    let mut trail: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    // Program comments: up to the last `@flow`, else a leading `/** ... */`.
    // A `#!` line is not a token: the docblock after it still belongs to the program.
    let first_token = skip_fwd(if src.starts_with("#!") { src.find('\n').unwrap_or(src.len()) } else { 0 });
    let before: Vec<usize> = (0..ranges.len()).filter(|&i| ranges[i].1 <= first_token).collect();
    let last_flow = before.iter().rev().find(|&&i| comments[i]["value"].as_str().is_some_and(|v| v.contains("@flow")));
    let n_prog = match last_flow {
        Some(&i) => before.iter().position(|&x| x == i).unwrap() + 1,
        None => match before.first() {
            Some(&i)
                if comments[i]["type"] == "Block"
                    && comments[i]["value"].as_str().is_some_and(|v| v.starts_with('*')) =>
            {
                1
            }
            _ => 0,
        },
    };
    program_lead.extend(&before[..n_prog]);
    for (a, nx, g) in gaps {
        let g: Vec<usize> = g.into_iter().filter(|c| !program_lead.contains(c)).collect();
        if g.is_empty() {
            continue;
        }
        // Nodes ending at the previous token (innermost first), looking through closing parens.
        let mut a_eff = a;
        let mut chain: Vec<usize> = Vec::new();
        let mut paren_stmt_hit = false;
        loop {
            if let Some(v) = by_end.get(&a_eff) {
                // `(x = 1) /* c */`: the expression statement ends at the `)`, but the comment trails the expression.
                let paren_stmt = a_eff == a
                    && a > 0
                    && b[a - 1] == b')'
                    && v.iter().all(|&i| matches!(nodes[i].kind.as_str(), "ExpressionStatement" | "Decorator"));
                if !paren_stmt {
                    chain = v.clone();
                    break;
                }
                paren_stmt_hit = true;
            }
            if a_eff > 0 && b[a_eff - 1] == b')' {
                a_eff = skip_back(a_eff - 1);
            } else {
                break;
            }
        }
        chain.retain(|&i| nodes[i].kind != "TemplateElement");
        // `while (x) /* c */ {}`: the `)` belongs to the statement header, so what follows it leads the body.
        if a_eff != a
            && chain.first().and_then(|&i| nodes[i].parent).is_some_and(|p| {
                is_header_statement(&nodes[p].kind)
                    && nodes[p].start < a_eff
                    && (0..nodes.len()).any(|j| nodes[j].parent == Some(p) && nodes[j].start == nx)
            })
        {
            // Flow drops the comments around a `switch` header.
            if chain.first().and_then(|&i| nodes[i].parent).is_some_and(|p| nodes[p].kind == "SwitchStatement") {
                continue;
            }
            chain.clear();
            a_eff = a;
        }
        // `while /* c */ (x)`: between the keyword and its `(` the statement takes the comment.
        if nx < b.len() && b[nx] == b'(' {
            let owner = by_start.values().flatten().copied().find(|&i| {
                is_header_statement(&nodes[i].kind)
                    && src
                        .get(nodes[i].start..a)
                        .is_some_and(|k| matches!(k.trim(), "while" | "with" | "if" | "switch" | "for"))
            });
            if let Some(o) = owner {
                if nodes[o].kind != "SwitchStatement" {
                    lead[o].extend(&g);
                }
                continue;
            }
        }
        if chain.iter().any(|&i| nodes[i].kind == "JSXElement") {
            chain.retain(|&i| nodes[i].kind != "JSXOpeningElement");
        }
        chain.sort_by_key(|&i| std::cmp::Reverse((nodes[i].depth, i)));
        if a_eff != a {
            // `(a + b) /* c */`: the comment follows the parenthesized expression as a whole.
            chain.reverse();
        }
        // `enum Foo /* c */ {`, `declare class A extends B /* c */ {`: comments after the name trail it.
        if let Some(&id) = chain.first() {
            let named_decl = nodes[id].kind == "Identifier"
                && nodes[id].end == a
                && nodes[id].parent.is_some_and(|p| {
                    nodes[p].kind == "EnumDeclaration"
                        && (0..nodes.len())
                            .filter(|&j| nodes[j].parent == Some(p))
                            .all(|j| nodes[j].start >= nodes[id].start)
                });
            let before_body = nx < b.len()
                && b[nx] == b'{'
                && (0..nodes.len()).any(|j| {
                    nodes[j].start == nx
                        && matches!(nodes[j].kind.as_str(), "ObjectTypeAnnotation")
                        && nodes[j].parent.is_some_and(|p| {
                            matches!(
                                nodes[p].kind.as_str(),
                                "DeclareClass" | "DeclareInterface" | "InterfaceDeclaration"
                            )
                        })
                });
            let in_extends = nodes[id].parent.is_some_and(|p| {
                matches!(nodes[p].kind.as_str(), "DeclareClassExtends" | "InterfaceExtends" | "ClassImplements")
            });
            if (named_decl || (before_body && in_extends)) && nodes[id].kind == "Identifier" {
                trail[id].extend(&g);
                continue;
            }
        }
        let eof = nx >= b.len();
        let closer = !eof && matches!(b[nx], b'}' | b']' | b')');
        let same_line_next = !eof && line_of(nx) == line_of(a);
        // Comments from which position on are not trailing comments of the chain.
        let boundary = if eof || closer {
            usize::MAX
        } else if same_line_next {
            a
        } else {
            next_line_start(a)
        };
        let mut remaining: Vec<usize> = g.clone();
        if a > 0 && b[a - 1] == b')' && nx < b.len() && b[nx] == b':' {
            let owner = (0..nodes.len())
                .filter(|&i| nodes[i].start < a && nx < nodes[i].end && nodes[i].kind == "FunctionExpression")
                .max_by_key(|&i| nodes[i].depth);
            if let Some(p) = owner {
                trail[p].extend(&remaining);
                continue;
            }
        }
        // `a, // note`: comments after a comma on its line trail the element before the comma.
        if a > 0 && b[a - 1] == b',' && (eof || closer || !same_line_next) {
            let elem_end = skip_back(a - 1);
            if let Some(mut v) = by_end.get(&elem_end).cloned() {
                if v.iter().any(|&i| nodes[i].kind == "JSXElement") {
                    v.retain(|&i| nodes[i].kind != "JSXOpeningElement");
                }
                v.sort_by_key(|&i| std::cmp::Reverse((nodes[i].depth, i)));
                // `f(a, /* c */)`: a block comment before a closer is internal to the call, not the last element's.
                let take: Vec<usize> = g
                    .iter()
                    .copied()
                    .filter(|&ci| line_of(ranges[ci].0) == line_of(a) && !(closer && comments[ci]["type"] == "Block"))
                    .collect();
                if !take.is_empty() {
                    // `get foo() {}, // c`: Flow attaches nothing after a method's body.
                    let method_body = nodes[v[0]].kind == "BlockStatement"
                        && nodes[v[0]].parent.is_some_and(|f| {
                            nodes[f].kind == "FunctionExpression"
                                && nodes[f].parent.is_some_and(|p| nodes[p].kind == "Property")
                        });
                    // It leads the next property (or trails the object when none follows).
                    if !method_body {
                        trail[v[0]].extend(&take);
                        remaining.retain(|c| !take.contains(c));
                    }
                }
            }
        }
        // `} // note \n else ...`: comments before `else` lead the alternate.
        if nx + 4 <= b.len() && &b[nx..nx + 4] == b"else" && a > 0 && b[a - 1] == b'}' {
            let alt = (0..nodes.len())
                .filter(|&i| nodes[i].kind == "IfStatement" && nodes[i].start < a && a < nodes[i].end)
                .max_by_key(|&i| nodes[i].depth)
                .and_then(|f| {
                    (0..nodes.len())
                        .filter(|&j| nodes[j].parent == Some(f) && nodes[j].start >= nx + 4)
                        .min_by_key(|&j| nodes[j].start)
                });
            if let Some(t) = alt {
                // Comments on the line of the `}` still trail the consequent.
                let own: Vec<usize> = remaining
                    .iter()
                    .copied()
                    .filter(|&ci| same_line_next || line_of(ranges[ci].0) != line_of(a))
                    .collect();
                if !own.is_empty() {
                    lead[t].extend(&own);
                    remaining.retain(|c| !own.contains(c));
                    if remaining.is_empty() {
                        continue;
                    }
                }
            }
        }
        // `case x: // note`: a same-line comment after the colon trails the whole case.
        if a > 0 && b[a - 1] == b':' && !same_line_next && !eof {
            let owner = (0..nodes.len())
                .filter(|&i| nodes[i].kind == "SwitchCase" && nodes[i].start < a && a <= nodes[i].end)
                .max_by_key(|&i| nodes[i].depth);
            if let Some(p) = owner {
                let take: Vec<usize> =
                    remaining.iter().copied().filter(|&ci| line_of(ranges[ci].0) == line_of(a)).collect();
                if !take.is_empty() {
                    trail[p].extend(&take);
                    remaining.retain(|c| !take.contains(c));
                    if remaining.is_empty() {
                        continue;
                    }
                }
            }
        }
        // A `match` case includes its comma: what follows the comma on later lines trails the case.
        if a > 0 && b[a - 1] == b',' && !same_line_next && !remaining.is_empty() {
            if let Some(&case) =
                by_end.get(&a).and_then(|v| v.iter().find(|&&i| nodes[i].kind == "MatchExpressionCase"))
            {
                trail[case].extend(&remaining);
                continue;
            }
        }
        if !chain.is_empty() && a > 0 {
            let inner = chain[0];
            // Statements, and the first child of a call/member chain, only keep comments on their
            // own line; the rest leads whatever follows.
            // `x /* c */ .y`: the object keeps comments before the dot.
            let dot_next = nx < b.len()
                && (b[nx] == b'.' || (b[nx] == b'[' && !by_start.contains_key(&nx)) || b[nx..].starts_with(b"?."));
            // Flow's `match` statement never takes its trailing comments back.
            let strict = !dot_next
                && !chain.iter().any(|&i| nodes[i].kind == "MatchStatement")
                && (chain.iter().any(|&i| {
                    // `for (let x /* c */ of y)`: the declaration is not a statement of its own.
                    statement_like(&nodes[i].kind)
                        && !nodes[i].parent.is_some_and(|p| {
                            matches!(nodes[p].kind.as_str(), "ForStatement" | "ForInStatement" | "ForOfStatement")
                        })
                }) || by_start.contains_key(&nx)
                    || (nx < b.len() && b[nx] == b'(')
                    || by_start.get(&nodes[inner].start).into_iter().flatten().any(|&p| {
                        nodes[p].end > a
                            && nodes[p].depth < nodes[inner].depth
                            && matches!(
                                nodes[p].kind.as_str(),
                                "CallExpression" | "MemberExpression" | "TaggedTemplateExpression" | "ChainExpression"
                            )
                    }));
            let take: Vec<usize> = remaining
                .iter()
                .copied()
                .filter(|&ci| !strict || (a_eff != a && !paren_stmt_hit) || ranges[ci].0 < boundary)
                .collect();
            if !take.is_empty() {
                trail[inner].extend(&take);
                remaining.retain(|c| !take.contains(c));
            }
        }
        if remaining.is_empty() {
            continue;
        }
        remaining.sort();
        // `f /* c */ (args)`: between the callee (or its type arguments) and `(` the call takes the comment;
        // a function takes what lies between its name (or `function`) and its parameters.
        if nx < b.len() && b[nx] == b'(' {
            let call = (0..nodes.len())
                .filter(|&i| {
                    matches!(
                        nodes[i].kind.as_str(),
                        "CallExpression"
                            | "NewExpression"
                            | "FunctionDeclaration"
                            | "FunctionExpression"
                            | "FunctionTypeAnnotation"
                    ) && (nodes[i].start < a
                        || (nodes[i].start == nx
                            && nodes[i]
                                .parent
                                .is_some_and(|p| matches!(nodes[p].kind.as_str(), "Property" | "MethodDefinition"))))
                        && nx < nodes[i].end
                        && (0..nodes.len())
                            .all(|j| nodes[j].parent != Some(i) || nodes[j].end <= a || nodes[j].start >= nx)
                })
                .max_by_key(|&i| nodes[i].depth);
            if let Some(c) = call {
                lead[c].extend(remaining);
                continue;
            }
        }
        // Leading: outermost non-left-recursive node starting at the next token.
        let target;
        let mut paren = false;
        let mut pos = nx;
        loop {
            let mut v = by_start.get(&pos).cloned().unwrap_or_default();
            v.sort_by_key(|&i| (nodes[i].depth, i));
            let pick = if paren { v.first().copied() } else { v.iter().copied().find(|&i| !nodes[i].lr) };
            if pick.is_some() {
                target = pick;
                break;
            }
            if pos < b.len() && b[pos] == b'(' {
                paren = true;
                pos = skip_fwd(pos + 1);
            } else {
                target = v.first().copied();
                break;
            }
        }
        match target {
            Some(t) => lead[t].extend(remaining),
            None if nx < b.len() && b[nx] == b';' && stmt_before_semicolon(&nodes, &by_end, nx).is_some() => {
                let t = stmt_before_semicolon(&nodes, &by_end, nx).unwrap();
                trail[t].extend(remaining);
            }
            None if header_owner(&nodes, ranges[remaining[0]]).is_some() => {
                let e = header_owner(&nodes, ranges[remaining[0]]).unwrap();
                lead[e].extend(remaining);
            }
            None => {
                // Inside an empty construct: the smallest enclosing node takes them as trailing.
                let c0 = ranges[remaining[0]];
                let enc = (0..nodes.len())
                    .filter(|&i| nodes[i].start <= c0.0 && c0.1 <= nodes[i].end)
                    .max_by_key(|&i| (nodes[i].depth, i))
                    // `{/* c */}`: the empty expression inside a JSX container is not a place for comments.
                    .map(|e| match (nodes[e].kind.as_str(), nodes[e].parent) {
                        ("JSXEmptyExpression", Some(p)) => p,
                        _ => e,
                    });
                if let Some(e) = enc.filter(|&e| takes_internal(&nodes[e].kind)) {
                    trail[e].extend(remaining);
                }
            }
        }
    }
    // Shorthand properties: key and value are the same source text; Flow gives both the comments.
    let mut twins: std::collections::HashMap<(usize, usize, usize), Vec<usize>> = std::collections::HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if let (Some(mut p), "Identifier") = (n.parent, n.kind.as_str()) {
            // `{ a = 0 }`: the key and the default's left side are twins too.
            if nodes[p].kind == "AssignmentPattern" {
                if let Some(gp) = nodes[p].parent.filter(|&g| nodes[g].kind == "Property") {
                    p = gp;
                }
            }
            twins.entry((p, n.start, n.end)).or_default().push(i);
        }
    }
    for group in twins.values().filter(|g| g.len() > 1) {
        let mut l: Vec<usize> = group.iter().flat_map(|&i| lead[i].iter().copied()).collect();
        let mut t: Vec<usize> = group.iter().flat_map(|&i| trail[i].iter().copied()).collect();
        l.sort();
        l.dedup();
        t.sort();
        t.dedup();
        for &j in group {
            lead[j] = l.clone();
            trail[j] = t.clone();
        }
    }
    // A `match` case and its pattern (and the literal inside it) start together and all lead.
    for i in 0..nodes.len() {
        if matches!(nodes[i].kind.as_str(), "MatchExpressionCase" | "MatchStatementCase") && !lead[i].is_empty() {
            let mut cur = i;
            while let Some(pat) =
                (0..nodes.len()).find(|&j| nodes[j].parent == Some(cur) && nodes[j].start == nodes[i].start)
            {
                let wrapper = matches!(
                    nodes[pat].kind.as_str(),
                    "MatchLiteralPattern"
                        | "MatchIdentifierPattern"
                        | "MatchMemberPattern"
                        | "MatchInstancePattern"
                        | "MatchOrPattern"
                );
                if !wrapper && lead[pat].is_empty() {
                    lead[pat] = lead[i].clone();
                }
                cur = pat;
            }
        }
    }
    // A record property's, enum member's or component parameter's comments are also kept on its name.
    for i in 0..nodes.len() {
        if matches!(
            nodes[i].kind.as_str(),
            "RecordDeclarationProperty"
                | "RecordDeclarationStaticProperty"
                | "EnumBooleanMember"
                | "EnumNumberMember"
                | "EnumStringMember"
                | "EnumBigIntMember"
                | "ComponentParameter"
        ) && !lead[i].is_empty()
        {
            for k in (0..nodes.len()).filter(|&j| {
                nodes[j].parent == Some(i) && nodes[j].start == nodes[i].start && nodes[j].kind == "Identifier"
            }) {
                lead[k] = lead[i].clone();
            }
        }
    }
    // Flow never hangs comments on these wrappers.
    for (i, n) in nodes.iter().enumerate() {
        if matches!(n.kind.as_str(), "TypeAnnotation" | "TemplateElement") {
            lead[i].clear();
            trail[i].clear();
        }
    }
    let to_vals = |v: &Vec<Vec<usize>>| -> Vec<Vec<Value>> {
        v.iter().map(|l| l.iter().map(|&ci| comments[ci].clone()).collect()).collect()
    };
    let (lead, trail) = (to_vals(&lead), to_vals(&trail));
    if !program_lead.is_empty() {
        json["leadingComments"] = Value::Array(program_lead.iter().map(|&ci| comments[ci].clone()).collect());
    }
    let mut counter = 0;
    assign(json, &mut counter, &lead, &trail, true);
}
