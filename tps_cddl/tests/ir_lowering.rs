/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The Phase 10.1 gate for the resolved IR.
//!
//! `CDDL_IR_DESIGN.md` §14 sets three conditions on the lowering phase: the
//! whole corpus lowers, the self-check passes after every pass, and the
//! serialize round trip is the identity. The middle one is enforced inside
//! `ir::lower` by a debug assertion between passes, so running these tests in
//! a debug build exercises it; this file covers the other two, over a corpus
//! wide enough that each construct in RFC 8610, RFC 9165, and RFC 9682 is
//! lowered at least once.
//!
//! Every case asserts the same three properties, because the point is that
//! they hold uniformly rather than for a hand-picked subset:
//!
//! * lowering is total — it returns a schema for any input that parses,
//!   recording problems as diagnostics rather than refusing;
//! * the schema satisfies its own invariants at [`Strictness::Lowered`],
//!   including that no lowering scaffolding survives;
//! * serializing and reading back yields the same schema, and the same bytes.

use std::path::{Path, PathBuf};

use tps_cddl::ir::{self, Schema, Strictness};
use tps_cddl::{Level, build_cddl, lex};

// ─── Harness ─────────────────────────────────────────────────────────────────

/// Lower `src` and check every invariant the phase gate names.
///
/// `label` identifies the case in a failure message; for the file corpus it is
/// the path, which is what makes a regression findable.
fn gate(label: &str, src: &str) -> Schema {
    let pairs = lex(src).unwrap_or_else(|e| panic!("{label}: lex failed: {e}"));
    let cddl = build_cddl(pairs).unwrap_or_else(|e| panic!("{label}: parse failed: {e}"));

    let lowered = ir::lower(&cddl);
    let violations = lowered.schema.validate(Strictness::Lowered);
    assert!(
        violations.is_empty(),
        "{label}: self-check failed:\n  {}",
        violations
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n  ")
    );

    let bytes = ir::to_bytes(&lowered.schema);
    let decoded = ir::from_bytes(&bytes).unwrap_or_else(|e| panic!("{label}: decode failed: {e}"));
    assert_eq!(
        lowered.schema, decoded,
        "{label}: round trip changed the schema"
    );
    assert_eq!(
        bytes,
        ir::to_bytes(&decoded),
        "{label}: encoding is not deterministic"
    );

    lowered.schema
}

/// Lower `src` and additionally require that lowering found nothing wrong.
///
/// Separate from [`gate`] because most of the corpus is well-formed and a new
/// spurious diagnostic is a regression worth catching, while a handful of
/// cases are *meant* to produce errors.
fn gate_clean(label: &str, src: &str) -> Schema {
    let pairs = lex(src).unwrap_or_else(|e| panic!("{label}: lex failed: {e}"));
    let cddl = build_cddl(pairs).unwrap_or_else(|e| panic!("{label}: parse failed: {e}"));
    let lowered = ir::lower(&cddl);
    let errors: Vec<_> = lowered
        .diagnostics
        .iter()
        .filter(|d| d.level == Level::Error)
        .collect();
    assert!(errors.is_empty(), "{label}: unexpected errors: {errors:#?}");
    gate(label, src)
}

// ─── RFC 8610 ────────────────────────────────────────────────────────────────

#[test]
fn rfc8610_type_and_group_choices_lower() {
    gate_clean("type choice", "a = int / tstr / bool");
    gate_clean("group choice", "a = [( 1, 2 ) // ( 3 )]");
    gate_clean("extended type", "a = int\na /= tstr\na /= bool");
    gate_clean(
        "extended group",
        "$$g //= (x: 1)\n$$g //= (y: 2)\na = {$$g}",
    );
}

#[test]
fn rfc8610_maps_and_arrays_lower() {
    gate_clean("struct", "a = {b: int, c: tstr}");
    gate_clean("optional", "a = {? b: int}");
    gate_clean("type key", "a = {* tstr => int}");
    gate_clean("cut", "a = {b: int, * tstr => any}");
    gate_clean("explicit cut", "a = {? \"b\" ^ => int, * tstr => any}");
    gate_clean("array", "a = [1*3 int]");
    gate_clean("nested", "a = [[int], {b: [tstr]}]");
}

#[test]
fn rfc8610_occurrence_applies_to_a_group_as_a_unit() {
    // RFC 8610 §3.2. The IR has to keep the sub-group nested rather than
    // flatten it, so this case is the one that would regress if a later pass
    // started flattening unconditionally.
    let schema = gate_clean("group occurrence", "a = [* (x: int, y: int)]");
    let has_nested_group = schema
        .nodes()
        .iter()
        .any(|n| matches!(n, ir::Node::Array(_)))
        && schema.choices().iter().any(|c| {
            c.entries
                .iter()
                .any(|e| matches!(e.body, ir::EntryBody::Group(_)) && e.occur.is_repeating())
        });
    assert!(
        has_nested_group,
        "a repeated sub-group must stay nested; flattening it changes the language"
    );
}

#[test]
fn rfc8610_ranges_and_values_lower() {
    gate_clean("inclusive", "a = 1..10");
    gate_clean("exclusive", "a = 1...10");
    gate_clean("negative", "a = -10..-1");
    gate_clean("float", "a = 0.0..1.0");
    gate_clean(
        "values",
        "a = 1 / -1 / 1.5 / \"t\" / 'b' / h'00ff' / b64'AAE='",
    );
    gate_clean("booleans", "a = true / false / null / undefined");
}

#[test]
fn rfc8610_control_operators_lower() {
    gate_clean("size", "a = bstr .size 16\nb = uint .size 1");
    gate_clean("bits", "a = uint .bits b\nb = &(r: 0, w: 1)");
    gate_clean("regexp", "a = tstr .regexp \"[a-z]+\"");
    gate_clean("cbor", "a = bstr .cbor b\nb = [int]");
    gate_clean("cborseq", "a = bstr .cborseq int");
    gate_clean("within", "a = b .within c\nb = int\nc = number");
    gate_clean("and", "a = int .and b\nb = 1..10");
    gate_clean(
        "comparisons",
        "a = uint .lt 10\nb = uint .le 10\nc = uint .gt 0\nd = uint .ge 0\ne = uint .eq 1\nf = uint .ne 1",
    );
    gate_clean("default", "a = {? b: int .default 0}");
}

#[test]
fn rfc8610_generics_lower_by_monomorphization() {
    let schema = gate_clean(
        "generic",
        "messages = message<\"reboot\", \"now\">\nmessage<t, v> = {type: 2, value: t, extra: v}",
    );
    // RFC 8610 §3.10 defines generics by substitution, so the instantiation
    // must exist as its own rule rather than as a parameterized reference.
    let instantiated = schema
        .rules()
        .filter(|(_, r)| matches!(r.origin, ir::Origin::Instantiated(_)))
        .count();
    assert_eq!(instantiated, 1, "one instantiation was expected");
    gate_clean("nested generic", "a = p<q<int>>\np<t> = [t]\nq<t> = {v: t}");
    gate_clean(
        "shared generic",
        "a = [p<int>, p<int>, p<tstr>]\np<t> = [t]",
    );
}

#[test]
fn the_entry_point_is_the_first_rule_that_can_be_matched() {
    // RFC 8610 §3.1 nominates "the first rule" without saying what happens
    // when it is a generic template, which has no instances. Lowering skips
    // templates, so the root is always something a consumer can match.
    let plain = gate_clean("first rule", "a = int\nb = tstr");
    assert_eq!(plain.root(), plain.lookup("a"));

    let template_first = gate_clean("template first", "p<t> = [t]\nb = p<int>");
    assert_eq!(
        template_first.root(),
        template_first.lookup("b"),
        "a template cannot be the entry point, so the next rule is"
    );

    // Nothing matchable at all is the same answer as an empty document.
    let only_templates = gate_clean("only templates", "p<t> = [t]\nq<t> = {v: t}");
    assert!(only_templates.root().is_none());
}

#[test]
fn rfc8610_unwrap_and_enumeration_lower() {
    // §3.7's `~` is two-valued, so both results have to lower cleanly: a group
    // to splice, and the type inside a tag. The tag cases are the ones that
    // used to be reported as errors on valid CDDL, because lowering committed
    // to the group reading on syntax; `a = {1 => ~time}` is the shape
    // `draft-ietf-rats-epoch-markers` writes, resolved through the prelude.
    gate_clean("unwrap array", "a = [~b]\nb = [c: int, d: int]");
    gate_clean("unwrap map", "a = {~b}\nb = {c: int}");
    gate_clean("unwrap generic", "a = [~p<int>]\np<t> = [v: t]");
    gate_clean("unwrap tag", "a = ~b\nb = #6.1(int)");
    gate_clean("unwrap tag as a map value", "a = {1 => ~time}");
    gate_clean("unwrap tag as an array element", "a = [~b]\nb = #6.1(int)");
    gate_clean("unwrap through an alias", "a = ~b\nb = c\nc = #6.1(int)");
    gate_clean(
        "unwrap of an unwrap",
        "a = ~b\nb = ~c\nc = #6.1(#6.2(bstr))",
    );
    gate_clean("enum group", "a = &b\nb = (c: 1, d: 2)");
    gate_clean("enum inline", "a = &(c: 1, d: 2)");
}

#[test]
fn rfc8610_sockets_lower_even_when_unplugged() {
    // RFC 8610 §3.9: an unplugged socket is legal and matches nothing. The
    // reference still has to resolve, or every consumer needs a special case.
    let schema = gate("unplugged type socket", "a = $undefined-socket");
    assert!(
        schema.lookup("$undefined-socket").is_some(),
        "an unplugged socket must still be a rule"
    );
    gate("unplugged group socket", "a = {$$undefined-socket}");
    gate_clean(
        "plugged socket",
        "tcp-header = {$$tcp-option}\n$$tcp-option //= (sack: [+(left: uint, right: uint)])",
    );
}

#[test]
fn rfc8610_major_type_syntax_lowers() {
    gate_clean("bare", "a = #");
    gate_clean(
        "major only",
        "a = #0\nb = #1\nc = #2\nd = #3\ne = #4\nf = #5\ng = #7",
    );
    gate_clean("with ai", "a = #7.25\nb = #7.26\nc = #7.27\nd = #1.2");
    gate_clean("tag", "a = #6.32(tstr)\nb = #6(any)");
}

#[test]
fn rfc8610_the_whole_prelude_lowers() {
    // Appendix D is ordinary CDDL written in terms of major types, so lowering
    // it exercises the same paths as a user document rather than a table of
    // built-in names. An empty source still pulls the prelude in.
    let schema = gate_clean("prelude", "");
    for name in [
        "uint",
        "nint",
        "int",
        "bstr",
        "bytes",
        "tstr",
        "text",
        "any",
        "bool",
        "nil",
        "null",
        "number",
        "float",
        "float16",
        "float32",
        "float64",
        "biguint",
        "bignint",
        "bigint",
        "integer",
        "unsigned",
        "decfrac",
        "bigfloat",
        "tdate",
        "time",
        "eb64url",
        "eb64legacy",
        "eb16",
        "encoded-cbor",
        "uri",
        "b64url",
        "b64legacy",
        "regexp",
        "mime-message",
        "cbor-any",
        "undefined",
    ] {
        assert!(
            schema.lookup(name).is_some(),
            "prelude name `{name}` must be present after lowering"
        );
    }
}

#[test]
fn rfc8610_biguint_lowers_structurally_not_as_an_integer() {
    // `biguint = #6.2(bstr)`. Lowering the prelude as CDDL is what keeps this
    // honest: a hardcoded table of predefined names has to decide what
    // `biguint` "is", and the existing generator backend answers `i64`, which
    // silently truncates. Here the answer comes from the prelude text.
    let schema = gate_clean("biguint", "a = biguint");
    let rule = schema.lookup("biguint").expect("biguint is in the prelude");
    let ir::RuleBody::Type(body) = schema.rule(rule).expect("rule exists").body else {
        panic!("biguint is a type rule");
    };
    let (_, node) = schema.resolve(body).expect("body resolves");
    assert!(
        matches!(node, ir::Node::Tag { .. }),
        "biguint must lower to a tagged byte string, not an integer; got {node:?}"
    );
}

#[test]
fn rfc8610_recursive_rules_lower_without_expanding() {
    // RFC 8610 §3.1's own example. Lowering must not inline through the
    // recursion, and the recursion has to be recorded so later passes know
    // not to.
    let schema = gate_clean("tree", "tree = [any, * tree]");
    let id = schema.lookup("tree").expect("rule defined");
    assert!(
        schema.facts().is_recursive(id),
        "a self-referential rule must be marked recursive"
    );
    let mutual = gate_clean("mutual", "a = [b]\nb = [a]");
    let (x, y) = (
        mutual.lookup("a").expect("defined"),
        mutual.lookup("b").expect("defined"),
    );
    assert_eq!(
        mutual.facts().component_of(x),
        mutual.facts().component_of(y),
        "mutually recursive rules belong to one component"
    );
}

#[test]
fn rfc8610_appendix_h_examples_lower() {
    gate_clean(
        "reputon",
        r#"
        reputation-object = {
          reputation-context,
          reputon-list
        }
        reputation-context = ( application: text )
        reputon-list = ( reputons: reputon-array )
        reputon-array = [* reputon]
        reputon = {
          rater-value, assertion-value, rated-value, rating-value,
          ? conf-value, ? normal-value, ? sample-value, ? gen-value, ? expire-value,
          * ext-value
        }
        rater-value = ( rater: text )
        assertion-value = ( assertion: text )
        rated-value = ( rated: text )
        rating-value = ( rating: float16 )
        conf-value = ( confidence: float16 )
        normal-value = ( normal-rating: float16 )
        sample-value = ( sample-size: uint )
        gen-value = ( generated: uint )
        expire-value = ( expires: uint )
        ext-value = ( text => any )
        "#,
    );
    gate_clean(
        "tagged union",
        r#"
        my-ast = tagged-pair / tagged-int
        tagged-pair = #6.1234([a: int, b: int])
        tagged-int = #6.1235(int)
        "#,
    );
}

// ─── RFC 9165 ────────────────────────────────────────────────────────────────

#[test]
fn rfc9165_control_operators_lower() {
    gate_clean("plus", "a = 1 .plus 2");
    gate_clean("cat", "a = \"x\" .cat \"y\"");
    gate_clean("det", "a = tstr .det \"x\"");
    gate_clean("abnf", "a = tstr .abnf \"1*DIGIT\"");
    gate_clean("abnfb", "a = bstr .abnfb \"1*OCTET\"");
    gate_clean("feature", "a = tstr .feature \"experimental\"");
    gate_clean("feature array", "a = tstr .feature [\"name\", \"detail\"]");
}

#[test]
fn rfc9165_non_literal_head_numbers_lower() {
    // A tag number given by a type rather than a literal. The IR keeps it as a
    // dynamic head selector; what a decoder can do with one is design question
    // S5.
    gate_clean("dynamic tag", "a = #6.<my-tag>(tstr)\nmy-tag = 1234");
}

// ─── RFC 9682 ────────────────────────────────────────────────────────────────

#[test]
fn rfc9682_empty_data_model_lowers() {
    // RFC 9682 §3.1 permits a document with no rules. Lowering still produces
    // a usable schema — the prelude — with no entry point.
    let schema = gate_clean("empty", "");
    assert!(
        schema.root().is_none(),
        "a document with no rules nominates no entry point"
    );
    assert!(schema.rule_count() > 0, "the prelude is still present");
}

#[test]
fn rfc9682_string_literal_corrections_lower() {
    gate_clean("hex pairs", "a = h'00 11 22'");
    gate_clean("empty strings", "a = \"\" / '' / h''");
}

// ─── Degenerate input ────────────────────────────────────────────────────────

#[test]
fn malformed_schemas_still_lower_to_something_checkable() {
    // Lowering is total: a document with semantic errors must still yield a
    // schema that satisfies its own invariants, because the tooling that
    // reports those errors needs something to report against. An undefined
    // name becomes an unplugged socket, which matches nothing — narrowing the
    // language rather than widening it.
    for (label, src) in [
        ("undefined name", "a = [undefined-thing]"),
        ("undefined group", "a = {undefined-group}"),
        ("type used as group", "a = {b}\nb = int"),
        ("group used as type", "a = b\nb = (c: int)"),
        ("unwrap of a scalar", "a = [~b]\nb = int"),
        // §3.7 names three targets — a map, an array and a tag — and says what
        // one layer of each is. A choice of two tags is not one of them, so it
        // is diagnosed rather than guessed at; `draft-jod-cbor-codegen` Q11
        // records the question. `~` of an array in a *type* position is the
        // other diagnosed case: the result is a group and there is no enclosing
        // container to splice it into.
        (
            "unwrap of a type choice",
            "a = ~b\nb = #6.1(int) / #6.2(bstr)",
        ),
        (
            "unwrap of an array in a type position",
            "a = ~b\nb = [int, int]",
        ),
        ("wrong generic arity", "a = p<int, tstr>\np<t> = [t]"),
        ("cyclic alias", "a = b\nb = a"),
        ("unsatisfiable occurrence", "a = [3*2 int]"),
        ("empty choice arms", "a = [* b]\nb = $nothing"),
    ] {
        gate(label, src);
    }
}

#[test]
fn deeply_nested_and_wide_schemas_lower() {
    // `lexer::MAX_LEX_NESTING_DEPTH` caps bracket nesting at 12 to keep `pest`
    // off a stack overflow, so the frontend, not the IR, sets the depth a
    // schema can reach. Testing past the cap would test the lexer's rejection
    // path; this stays one below it, which is the deepest input lowering can
    // ever be handed.
    let deep = format!("a = {}int{}", "[".repeat(11), "]".repeat(11));
    gate_clean("deep nesting", &deep);

    let mut chain = String::new();
    for i in 0..500 {
        chain.push_str(&format!("r{i} = [r{}]\n", i + 1));
    }
    chain.push_str("r500 = int\n");
    gate_clean("long reference chain", &chain);

    let wide: String = std::iter::once("a = [".to_owned())
        .chain((0..500).map(|i| format!("f{i}: int, ")))
        .chain(std::iter::once("]".to_owned()))
        .collect();
    gate_clean("wide group", &wide);
}

#[test]
fn a_recursive_generic_is_bounded_rather_than_expanding_forever() {
    // `a<t> = [a<[t]>]` has no finite expansion: each round wraps the argument
    // in one more array. RFC 8610 says nothing about this, so lowering imposes
    // a budget and reports reaching it. The requirement here is only that it
    // terminates and produces a checkable schema — which rule the language
    // should adopt is design question S8.
    let schema = gate("recursive generic", "a<t> = [a<[t]>]\nb = a<int>");
    assert!(
        schema.rule_count() > 0,
        "lowering must still produce a schema"
    );
}

#[test]
fn a_generic_instantiated_through_another_generic_lowers() {
    // Corpus finding F2. A template whose body instantiates another template
    // with its own parameter is the shape eight RFC and draft blocks use, and
    // L4 used to monomorphize the inner instantiation where it stood — giving a
    // rule that declares no parameters but whose body still holds
    // `Node::Param`, which the self-check correctly rejects. The inner
    // instantiation has to wait for substitution to supply a real argument.
    let schema = gate_clean(
        "generic through generic",
        "a = JC<1>\nJC<C> = CO<C>\nCO<Y> = Y",
    );
    let root = schema.root().expect("`a` is the entry point");
    let outcome =
        tps_cddl::ir::interp::check_rule(&schema, root, &[0x01]).expect("the root is matchable");
    assert!(
        outcome.matched && outcome.is_exact(),
        "`a = JC<1>` must still match 1 exactly: {outcome:?}"
    );
    let outcome =
        tps_cddl::ir::interp::check_rule(&schema, root, &[0x02]).expect("the root is matchable");
    assert!(
        !outcome.matched,
        "the argument must reach `CO`'s parameter, so 2 must not match"
    );

    // The template need not be instantiated at all for the old defect to fire:
    // the arena scan reached the `Inst` nodes regardless of reachability.
    gate_clean(
        "uninstantiated template",
        "a = int\nJC<J,C> = JO<J> / CO<C>\nJO<X> = X\nCO<Y> = Y",
    );

    // Concrete arguments inside a template body are still monomorphized where
    // they stand, which is what has to keep working: nothing later would
    // substitute into them.
    gate_clean(
        "concrete argument in a template",
        "a = JC<tstr>\nJC<C> = [C, CO<int>]\nCO<Y> = [Y]",
    );

    // A parameter reached through a structure, rather than passed bare.
    gate_clean(
        "parameter inside an argument",
        "a = JC<1>\nJC<C> = CO<[C]>\nCO<Y> = Y",
    );
}

// ─── File corpus ─────────────────────────────────────────────────────────────

/// Every `.cddl` file shipped with this crate.
fn corpus_files() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "cddl") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .as_path(),
        &mut out,
    );
    out.sort();
    out
}

#[test]
fn every_shipped_cddl_file_lowers() {
    let files = corpus_files();
    assert!(
        files.len() > 20,
        "the corpus should not have shrunk to {} files",
        files.len()
    );
    let mut lowered = 0usize;
    let mut unparseable = Vec::new();
    for path in &files {
        let src = std::fs::read_to_string(path).expect("fixture is readable");
        let label = path
            .strip_prefix(env!("CARGO_MANIFEST_DIR"))
            .unwrap_or(path)
            .display()
            .to_string();
        // A fixture that deliberately fails to parse has nothing to lower;
        // those are the parser's own test cases, not this phase's.
        match lex(&src).and_then(build_cddl) {
            Ok(_) => {
                gate(&label, &src);
                lowered += 1;
            }
            Err(_) => unparseable.push(label),
        }
    }
    assert!(
        lowered + unparseable.len() == files.len(),
        "every file must be accounted for"
    );
    assert!(
        lowered >= files.len() - 4,
        "only the deliberately malformed fixtures should fail to parse, but these did: {unparseable:#?}"
    );
}
