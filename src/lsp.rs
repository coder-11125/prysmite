//! A small Language Server (`prysmite --lsp`) over stdio: syntax diagnostics for every error in a file
//! (using the recovering parser), a document outline of declared types, components and hooks,
//! go to definition, references, hover, folding ranges and semantic tokens. Everything is per file.

use crate::api::{self, Request};
use crate::loc::{offset, position};
use crate::{analysis, navigate};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};

fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            length = v.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0u8; length?];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn send<W: Write + ?Sized>(out: &mut W, v: &Value) {
    let body = v.to_string();
    let _ = write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
    let _ = out.flush();
}

fn range_json(src: &str, start: usize, end: usize) -> Value {
    let (sl, sc) = position(src, start);
    let (el, ec) = position(src, end);
    json!({ "start": { "line": sl, "character": sc }, "end": { "line": el, "character": ec } })
}

fn diagnostics(src: &str, req: &Request) -> Vec<Value> {
    // Report every error, not just the first.
    let mut req = req.clone();
    req.recover = true;
    req.output = Default::default();
    let outcome = api::parse(src, &req);
    outcome
        .diagnostics
        .iter()
        .map(|d| {
            // Underline the token at the error position.
            let end = src[d.start.min(src.len())..]
                .char_indices()
                .nth(1)
                .map_or(src.len(), |(i, _)| d.start + i)
                .max(d.start);
            let message = match d.hint {
                Some(h) => format!("{}\n{}", d.message, h),
                None => d.message.clone(),
            };
            json!({ "range": range_json(src, d.start, end), "severity": 1, "source": "prysmite", "message": message })
        })
        .collect()
}

/// The tree, partial if there are errors, with byte offsets.
fn tree_of(src: &str, req: &Request) -> Option<Value> {
    let mut req = req.clone();
    req.recover = true;
    req.output = Default::default();
    api::parse(src, &req).ast
}

/// Answer a request about one document. `None` if the method isn't one of these.
fn answer(method: &str, params: &Value, src: &str, req: &Request) -> Option<Value> {
    if !matches!(
        method,
        "textDocument/definition"
            | "textDocument/references"
            | "textDocument/hover"
            | "textDocument/foldingRange"
            | "textDocument/semanticTokens/full"
    ) {
        return None;
    }
    let Some(tree) = tree_of(src, req) else { return Some(Value::Null) };
    if method == "textDocument/foldingRange" {
        return Some(folding_ranges(src, &tree));
    }
    let resolution = analysis::resolve(&tree);
    if method == "textDocument/semanticTokens/full" {
        return Some(json!({ "data": encode_tokens(src, &navigate::semantic_tokens(&resolution)) }));
    }
    let at = &params["position"];
    let (line, character) = (at["line"].as_u64()? as usize, at["character"].as_u64()? as usize);
    let bindings = navigate::bindings_at(&resolution, offset(src, line, character));
    let uri = &params["textDocument"]["uri"];
    let location = |(start, end): (usize, usize)| json!({ "uri": uri, "range": range_json(src, start, end) });
    Some(match method {
        "textDocument/definition" => {
            json!(bindings.iter().filter_map(|b| navigate::declaration(b)).map(location).collect::<Vec<_>>())
        }
        "textDocument/references" => {
            let include = params["context"]["includeDeclaration"] == true;
            let mut spans: Vec<(usize, usize)> = bindings
                .iter()
                .flat_map(|b| navigate::declaration(b).into_iter().filter(|_| include).chain(navigate::references(b)))
                .collect();
            spans.sort_unstable();
            spans.dedup();
            json!(spans.into_iter().map(location).collect::<Vec<_>>())
        }
        _ => {
            let text: Vec<String> = bindings.iter().filter_map(|b| navigate::describe(b, &tree, src)).collect();
            if text.is_empty() {
                Value::Null
            } else {
                json!({ "contents": { "kind": "markdown", "value": format!("```js\n{}\n```", text.join("\n")) } })
            }
        }
    })
}

fn folding_ranges(src: &str, tree: &Value) -> Value {
    let mut lines: Vec<(usize, usize)> = navigate::folds(tree)
        .into_iter()
        .filter_map(|(start, end, has_closer)| {
            let (first, _) = position(src, start);
            let (last, _) = position(src, end);
            // Leave the closing line showing.
            let last = if has_closer { last.checked_sub(1)? } else { last };
            (last > first).then_some((first, last))
        })
        .collect();
    lines.sort_unstable();
    // One fold per starting line: the longest.
    lines.reverse();
    lines.dedup_by_key(|l| l.0);
    lines.reverse();
    json!(lines.iter().map(|(a, b)| json!({ "startLine": a, "endLine": b })).collect::<Vec<_>>())
}

/// The protocol's relative encoding: line delta, column delta, length, type, modifiers.
fn encode_tokens(src: &str, tokens: &[(usize, usize, usize)]) -> Vec<usize> {
    let mut out = Vec::with_capacity(tokens.len() * 5);
    let (mut line, mut column) = (0, 0);
    for &(start, end, token_type) in tokens {
        let Some(text) = src.get(start..end) else { continue };
        let (l, c) = position(src, start);
        let delta = if l == line { c - column } else { c };
        out.extend([l - line, delta, text.encode_utf16().count(), token_type, 0]);
        (line, column) = (l, c);
    }
    out
}

fn symbols(src: &str, req: &Request) -> Vec<Value> {
    let Some(tree) = tree_of(src, req) else { return vec![] };
    let Ok(Value::Array(items)) = api::analyze(&tree, src, "types", "") else { return vec![] };
    items
        .iter()
        .filter_map(|t| {
            let name = t["name"].as_str()?;
            let (s, e) = (t["start"].as_u64()? as usize, t["end"].as_u64()? as usize);
            let kind = match t["kind"].as_str()? {
                k if k.contains("interface") => 11,
                k if k.contains("enum") => 10,
                k if k.contains("component") || k.contains("hook") => 12,
                k if k.contains("class") || k.contains("record") => 5,
                _ => 26, // TypeParameter
            };
            let range = range_json(src, s, e);
            Some(json!({ "name": name, "kind": kind, "range": range, "selectionRange": range, "detail": t["kind"] }))
        })
        .collect()
}

/// Run the server until the client disconnects or sends `exit`. Returns the process exit code.
pub fn serve(input: impl Read, mut out: impl Write) -> i32 {
    let mut input = std::io::BufReader::new(input);
    let mut docs: HashMap<String, String> = HashMap::new();
    let mut req = Request::default();
    req.parse.comment_types = true;
    let mut shutdown = false;
    while let Some(msg) = read_message(&mut input) {
        let method = msg["method"].as_str().unwrap_or("");
        let id = msg.get("id").cloned();
        let params = &msg["params"];
        let publish = |out: &mut dyn Write, uri: &str, src: &str, req: &Request| {
            let notification = json!({
                "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                "params": { "uri": uri, "diagnostics": diagnostics(src, req) }
            });
            send(out, &notification);
        };
        match method {
            "initialize" => {
                if let Some(opts) = params["initializationOptions"].as_object() {
                    if let Ok(r) = Request::from_json(&Value::Object(opts.clone())) {
                        req = r;
                        req.output = Default::default();
                    }
                }
                send(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": {
                        "capabilities": {
                            "textDocumentSync": 1,
                            "documentSymbolProvider": true,
                            "definitionProvider": true,
                            "referencesProvider": true,
                            "hoverProvider": true,
                            "foldingRangeProvider": true,
                            "semanticTokensProvider": {
                                "legend": { "tokenTypes": navigate::TOKEN_TYPES, "tokenModifiers": [] },
                                "full": true
                            }
                        },
                        "serverInfo": { "name": "prysmite", "version": env!("CARGO_PKG_VERSION") }
                    }}),
                );
            }
            "textDocument/didOpen" => {
                let (uri, text) = (params["textDocument"]["uri"].as_str(), params["textDocument"]["text"].as_str());
                if let (Some(uri), Some(text)) = (uri, text) {
                    docs.insert(uri.to_string(), text.to_string());
                    publish(&mut out, uri, text, &req);
                }
            }
            "textDocument/didChange" => {
                let uri = params["textDocument"]["uri"].as_str();
                // Full-document sync: the last change carries the whole text.
                let text = params["contentChanges"].as_array().and_then(|c| c.last()).and_then(|c| c["text"].as_str());
                if let (Some(uri), Some(text)) = (uri, text) {
                    docs.insert(uri.to_string(), text.to_string());
                    publish(&mut out, uri, text, &req);
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = params["textDocument"]["uri"].as_str() {
                    docs.remove(uri);
                    send(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                                 "params": { "uri": uri, "diagnostics": [] } }),
                    );
                }
            }
            "textDocument/documentSymbol" => {
                let result = params["textDocument"]["uri"]
                    .as_str()
                    .and_then(|u| docs.get(u))
                    .map_or(vec![], |src| symbols(src, &req));
                send(&mut out, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            }
            "shutdown" => {
                shutdown = true;
                send(&mut out, &json!({ "jsonrpc": "2.0", "id": id, "result": null }));
            }
            "exit" => return if shutdown { 0 } else { 1 },
            _ => {
                let document = params["textDocument"]["uri"].as_str().and_then(|u| docs.get(u));
                if let (Some(id), Some(src)) = (&id, document) {
                    if let Some(result) = answer(method, params, src, &req) {
                        send(&mut out, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                        continue;
                    }
                }
                // Requests we don't implement must still be answered.
                if let (Some(id), false) = (id, method.is_empty()) {
                    send(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "method not found" } }),
                    );
                }
            }
        }
    }
    if shutdown {
        0
    } else {
        1
    }
}
