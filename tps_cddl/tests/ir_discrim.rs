/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Gate on `ir::discrim`, the S1 discriminability analysis.
//!
//! Three things are checked, in increasing order of how much they are worth.
//!
//! 1. **Named shapes land on the layer they should.** A ladder nobody can
//!    predict is a ladder nobody can interpret, so each rung has a case written
//!    against it by hand.
//! 2. **The ladder is monotone.** Disjointness at a layer must imply
//!    disjointness at every stronger layer, or "the weakest layer that works"
//!    is not a well-defined quantity and the measurement means nothing.
//! 3. **The analysis is sound, measured against the interpreter.** For every
//!    pair of arms `discrim` calls disjoint, no corpus input may match both.
//!    This is the one that matters: the analysis exists to licence a jump table,
//!    and a false "disjoint" would licence one that silently rejects data RFC
//!    8610 accepts. Checking it against `ir::interp` over the whole matching
//!    corpus is the difference between a claim and a measurement.
//!
//! The report itself — the deliverable for `CDDL_IR_DESIGN.md` §12 S1 — is
//! printed by `the_hand_written_corpus_discriminability_report` here and by
//! `the_ietf_corpus_discriminability_report` in `tests/ietf_corpus.rs`. Run
//! either with `--nocapture`.

use tps_cddl::ir::discrim::{self, Band, Layer, Reason};
use tps_cddl::ir::interp::{self, MatchPolicy};
use tps_cddl::ir::node::{Kind, Origin, RuleBody, RuleDef};
use tps_cddl::ir::{self, Node, NodeId, Schema};
use tps_cddl::{build_cddl, lex};

mod corpus;

/// Lower, analyse and optimize — the state a generator would see.
fn prepare(src: &str) -> Schema {
    let cddl = lex(src)
        .and_then(build_cddl)
        .unwrap_or_else(|e| panic!("{src:?} should parse: {}", e.message()));
    let mut schema = ir::lower(&cddl).schema;
    ir::analyse(&mut schema);
    let result = ir::optimize(&mut schema, &ir::OptOptions::default());
    // The optimizer invalidates facts when it rewrites, and the analysis is
    // only meaningful with them.
    let _ = result;
    if !schema.facts().is_computed() {
        ir::analyse(&mut schema);
    }
    schema
}

/// The site for the choice written at the top level of the entry rule.
///
/// A report covers every choice the document can reach, and that includes
/// prelude choices pulled in by a reference — `int` is `uint / nint`, so
/// `a = int / tstr` legitimately reports two sites. The cases below are each
/// written about one specific choice, so they have to name it rather than take
/// the first thing in the report.
fn root_site(schema: &Schema, report: &discrim::Report, src: &str) -> discrim::Site {
    let root = schema.root().expect("the entry rule should exist");
    let RuleBody::Type(body) = schema.rule(root).expect("entry rule").body else {
        panic!("{src:?}: the entry rule should be a type rule");
    };
    // The body may be a `Ref` into another rule if the optimizer left one.
    let target = schema.resolve(body).map(|(id, _)| id).unwrap_or(body);
    report
        .sites
        .iter()
        .find(|s| s.choice == body || s.choice == target)
        .unwrap_or_else(|| {
            panic!(
                "{src:?}: no choice at the top level of the entry rule; sites are {:?}",
                report.sites.iter().map(|s| s.choice).collect::<Vec<_>>()
            )
        })
        .clone()
}

/// The weakest layer at which the entry rule's own choice dispatches.
fn layer_of(src: &str) -> Option<Layer> {
    let schema = prepare(src);
    let report = discrim::discriminability(&schema);
    assert!(
        report.facts_computed,
        "{src:?}: the analysis needs A2/A3 to have run"
    );
    root_site(&schema, &report, src).layer
}

/// Why the entry rule's own choice cannot be dispatched.
fn reason_of(src: &str) -> Reason {
    let schema = prepare(src);
    let report = discrim::discriminability(&schema);
    let site = root_site(&schema, &report, src);
    assert!(
        site.layer.is_none(),
        "{src:?} was expected to be indiscriminable, but dispatches at {:?}",
        site.layer
    );
    assert_eq!(
        site.overlaps.len(),
        1,
        "{src:?} should have exactly one overlapping pair, found {:?}",
        site.overlaps
    );
    site.overlaps[0].reason.clone()
}

// ─── 1. Each rung, by hand ───────────────────────────────────────────────────

#[test]
fn a_major_type_difference_is_the_cheapest_rung() {
    assert_eq!(layer_of("a = int / tstr"), Some(Layer::Major));
    assert_eq!(layer_of("a = bstr / [* int]"), Some(Layer::Major));
    assert_eq!(layer_of("a = tstr / {* int => int}"), Some(Layer::Major));
}

#[test]
fn a_flattened_arm_raises_the_site_to_what_its_own_pieces_need() {
    // `bool` is `true / false`, and the optimizer's choice flattening splices
    // those into the outer choice. Both are major 7, so the site needs the
    // argument byte — the verdict is `Value` even though every arm as *written*
    // differs in major type. This is the right answer for a generator, which
    // sees the flattened arms and not the source, and it is why the report is
    // taken after optimization rather than before.
    assert_eq!(layer_of("a = bool / {* int => int}"), Some(Layer::Value));
}

#[test]
fn two_tags_are_separated_by_their_numbers() {
    assert_eq!(
        layer_of("a = #6.1(tstr) / #6.2(tstr)"),
        Some(Layer::Tag),
        "two tag numbers over the same inner type need the tag and nothing more"
    );
}

#[test]
fn a_tag_whose_inner_types_differ_does_not_need_the_tag_number() {
    // Both arms are major 6 with the same number, so `Major` and `Tag` cannot
    // separate them; the inner first sets can, which is layer 3's business.
    assert_eq!(layer_of("a = #6.1(int) / #6.1(tstr)"), Some(Layer::Value));
}

#[test]
fn literal_values_are_the_third_rung() {
    assert_eq!(layer_of("a = 1 / 2"), Some(Layer::Value));
    assert_eq!(layer_of(r#"a = "x" / "y""#), Some(Layer::Value));
    assert_eq!(layer_of("a = 0..9 / 20..29"), Some(Layer::Value));
    assert_eq!(layer_of("a = false / null"), Some(Layer::Value));
}

#[test]
fn a_required_key_present_in_one_map_and_absent_from_the_other_is_the_shape_rung() {
    assert_eq!(
        layer_of("a = { b: int } / { c: int }"),
        Some(Layer::Shape),
        "a CDDL map is exact, so a key one arm requires and the other cannot \
         accept separates them without reading any value"
    );
}

#[test]
fn array_lengths_that_cannot_overlap_are_the_shape_rung() {
    assert_eq!(
        layer_of("a = [int, int] / [int, int, int]"),
        Some(Layer::Shape)
    );
    assert_eq!(
        layer_of("a = [] / [+ int]"),
        Some(Layer::Shape),
        "the empty array and a non-empty one are separated by the header alone"
    );
}

#[test]
fn a_fixed_position_array_element_is_the_prefix_rung() {
    assert_eq!(
        layer_of("a = [1, tstr] / [2, tstr]"),
        Some(Layer::Prefix),
        "same length, same element types but for position 0"
    );
    assert_eq!(
        layer_of("a = [int, int] / [tstr, int]"),
        Some(Layer::Prefix)
    );
}

#[test]
fn a_designated_map_key_is_the_last_rung() {
    assert_eq!(
        layer_of(r#"a = { t: 1, v: int } / { t: 2, v: int }"#),
        Some(Layer::Key),
        "the key sets and the entry counts agree; only the value of `t` differs"
    );
}

#[test]
fn an_enumerated_key_counts_as_the_literal_it_names() {
    // How the pattern is actually written in the field. RFC CDDL gives a map
    // discriminant key a name with `&(label: number)` rather than writing the
    // number bare, so an analysis that only understood `Key::Lit` would score
    // every real instance at zero and report that the map-key layer buys
    // nothing. It would be measuring an idiom, not a schema.
    assert_eq!(
        layer_of(r#"a = { &(p: 265) => "x", v: int } / { &(p: 265) => "y", v: int }"#),
        Some(Layer::Key)
    );
    // And the presence test, where the enumerated key is in one arm only.
    assert_eq!(
        layer_of("a = { &(p: 265) => int } / { &(q: 266) => int }"),
        Some(Layer::Shape)
    );
    // A multi-member enumeration still enumerates its keys, so it can be proved
    // to *exclude* one. It requires no single key, though, which is why the
    // separating layer here is presence rather than value.
    assert_eq!(
        layer_of("a = { &(p: 1, q: 2) => int } / { &(r: 3) => int }"),
        Some(Layer::Shape)
    );
}

#[test]
fn the_rungs_are_ordered_by_what_a_decoder_must_hold() {
    assert_eq!(Layer::Major.band(), Band::Head);
    assert_eq!(Layer::Tag.band(), Band::Head);
    assert_eq!(Layer::Value.band(), Band::Head);
    assert_eq!(Layer::Shape.band(), Band::Header);
    assert_eq!(Layer::Prefix.band(), Band::Inner);
    assert_eq!(Layer::Key.band(), Band::Inner);
    assert!(Layer::Major < Layer::Tag);
    assert!(Layer::Value < Layer::Shape);
    assert!(Layer::Shape < Layer::Prefix);
    assert!(Layer::Prefix < Layer::Key);
    assert!(Band::Head < Band::Header && Band::Header < Band::Inner);
}

// ─── What the ladder cannot do, named ────────────────────────────────────────

#[test]
fn two_open_maps_are_not_discriminable() {
    assert_eq!(
        reason_of("a = { * tstr => int } / { * tstr => tstr }"),
        Reason::Maps,
        "both admit any text key, so no key-set comparison can separate them \
         and the discriminating information is in a value whose key is not known \
         in advance"
    );
}

#[test]
fn two_unbounded_arrays_of_different_element_types_are_not_discriminable() {
    // `[* int]` and `[* tstr]` both admit the empty array, so no length and no
    // fixed position separates them. This is the honest answer: the empty array
    // really does match both, and PEG order really is what decides.
    assert_eq!(reason_of("a = [* int] / [* tstr]"), Reason::Arrays);
}

#[test]
fn an_any_arm_defeats_everything() {
    // `int` flattens to `uint / nint`, so this site has three arms and two
    // overlapping pairs — both against `any`, and neither between the two
    // integer arms, which remain separable.
    let schema = prepare("a = int / any");
    let report = discrim::discriminability(&schema);
    let site = report
        .sites
        .iter()
        .find(|s| s.arms == 3)
        .expect("the flattened site");
    assert_eq!(site.layer, None);
    assert_eq!(site.overlaps.len(), 2);
    assert!(site.overlaps.iter().all(|o| o.reason == Reason::AnyArm));
}

#[test]
fn an_open_text_set_cannot_be_separated_from_a_literal() {
    assert_eq!(reason_of(r#"a = "x" / tstr"#), Reason::OpenPayload);
}

#[test]
fn a_dynamic_tag_number_defeats_tag_dispatch() {
    // RFC 9682 §3.2's head-number-as-type. `CDDL_IR_DESIGN.md` §12 S5 is about
    // exactly this, and the analysis has to report it as its own obstacle
    // rather than as a same-major collision. The inner types have to agree for
    // the tag number to be the only thing left to go on.
    assert_eq!(
        reason_of("a = #6.<n>(int) / #6.<m>(int)\nn = 1..3\nm = 4..6"),
        Reason::DynamicTag
    );
}

#[test]
fn a_dynamic_tag_whose_inner_types_differ_does_not_need_the_tag_number() {
    // Worth pinning separately, because the sound answer here is the
    // *permissive* one: a tagged item matches only if its content does, so
    // disjoint contents separate the arms whatever the two head numbers turn
    // out to be. An analysis that gave up on seeing `Dynamic` would under-report
    // this, and under-reporting is allowed — so only a test says we don't.
    assert_eq!(
        layer_of("a = #6.<n>(int) / #6.<m>(tstr)\nn = 1..3\nm = 4..6"),
        Some(Layer::Value)
    );
}

// ─── 2. Monotonicity ────────────────────────────────────────────────────────

/// Disjointness at a layer must imply disjointness at every stronger one.
///
/// Checked over every pair of nodes in every corpus schema, not just over pairs
/// that happen to be choice arms: `disjoint_at` is a predicate on two types and
/// nothing in its contract restricts it to arms.
#[test]
fn the_ladder_is_monotone_over_the_whole_corpus() {
    let mut pairs = 0usize;
    for case in corpus::SCHEMAS {
        let schema = prepare(case.src);
        let ids: Vec<NodeId> = (0..schema.node_count() as u32).map(NodeId).collect();
        // Quadratic in the arena, so cap the arena size considered; the corpus
        // schemas are small and this keeps one large one from dominating.
        if ids.len() > 120 {
            continue;
        }
        for (i, &a) in ids.iter().enumerate() {
            for &b in &ids[i..] {
                let mut seen_true = None;
                for &layer in Layer::LADDER {
                    let d = discrim::disjoint_at(&schema, a, b, layer);
                    match seen_true {
                        Some(weaker) => assert!(
                            d,
                            "{}: ({a:?}, {b:?}) disjoint at {weaker:?} but not at {layer:?}",
                            case.src
                        ),
                        None if d => seen_true = Some(layer),
                        None => {}
                    }
                }
                pairs += 1;
            }
        }
    }
    assert!(pairs > 10_000, "only {pairs} node pairs examined");
    println!("ladder monotonicity: {pairs} node pairs");
}

#[test]
fn disjointness_is_symmetric() {
    for case in corpus::SCHEMAS {
        let schema = prepare(case.src);
        if schema.node_count() > 120 {
            continue;
        }
        for a in (0..schema.node_count() as u32).map(NodeId) {
            for b in (0..schema.node_count() as u32).map(NodeId) {
                for &layer in Layer::LADDER {
                    assert_eq!(
                        discrim::disjoint_at(&schema, a, b, layer),
                        discrim::disjoint_at(&schema, b, a, layer),
                        "{}: ({a:?}, {b:?}) at {layer:?} is asymmetric",
                        case.src
                    );
                }
            }
        }
    }
}

// ─── 3. Soundness against the interpreter ───────────────────────────────────

/// Append a rule whose body is `node` and make it the root, so the interpreter
/// can be pointed at an arm that is not itself a rule.
///
/// Appending leaves every existing handle valid, and the analysis's facts are
/// indexed by node, so nothing is invalidated.
fn schema_rooted_at(schema: &Schema, node: NodeId) -> Schema {
    let mut s = schema.clone();
    let name = s.intern_symbol("__arm_under_test");
    let prov = s.record_synthetic(ir::Pass::L1Intern);
    let rule = s.push_rule(RuleDef {
        name,
        kind: Kind::Type,
        params: Box::new([]),
        body: RuleBody::Type(node),
        origin: Origin::Document,
        prov,
    });
    s.set_root(Some(rule));
    s
}

/// The soundness gate.
///
/// For every choice in the corpus and every pair of its arms that `discrim`
/// reports disjoint, no corpus input may match both arms. A violation is a
/// false "disjoint", which is the one direction that is not allowed to be
/// wrong.
///
/// Only pairs where *both* arms give the interpreter an exact verdict count. An
/// inconclusive verdict is an upper bound, and an upper bound cannot witness a
/// double match.
#[test]
fn a_disjoint_pair_is_never_matched_by_one_input() {
    let mut claimed = 0usize;
    let mut witnessed = 0usize;
    let mut violations: Vec<String> = Vec::new();

    for case in corpus::SCHEMAS {
        let schema = prepare(case.src);
        let report = discrim::discriminability(&schema);
        for site in &report.sites {
            let Some(Node::Choice { arms }) = schema.node(site.choice).cloned() else {
                continue;
            };
            for i in 0..arms.len() {
                for j in (i + 1)..arms.len() {
                    // Take the strongest layer: it admits every pair any
                    // weaker layer admits, so checking it checks them all.
                    if !discrim::disjoint_at(&schema, arms[i], arms[j], Layer::Key) {
                        continue;
                    }
                    claimed += 1;
                    let sa = schema_rooted_at(&schema, arms[i]);
                    let sb = schema_rooted_at(&schema, arms[j]);
                    let (ra, rb) = match (sa.root(), sb.root()) {
                        (Some(a), Some(b)) => (a, b),
                        _ => continue,
                    };
                    for (label, hex) in corpus::INPUTS {
                        let cbor = corpus::hex(hex);
                        let Ok(oa) = interp::check_rule_with(&sa, ra, &cbor, MatchPolicy::RFC)
                        else {
                            continue;
                        };
                        let Ok(ob) = interp::check_rule_with(&sb, rb, &cbor, MatchPolicy::RFC)
                        else {
                            continue;
                        };
                        if !oa.is_exact() || !ob.is_exact() {
                            continue;
                        }
                        witnessed += 1;
                        if oa.matched && ob.matched {
                            violations.push(format!(
                                "{}\n      arms {i} and {j} were called disjoint, but \
                                 input `{label}` matches both",
                                case.src.replace('\n', " / ")
                            ));
                        }
                    }
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "{} unsound disjointness claims:\n  {}",
        violations.len(),
        violations.join("\n  ")
    );
    assert!(
        claimed > 50,
        "only {claimed} disjoint pairs found; the gate is not exercising anything"
    );
    println!(
        "soundness: {claimed} disjoint arm pairs, {witnessed} decided (pair, input) checks, \
         0 double matches"
    );
}

// ─── The measurement ────────────────────────────────────────────────────────

/// The S1 report over the hand-written corpus.
///
/// Printed rather than asserted on, except for floors: the numbers are the
/// deliverable and pinning them would mean editing this test every time a
/// corpus schema is added.
#[test]
fn the_hand_written_corpus_discriminability_report() {
    let mut sites = 0usize;
    let mut by_layer = [0usize; 6];
    let mut undiscriminable = 0usize;
    let mut reasons: Vec<(String, usize)> = Vec::new();
    let mut schemas_fully = 0usize;
    let mut schemas_with_choice = 0usize;
    let mut group_choices = 0usize;
    let mut nested = 0usize;

    for case in corpus::SCHEMAS {
        let schema = prepare(case.src);
        let report = discrim::discriminability(&schema);
        group_choices += report.group_choices;
        if report.sites.is_empty() {
            continue;
        }
        schemas_with_choice += 1;
        if report.schema_layer().is_some() {
            schemas_fully += 1;
        }
        for site in &report.sites {
            sites += 1;
            if site.nested {
                nested += 1;
            }
            match site.layer {
                Some(l) => by_layer[l as usize] += 1,
                None => {
                    undiscriminable += 1;
                    for overlap in &site.overlaps {
                        let key = overlap.reason.as_str().to_string();
                        match reasons.iter_mut().find(|(k, _)| *k == key) {
                            Some((_, n)) => *n += 1,
                            None => reasons.push((key, 1)),
                        }
                    }
                }
            }
        }
    }

    println!(
        "\nS1 discriminability, hand-written corpus ({} schemas)",
        corpus::SCHEMAS.len()
    );
    println!(
        "  {schemas_with_choice} schemas hold a type choice; {schemas_fully} are fully discriminable"
    );
    println!(
        "  {sites} choice sites, {} discriminable, {undiscriminable} not",
        sites - undiscriminable
    );
    let mut cumulative = 0usize;
    for (i, &layer) in Layer::LADDER.iter().enumerate() {
        cumulative += by_layer[i];
        println!(
            "    {:<8} {:>4} sites   cumulative {:>4}  ({} band)",
            layer.as_str(),
            by_layer[i],
            cumulative,
            layer.band().as_str()
        );
    }
    reasons.sort_by_key(|r| std::cmp::Reverse(r.1));
    for (reason, n) in &reasons {
        println!("    overlap {reason:<14} {n}");
    }
    println!(
        "  {group_choices} group (`//`) choices, not analysed; {nested} sites hold a nested choice"
    );

    assert!(sites > 40, "only {sites} choice sites in the corpus");
}
