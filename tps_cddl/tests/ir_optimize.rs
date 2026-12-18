/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The Phase 3 gate: optimization must not change a verdict.
//!
//! `CDDL_IR_DESIGN.md` §14 sets the condition as "interpreter verdicts
//! unchanged from Phase 2 with every pass enabled and with each individually
//! disabled (pass-isolation testing)". This file is that check, run against
//! exactly the corpus the Phase 2 differential gate uses — the same `Case` list
//! and the same inputs, shared through `tests/corpus`, so a construct added for
//! one gate strengthens both.
//!
//! # "Unchanged" means unchanged where Phase 2 decided
//!
//! `ir::interp` reports an [`Outcome`](tps_cddl::ir::interp::Outcome) that is
//! either a decision or an upper bound; `is_exact` is the difference. The
//! optimizer is allowed to *improve* a bound, and O1 does so by design: a
//! `.plus` the interpreter could not evaluate carries a caveat before folding
//! and is an ordinary literal after. So the comparison skips pairs where the
//! unoptimized verdict was not exact, and requires the optimized verdict to be
//! exact and equal everywhere it was. Nothing is lost by the skip — those pairs
//! are already outside what Phase 2 established.
//!
//! The converse direction is the one that would be a bug and is checked: a pair
//! Phase 2 decided must still be decided, and decided the same way. An
//! optimization that turned a decision back into a bound would be hiding a
//! rewrite it could not justify.
//!
//! # Why each pass is run alone as well as all together
//!
//! A pass-set that is sound as a whole can be made of one pass that breaks a
//! schema and another that happens to repair it. Running each pass alone finds
//! that; running the set with one pass removed finds the opposite failure,
//! where a pass is only sound because an earlier one normalized its input.
//! Both halves are cheap, so both are here.

use tps_cddl::feature_manifest::FeatureManifest;
use tps_cddl::ir::interp::{self, MatchPolicy, Outcome};
use tps_cddl::ir::{
    self, CtlOp, EntryBody, Node, OptOptions, OptStats, Presence, Repeat, RuleBody, Schema,
};
use tps_cddl::{build_cddl, lex};

mod corpus;

use corpus::{INPUTS, SCHEMAS, hex};

// ─── Harness ─────────────────────────────────────────────────────────────────

/// Lower `src`, returning the schema and the handle of `root`.
fn lower(src: &str, root: &str) -> (Schema, ir::RuleId) {
    let cddl = build_cddl(lex(src).unwrap_or_else(|e| panic!("{src}: lex: {e}")))
        .unwrap_or_else(|e| panic!("{src}: parse: {e}"));
    let schema = ir::lower(&cddl).schema;
    let rule = schema
        .lookup(root)
        .unwrap_or_else(|| panic!("{src}: no rule named `{root}`"));
    (schema, rule)
}

/// Lower `src` with every optimization on, returning the schema, the root, and
/// what the passes did.
fn lower_and_optimize(src: &str, root: &str) -> (Schema, ir::RuleId, OptStats) {
    let (mut schema, rule) = lower(src, root);
    let stats = ir::optimize(&mut schema, &OptOptions::default()).stats;
    (schema, rule, stats)
}

fn verdict(schema: &Schema, rule: ir::RuleId, cbor: &[u8], policy: MatchPolicy) -> Outcome {
    interp::check_rule_with(schema, rule, cbor, policy)
        .unwrap_or_else(|e| panic!("interp refused a corpus input: {e}"))
}

/// Run the gate over the whole corpus with `options`, under `policy`.
///
/// Returns the number of pairs actually compared, so the caller can assert the
/// gate measured something rather than skipping its way to a pass.
fn gate(options: &OptOptions, policy: MatchPolicy, label: &str) -> usize {
    let mut compared = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for case in SCHEMAS {
        let (base, rule) = lower(case.src, case.root);
        // `Schema` is `Clone`, so the baseline and the optimized schema are the
        // same lowering — a second `lower` call would be comparing two
        // schemas that are only *supposed* to be identical.
        let mut opt = base.clone();
        ir::optimize(&mut opt, options);

        for (name, bytes) in INPUTS {
            let cbor = hex(bytes);
            let before = verdict(&base, rule, &cbor, policy);
            if !before.is_exact() {
                continue;
            }
            let after = verdict(&opt, rule, &cbor, policy);
            compared += 1;
            if !after.is_exact() {
                failures.push(format!(
                    "{label}: {} / {name}: was decided {}, now carries caveats {:?}",
                    case.src, before.matched, after.caveats
                ));
            } else if after.matched != before.matched {
                failures.push(format!(
                    "{label}: {} / {name}: was {}, now {}",
                    case.src, before.matched, after.matched
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} verdict change(s) under {label}:\n{}",
        failures.len(),
        failures.join("\n")
    );
    compared
}

/// Every single-flag configuration, and every all-but-one configuration.
///
/// The names are the ones that appear in a failure message, so they say which
/// flag was the odd one out rather than which index it had.
fn isolations() -> Vec<(String, OptOptions)> {
    type Flag = (&'static str, fn(&mut OptOptions, bool));
    const FLAGS: &[Flag] = &[
        ("fold_constants", |o, v| o.fold_constants = v),
        ("flatten_choices", |o, v| o.flatten_choices = v),
        ("eliminate_dead", |o, v| o.eliminate_dead = v),
        ("inline", |o, v| o.inline = v),
        ("hash_cons", |o, v| o.hash_cons = v),
        ("plan_layout", |o, v| o.plan_layout = v),
    ];
    let mut out = Vec::with_capacity(FLAGS.len() * 2);
    for (name, set) in FLAGS {
        let mut only = OptOptions::none();
        set(&mut only, true);
        out.push((format!("only {name}"), only));

        let mut without = OptOptions::default();
        set(&mut without, false);
        out.push((format!("without {name}"), without));
    }
    out
}

// ─── The gate ────────────────────────────────────────────────────────────────

#[test]
fn optimization_preserves_every_decided_verdict() {
    for policy in MatchPolicy::ALL {
        let label = format!("{policy:?}");
        let compared = gate(&OptOptions::default(), policy, &label);
        assert!(
            compared > 4000,
            "{label}: only {compared} pairs were decided before optimizing, \
             which is too few for this to be measuring anything"
        );
    }
}

#[test]
fn each_pass_in_isolation_preserves_every_decided_verdict() {
    // One policy rather than all four. The axis this test varies is the pass
    // set, and `optimization_preserves_every_decided_verdict` already varies
    // the policy with every pass on; crossing the two would multiply the
    // runtime by four to re-check the same rewrites against readings that
    // differ only in how an occurrence or a map is searched.
    for (label, options) in isolations() {
        gate(&options, MatchPolicy::RFC, &label);
    }
}

// ─── What the optimizer buys ─────────────────────────────────────────────────

/// Report what the passes achieve on the corpus.
///
/// The counterpart of `ir_differential.rs`'s `policy_disagreements_are_measured`:
/// a number that only means something when it is printed. Run with
/// `cargo test --test ir_optimize -- --nocapture reachable_nodes` to see it.
///
/// Reachable nodes rather than `node_count`, because the passes redirect
/// handles rather than compacting the arenas — nothing is freed until a
/// serialize/deserialize round trip, and the arena length would therefore
/// report no progress at all.
#[test]
fn reachable_nodes_fall_across_the_whole_corpus() {
    let mut before_total = 0usize;
    let mut after_total = 0usize;
    let mut worst: Option<(&str, usize, usize)> = None;

    for case in SCHEMAS {
        let (base, rule) = lower(case.src, case.root);
        let before = reachable(&base, rule);
        let mut opt = base.clone();
        ir::optimize(&mut opt, &OptOptions::default());
        let after = reachable(&opt, rule);
        before_total += before;
        after_total += after;
        if after > before && worst.is_none_or(|(_, b, a)| a - b < after - before) {
            worst = Some((case.src, before, after));
        }
    }

    println!(
        "reachable nodes: {before_total} -> {after_total} \
         ({:.1}% removed over {} schemas)",
        100.0 * (before_total - after_total) as f64 / before_total as f64,
        SCHEMAS.len()
    );
    if let Some((src, b, a)) = worst {
        println!("largest growth: {src} ({b} -> {a})");
    }

    assert!(
        after_total < before_total,
        "the optimizer removed nothing: {before_total} -> {after_total}"
    );
}

/// How many distinct nodes are reachable from `rule`.
fn reachable(schema: &Schema, rule: ir::RuleId) -> usize {
    use tps_cddl::ir::{GroupId, HeadSel, Key, NodeId};

    let mut seen_nodes = vec![false; schema.node_count()];
    let mut seen_groups = vec![false; schema.group_count()];
    let mut seen_rules = vec![false; schema.rule_count()];
    let mut nodes: Vec<NodeId> = Vec::new();
    let mut groups: Vec<GroupId> = Vec::new();
    let mut rules: Vec<ir::RuleId> = vec![rule];
    let mut count = 0usize;

    // Three worklists rather than one tagged enum, because the arenas are
    // separate and the visited sets have to be too.
    loop {
        if let Some(r) = rules.pop() {
            match seen_rules.get_mut(r.0 as usize) {
                Some(slot) if !*slot => *slot = true,
                _ => continue,
            }
            match schema.rule(r).map(|d| &d.body) {
                Some(RuleBody::Type(body)) => nodes.push(*body),
                Some(RuleBody::Group(group)) => groups.push(*group),
                None => {}
            }
            continue;
        }
        if let Some(g) = groups.pop() {
            match seen_groups.get_mut(g.0 as usize) {
                Some(slot) if !*slot => *slot = true,
                _ => continue,
            }
            for entry in schema.group_entries(g) {
                if let Key::Type(key) = &entry.key {
                    nodes.push(*key);
                }
                match &entry.body {
                    EntryBody::Value(node) => nodes.push(*node),
                    EntryBody::Group(sub) => groups.push(*sub),
                    EntryBody::Include { rule, args, .. } => {
                        rules.push(*rule);
                        nodes.extend(args.iter().copied());
                    }
                }
            }
            continue;
        }
        let Some(id) = nodes.pop() else { break };
        match seen_nodes.get_mut(id.0 as usize) {
            Some(slot) if !*slot => *slot = true,
            _ => continue,
        }
        count += 1;
        let Some(node) = schema.node(id) else {
            continue;
        };
        let head = |sel: &HeadSel, out: &mut Vec<NodeId>| {
            let mut stack = vec![sel.clone()];
            while let Some(s) = stack.pop() {
                match s {
                    HeadSel::Dynamic(n) => out.push(n),
                    HeadSel::Set(items) => stack.extend(items.iter().cloned()),
                    HeadSel::Absent | HeadSel::Exact(_) | HeadSel::Range(_, _) => {}
                }
            }
        };
        match node {
            Node::Any | Node::Lit(_) | Node::Param(_) | Node::Unresolved(_) => {}
            Node::Major { ai, .. } => head(ai, &mut nodes),
            Node::Range { lo, hi, .. } => nodes.extend([*lo, *hi]),
            Node::Tag { number, inner } => {
                head(number, &mut nodes);
                nodes.push(*inner);
            }
            Node::Choice { arms } => nodes.extend(arms.iter().copied()),
            Node::Map(group) | Node::Array(group) | Node::Enum(group) => groups.push(*group),
            Node::Control {
                target, controller, ..
            } => nodes.extend([*target, *controller]),
            Node::Ref(r) => rules.push(*r),
            Node::Inst { rule, args } => {
                rules.push(*rule);
                nodes.extend(args.iter().copied());
            }
            Node::Unwrap { rule, args } => {
                rules.push(*rule);
                nodes.extend(args.iter().copied());
            }
        }
    }
    count
}

// ─── Each pass fires somewhere ───────────────────────────────────────────────

/// A gate that no pass ever fires on would pass trivially, so each counter is
/// shown to be reachable.
///
/// `groups_shared` and `choices_shared` are deliberately absent. O9 merges two
/// group choices only when their entries are equal including `Entry::prov`, and
/// two source positions never share a `ProvId` — so those two counters are
/// structurally zero for any schema written in one file, and asserting
/// otherwise would be asserting that provenance is not tracked.
#[test]
fn every_pass_fires_somewhere_on_the_corpus() {
    // `.plus` on two literals: the whole of O1.
    assert!(
        lower_and_optimize("a = 1 .plus 2", "a").2.folded > 0,
        "folded"
    );

    // A duplicate arm, which O2 drops — leaving one arm, which it then unwraps.
    let dup = lower_and_optimize("a = int / int", "a").2;
    assert!(dup.arms_deduped > 0, "arms_deduped");
    assert!(dup.choices_unwrapped > 0, "choices_unwrapped");

    // Appendix D's prelude is lowered into every schema, and it supplies both
    // the nested choices O2 splices and the small single-use rules O8 inlines.
    let prelude = lower_and_optimize("a = int", "a").2;
    assert!(prelude.choices_flattened > 0, "choices_flattened");
    assert!(prelude.refs_inlined > 0, "refs_inlined");
    assert!(prelude.nodes_shared > 0, "nodes_shared");

    // `int .and tstr` matches nothing (A4), so O4 can remove it wherever its
    // removal is not observable.
    let dead = "int .and tstr";
    assert!(
        lower_and_optimize(&format!("a = int / ({dead})"), "a")
            .2
            .arms_removed
            > 0,
        "arms_removed"
    );
    // No member key, so no implied cut — see
    // `an_unsatisfiable_optional_entry_with_a_cut_is_kept` for why that
    // matters.
    assert!(
        lower_and_optimize(&format!("a = [? ({dead})]"), "a")
            .2
            .entries_removed
            > 0,
        "entries_removed"
    );
    assert!(
        lower_and_optimize(&format!("a = [({dead}) // int]"), "a")
            .2
            .group_choices_removed
            > 0,
        "group_choices_removed"
    );

    // `.feature` needs a manifest, so it does not come from `default()`.
    let (mut schema, _) = lower(r#"a = tstr .feature "x" / int"#, "a");
    let options = OptOptions {
        features: Some(FeatureManifest::from_json(r#"{"x": "disabled"}"#).expect("manifest")),
        ..OptOptions::default()
    };
    let stats = ir::optimize(&mut schema, &options).stats;
    assert!(stats.features_resolved > 0, "features_resolved");
}

// ─── Driver properties ───────────────────────────────────────────────────────

#[test]
fn the_optimizer_reaches_a_fixpoint_within_its_round_budget() {
    // `max_rounds` is a safety net, not the expected number of rounds. A schema
    // that reaches the cap is one where a pass reports progress it did not make
    // — the `hash_cons` failure mode — and that is worth failing a build over
    // even though the result is still correct.
    for case in SCHEMAS {
        let (mut schema, _) = lower(case.src, case.root);
        let stats = ir::optimize(&mut schema, &OptOptions::default()).stats;
        assert!(
            !stats.hit_round_limit,
            "{}: still changing after {} rounds: {stats:?}",
            case.src, stats.rounds
        );
    }
}

#[test]
fn optimization_is_idempotent() {
    for case in SCHEMAS {
        let (mut once, _) = lower(case.src, case.root);
        ir::optimize(&mut once, &OptOptions::default());
        let mut twice = once.clone();
        let stats = ir::optimize(&mut twice, &OptOptions::default()).stats;
        assert_eq!(
            once, twice,
            "{}: a second optimization changed the schema: {stats:?}",
            case.src
        );
    }
}

#[test]
fn an_optimized_schema_round_trips_through_the_binary_form() {
    // §7.2 promises the serialized form round-trips, and an optimized schema is
    // the interesting case: its facts were computed, then invalidated by a
    // rewrite, then recomputed, and the format stores them verbatim.
    for case in SCHEMAS {
        let (mut schema, _) = lower(case.src, case.root);
        ir::optimize(&mut schema, &OptOptions::default());
        let bytes = ir::to_bytes(&schema);
        let back =
            ir::from_bytes(&bytes).unwrap_or_else(|e| panic!("{}: deserialise: {e:?}", case.src));
        assert_eq!(schema, back, "{}: round trip", case.src);
    }
}

// ─── O1 against RFC 9165 ─────────────────────────────────────────────────────

/// The literal a rule's body folded to, as bytes, whatever its string type.
fn folded_payload(schema: &Schema, rule: ir::RuleId) -> Option<Vec<u8>> {
    let RuleBody::Type(body) = schema.rule(rule)?.body else {
        return None;
    };
    let Node::Lit(lit) = schema.resolve(body).map(|(_, n)| n)? else {
        return None;
    };
    match schema.lit(*lit)? {
        ir::Lit::Text(s) | ir::Lit::Bytes(s) => schema.bytes(s).map(|b| b.to_vec()),
        ir::Lit::Int(_) | ir::Lit::Float(_) => None,
    }
}

#[test]
fn constant_folding_follows_rfc_9165() {
    // §2.2: "The concatenation is performed on the bytes in both strings."
    let (schema, rule, stats) = lower_and_optimize(r#"a = "ab" .cat "cd""#, "a");
    assert_eq!(stats.folded, 1);
    assert_eq!(folded_payload(&schema, rule).as_deref(), Some(&b"abcd"[..]));

    // §2.3, and RFC 9165 Figure 3 → Figure 4 exactly. The result keeps the
    // target's type, so this is a *text* string even though Figure 4 writes it
    // with byte-string quoting — RFC 8610's `SCHAR` excludes %x0A, so a text
    // literal cannot be written across lines and the figure has no choice.
    let src = "a = \"oid\" .det b\nb = '\n  oid = 1*arc\n  roid = *arc\n'\n";
    let (schema, rule, stats) = lower_and_optimize(src, "a");
    assert_eq!(stats.folded, 1);
    assert_eq!(
        folded_payload(&schema, rule).as_deref(),
        Some(&b"oid\noid = 1*arc\nroid = *arc\n"[..])
    );

    // §2.1: the sum takes the target's type, and float → integer takes the
    // floor. Checked here end to end because the unit tests in `ir::optimize`
    // exercise `fold_plus` directly and not the node rewrite around it.
    for (src, expected) in [("a = 1 .plus 2", 3i64), ("a = 1 .plus 1.5", 2)] {
        let (schema, rule, stats) = lower_and_optimize(src, "a");
        assert_eq!(stats.folded, 1, "{src}");
        let RuleBody::Type(body) = schema.rule(rule).expect("rule").body else {
            panic!("{src}: not a type rule");
        };
        let Some(Node::Lit(lit)) = schema.resolve(body).map(|(_, n)| n) else {
            panic!("{src}: did not fold to a literal");
        };
        assert_eq!(schema.lit(*lit), Some(ir::Lit::Int(expected)), "{src}");
    }

    // A non-numeric operand is a schema error for `validate` to report, so O1
    // leaves the node alone rather than deciding what the sum of a string is.
    assert_eq!(lower_and_optimize(r#"a = 1 .plus "x""#, "a").2.folded, 0);
}

// ─── O4's boundaries ─────────────────────────────────────────────────────────

#[test]
fn a_disabled_feature_removes_its_branch_and_an_unconfigured_one_does_not() {
    let src = r#"a = tstr .feature "x" / int"#;
    // "Not mentioned" is not "disabled": an empty manifest must leave the
    // branch in place, because the same `resolve` answers `None` for both.
    for manifest in ["{}", r#"{"y": "disabled"}"#] {
        let (mut schema, _) = lower(src, "a");
        let options = OptOptions {
            features: Some(FeatureManifest::from_json(manifest).expect("manifest")),
            ..OptOptions::default()
        };
        let stats = ir::optimize(&mut schema, &options).stats;
        assert_eq!(stats.features_resolved, 0, "manifest {manifest}");
        assert_eq!(stats.arms_removed, 0, "manifest {manifest}");
    }

    // Disabled: the control node becomes the empty type and the arm goes.
    let (mut schema, rule) = lower(src, "a");
    let options = OptOptions {
        features: Some(FeatureManifest::from_json(r#"{"x": "disabled"}"#).expect("manifest")),
        ..OptOptions::default()
    };
    let stats = ir::optimize(&mut schema, &options).stats;
    assert_eq!(stats.features_resolved, 1);
    assert!(stats.arms_removed > 0);
    // `"x"` no longer matches, and `1` still does.
    let text = verdict(&schema, rule, &hex("6161"), MatchPolicy::RFC);
    assert!(text.is_exact() && !text.matched, "{text:?}");
    let int = verdict(&schema, rule, &hex("01"), MatchPolicy::RFC);
    assert!(int.is_exact() && int.matched, "{int:?}");

    // Enabled: the control node becomes its target, and the arm stays.
    let (mut schema, rule) = lower(src, "a");
    let options = OptOptions {
        features: Some(FeatureManifest::from_json(r#"{"x": "enabled"}"#).expect("manifest")),
        ..OptOptions::default()
    };
    assert_eq!(
        ir::optimize(&mut schema, &options).stats.features_resolved,
        1
    );
    let text = verdict(&schema, rule, &hex("6161"), MatchPolicy::RFC);
    assert!(text.is_exact() && text.matched, "{text:?}");
}

#[test]
fn an_unsatisfiable_optional_entry_with_a_cut_is_kept() {
    // RFC 8610 §3.5.4: a bareword member key carries an implied cut. So the
    // optional entry here is not dead weight — it is what makes `{"b": 1}` a
    // mismatch, by cutting off the wildcard that would otherwise accept it.
    // Dropping the entry would turn a rejection into an acceptance, which is
    // why `prune_group_entries` requires `!entry.cut`.
    let src = "a = {? b: (int .and tstr), * tstr => any}";
    let (base, rule) = lower(src, "a");
    let mut opt = base.clone();
    let stats = ir::optimize(&mut opt, &OptOptions::default()).stats;
    assert_eq!(stats.entries_removed, 0, "{stats:?}");

    // `{"b": 1}`, which the cut rejects. Checked rather than assumed, because
    // the counter staying at zero would also be satisfied by O4 never looking.
    let map = hex("a1616201");
    let before = verdict(&base, rule, &map, MatchPolicy::RFC);
    let after = verdict(&opt, rule, &map, MatchPolicy::RFC);
    assert!(before.is_exact() && !before.matched, "{before:?}");
    assert_eq!(after.matched, before.matched, "{after:?}");
}

// ─── O9's boundary ───────────────────────────────────────────────────────────

#[test]
fn hash_consing_keeps_structurally_equal_groups_with_different_provenance_apart() {
    // Two maps with identical shape written at two source positions. Merging
    // them would lose the provenance a diagnostic needs to point at the right
    // one, so O9 declines: `Entry::prov` is part of the equality it hashes.
    let (mut schema, _) = lower("a = [b, c]\nb = {x: int}\nc = {x: int}", "a");
    ir::optimize(&mut schema, &OptOptions::default());
    let group_of = |name: &str| {
        let rule = schema.lookup(name).expect(name);
        let RuleBody::Type(body) = schema.rule(rule).expect(name).body else {
            panic!("{name}: not a type rule");
        };
        match schema.resolve(body).map(|(_, n)| n) {
            Some(Node::Map(group)) => *group,
            other => panic!("{name}: expected a map, got {other:?}"),
        }
    };
    assert_ne!(group_of("b"), group_of("c"));
}

// ─── O10 ─────────────────────────────────────────────────────────────────────

#[test]
fn field_plans_fold_a_default_into_the_field() {
    let (mut schema, rule) = lower("a = {? b: int .default 0}", "a");
    let plans = ir::optimize(&mut schema, &OptOptions::default()).plans;

    let RuleBody::Type(body) = schema.rule(rule).expect("rule").body else {
        panic!("not a type rule");
    };
    let Some(Node::Map(group)) = schema.resolve(body).map(|(_, n)| n) else {
        panic!("not a map");
    };
    let choice = schema.group(*group).expect("group").choices[0];
    let plan = plans.field(choice, 0).expect("a plan for the only entry");

    // §3.8.6's default stands in for the absent field, so the field is `T` with
    // an initializer rather than `Option<T>`.
    let Presence::Default(lit) = plan.presence else {
        panic!("expected a default, got {:?}", plan.presence);
    };
    assert_eq!(schema.lit(lit), Some(ir::Lit::Int(0)));
    assert_eq!(plan.repeat, Repeat::Once);
    assert!(!plan.borrows, "an int field does not borrow");
}

#[test]
fn a_required_text_field_is_always_present_and_borrows() {
    let (mut schema, rule) = lower("a = {b: tstr, * int => int}", "a");
    let plans = ir::optimize(&mut schema, &OptOptions::default()).plans;

    let RuleBody::Type(body) = schema.rule(rule).expect("rule").body else {
        panic!("not a type rule");
    };
    let Some(Node::Map(group)) = schema.resolve(body).map(|(_, n)| n) else {
        panic!("not a map");
    };
    let choice = schema.group(*group).expect("group").choices[0];

    let first = plans.field(choice, 0).expect("a plan for the first entry");
    assert_eq!(first.presence, Presence::Always);
    assert_eq!(first.repeat, Repeat::Once);
    assert!(first.borrows, "a tstr field borrows from the input");

    // `* int => int` repeats without bound, and a repeating entry is always
    // "present" — the collection is, even when it is empty.
    let second = plans.field(choice, 1).expect("a plan for the second entry");
    assert_eq!(second.presence, Presence::Always);
    assert_eq!(second.repeat, Repeat::Unbounded(0));
    assert!(!second.borrows);
}

// ─── A regression the passes have to respect together ────────────────────────

#[test]
fn inlining_does_not_unroll_a_recursive_rule() {
    // O8 guards on A1's recursion answer. Without that guard this schema grows
    // by one copy of `b` per round until the round budget stops it, and the
    // test for it is that the node count does not grow.
    let (base, _) = lower("a = b\nb = [int, * b]", "a");
    let before = base.node_count();
    let mut opt = base.clone();
    let stats = ir::optimize(&mut opt, &OptOptions::default()).stats;
    assert!(
        opt.node_count() <= before,
        "the schema grew from {before} to {} nodes: {stats:?}",
        opt.node_count()
    );
}

#[test]
fn a_control_operator_the_optimizer_cannot_fold_is_left_alone() {
    // `.regexp` is not in O1's set, and its target is not a literal in any
    // case. The node must survive, caveat and all, rather than being folded
    // into something the interpreter would then decide wrongly.
    let (mut schema, rule) = lower(r#"a = tstr .regexp "a+""#, "a");
    assert_eq!(
        ir::optimize(&mut schema, &OptOptions::default())
            .stats
            .folded,
        0
    );
    let RuleBody::Type(body) = schema.rule(rule).expect("rule").body else {
        panic!("not a type rule");
    };
    assert!(
        matches!(
            schema.resolve(body).map(|(_, n)| n),
            Some(Node::Control {
                op: CtlOp::Regexp,
                ..
            })
        ),
        "the control node was rewritten"
    );
}

#[test]
fn an_unsatisfiable_group_choice_is_removed_without_emptying_the_group() {
    // O4 declines to remove the last group choice: a group with no choices is
    // `Group::nothing()`, which matches the *empty sequence* — so emptying a
    // group turns "matches nothing" into "matches everything of length zero".
    let (mut schema, rule) = lower("a = [(int .and tstr) // (tstr .and int)]", "a");
    let stats = ir::optimize(&mut schema, &OptOptions::default()).stats;
    assert_eq!(stats.group_choices_removed, 0, "{stats:?}");
    // The empty array must still not match.
    let empty = verdict(&schema, rule, &hex("80"), MatchPolicy::RFC);
    assert!(empty.is_exact() && !empty.matched, "{empty:?}");
}

#[test]
fn entries_are_only_dropped_when_the_group_still_rejects_what_it_did() {
    // The removable shape: no member key, so no implied cut, and an occurrence
    // that admits zero. Removing it is observationally identical, and the
    // check is that both schemas answer every corpus array the same way.
    let (base, rule) = lower("a = [? (int .and tstr), * int]", "a");
    let mut opt = base.clone();
    let stats = ir::optimize(&mut opt, &OptOptions::default()).stats;
    assert!(stats.entries_removed > 0, "{stats:?}");
    for (name, bytes) in INPUTS {
        let cbor = hex(bytes);
        let before = verdict(&base, rule, &cbor, MatchPolicy::RFC);
        if !before.is_exact() {
            continue;
        }
        let after = verdict(&opt, rule, &cbor, MatchPolicy::RFC);
        assert!(after.is_exact(), "{name}: {after:?}");
        assert_eq!(after.matched, before.matched, "{name}");
    }
}

#[test]
fn an_optimized_schema_still_mentions_only_live_handles() {
    // O9 redirects handles rather than rebuilding the arenas, and O4 removes
    // entries that referred to nodes. Either could leave a dangling handle, and
    // `validate` is what notices: every accessor it uses answers `None` for an
    // out-of-range handle, and a `None` there is a violation.
    for case in SCHEMAS {
        let (base, _) = lower(case.src, case.root);
        // `Strictness::Handles` rather than `Lowered`: scaffolding is still
        // present by design at this point — `optimize` is not the pass that
        // resolves generics or splices sockets — and the question here is only
        // whether every handle still resolves.
        let before = base.validate(ir::Strictness::Handles).len();
        let mut opt = base.clone();
        ir::optimize(&mut opt, &OptOptions::default());
        let after = opt.validate(ir::Strictness::Handles);
        assert!(
            after.len() <= before,
            "{}: optimization introduced {} violation(s): {:?}",
            case.src,
            after.len() - before,
            after
        );
    }
}

/// A group inclusion and an unwrap are spliced positions, and none of the
/// passes may collapse one into the entry that holds it.
///
/// Lowering resolves `EntryBody::Include` into `EntryBody::Group` — that is
/// what [`Strictness::Lowered`](tps_cddl::ir::Strictness) checks — so the shape
/// the optimizer actually sees here is two nested groups, and the point of the
/// test is that it still is afterwards. O8 inlines *references in value
/// positions*; a spliced group is not one, because replacing it with its
/// contents would change how many data items the entry consumes and the
/// entries' own occurrence indicators are what carry that.
#[test]
fn a_spliced_group_survives_optimization() {
    let src = "a = {b: int, c, ~d}\nc = (x: int)\nd = {y: int}";
    let (mut schema, rule) = lower(src, "a");
    ir::optimize(&mut schema, &OptOptions::default());
    let RuleBody::Type(body) = schema.rule(rule).expect("rule").body else {
        panic!("not a type rule");
    };
    let Some(Node::Map(group)) = schema.resolve(body).map(|(_, n)| n) else {
        panic!("not a map");
    };
    let mut values = 0;
    let mut includes = 0;
    let mut groups = 0;
    for entry in schema.group_entries(*group) {
        match &entry.body {
            EntryBody::Value(_) => values += 1,
            EntryBody::Group(_) => groups += 1,
            EntryBody::Include { .. } => includes += 1,
        }
    }
    assert_eq!(values, 1, "`b: int`");
    assert_eq!(groups, 2, "`c` and `~d`, each spliced as a nested group");
    assert_eq!(includes, 0, "lowering resolves every include it can");

    // `{"b": 1, "x": 2, "y": 3}` — one item from each of the three entries.
    let cbor = hex("a3616201617802617903");
    let got = verdict(&schema, rule, &cbor, MatchPolicy::RFC);
    assert!(got.is_exact() && got.matched, "{got:?}");
}
