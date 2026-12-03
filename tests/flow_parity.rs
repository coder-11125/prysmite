//! Behaviour checked against Flow's own parser (see `tools/conformance/oracle`): optional-call
//! quirks, the `oxc_type_feature_parser_rules` mode, native output flavor, comment interning and
//! the real-world fixes found by running Flow-heavy code (React Native, Metro).

use prysmite::{comments::intern_comments, parse, parse_with, to_json, to_native_flavor, ParseOptions};
use serde_json::Value;

fn json(src: &str) -> Value {
    to_json(&parse(src).unwrap_or_else(|e| panic!("{src:?}: {}", e.message)))
}

fn oxc(src: &str) -> Result<(), String> {
    let opts = ParseOptions { oxc_type_rules: true, ..ParseOptions::default() };
    parse_with(src, &opts).map(|_| ()).map_err(|e| e.message)
}

fn ty(v: &Value) -> &str {
    v["type"].as_str().unwrap_or("")
}

#[test]
fn optional_type_arguments_without_a_call() {
    // Flow drops the `?.` and reads `o.m < T > e`.
    let e = &json("o.m?.<T>e;")["body"][0]["expression"];
    assert_eq!(ty(e), "BinaryExpression");
    assert_eq!(e["operator"], ">");
    assert_eq!(e["left"]["operator"], "<");
    // With a call it is still an optional call.
    let e = &json("o.m?.<T>(e);")["body"][0]["expression"];
    assert_eq!(ty(e), "ChainExpression");
    // A template after the type arguments is a tagged template, with no chain.
    let e = &json("a?.<T>`x`;")["body"][0]["expression"];
    assert_eq!(ty(e), "TaggedTemplateExpression");
    // After an optional chain the chain itself becomes the tag.
    let e = &json("a?.b<T>`x`;")["body"][0]["expression"];
    assert_eq!(ty(&e["tag"]), "ChainExpression");
}

#[test]
fn oxc_type_rules() {
    for (src, msg) in [
        ("type A = (string) => void;", "Missing a name on this function type parameter"),
        ("type A = string | () => void;", "Function type notation must be parenthesized when used in a union type."),
        (
            "type A = string & new () => void;",
            "Constructor type notation must be parenthesized when used in an intersection type.",
        ),
        ("type A = keyof () => void;", "as the operand of a type operator"),
        ("type A = {[string]: number};", "Missing a name on this indexer key"),
        ("type A = {set a(x?: string)};", "A setter cannot have an optional parameter."),
        ("declare class C { a: string, b: number }", "Unexpected `,` between class members"),
        ("type A = {[K in keyof O]: T,};", "Unexpected `,` after a mapped type"),
    ] {
        let e = oxc(src).expect_err(src);
        assert!(e.contains(msg), "{src}: {e}");
        assert!(parse(src).is_ok(), "{src} is plain Flow");
    }
    // Accepted: named parameters, parenthesized function types, line-break separators.
    for src in [
        "type A = (x: string) => void;",
        "type A = string | (() => void);",
        "type A = ?() => void;",
        "type A = {a: string\n b: number};",
        "interface I { a: B\n <T>(x: T): void }",
        "type C = D extends E ? F : G;",
    ] {
        oxc(src).unwrap_or_else(|e| panic!("{src}: {e}"));
    }
    // `extends` and `<` on a new line end the type under the oxc rules.
    assert!(oxc("type H = Array<J\n extends K ? L : M>;").is_err());
}

#[test]
fn native_flavor_drops_babel_extras() {
    let mut v = json("x = 1; export { a as b }; type T = 1n");
    assert_eq!(v["body"][0]["expression"]["right"]["literalType"], "numeric");
    to_native_flavor(&mut v);
    assert!(v["body"][0]["expression"]["right"].get("literalType").is_none());
}

#[test]
fn comment_interning() {
    let src = "/* a */ 1 /* b */ + /* c */ 2 /* d */;\nfoo(/* e */);\n";
    let mut v = json(src);
    intern_comments(&mut v, src);
    let bin = &v["body"][0]["expression"];
    let text = |c: &Value| c["value"].as_str().unwrap().trim().to_string();
    let names = |x: &Value| x.as_array().map(|a| a.iter().map(text).collect::<Vec<_>>()).unwrap_or_default();
    assert_eq!(names(&bin["left"]["leadingComments"]), ["a"]);
    assert_eq!(names(&bin["left"]["trailingComments"]), ["b"]);
    assert_eq!(names(&bin["right"]["leadingComments"]), ["c"]);
    assert_eq!(names(&bin["right"]["trailingComments"]), ["d"]);
    // A comment inside empty arguments trails the call.
    assert_eq!(names(&v["body"][1]["expression"]["trailingComments"]), ["e"]);
    // Every comment is still listed on the program.
    assert_eq!(v["comments"].as_array().unwrap().len(), 5);
}

#[test]
fn comment_interning_statement_headers_and_calls() {
    // Each expectation was checked against Flow's own parser (the `comment_interning` fixtures).
    let attach = |src: &str| {
        let mut v = json(src);
        intern_comments(&mut v, src);
        v
    };
    let text = |c: &Value| c["value"].as_str().unwrap().trim().to_string();
    let names = |x: &Value| x.as_array().map(|a| a.iter().map(text).collect::<Vec<_>>()).unwrap_or_default();

    // Between a statement's keyword and `(` the statement takes the comment; after `)` the body does.
    let v = attach("while /* kw */ (/* t */ true /* e */) /* body */ {}");
    let w = &v["body"][0];
    assert_eq!(names(&w["leadingComments"]), ["kw"]);
    assert_eq!(names(&w["body"]["leadingComments"]), ["body"]);
    assert_eq!(names(&w["test"]["leadingComments"]), ["t"]);
    assert_eq!(names(&w["test"]["trailingComments"]), ["e"]);

    // Between the callee and the argument list the call takes the comment.
    let v = attach("f /* args */ (1);");
    assert_eq!(names(&v["body"][0]["expression"]["leadingComments"]), ["args"]);

    // A parenthesised expression statement's trailing comment goes to the expression.
    let v = attach("(x = 1) /* t */\nx;");
    assert_eq!(names(&v["body"][0]["expression"]["trailingComments"]), ["t"]);
    assert!(v["body"][0].get("trailingComments").is_none());

    // A record property's comment is kept on its key too.
    let v = attach("record R {\n  /* p */\n  a: string,\n}");
    let prop = &v["body"][0]["body"]["elements"][0];
    assert_eq!(names(&prop["leadingComments"]), ["p"]);
    assert_eq!(names(&prop["key"]["leadingComments"]), ["p"]);

    // A shebang does not stop the docblock from belonging to the program.
    let v = attach("#!/usr/bin/env node\n/** @flow */\n'use strict';");
    assert_eq!(names(&v["leadingComments"]), ["* @flow"]);
}

#[test]
fn real_world_regressions() {
    // Combining marks and other ID_Continue characters.
    json("x = { भारतम्: 1 };");
    // A union beginning with `|` as the argument of an object type spread.
    json("type T = { a: 1, ...\n | A\n | B };");
    // Radix literals past 64 bits.
    let v = json("x = 0x10000000000000000; y = 0x0;");
    assert_eq!(v["body"][0]["expression"]["right"]["value"], 1.8446744073709552e19);
    assert_eq!(v["body"][1]["expression"]["right"]["value"], 0.0);
}

#[test]
fn flow_style_error_messages() {
    let m = |s: &str| parse(s).unwrap_err().message;
    assert_eq!(m("a b"), "Unexpected identifier, expected the end of an expression statement (`;`)");
    assert_eq!(m("f(1 2)"), "Unexpected number, expected the token `,`");
    assert_eq!(m("type T = ;"), "Unexpected token `;`, expected a type");
    assert_eq!(m("foo("), "Unexpected end of input, expected the token `)`");
    assert_eq!(m("foo(a"), "Unexpected end of input, expected the token `,`");
    assert_eq!(m("break;"), "Illegal break statement.");
}

#[test]
fn match_and_records_can_be_switched_off() {
    // Each expectation was checked against flow-parser 0.342 with the two `enable*` switches off.
    let off = ParseOptions { pattern_matching: false, records: false, ..ParseOptions::default() };
    for src in [
        "match (x) { 1 => 2 };",
        "const a = match (x) { 1 => 2 };",
        "match (x) { 1 => {} }",
        "record R { a: number }",
        "record R<T> implements I { a: T }",
        "export record R {}",
        "export default record R {}",
        "const r = R {a: 1};",
        "record\nR {}",
        "record of {}",
        "if (a) record R {}",
        "label: record R {}",
        "x = a.b {a:1}",
    ] {
        assert!(parse_with(src, &off).is_err(), "{src} should be rejected");
    }
    for src in ["match(x);", "match (x)\n{ a }", "match: for (;;) {}", "const r = R<T> {a: 1};", "var match, record;"] {
        parse_with(src, &off).unwrap_or_else(|e| panic!("{src}: {}", e.message));
    }
    // The switches are independent.
    let no_match = ParseOptions { pattern_matching: false, ..ParseOptions::default() };
    parse_with("record R {}", &no_match).unwrap();
    let no_records = ParseOptions { records: false, ..ParseOptions::default() };
    parse_with("match (x) { 1 => {} }", &no_records).unwrap();
}

#[test]
fn first_errors_match_flow() {
    // Message and zero-based column of the first error, as flow-parser 0.342 reports them.
    for (src, column, message) in [
        ("var enum = 1;", 4, "Unexpected reserved word"),
        ("function this() {}", 9, "Unexpected token `this`, expected an identifier"),
        ("x = \"abc", 5, "Unexpected token ILLEGAL"),
        ("x = 3abc", 4, "Unexpected token ILLEGAL"),
        ("x = 1__2", 5, "Unexpected identifier, expected the end of an expression statement (`;`)"),
        ("var y = 1_;", 9, "Unexpected identifier, expected the token `;`"),
        ("if (a) {", 8, "Unexpected end of input, expected the token `}`"),
        ("x = [1", 6, "Unexpected end of input, expected the token `,`"),
        ("import {a", 9, "Unexpected end of input, expected the token `}`"),
        ("x = `a${1", 9, "Unexpected end of input, expected a template literal part"),
        (
            "a ?? b || c",
            7,
            "Unexpected token `||`. Parentheses are required to combine `??` with `&&` or `||` expressions.",
        ),
        (
            "a || b ?? c",
            7,
            "Unexpected token `??`. Parentheses are required to combine `??` with `&&` or `||` expressions.",
        ),
        ("match () {}", 6, "`match` argument must not be empty"),
        ("import x from;", 13, "Unexpected token `;`, expected a string"),
        ("import source x from \"y\";", 7, "The `source` import phase is not supported."),
    ] {
        let e = parse(src).expect_err(src);
        assert_eq!((e.line_col(src).1 - 1, e.message.as_str()), (column, message), "{src}");
    }
    // The new checks must not reject valid code.
    for src in [
        "match();",
        "match(...a);",
        "match()\n{}",
        "import source from \"m\";",
        "import source, { x } from \"m\";",
        "import defer * as ns from \"m\";",
        "import defer from \"m\";",
        "import from from \"m\";",
        "x = 1_000 + 0x1_F;",
    ] {
        parse(src).unwrap_or_else(|e| panic!("{src}: {}", e.message));
    }
}

#[test]
fn first_errors_in_types_and_jsx_match_flow() {
    for (src, column, message) in [
        ("type T = [foo string]", 14, "Unexpected token `string`, expected the token `,`"),
        ("type T<U V> = number", 9, "Unexpected identifier, expected the token `,`"),
        ("type T<()> = number", 7, "Unexpected token `(`, expected the token `>`"),
        ("type T = {a: number b: number}", 20, "Unexpected identifier, expected the token `,`"),
        (
            "type T = {a: string}.a;",
            20,
            "Invalid indexed access. Indexed access uses bracket notation. Use the format `T[K]`.",
        ),
        ("x = <a></>", 7, "Expected corresponding JSX closing tag for a"),
        ("x = <a><b></a>", 8, "JSX element b has no corresponding closing tag."),
        ("let a!;", 5, "Declarations with definite assignment assertions must also have type annotations."),
        (
            "((this: string) => {});",
            2,
            "Arrow functions cannot have a `this` parameter; arrow functions automatically bind `this` when declared.",
        ),
        ("function* g() { (x = yield) => 1 }", 21, "Yield expression not allowed in formal parameter"),
        (
            "component A(a: T): R {}",
            17,
            "Components use `renders` instead of `:` to annotate the render type of a component.",
        ),
    ] {
        let e = parse(src).expect_err(src);
        assert_eq!((e.line_col(src).1 - 1, e.message.as_str()), (column, message), "{src}");
    }
    // Close to each rule, but valid.
    for src in [
        "type T = [foo?: string, +bar: number, readonly string[]]",
        "type T<U, V = U> = V",
        "x = <a><b></b></a>; y = a < b; z = <a/>;",
        "let a!: number;",
        "class A { a!: number }",
        "type F = (this: T) => void",
        "(x = a) => x; async (x = 1) => await x;",
        "for (var x in o) {}",
    ] {
        parse(src).unwrap_or_else(|e| panic!("{src}: {}", e.message));
    }
}
