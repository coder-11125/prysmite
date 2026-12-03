//! Locations, tokens, analyses, strip-types and the config file.

use prysmite::{analysis, loc, parse, parse_with, strip, to_json, tokens, ParseOptions};
use serde_json::Value;
use std::process::Command;

fn json(src: &str) -> Value {
    to_json(&parse(src).unwrap_or_else(|e| panic!("{src:?}: {}", e.message)))
}

#[test]
fn line_and_column_locations() {
    let src = "a;\n  é = 1;\r\nb";
    let mut v = json(src);
    loc::add_locations(&mut v, src);
    let assign = &v["body"][1]["expression"];
    assert_eq!(assign["loc"]["start"], serde_json::json!({ "line": 2, "column": 2 }));
    assert_eq!(assign["loc"]["end"], serde_json::json!({ "line": 2, "column": 7 }));
    assert_eq!(v["body"][2]["loc"]["start"], serde_json::json!({ "line": 3, "column": 0 }));
}

#[test]
fn token_stream() {
    let src = "const re = /a+/g, t = `x${1}y`; <a-b c=\"d\">hi</a-b>";
    let v = json(src);
    let toks = tokens::tokenize(src, &v);
    let kinds: Vec<(&str, &str)> =
        toks.iter().map(|t| (t["type"].as_str().unwrap(), t["value"].as_str().unwrap())).collect();
    assert_eq!(kinds[0], ("Keyword", "const"));
    assert!(kinds.contains(&("RegularExpression", "/a+/g")));
    assert!(kinds.contains(&("Template", "`x${")));
    assert!(kinds.contains(&("JSXIdentifier", "a-b")));
    assert!(kinds.contains(&("JSXText", "hi")));
    // Tokens are in order and never overlap.
    let mut end = 0;
    for t in &toks {
        let (s, e) = (t["start"].as_u64().unwrap(), t["end"].as_u64().unwrap());
        assert!(s >= end && e > s);
        end = e;
    }
}

const SAMPLE: &str = "import type { A } from './a';
import React, { useState as us } from 'react';
const x = require('lodash');
export type Props = { a: number };
export default component Btn(a: number) { return <div>{a}</div>; }
function f(p) { let unused = 2; return p + undef + us(); }
const y = import('./lazy');
";

#[test]
fn imports_types_and_features() {
    let v = json(SAMPLE);
    let imports = analysis::imports(&v);
    let sources: Vec<&str> = imports.iter().map(|i| i["source"].as_str().unwrap()).collect();
    assert_eq!(sources, ["./a", "react", "lodash", "./lazy"]);
    assert_eq!(imports[0]["importKind"], "type");
    assert_eq!(imports[3]["kind"], "dynamic-import");
    let types = analysis::types(&v);
    assert_eq!(types[0]["name"], "Props");
    assert_eq!(types[0]["exported"], true);
    assert_eq!(types[1]["kind"], "component");
    let f = analysis::features(&v);
    assert_eq!(f["components"], 1);
    assert_eq!(f["jsx"], 1);
    assert_eq!(f["dynamic import"], 1);
}

#[test]
fn queries() {
    let v = json("f(a, 3); g(4);");
    assert_eq!(analysis::query(&v, "CallExpression").unwrap().len(), 2);
    assert_eq!(analysis::query(&v, "CallExpression > Identifier").unwrap().len(), 3); // f, a and g
    assert_eq!(analysis::query(&v, "Literal[value=3]").unwrap().len(), 1);
    assert_eq!(analysis::query(&v, "Identifier,Literal").unwrap().len(), 5);
    assert!(analysis::query(&v, "Literal[oops").is_err());
}

#[test]
fn query_descendant_selectors() {
    let v = json("function f(){ if (x) { return 1; } }\nreturn_(2);");
    let count = |sel: &str| analysis::query(&v, sel).unwrap().len();
    assert_eq!(count("FunctionDeclaration ReturnStatement"), 1);
    assert_eq!(count("FunctionDeclaration > ReturnStatement"), 0);
    assert_eq!(count("FunctionDeclaration Literal"), 1);
    assert_eq!(count("Program   IfStatement\n\tLiteral"), 1);
    // Mixed combinators: the nearest `BlockStatement` is not the one that satisfies `>`.
    assert_eq!(count("FunctionDeclaration > BlockStatement ReturnStatement"), 1);
    assert_eq!(count("IfStatement > BlockStatement > ReturnStatement"), 1);
    assert_eq!(count("ReturnStatement FunctionDeclaration"), 0);
    // Spaces around `,` and `>`, and inside filters, are not combinators.
    assert_eq!(count("Identifier , Literal"), count("Identifier,Literal"));
    assert_eq!(count("ReturnStatement>Literal"), 1);
    assert_eq!(count("Literal[ value = 1 ]"), 1);
    let s = json("a = 'x > y [z]';");
    assert_eq!(analysis::query(&s, "Literal[value=\"x > y [z]\"]").unwrap().len(), 1);
    assert_eq!(count("FunctionDeclaration *[value=1]"), 1);
}

#[test]
fn query_rejects_malformed_selectors() {
    let v = json("f(1);");
    for sel in ["", "  ", "A >", "> A", "A > > B", "A,", ",A", "A,,B", "A + B", "A ~ B", ":not(A)", "A[x=1]B", "A]"] {
        assert!(analysis::query(&v, sel).is_err(), "{sel:?} should be rejected");
    }
}

#[test]
fn scope_knows_declared_variables() {
    for src in [
        "declare var d: number; d;",
        "declare let d: number; d;",
        "declare const d: number; export default d;",
        "declare var d: number, e: string; d; e;",
        "f(); declare var f: () => void;",
        "{ declare var d: number; } d;",
    ] {
        let s = analysis::scope(&json(src));
        assert!(s["undeclared"].as_array().unwrap().is_empty(), "{src}: {s}");
        assert!(s["unused"].as_array().unwrap().is_empty(), "{src}: {s}");
    }
    let s = analysis::scope(&json("declare namespace N { declare var y: number; } y;"));
    assert!(s["undeclared"].as_array().unwrap().iter().any(|u| u["name"] == "y"), "{s}");
    let s = analysis::scope(&json("declare export var d: number;"));
    assert!(s["undeclared"].as_array().unwrap().is_empty() && s["unused"].as_array().unwrap().is_empty(), "{s}");
    let s = analysis::scope(&json("declare const d: number;"));
    assert_eq!(s["unused"][0]["name"], "d", "{s}");
}

#[test]
fn scope_check() {
    let v = json(SAMPLE);
    let s = analysis::scope(&v);
    let unused: Vec<&str> = s["unused"].as_array().unwrap().iter().map(|u| u["name"].as_str().unwrap()).collect();
    assert!(unused.contains(&"unused") && unused.contains(&"x") && unused.contains(&"React"));
    assert!(!unused.contains(&"us") && !unused.contains(&"Btn") && !unused.contains(&"p"));
    let undeclared: Vec<&str> =
        s["undeclared"].as_array().unwrap().iter().map(|u| u["name"].as_str().unwrap()).collect();
    assert_eq!(undeclared, ["undef"]);
    // Type parameters, function type parameter names and globals are not reported.
    let s = analysis::scope(&json(
        "function g<T>(x: T, cb: (n: number) => void): Array<T> { cb(1); return [x]; }\ng(1, console.log);",
    ));
    assert!(s["undeclared"].as_array().unwrap().is_empty(), "{s}");
}

fn strip_ok(src: &str) -> String {
    let v = json(src);
    let r = strip::strip_types(src, &v);
    assert!(r.unsupported.is_empty(), "{:?}", r.unsupported);
    assert_eq!(r.code.len(), src.len(), "layout must be preserved");
    let opts = ParseOptions { types: false, ..ParseOptions::default() };
    parse_with(&r.code, &opts).unwrap_or_else(|e| panic!("stripped {:?} does not parse: {}", r.code, e.message));
    r.code
}

#[test]
fn strip_types_keeps_layout_and_yields_plain_js() {
    let code = strip_ok(
        "import type { A } from './a';
import { type B, c, typeof D } from './b';
export type P = {| a: number |};
declare function foo(x: number): void;
class K<T> extends Base<T> implements I, J {
  x: number = 1;
  declare y: string;
  m<U>(a?: U, b: number = 2): T { return (a: any); }
}
const f = async <T>(x: T): Promise<T> => x as T;
const g = ({}) as Foo;
function h(this: Ctx, x: number): boolean %checks { return !!x; }
export { type B };
",
    );
    assert!(code.contains("import {") && code.contains(" c") && !code.contains("type"));
    assert!(code.contains("class K    extends Base"));
    assert!(code.contains("({})"));
}

#[test]
fn strip_types_reports_runtime_constructs() {
    let src = "enum E { A, B }\ncomponent C() { return null; }\nlet x: number = 1;";
    let r = strip::strip_types(src, &json(src));
    let kinds: Vec<&str> = r.unsupported.iter().map(|u| u.kind.as_str()).collect();
    assert_eq!(kinds, ["EnumDeclaration", "ComponentDeclaration"]);
    assert!(
        r.code.contains("enum E") && r.code.contains("let x") && r.code.contains("= 1;") && !r.code.contains("number")
    );
}

fn cli(args: &[&str], dir: Option<&std::path::Path>) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_prysmite"));
    c.args(args);
    if let Some(d) = dir {
        c.current_dir(d);
    }
    c.output().unwrap()
}

#[test]
fn cli_analysis_flags_and_config_file() {
    let o = cli(&["-m", "--imports", "-e", "import a from 'x'"], None);
    assert!(String::from_utf8_lossy(&o.stdout).contains("\"source\":\"x\""));
    let o = cli(&["-m", "--query", "Literal", "--loc", "-e", "1+2"], None);
    assert!(String::from_utf8_lossy(&o.stdout).contains("\"loc\""));
    let o = cli(&["--strip-types", "-e", "let a: number = 1;"], None);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(out.starts_with("let a") && out.trim_end().ends_with("= 1;") && !out.contains("number"));

    let dir = std::env::temp_dir().join(format!("prysmite-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".prysmiterc"), r#"{ "types": false, "pretty": false }"#).unwrap();
    // `types: false` from the config makes Flow syntax an error ...
    assert_eq!(cli(&["-c", "-e", "let a: number = 1;"], Some(&dir)).status.code(), Some(1));
    // ... unless the config is ignored.
    assert_eq!(cli(&["-c", "--no-config", "-e", "let a: number = 1;"], Some(&dir)).status.code(), Some(0));
    std::fs::write(dir.join(".prysmiterc"), r#"{ "nope": 1 }"#).unwrap();
    assert_eq!(cli(&["-c", "-e", "1"], Some(&dir)).status.code(), Some(2));
    std::fs::remove_dir_all(&dir).ok();
}

// ─────────────── MessagePack, diagnostics, directories ───────────────

/// A minimal MessagePack decoder, enough to check the encoder against `serde_json`.
fn unpack(b: &[u8], i: &mut usize) -> Value {
    let t = b[*i];
    *i += 1;
    let take = |i: &mut usize, n: usize| {
        let v = b[*i..*i + n].to_vec();
        *i += n;
        v
    };
    let be = |v: Vec<u8>| v.iter().fold(0u64, |a, &x| a << 8 | x as u64);
    match t {
        0x00..=0x7f => Value::from(t),
        0x80..=0x8f | 0xde | 0xdf => {
            let n = match t {
                0xde => be(take(i, 2)) as usize,
                0xdf => be(take(i, 4)) as usize,
                _ => (t & 0x0f) as usize,
            };
            let mut m = serde_json::Map::new();
            for _ in 0..n {
                let k = unpack(b, i);
                let v = unpack(b, i);
                m.insert(k.as_str().unwrap().to_string(), v);
            }
            Value::Object(m)
        }
        0x90..=0x9f | 0xdc | 0xdd => {
            let n = match t {
                0xdc => be(take(i, 2)) as usize,
                0xdd => be(take(i, 4)) as usize,
                _ => (t & 0x0f) as usize,
            };
            Value::Array((0..n).map(|_| unpack(b, i)).collect())
        }
        0xa0..=0xbf | 0xd9 | 0xda | 0xdb => {
            let n = match t {
                0xd9 => be(take(i, 1)) as usize,
                0xda => be(take(i, 2)) as usize,
                0xdb => be(take(i, 4)) as usize,
                _ => (t & 0x1f) as usize,
            };
            Value::String(String::from_utf8(take(i, n)).unwrap())
        }
        0xc0 => Value::Null,
        0xc2 => Value::Bool(false),
        0xc3 => Value::Bool(true),
        0xcc => Value::from(be(take(i, 1))),
        0xcd => Value::from(be(take(i, 2))),
        0xce => Value::from(be(take(i, 4))),
        0xcf => Value::from(be(take(i, 8))),
        0xd0 => Value::from(be(take(i, 1)) as u8 as i8),
        0xd1 => Value::from(be(take(i, 2)) as u16 as i16),
        0xd2 => Value::from(be(take(i, 4)) as u32 as i32),
        0xd3 => Value::from(be(take(i, 8)) as i64),
        0xcb => Value::from(f64::from_bits(be(take(i, 8)))),
        0xe0..=0xff => Value::from(t as i8),
        _ => panic!("unsupported msgpack type {t:#x}"),
    }
}

#[test]
fn msgpack_round_trips_values_and_trees() {
    let v = serde_json::json!({
        "a": [0, 1, 127, 128, 255, 256, 65535, 65536, 4294967295u64, 4294967296u64, -1, -32, -33, -128, -129, -32768, -32769, -2147483648i64, -2147483649i64],
        "s": ["", "é😀", "x".repeat(40), "y".repeat(300), "z".repeat(70000)],
        "f": [1.5, -0.25], "n": null, "t": true, "u": false,
        "big": (0..20).collect::<Vec<_>>(),
    });
    let bytes = prysmite::msgpack::to_vec(&v);
    let mut i = 0;
    assert_eq!(unpack(&bytes, &mut i), v);
    assert_eq!(i, bytes.len());
    let tree = json("const x: number = [1, 'two', `t${3}`];");
    let bytes = prysmite::msgpack::to_vec(&tree);
    let mut i = 0;
    assert_eq!(unpack(&bytes, &mut i), tree);
    assert!(bytes.len() < serde_json::to_vec(&tree).unwrap().len());
}

#[test]
fn diagnostics_have_hints_and_optional_color() {
    let src = "const a = f(\n";
    let e = parse(src).unwrap_err();
    assert!(e.hint().is_some());
    let plain = e.render(src, "a.js");
    assert!(plain.contains("help:") && !plain.contains('\x1b'));
    assert!(e.render_with(src, "a.js", true).contains("\x1b[1;31merror"));
    // The line above the error is shown as context.
    let src = "let a = 1;\nlet b = ;\n";
    let r = parse(src).unwrap_err().render(src, "a.js");
    assert!(r.contains("1 | let a = 1;") && r.contains("2 | let b = ;"), "{r}");
}

#[test]
fn cli_checks_directories_in_parallel() {
    let dir = std::env::temp_dir().join(format!("prysmite-dir-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::create_dir_all(dir.join("node_modules")).unwrap();
    std::fs::write(dir.join("ok.js"), "const a: number = 1;").unwrap();
    std::fs::write(dir.join("sub/other.mjs"), "export default 1;").unwrap();
    std::fs::write(dir.join("node_modules/ignored.js"), "let = = ;").unwrap();
    std::fs::write(dir.join("README.md"), "not code").unwrap();
    let d = dir.to_str().unwrap();
    let o = cli(&["-c", "-j", "2", d], None);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stderr).contains("checked 2 files"));
    std::fs::write(dir.join("sub/bad.js"), "let x = ;").unwrap();
    let o = cli(&["-c", "--color", "never", d], None);
    assert_eq!(o.status.code(), Some(1));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("bad.js:1:9") && err.contains("checked 3 files") && err.contains("1 failed"), "{err}");
    let o = cli(&["--format", "msgpack", "-e", "a"], None);
    assert_eq!(o.stdout[0] & 0xf0, 0x80);
    std::fs::remove_dir_all(&dir).ok();
}

// ─────────────── language server ───────────────

fn frame(v: &Value) -> Vec<u8> {
    let b = v.to_string();
    format!("Content-Length: {}\r\n\r\n{}", b.len(), b).into_bytes()
}

fn lsp_session(messages: &[Value]) -> (i32, Vec<Value>) {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_prysmite"))
        .arg("--lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for m in messages {
        stdin.write_all(&frame(m)).unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let mut replies = Vec::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("\r\n\r\n") {
        let n: usize = rest[..i].trim().strip_prefix("Content-Length:").unwrap().trim().parse().unwrap();
        replies.push(serde_json::from_str(&rest[i + 4..i + 4 + n]).unwrap());
        rest = &rest[i + 4 + n..];
    }
    (out.status.code().unwrap(), replies)
}

#[test]
fn language_server_publishes_every_diagnostic_and_symbols() {
    let uri = "file:///a.js";
    let (code, replies) = lsp_session(&[
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
        serde_json::json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": {
            "uri": uri, "text": "type T = {a: number};\nlet x = ;\nlet y = (;\n" } } }),
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "textDocument/documentSymbol",
            "params": { "textDocument": { "uri": uri } } }),
        serde_json::json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
            "textDocument": { "uri": uri }, "contentChanges": [{ "text": "let ok = 1;\n" }] } }),
        serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "nonsense/method", "params": {} }),
        serde_json::json!({ "jsonrpc": "2.0", "id": 4, "method": "shutdown" }),
        serde_json::json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);
    assert_eq!(code, 0);
    assert_eq!(replies[0]["result"]["capabilities"]["textDocumentSync"], 1);
    let diags = &replies[1]["params"]["diagnostics"];
    assert_eq!(diags.as_array().unwrap().len(), 3);
    assert_eq!(diags[0]["range"]["start"], serde_json::json!({ "line": 1, "character": 8 }));
    assert_eq!(replies[2]["result"][0]["name"], "T");
    // Editing to valid code clears the diagnostics.
    assert!(replies[3]["params"]["diagnostics"].as_array().unwrap().is_empty());
    assert_eq!(replies[4]["error"]["code"], -32601);
    assert_eq!(replies[5]["result"], Value::Null);
}

#[test]
fn api_request_options() {
    use prysmite::api::{self, Request};
    let req = Request::from_json(&serde_json::json!({ "types": false, "loc": true, "recover": true })).unwrap();
    let out = api::parse("let a: number = 1; let b = ;", &req);
    assert!(out.ast.is_some() && out.diagnostics.len() == 2);
    assert!(Request::from_json(&serde_json::json!({ "nope": true })).is_err());
    let out = api::parse("a;", &Request::from_json(&serde_json::json!({ "loc": true })).unwrap());
    assert_eq!(out.ast.unwrap()["body"][0]["loc"]["start"]["line"], 1);
}

#[test]
fn query_attributes_and_outputs() {
    let src = "function a() {}\nfunction (x) {}\nasync function c(y) { return 1 }";
    let src = &src.replace("\nfunction (x) {}", "\n(function (x) {});");
    let v = json(src);
    let count = |sel: &str| analysis::query(&v, sel).unwrap().len();
    assert_eq!(count("FunctionDeclaration[id]"), 2);
    assert_eq!(count("FunctionExpression[id]"), 0);
    assert_eq!(count("FunctionDeclaration[params]"), 1);
    assert_eq!(count("FunctionDeclaration[async]"), 1);
    assert_eq!(count("FunctionDeclaration[ async ][id] > BlockStatement"), 1);
    assert_eq!(count("FunctionDeclaration[nope]"), 0);
    let found = analysis::query_source(&v, src, "ReturnStatement").unwrap();
    assert_eq!(found[0]["source"], "return 1");
    let nodes = analysis::query_nodes(&v, "ReturnStatement").unwrap();
    assert_eq!(nodes[0]["argument"]["value"], 1);
}

/// `(unused as "name:kind:namespace", undeclared names)`.
fn scope_of(src: &str) -> (Vec<String>, Vec<String>) {
    let s = analysis::scope(&json(src));
    let field = |u: &serde_json::Value, k: &str| u[k].as_str().unwrap().to_string();
    (
        s["unused"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| format!("{}:{}:{}", field(u, "name"), field(u, "kind"), field(u, "namespace")))
            .collect(),
        s["undeclared"].as_array().unwrap().iter().map(|u| field(u, "name")).collect(),
    )
}

#[test]
fn scope_separates_types_from_values() {
    // The same name in both worlds is two bindings.
    assert_eq!(scope_of("type Foo = number; const Foo = 1; export const y: Foo = 2;").0, ["Foo:const:value"]);
    assert_eq!(scope_of("type Foo = number; const Foo = 1; export default Foo + 1;").0, ["Foo:type:type"]);
    // `typeof` reaches a value from a type position.
    assert!(scope_of("const x = 1; export type U = typeof x;").0.is_empty());
    // A type alias is not a value, and a value is not a type.
    assert_eq!(scope_of("type A = 1; export const b = A;").1, ["A"]);
    assert_eq!(scope_of("const a = 1; export type B = a;").1, ["a"]);
    // Classes, enums and value imports are both.
    assert!(scope_of("class C {} export const c: C = null;").0.is_empty());
    assert!(scope_of("enum E { A } export type T = E;").1.is_empty());
    assert!(scope_of("import {C} from 'm'; export type T = C;").0.is_empty());
    assert!(scope_of("import * as ns from 'm'; export type T = ns.A;").0.is_empty());
    assert!(scope_of("type A = 1; export type {A};").0.is_empty());
    // `[k]: T` may name a value (a computed property) or a type (an indexer).
    assert_eq!(scope_of("const k = 'k'; export type O = {[k]: number};"), (vec![], vec![]));
    assert_eq!(scope_of("type K = string; export type O = {[K]: number};"), (vec![], vec![]));
}

#[test]
fn scope_reports_unused_type_imports_and_parameters() {
    let (unused, _) = scope_of("import type {A, B} from 'm'; import {type C, d} from 'n'; export type U = B;");
    assert_eq!(unused, ["A:type import:type", "C:type import:type", "d:import:both"]);
    assert_eq!(scope_of("export function f<T, U>(x: T): T { return x; }").0, ["U:type parameter:type"]);
    assert_eq!(scope_of("export type P<X> = number;").0, ["X:type parameter:type"]);
    for used in [
        "export class A<T> { x: T }",
        "export interface I<T> { m(): T }",
        "export opaque type O<T>: T = T;",
        "export type F = <T>(x: T) => void;",
        "export class B<T> { m<U>(a: U): T { return a; } }",
        "export type _Q<_T> = 1;",
    ] {
        assert_eq!(scope_of(used), (vec![], vec![]), "{used}");
    }
}

#[test]
fn scope_has_no_false_reports_for_names_that_are_not_references() {
    for src in [
        "export enum E { A, B = 2 }",
        "export type R<X> = X extends Array<infer U> ? U : X;",
        "export type M<O> = {[K in keyof O]: O[K]};",
        "export function f() { return import.meta.url; }",
        "declare namespace N { declare var y: number; } N.y;",
        "declare module 'm' { declare var z: number; declare type T = 1; }",
    ] {
        assert_eq!(scope_of(src), (vec![], vec![]), "{src}");
    }
}

#[test]
fn scope_is_careful_around_eval_and_with() {
    assert!(scope_of("export function g(a) { let b; eval(a); }").0.is_empty());
    // `eval` can't see into sibling scopes.
    assert_eq!(scope_of("export function g() { let b; } eval('1');").0, ["b:let:value"]);
    let v = {
        let opts = ParseOptions { early_errors: false, ..ParseOptions::default() };
        prysmite::to_json(&parse_with("export function h(o) { with (o) { foo(); } bar(); }", &opts).unwrap())
    };
    let names: Vec<String> = analysis::resolve(&v).undeclared.into_keys().collect();
    assert_eq!(names, ["bar"]);
}

#[test]
fn resolve_lists_references() {
    let src = "const a = 1; a; export function f(a) { return a; }";
    let r = analysis::resolve(&json(src));
    let counts: Vec<(&str, usize)> = r.bindings.iter().map(|b| (b.kind, b.references.len())).collect();
    assert_eq!(counts, [("const", 1), ("function", 0), ("parameter", 1)]);
}

#[test]
fn language_server_navigates_within_a_file() {
    let uri = "file:///a.js";
    // The emoji takes two UTF-16 code units, which is what positions count.
    let text = "type T = number;\nfunction f(x: T): T {\n  '\u{1F600}'; return x;\n}\n/*\n */\nf(1);\n";
    let at = |id: u32, method: &str, line: u32, character: u32| {
        serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {
            "textDocument": { "uri": uri }, "position": { "line": line, "character": character },
            "context": { "includeDeclaration": true } } })
    };
    let (_, replies) = lsp_session(&[
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
        serde_json::json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen",
            "params": { "textDocument": { "uri": uri, "text": text } } }),
        at(2, "textDocument/definition", 2, 15),
        at(3, "textDocument/references", 0, 5),
        at(4, "textDocument/hover", 6, 0),
        at(5, "textDocument/hover", 2, 15),
        at(6, "textDocument/foldingRange", 0, 0),
        at(7, "textDocument/semanticTokens/full", 0, 0),
        at(8, "textDocument/definition", 0, 10),
        serde_json::json!({ "jsonrpc": "2.0", "id": 9, "method": "shutdown" }),
        serde_json::json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);
    let result = |id: u64| replies.iter().find(|r| r["id"] == id).unwrap()["result"].clone();
    assert_eq!(result(1)["capabilities"]["definitionProvider"], true);
    let start =
        |v: &Value| (v["range"]["start"]["line"].as_u64().unwrap(), v["range"]["start"]["character"].as_u64().unwrap());
    // `x` in `return x` jumps to the parameter.
    assert_eq!(start(&result(2)[0]), (1, 11));
    let uses: Vec<_> = result(3).as_array().unwrap().iter().map(start).collect();
    assert_eq!(uses, [(0, 5), (1, 14), (1, 18)]);
    assert!(result(4)["contents"]["value"].as_str().unwrap().contains("(function) function f(x: T): T"));
    assert!(result(5)["contents"]["value"].as_str().unwrap().contains("(parameter) x: T"));
    assert_eq!(result(6), serde_json::json!([{ "startLine": 1, "endLine": 2 }, { "startLine": 4, "endLine": 5 }]));
    let data: Vec<u64> = result(7)["data"].as_array().unwrap().iter().map(|n| n.as_u64().unwrap()).collect();
    // The first token is `T` on line 0, column 5, one unit long, a type.
    assert_eq!(data[..5], [0, 5, 1, 1, 0]);
    assert_eq!(data.len() % 5, 0);
    // Nothing is declared by `number`.
    assert_eq!(result(8), serde_json::json!([]));
}

fn lowered(src: &str) -> prysmite::lower::Lowered {
    let r = prysmite::lower::lower(src, &json(src), "in.js");
    assert_eq!(r.code.matches('\n').count(), src.matches('\n').count(), "lines must be kept: {}", r.code);
    if r.unsupported.is_empty() {
        let opts = ParseOptions { types: false, enums: false, components: false, ..ParseOptions::default() };
        parse_with(&r.code, &opts).unwrap_or_else(|e| panic!("{:?} is not plain JS: {}", r.code, e.message));
    }
    r
}

/// The output with runs of blanks collapsed, to compare shapes rather than layout.
fn squeezed(src: &str) -> String {
    let r = lowered(src);
    assert!(r.unsupported.is_empty(), "{:?}", r.unsupported);
    r.code.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn lower_hooks_components_and_enums() {
    assert_eq!(squeezed("export hook useA<T>(x: T): T { return x }"), "export function useA (x ) { return x }");
    assert_eq!(
        squeezed("component /* c ( */ A<T>(a: T, 'b-c' as d: string = 'x', e as {f}: O, ...g: G,) renders B {}"),
        "function /* c ( */ A ({a , 'b-c': d = 'x', e: {f} , ...g }) {}"
    );
    assert_eq!(squeezed("export default component A() {}"), "export default function A() {}");
    assert_eq!(squeezed("enum E {A, B}"), "const E = require('flow-enums-runtime').Mirrored(['A', 'B']);");
    assert_eq!(
        squeezed("export enum N {X = 1, Y = -2}"),
        "export const N = require('flow-enums-runtime')({X: 1, Y: -2});"
    );
    assert_eq!(
        squeezed("export default enum S of symbol {Q}"),
        "const S = require('flow-enums-runtime')({Q: Symbol('Q')}); export default S;"
    );
    assert_eq!(squeezed("enum E {'a b'}"), "const E = require('flow-enums-runtime').Mirrored(['a b']);");
    assert_eq!(squeezed("enum E {}"), "const E = require('flow-enums-runtime')({});");
    // Enums inside components lower too.
    assert!(squeezed("component A(x: number) { enum E {B} return E.B + x }").contains("Mirrored(['B'])"));
}

#[test]
fn lower_components_with_ref_and_destructured_rest() {
    assert_eq!(squeezed("component A(ref: R, a: number) {}"), "const A = React.forwardRef(function A({ a }, ref) {});");
    assert_eq!(
        squeezed("component A(a: number, ref: R,) {}"),
        "const A = React.forwardRef(function A({a ,}, ref) {});"
    );
    assert_eq!(squeezed("component A(ref: R) {}"), "const A = React.forwardRef(function A(_props, ref ) {});");
    assert_eq!(
        squeezed("export default component A(ref: R) {}"),
        "export default React.forwardRef(function A(_props, ref ) {});"
    );
    assert_eq!(squeezed("component A(...{b, c}: P) {}"), "function A( {b, c} ) {}");
    assert_eq!(
        squeezed("component A(x: number, ...{b}: P) { return b }"),
        "function A({x , ...$rest}) { const {b} = $rest; return b }"
    );
    assert_eq!(squeezed("component A(ref: R, ...{b}: P) {}"), "const A = React.forwardRef(function A( {b} , ref) {});");
}

#[test]
fn lower_match_expressions_and_statements() {
    let e = squeezed("const a = match (x) { 1 | 2 => 'a', {k: const v} if (v > 1) => v, _ => 0 };");
    assert!(e.starts_with("const a = (() => { const $m = x;"), "{e}");
    assert!(e.contains("if (($m === 1 || $m === 2)) { return ( 'a'); }"), "{e}");
    assert!(e.contains(
        "if (typeof $m === \"object\" && $m !== null && \"k\" in $m) { const v = $m.k; if (v > 1) { return ( v); } }"
    ));
    assert!(e.ends_with("})();"), "{e}");
    let s = squeezed("match (x) { [const a, ...const r] => { f(a, r); } _ => { g(); } }");
    assert!(s.starts_with("$match1: { const $m = x;"), "{s}");
    assert!(s.contains("Array.isArray($m) && $m.length >= 1"), "{s}");
    assert!(s.contains("const a = $m[0]; const r = $m.slice(1); { f(a, r); } break $match1; }"), "{s}");
    // Nested matches get their own labels and are lowered too.
    let n = squeezed("match (a) { _ => { match (b) { _ => {} } } }");
    assert!(n.contains("$match1:") && n.contains("$match2:"), "{n}");
}

#[test]
fn lower_records() {
    assert_eq!(
        squeezed("record R { a: number, b: string = 'x', static c: number = 1 }"),
        "class R {constructor(p) { this.a = p.a; this.b = p.b === undefined ? ('x') : p.b; Object.freeze(this); } static c = 1; }"
    );
    assert_eq!(squeezed("const r = R<T> {a: 1, ...o};"), "const r = new R ({a: 1, ...o});");
    // A default that still needs type erasure is reported rather than copied.
    let r = lowered("record R { a: number = (x: any) }");
    assert_eq!(r.unsupported.len(), 1, "{}", r.code);
}

#[test]
fn lower_writes_a_source_map() {
    let r = lowered("hook useA(x: number) {}\n");
    assert_eq!(r.source_map["version"], 3);
    assert_eq!(r.source_map["sources"][0], "in.js");
    // Starts at (0,0) -> (0,0); one generated line has segments.
    assert!(r.source_map["mappings"].as_str().unwrap().starts_with("AAAA,"));
}
