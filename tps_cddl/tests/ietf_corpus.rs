/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Gate on the IETF CDDL corpus in `tps_cddl/ietf_corpus/`.
//!
//! The corpus is 662 CDDL blocks extracted from 69 published RFCs and active
//! Internet-Drafts. Unlike the hand-written fixtures, none of it was written
//! with this tool's capabilities in mind, so it tests what the hand-written
//! fixtures cannot.
//!
//! # Why the data is not under `tests/`
//!
//! Two walkers already recurse over the whole of `tests/` collecting `.cddl`
//! files: `collect_cddl` in `ir_differential.rs` and `corpus_files` in
//! `ir_lowering.rs`. The latter asserts `lowered >= files.len() - 4`, a
//! hard-coded count of the deliberately-malformed fixtures, so 670 new files
//! under `tests/` would break it outright; the former would silently grow by
//! roughly 50,000 matcher runs. The corpus therefore lives in
//! `tps_cddl/ietf_corpus/`, reached here through `CARGO_MANIFEST_DIR`, and
//! neither walker is touched.
//!
//! # What is checked
//!
//! * **No drift** — the manifest and the files on disk agree exactly.
//! * **Reproducible classification** — every tier is re-derived from the file
//!   and compared with the manifest. A parser regression fails here. So does a
//!   parser *improvement*, with a message saying to regenerate: the corpus diff
//!   should be reviewed, not absorbed into an unrelated commit.
//! * **Lowering** — `ir::lower` plus `Schema::validate` on every usable block.
//!   This is the immediate win: it multiplies the lowering gate's input by an
//!   order of magnitude over the 55 hand-written fixtures.
//! * **Floors** — silent corpus loss fails rather than passing vacuously.
//!
//! The full matcher sweep across all four `MatchPolicy` readings is behind
//! `#[ignore]`. At 665 usable schemas times 81 inputs times 4 policies it is a
//! six-figure run, which belongs in a deliberate measurement rather than in
//! every `cargo test`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tps_cddl::ir::discrim::{self, Layer};
use tps_cddl::ir::interp::{self, MatchPolicy};
use tps_cddl::ir::node::{CtlOp, Node};
use tps_cddl::ir::{self, Strictness};
use tps_cddl::{build_cddl, lex};

// The same classification the extractor used to build the manifest. Shared
// rather than reimplemented, or the drift check below would be comparing this
// file's opinion against itself.
#[path = "../examples/corpus/classify.rs"]
mod classify;

mod corpus;

use classify::{Tier, classify, silence_panics};

/// Floors, set below the current figures so that ordinary growth does not fail
/// the suite but a collapse does. Current values are in the table in
/// `ietf_corpus/README.md`.
const MIN_DOCUMENTS: usize = 55;
const MIN_USABLE_BLOCKS: usize = 500;
const MIN_CLOSED_BLOCKS: usize = 200;

/// Blocks that fail the post-lowering self-check for a known `tps_cddl` defect.
///
/// Same idea as `ADJUDICATED` in `ir_differential.rs`: a failure not on this
/// list fails the build, and a listed entry that starts passing *also* fails
/// the build, so a fix cannot land without the record being updated.
///
/// Empty, and that is the interesting state. It held eight blocks when the
/// corpus landed, all of them defect L4-PARAM — a generic template whose body
/// instantiates another generic with its own parameter, which `src/ir/mono.rs`
/// monomorphized where it stood. Fixing that emptied the list, so every block
/// the corpus commits now lowers to an IR that satisfies its own invariants.
const KNOWN_LOWERING_DEFECTS: &[(&str, &str)] = &[];

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("ietf_corpus")
}

fn manifest() -> Value {
    let path = corpus_dir().join("manifest.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "the corpus manifest should be committed at {}: {e}\n\
             regenerate with: cargo run -p tps_cddl --example extract_corpus",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("the manifest is valid JSON")
}

/// Every `(document, file)` pair the manifest claims, usable blocks only.
fn manifest_files(m: &Value) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for doc in m["documents"].as_array().expect("documents is an array") {
        let slug = doc["slug"].as_str().expect("slug is a string").to_string();
        for block in doc["blocks"].as_array().expect("blocks is an array") {
            if let Some(file) = block["file"].as_str() {
                let tier = block["tier"].as_str().expect("tier is a string");
                out.push((slug.clone(), file.to_string(), tier.to_string()));
            }
        }
        if let Some(all) = doc["concatenation"].as_object() {
            let tier = all["tier"].as_str().expect("tier is a string");
            out.push((slug.clone(), "all.cddl".to_string(), tier.to_string()));
        }
    }
    out
}

#[test]
fn manifest_and_disk_agree() {
    let m = manifest();
    let dir = corpus_dir();

    let claimed: BTreeSet<PathBuf> = manifest_files(&m)
        .iter()
        .map(|(slug, file, _)| dir.join(slug).join(file))
        .collect();

    let mut present = BTreeSet::new();
    let mut stack = vec![dir.clone()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("the corpus directory is readable") {
            let path = entry.expect("the entry is readable").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "cddl") {
                present.insert(path);
            }
        }
    }

    let missing: Vec<_> = claimed.difference(&present).collect();
    let extra: Vec<_> = present.difference(&claimed).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the manifest and the corpus on disk disagree; regenerate with\n  \
         cargo run -p tps_cddl --example extract_corpus\n\
         in the manifest but not on disk: {missing:#?}\n\
         on disk but not in the manifest: {extra:#?}"
    );
}

#[test]
fn every_committed_block_classifies_as_the_manifest_says() {
    silence_panics();
    let m = manifest();
    let dir = corpus_dir();
    let mut drifted = Vec::new();
    let mut checked = 0usize;

    for (slug, file, recorded) in manifest_files(&m) {
        let path = dir.join(&slug).join(&file);
        let src = std::fs::read_to_string(&path).expect("the committed block is readable");
        let derived = classify(&src);
        if derived.as_str() != recorded {
            drifted.push(format!(
                "{slug}/{file}: manifest says `{recorded}`, parser now says `{}`{}",
                derived.as_str(),
                match &derived {
                    Tier::NotCddl { message, .. } => format!(" ({message})"),
                    _ => String::new(),
                }
            ));
        }
        checked += 1;
    }

    assert!(
        drifted.is_empty(),
        "{} of {checked} committed blocks no longer classify as recorded.\n\
         If this is a parser improvement, regenerate the corpus so the diff can\n\
         be reviewed:\n  cargo run -p tps_cddl --example extract_corpus\n\n{}",
        drifted.len(),
        drifted.join("\n")
    );
    assert!(
        checked >= MIN_USABLE_BLOCKS,
        "only {checked} blocks committed"
    );
}

#[test]
fn every_committed_block_lowers_to_the_ir() {
    silence_panics();
    let m = manifest();
    let dir = corpus_dir();
    let mut failures = Vec::new();
    let mut lowered = 0usize;

    for (slug, file, _) in manifest_files(&m) {
        let key = format!("{slug}/{file}");
        let path = dir.join(&slug).join(&file);
        let src = std::fs::read_to_string(&path).expect("the committed block is readable");
        // Every committed block is known to parse — that is what `closed` and
        // `fragment` mean — so a parse failure here is itself the finding.
        let cddl = lex(&src)
            .and_then(build_cddl)
            .unwrap_or_else(|e| panic!("{key} no longer parses: {}", e.message()));

        // The same three invariants `gate` in `ir_lowering.rs` checks: the
        // schema satisfies its own post-lowering invariants, it round-trips
        // through the binary encoding, and the encoding is deterministic.
        let schema = ir::lower(&cddl).schema;
        let violations = schema.validate(Strictness::Lowered);
        if !violations.is_empty() {
            failures.push((
                key.clone(),
                violations
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        let bytes = ir::to_bytes(&schema);
        match ir::from_bytes(&bytes) {
            Err(e) => failures.push((key.clone(), format!("decode failed: {e}"))),
            Ok(decoded) => {
                if decoded != schema {
                    failures.push((key.clone(), "round trip changed the schema".to_string()));
                } else if ir::to_bytes(&decoded) != bytes {
                    failures.push((key.clone(), "encoding is not deterministic".to_string()));
                }
            }
        }
        lowered += 1;
    }

    let known: BTreeSet<&str> = KNOWN_LOWERING_DEFECTS.iter().map(|(p, _)| *p).collect();
    let failed: BTreeSet<&str> = failures.iter().map(|(p, _)| p.as_str()).collect();

    let unexpected: Vec<&(String, String)> = failures
        .iter()
        .filter(|(p, _)| !known.contains(p.as_str()))
        .collect();
    assert!(
        unexpected.is_empty(),
        "{} of {lowered} committed blocks fail the lowering gate for a reason \
         not recorded in KNOWN_LOWERING_DEFECTS:\n{}",
        unexpected.len(),
        unexpected
            .iter()
            .map(|(p, m)| format!("{p}: {m}"))
            .collect::<Vec<_>>()
            .join("\n")
    );

    let fixed: Vec<&str> = known.difference(&failed).copied().collect();
    assert!(
        fixed.is_empty(),
        "these blocks are recorded in KNOWN_LOWERING_DEFECTS but now pass. \
         If the defect is fixed, delete the entries and the write-up in \
         CORPUS_FINDINGS.md; if the block merely changed, say why:\n{fixed:#?}"
    );

    assert!(
        lowered >= MIN_USABLE_BLOCKS,
        "only {lowered} blocks lowered, expected at least {MIN_USABLE_BLOCKS}"
    );
}

#[test]
fn the_corpus_has_not_silently_shrunk() {
    let m = manifest();
    let documents = m["documents"]
        .as_array()
        .expect("documents is an array")
        .len();
    let closed = m["tier_counts"]["closed"].as_u64().unwrap_or(0) as usize;
    let usable = closed + m["tier_counts"]["fragment"].as_u64().unwrap_or(0) as usize;

    assert!(
        documents >= MIN_DOCUMENTS,
        "the corpus covers only {documents} documents, expected at least {MIN_DOCUMENTS}"
    );
    assert!(
        usable >= MIN_USABLE_BLOCKS,
        "the corpus has only {usable} usable blocks, expected at least {MIN_USABLE_BLOCKS}"
    );
    assert!(
        closed >= MIN_CLOSED_BLOCKS,
        "the corpus has only {closed} closed blocks, expected at least {MIN_CLOSED_BLOCKS}"
    );

    // No block should be rejected by one of this tool's own depth ceilings.
    // Nothing in the corpus hits them today; if that changes, the ceiling needs
    // raising rather than the corpus needing trimming.
    assert_eq!(
        m["tier_counts"]["tool-limit"].as_u64().unwrap_or(0),
        0,
        "a block is now rejected by a `tps_cddl` depth ceiling rather than by \
         the grammar; raise the ceiling, do not drop the block"
    );
}

/// Every part of the provenance split must stay populated.
///
/// If the text heuristic ever broke, the pre-RFC-8650 documents would vanish
/// silently and the remaining corpus would still look healthy — RFC 8610 and
/// RFC 8152, the two most important documents in it, are both text-era. The
/// untyped-XML sniffer fails the same way and is the newest and least tested of
/// the three, so it is pinned too.
#[test]
fn all_extraction_methods_still_contribute() {
    let m = manifest();
    let mut tagged = 0usize;
    let mut sniffed = 0usize;
    let mut heuristic = 0usize;
    for doc in m["documents"].as_array().expect("documents is an array") {
        for block in doc["blocks"].as_array().expect("blocks is an array") {
            match block["method"].as_str() {
                Some("xml-tagged") => tagged += 1,
                Some("xml-sniffed") => sniffed += 1,
                Some("text-heuristic") => heuristic += 1,
                other => panic!("unknown extraction method {other:?}"),
            }
        }
    }
    assert!(tagged > 300, "only {tagged} blocks came from tagged XML");
    assert!(
        heuristic > 150,
        "only {heuristic} blocks came from paginated text; the text path may have broken"
    );
    // The floor is 1 because the sniffer's whole purpose is to recover blocks
    // nobody labelled, and the one document known to need it contributes
    // exactly one: `draft-ietf-cbor-serialization-12`'s `pplus-bigint`.
    assert!(
        sniffed >= 1,
        "no blocks came from untyped XML; the sniffer may have broken, or \
         `draft-ietf-cbor-serialization` may have left the cache"
    );
}

/// The full matcher sweep: every committed block against every corpus input,
/// under all four readings of the places RFC 8610 is silent.
///
/// `#[ignore]`d because it is 665 schemas × 81 inputs × 4 policies — six
/// figures of matcher runs. It is a measurement to be taken deliberately when
/// the S2/S3 divergence figures in `CDDL_IR_DESIGN.md` §14 are being retaken,
/// not something every `cargo test` should pay for.
///
/// ```sh
/// cargo test -p tps_cddl --test ietf_corpus -- --ignored --nocapture
/// ```
///
/// What it asserts is only what a schema that lowered is entitled to: the
/// matcher reaches a verdict or says why it could not, and never sees
/// scaffolding. What it *reports* is the divergence count per policy pair,
/// which is the deliverable.
#[test]
#[ignore = "six-figure matcher sweep; run deliberately when retaking the S2/S3 measurement"]
fn the_whole_corpus_matches_under_every_policy() {
    silence_panics();
    let m = manifest();
    let dir = corpus_dir();

    let mut schemas = 0usize;
    let mut decided = 0usize;
    let mut inconclusive = 0usize;
    // Divergences, indexed by the pair of policies that disagreed.
    let mut divergent = vec![vec![0usize; MatchPolicy::ALL.len()]; MatchPolicy::ALL.len()];

    for (slug, file, _) in manifest_files(&m) {
        let path = dir.join(&slug).join(&file);
        let src = std::fs::read_to_string(&path).expect("the committed block is readable");
        let Ok(cddl) = lex(&src).and_then(build_cddl) else {
            panic!("{slug}/{file} no longer parses");
        };
        let schema = ir::lower(&cddl).schema;
        // A fragment whose first rule is a template has no matchable entry
        // point; that is a property of the extract, not a failure.
        let Some(root) = schema.root() else { continue };
        schemas += 1;

        for (label, bytes) in corpus::INPUTS {
            let cbor = corpus::hex(bytes);
            let mut verdicts = Vec::with_capacity(MatchPolicy::ALL.len());
            for policy in MatchPolicy::ALL {
                let outcome =
                    interp::check_rule_with(&schema, root, &cbor, policy).unwrap_or_else(|e| {
                        panic!("{slug}/{file} under {policy:?} refused `{label}`: {e:?}")
                    });
                assert!(
                    !outcome
                        .caveats
                        .iter()
                        .any(|c| matches!(c, interp::Caveat::Scaffolding(_))),
                    "{slug}/{file}: lowering left scaffolding reachable: {:?}",
                    outcome.caveats
                );
                if outcome.is_exact() {
                    decided += 1;
                } else {
                    inconclusive += 1;
                }
                verdicts.push(outcome);
            }
            for i in 0..verdicts.len() {
                for j in (i + 1)..verdicts.len() {
                    if verdicts[i].is_exact()
                        && verdicts[j].is_exact()
                        && verdicts[i].matched != verdicts[j].matched
                    {
                        divergent[i][j] += 1;
                    }
                }
            }
        }
    }

    println!(
        "corpus policy sweep: {schemas} schemas, {decided} decided, {inconclusive} inconclusive"
    );
    for (i, row) in divergent.iter().enumerate() {
        for (j, count) in row.iter().enumerate().skip(i + 1) {
            println!(
                "  {:?} vs {:?}: {count} divergent",
                MatchPolicy::ALL[i],
                MatchPolicy::ALL[j]
            );
        }
    }
    assert!(
        schemas >= MIN_CLOSED_BLOCKS,
        "only {schemas} matchable schemas"
    );
}

/// The S1 discriminability measurement, over real CDDL.
///
/// This is the deliverable `CDDL_IR_DESIGN.md` §14 Phase 4 asks for: "a report
/// of how many corpus schemas are fully discriminable, and for those that are
/// not, which arms overlap." §12 S1's open question is whether a determinism
/// profile is worth standardising and, if so, how strong its discriminator
/// should be — and that turns entirely on how many real choices each candidate
/// strength can actually dispatch. So the report is cumulative by layer: the
/// row for `tag` is "what a major-type-plus-tag discriminator buys", not "what
/// needs the tag and nothing else".
///
/// Analysis only. Nothing here rewrites a schema, so it is cheap enough to run
/// in the ordinary suite rather than behind `#[ignore]`.
///
/// `closed` blocks and `fragment` blocks are reported apart, because a fragment
/// references rules defined in another block and those references lower to
/// `Node::Unresolved`. An unresolved arm is not provably disjoint from
/// anything, so fragments systematically *under-report* — which is the safe
/// direction, but makes them useless as a measurement. The headline numbers are
/// the `closed` ones.
///
/// Prints its tables; run with `--nocapture`. The assertions are floors only,
/// so that adding corpus documents does not mean editing expected counts.
#[test]
fn the_ietf_corpus_discriminability_report() {
    silence_panics();
    let m = manifest();
    let dir = corpus_dir();
    let skip: BTreeSet<&str> = KNOWN_LOWERING_DEFECTS.iter().map(|(p, _)| *p).collect();

    let mut tally = [Tally::default(), Tally::default()];
    // Which schemas, by name, hit each obstacle — three examples per reason is
    // enough to go and look at, and a bare count is not actionable.
    let mut examples: Vec<(String, Vec<String>)> = Vec::new();
    let mut widest: Vec<(usize, String)> = Vec::new();

    for (slug, file, tier) in manifest_files(&m) {
        let key = format!("{slug}/{file}");
        if skip.contains(key.as_str()) {
            continue;
        }
        let slot = match tier.as_str() {
            "closed" => 0,
            "fragment" => 1,
            _ => continue,
        };

        let path = dir.join(&slug).join(&file);
        let src = std::fs::read_to_string(&path).expect("the committed block is readable");
        let cddl = lex(&src)
            .and_then(build_cddl)
            .unwrap_or_else(|e| panic!("{key} no longer parses: {}", e.message()));
        let mut schema = ir::lower(&cddl).schema;
        ir::analyse(&mut schema);
        ir::optimize(&mut schema, &ir::OptOptions::default());
        if !schema.facts().is_computed() {
            ir::analyse(&mut schema);
        }

        let report = discrim::discriminability(&schema);
        assert!(report.facts_computed, "{key}: facts should be computed");

        let t = &mut tally[slot];
        t.schemas += 1;
        t.group_choices += report.group_choices;
        if report.sites.is_empty() {
            t.without_choice += 1;
        } else {
            t.with_choice += 1;
            match report.schema_layer() {
                Some(l) => {
                    t.fully += 1;
                    t.fully_at[l as usize] += 1;
                }
                None => t.partly += 1,
            }
        }
        for site in &report.sites {
            t.sites += 1;
            if site.nested {
                t.nested += 1;
            }
            if site.arms > 8 {
                widest.push((site.arms, key.clone()));
            }
            match site.layer {
                Some(l) => t.by_layer[l as usize] += 1,
                None => {
                    t.indiscriminable += 1;
                    let arms = match schema.node(site.choice) {
                        Some(Node::Choice { arms }) => arms.clone(),
                        _ => Default::default(),
                    };
                    for overlap in &site.overlaps {
                        t.by_reason(overlap.reason.as_str()).1 += 1;
                        if slot == 0 {
                            note(&mut examples, overlap.reason.as_str(), &key);
                        }
                        // Two length-controlled strings of different
                        // lengths are separable from the header alone --
                        // `bytes .size 4` and `bytes .size 16` cannot both
                        // match -- and the ladder has no rung for it. Counting
                        // these says what a seventh rung would be worth before
                        // anyone writes one. See S1_DISCRIMINABILITY.md.
                        if let (Some(&x), Some(&y)) = (arms.get(overlap.a), arms.get(overlap.b)) {
                            if length_separable(&schema, x, y) {
                                t.size_controlled += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    for (slot, label) in [(0usize, "closed"), (1, "fragment")] {
        let t = &tally[slot];
        println!("\nS1 discriminability, IETF corpus — {label} blocks");
        println!(
            "  {} schemas; {} hold a type choice, {} do not",
            t.schemas, t.with_choice, t.without_choice
        );
        println!(
            "  of those with a choice: {} fully discriminable, {} not",
            t.fully, t.partly
        );
        println!(
            "  {} choice sites, {} not discriminable at any layer",
            t.sites, t.indiscriminable
        );
        println!("  layer              sites   cumulative   schemas fully discriminable at");
        let mut sites_cum = 0usize;
        let mut schemas_cum = 0usize;
        for (i, &layer) in Layer::LADDER.iter().enumerate() {
            sites_cum += t.by_layer[i];
            schemas_cum += t.fully_at[i];
            println!(
                "    {:<8} ({:>6}) {:>5}   {:>10}   {:>10}",
                layer.as_str(),
                layer.band().as_str(),
                t.by_layer[i],
                sites_cum,
                schemas_cum,
            );
        }
        let mut reasons = t.reasons.clone();
        reasons.sort_by_key(|r| std::cmp::Reverse(r.1));
        if !reasons.is_empty() {
            println!("  overlapping pairs by obstacle:");
            for (reason, n) in &reasons {
                println!("    {reason:<14} {n:>5}");
            }
            println!(
                "    of all the above, {} pairs are two `.size`-controlled strings \
                 of provably different length",
                t.size_controlled
            );
        }
        println!(
            "  {} group (`//`) choices counted but not analysed; {} sites hold a nested choice",
            t.group_choices, t.nested
        );
    }

    if !examples.is_empty() {
        println!("\nwhere to look (closed blocks):");
        for (reason, where_) in &examples {
            println!("  {reason:<14} {}", where_.join(", "));
        }
    }

    widest.sort_by_key(|w| std::cmp::Reverse(w.0));
    widest.dedup_by(|a, b| a.1 == b.1);
    if !widest.is_empty() {
        println!("\nwidest choices:");
        for (arms, key) in widest.iter().take(8) {
            println!("  {arms:>4} arms  {key}");
        }
    }

    // Floors. The point of these is that a corpus or analysis regression that
    // silently empties the measurement must fail rather than print zeroes.
    let closed = &tally[0];
    assert!(
        closed.schemas >= MIN_CLOSED_BLOCKS,
        "only {} closed blocks analysed",
        closed.schemas
    );
    assert!(
        closed.sites >= 200,
        "only {} choice sites found in closed blocks; the measurement is too \
         thin to say anything about S1",
        closed.sites
    );
    assert!(
        closed.by_layer[Layer::Shape as usize] + closed.by_layer[Layer::Key as usize] > 0,
        "no closed block needs the container layers. Either the corpus has lost \
         its map-discriminated choices or the container tests have stopped \
         firing — the hand-written corpus reaches none of them, so this is the \
         only place that would notice"
    );
}

/// Counts for one tier. Separated out because the report is produced twice.
#[derive(Default)]
struct Tally {
    schemas: usize,
    with_choice: usize,
    without_choice: usize,
    fully: usize,
    partly: usize,
    sites: usize,
    indiscriminable: usize,
    nested: usize,
    group_choices: usize,
    /// Sites whose weakest separating layer is this one.
    by_layer: [usize; 6],
    /// Schemas all of whose sites dispatch, worst site at this layer.
    fully_at: [usize; 6],
    /// Same-major overlaps that a length control would have separated.
    size_controlled: usize,
    reasons: Vec<(String, usize)>,
}

impl Tally {
    fn by_reason(&mut self, reason: &str) -> &mut (String, usize) {
        if let Some(i) = self.reasons.iter().position(|(k, _)| k == reason) {
            return &mut self.reasons[i];
        }
        self.reasons.push((reason.to_string(), 0));
        self.reasons.last_mut().expect("just pushed")
    }
}

/// Whether `a` and `b` are both `.size`-controlled and the two controllers
/// cannot admit a common length.
///
/// A lower bound on what a length rung would buy: it says nothing about pairs
/// whose lengths are fixed some other way, such as a `bstr` of a literal value.
fn length_separable(schema: &ir::Schema, a: ir::NodeId, b: ir::NodeId) -> bool {
    let sized = |n: ir::NodeId| match schema.resolve(n) {
        Some((
            _,
            Node::Control {
                op: CtlOp::Size,
                target,
                controller,
            },
        )) => Some((*target, *controller)),
        _ => None,
    };
    let (Some((ta, ca)), Some((tb, cb))) = (sized(a), sized(b)) else {
        return false;
    };
    // Same target major type, different admissible lengths.
    let facts = schema.facts();
    !facts.major_of(ta).is_disjoint(facts.major_of(tb))
        && facts.first_of(ca).is_disjoint(facts.first_of(cb))
}

/// Record up to three schemas per obstacle, for a reader who wants to go and
/// read the CDDL that defeated the analysis.
fn note(examples: &mut Vec<(String, Vec<String>)>, reason: &str, key: &str) {
    let slot = match examples.iter().position(|(r, _)| r == reason) {
        Some(i) => &mut examples[i].1,
        None => {
            examples.push((reason.to_string(), Vec::new()));
            &mut examples.last_mut().expect("just pushed").1
        }
    };
    if slot.len() < 3 && !slot.iter().any(|k| k == key) {
        slot.push(key.to_string());
    }
}
