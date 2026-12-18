/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `cbor_inspect`: a structural view of a document that cannot flood the reply.
//!
//! # The budget is per container, so the declared defaults do not bound anything
//!
//! `Budget::max_children` is applied to *each* node independently
//! (`tps_cbor_core/src/outline.rs`'s `prune`), so the schema's defaults -- `depth = 3`,
//! `max_items = 32` -- admit up to 32^3 nodes, around 32,768 lines and a megabyte of text. That is
//! bounded in the sense that it terminates and in no other sense.
//!
//! So the budget the caller asks for is a *starting point*. This module renders, measures, and
//! narrows until the result fits [`SOFT_REPLY_BYTES`], then reports the budget it actually used.
//! Narrowing has to be reported: a caller comparing two calls' output needs to know that the
//! second was pruned harder, and a model told `max_items: 32` that silently got 6 would draw
//! conclusions about the data from an artefact of the server.
//!
//! # Why offsets and not paths
//!
//! The follow-up argument is `at_offset`, a CBOR byte offset, because that is the coordinate
//! everything else here speaks: [`outline`] focuses on a byte range, `Node` carries `cbor` and
//! `edn` ranges, and `cddl_check` reports a failure as an offset. A dotted path would be a second
//! coordinate system with nothing behind it.

use std::fmt::Write as _;
use std::ops::Range;

use tps_cbor_core::cose::Artefact;
use tps_cbor_core::cose::describe::{self, Body, Described};
use tps_cbor_core::outline::{Budget, Node, Outline, outline};

use crate::config::Config;
use crate::reply::{SOFT_REPLY_BYTES, ToolError, ToolOutcome, failed};
use crate::source;
use crate::tools::{CBOR_SOURCES, optional_bool, optional_count, optional_offset, resolve};

/// The deepest and widest a request may ask for.
///
/// Both are beyond anything that will survive the narrowing loop on a real document, and exist so
/// that an absurd request is answered rather than refused.
const MAX_DEPTH: u64 = 16;
const MAX_ITEMS: u64 = 256;

/// The floors the narrowing loop will not go below.
///
/// Two children at one level is still an answer -- it names the root's kind and shows that it has
/// more than two children -- whereas zero of either is a reply that says nothing.
const MIN_CHILDREN: usize = 2;
const MIN_DEPTH: usize = 1;

/// How many times to re-render while narrowing.
///
/// Each attempt re-runs `SpanMap::build`, which is O(document), so the loop is deliberately short.
/// The estimate in [`narrowed`] converges in one or two steps; the rest is insurance against a
/// document whose shape defeats it.
const MAX_ATTEMPTS: usize = 6;

/// Answer a `cbor_inspect` call.
pub fn run(config: &Config, params: &serde_json::Value) -> ToolOutcome {
    let bytes = source::cbor(config, resolve(params, "", &CBOR_SOURCES)?)?;
    let requested = Budget {
        depth: optional_count(params, "depth", 3, MAX_DEPTH)? as usize,
        max_children: optional_count(params, "max_items", 32, MAX_ITEMS)? as usize,
        max_text: Budget::default().max_text,
    };
    let redact = optional_bool(params, "redact", true)?;
    let at = optional_offset(params, "at_offset")?;

    if bytes.is_empty() {
        return failed("the document is empty, so there is nothing to inspect");
    }
    let focus = match at {
        None => None,
        Some(offset) => {
            let offset = usize::try_from(offset).unwrap_or(usize::MAX);
            if offset >= bytes.len() {
                return failed(format!(
                    "byte offset {offset} is past the end of a {}-byte document",
                    bytes.len()
                ));
            }
            Some(offset..offset + 1)
        }
    };

    // Which labels to withhold is the document's business, not the caller's: `-1` is a Symmetric
    // key's secret `k` and an EC2 key's public `crv`, so there is no one constant set.
    let labels: &[i64] = if redact {
        describe::redact_labels(&bytes)
    } else {
        &[]
    };

    let (view, used) = narrowed(&bytes, &requested, focus.as_ref(), labels)?;

    let mut out = String::new();
    if let Ok(described) = describe::describe(&bytes) {
        out.push_str(&cose_summary(&described));
    }
    out.push_str(&view.render());
    out.push_str(&notes(&view, &requested, &used, focus.as_ref(), redact));
    Ok(out)
}

/// Render under `requested`, narrowing until the text fits.
///
/// The narrowing is driven by measurement rather than by halving, because an outline's size grows
/// as `branch^depth` and both factors can be the binding one:
///
/// * **Width binds** when the budget is narrower than the document's own branching -- a 65,536
///   element array under `max_items: 32`. Dividing the width by the depth-th root of the overrun
///   undoes it in one move.
/// * **Depth binds** when it is not -- a four-wide tree eight levels down under `max_items: 256`,
///   where lowering the width to 180, to 126, to 2 changes nothing at all because no container has
///   more than four children. There the step that works is lowering *depth*, by
///   `log(overrun) / log(branch)` levels, which again lands in one move.
///
/// Telling them apart needs the document's actual branching, and the built view reports it: a view
/// showing `n` nodes over `d` levels branched about `n^(1/d)` ways. The requested depth is also
/// clamped to the depth the document actually has, so that `depth: 16` on an eight-level document
/// does not spend seven attempts decrementing through levels that were never there.
///
/// [`MAX_ATTEMPTS`] bounds the loop whatever the shape, and each attempt is a full `SpanMap::build`
/// over the document, so landing in one or two steps is the point rather than a nicety.
fn narrowed(
    bytes: &[u8],
    requested: &Budget,
    focus: Option<&Range<usize>>,
    labels: &[i64],
) -> Result<(Outline, Budget), ToolError> {
    let mut budget = *requested;
    let mut attempts = 0;
    loop {
        let view = build(bytes, &budget, focus, labels)?;
        let rendered = view.render().len();
        attempts += 1;
        if rendered <= SOFT_REPLY_BYTES || attempts >= MAX_ATTEMPTS {
            return Ok((view, budget));
        }

        // A requested depth deeper than the document is not a request that can be met, and
        // reporting it as the budget in force would be a lie about what was pruned.
        let actual = depth_of(&view.root);
        budget.depth = budget.depth.min(actual.max(MIN_DEPTH));

        let overrun = rendered as f64 / SOFT_REPLY_BYTES as f64;
        let levels = budget.depth.max(1) as f64;
        let branch = (view.shown() as f64).powf(1.0 / levels).max(2.0);

        // Width is the constraint only while the budget is at or below the document's branching.
        let narrower = ((budget.max_children as f64 / overrun.powf(1.0 / levels)).floor() as usize)
            .clamp(MIN_CHILDREN, budget.max_children);
        let width_binds = (budget.max_children as f64) <= branch && narrower < budget.max_children;

        if width_binds {
            budget.max_children = narrower;
        } else if budget.depth > MIN_DEPTH {
            let drop = (overrun.ln() / branch.ln()).ceil().max(1.0) as usize;
            budget.depth = budget.depth.saturating_sub(drop).max(MIN_DEPTH);
        } else if narrower < budget.max_children {
            budget.max_children = narrower;
        } else {
            // At the floor of both and still over. `reply::bounded` is the backstop; returning
            // this is better than refusing, because the caller then sees what it is up against.
            return Ok((view, budget));
        }
    }
}

/// How many levels of children the view actually has below its root.
fn depth_of(node: &Node) -> usize {
    node.children
        .iter()
        .map(depth_of)
        .max()
        .map_or(0, |d| d + 1)
}

fn build(
    bytes: &[u8],
    budget: &Budget,
    focus: Option<&Range<usize>>,
    labels: &[i64],
) -> Result<Outline, ToolError> {
    outline(bytes, budget, focus, labels)
        .map_err(|e| ToolError::Failed(format!("the CBOR does not decode: {e}")))
}

/// The registry name for an artefact kind.
///
/// Written out rather than derived from `Debug`, because this is prose a model reads and
/// `COSE_Sign1` is the name in RFC 9052 where `Sign1` is a Rust variant.
fn artefact_name(artefact: Artefact) -> &'static str {
    match artefact {
        Artefact::Key => "COSE_Key",
        Artefact::Sign1 => "COSE_Sign1",
        Artefact::Encrypt0 => "COSE_Encrypt0",
    }
}

/// The header block for a document that is a COSE artefact.
///
/// Before the outline rather than after it, because it is what tells the caller whether the tree
/// below is a message, a key, or neither -- an outline of a `COSE_Sign1` is four opaque byte
/// strings until someone says which is which.
fn cose_summary(described: &Described) -> String {
    let mut out = format!(
        "{}, {} bytes",
        artefact_name(described.artefact),
        described.total_len
    );
    if let Some(algorithm) = described.algorithm() {
        let _ = write!(out, ", alg {algorithm}");
    } else if let Some(id) = described
        .protected
        .algorithm_id
        .or(described.unprotected.algorithm_id)
    {
        let _ = write!(out, ", alg {id} (no registry name in this build)");
    }
    if let Some(kid) = described.key_id_hex() {
        let _ = write!(out, ", kid {kid}");
    }
    out.push('\n');

    match &described.body {
        Body::Sign1 {
            payload_len,
            signature_len,
        } => {
            let payload = match payload_len {
                Some(len) => format!("{len}-byte attached payload"),
                // Worth saying plainly: `cose_verify` cannot check a detached payload at all.
                None => "a detached payload, which cose_verify cannot check".to_owned(),
            };
            let _ = writeln!(out, "{payload}, {signature_len}-byte signature");
        }
        Body::Encrypt0 { ciphertext_len } => {
            let ciphertext = match ciphertext_len {
                Some(len) => format!("{len}-byte ciphertext"),
                None => "detached ciphertext".to_owned(),
            };
            let _ = writeln!(out, "{ciphertext}");
        }
        Body::Key(key) => {
            let _ = write!(out, "{}", key.key_type);
            if let Some(curve) = &key.curve {
                let _ = write!(out, " {curve}");
            }
            if let Some(algorithm) = &key.algorithm {
                let _ = write!(out, ", alg {algorithm}");
            }
            let _ = writeln!(
                out,
                "{}",
                if key.has_private {
                    ", private material present"
                } else {
                    ", public only"
                }
            );
        }
    }

    if let Some(edn) = &described.protected_edn {
        let _ = writeln!(out, "protected: {edn}");
    }
    out
}

/// Whether anything in this subtree had its value withheld.
fn any_redacted(node: &Node) -> bool {
    node.redacted || node.children.iter().any(any_redacted)
}

/// What the caller needs in order to read the outline and to ask a better second question.
fn notes(
    view: &Outline,
    requested: &Budget,
    used: &Budget,
    focus: Option<&Range<usize>>,
    redact: bool,
) -> String {
    let mut out = format!(
        "\nbudget: depth {}, {} items per container",
        used.depth, used.max_children
    );
    if used != requested {
        let _ = write!(
            out,
            " (narrowed from depth {}, {} items, to fit the reply: the item budget applies to \
             every container, so the two multiply)",
            requested.depth, requested.max_children
        );
    }
    out.push('\n');

    if let Some(range) = focus {
        let _ = writeln!(
            out,
            "rooted at the item containing byte {}, which starts at {}",
            range.start, view.root.cbor.start
        );
    }
    if !view.is_complete() {
        let _ = writeln!(
            out,
            "{} of the document's {} items shown. To open an elided subtree, call again with \
             at_offset set to the number after `@` on its line.",
            view.shown(),
            view.items
        );
    }
    if redact && any_redacted(&view.root) {
        let _ = writeln!(
            out,
            "private key parameters were withheld; pass redact: false if the private half is what \
             you are checking."
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::UserKeyPolicy;
    use crate::reply::MAX_REPLY_BYTES;

    fn config() -> Config {
        Config::resolve(
            Some(std::path::PathBuf::from("/tmp/cbor-mcp-inspect/agent")),
            UserKeyPolicy::Hidden,
            Some(std::path::PathBuf::from("/tmp/cbor-mcp-inspect/out")),
        )
        .expect("explicit directories always resolve")
    }

    fn example(name: &str) -> String {
        format!("{}/../examples/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    fn testdata(name: &str) -> String {
        format!(
            "{}/../tps_cose_tool/testdata/{name}",
            env!("CARGO_MANIFEST_DIR")
        )
    }

    #[test]
    fn a_small_document_is_shown_whole() {
        let out = run(&config(), &json!({ "hex": "a26161016162820203" })).expect("inspectable");
        assert!(out.contains("@0 map(2)"), "{out}");
        assert!(!out.contains("items shown"), "nothing was elided: {out}");
        assert!(out.contains("budget: depth 3"), "{out}");
        assert!(!out.contains("narrowed from"), "{out}");
    }

    /// The case the whole tool exists for: 196 KB of CBOR and 579 KB of EDN, which as diagnostic
    /// notation is around 145,000 tokens.
    ///
    /// The EDN figure is pinned because it is the measurement that justifies the crate, and it is
    /// *not* the 382,108 that `PLAN.md` and `README.md` quote: that is `edn-tool decode`'s output,
    /// which is emitted on one line, while this is the pretty-printed rendering `SpanMap` carries
    /// and the outline header reports. Both are real, and the difference between them is
    /// indentation rather than the span table -- `SpanMap`'s text is byte-identical to
    /// `tps_cbor_core::convert::cbor_to_edn`.
    #[test]
    fn a_huge_document_is_bounded_and_says_what_it_left_out() {
        let out = run(
            &config(),
            &json!({ "path": example("large_uint_array.cbor") }),
        )
        .expect("inspectable");

        assert!(
            out.len() < SOFT_REPLY_BYTES,
            "{} bytes is not a bounded reply",
            out.len()
        );
        assert!(out.contains("196333 bytes CBOR"), "{out}");
        assert!(out.contains("578716 bytes EDN"), "{out}");
        assert!(out.contains("children elided"), "{out}");
        assert!(
            out.contains("at_offset"),
            "it must say how to see more: {out}"
        );
    }

    /// The point at which a per-container budget stops bounding anything: a balanced quaternary
    /// tree of arrays, which `depth: 16, max_items: 256` would otherwise render in full.
    #[test]
    fn a_deep_document_narrows_the_budget_rather_than_overrunning() {
        fn nest(level: usize, out: &mut Vec<u8>) {
            if level == 0 {
                out.push(0x01);
                return;
            }
            out.push(0x84);
            for _ in 0..4 {
                nest(level - 1, out);
            }
        }
        let mut bytes = Vec::new();
        nest(8, &mut bytes);

        let hex = tps_cbor_core::convert::to_hex(&bytes).replace(' ', "");
        let out = run(
            &config(),
            &json!({ "hex": hex, "depth": 16, "max_items": 256 }),
        )
        .expect("inspectable");

        assert!(
            out.len() <= MAX_REPLY_BYTES,
            "{} bytes got past both bounds",
            out.len()
        );
        assert!(
            out.contains("narrowed from"),
            "the narrowing must be visible: {out}"
        );
    }

    #[test]
    fn an_offset_roots_the_view_at_the_item_containing_it() {
        // [1, [2, 3], 4]: the inner array starts at offset 2.
        let whole = run(&config(), &json!({ "hex": "830182020304" })).expect("inspectable");
        assert!(whole.contains("@0 array(3)"), "{whole}");

        let inner =
            run(&config(), &json!({ "hex": "830182020304", "at_offset": 2 })).expect("inspectable");
        assert!(inner.contains("@2 array(2)"), "{inner}");
        assert!(
            inner.contains("rooted at the item containing byte 2"),
            "{inner}"
        );
    }

    #[test]
    fn an_offset_past_the_end_is_a_failure_that_says_how_long_the_document_is() {
        let error = run(
            &config(),
            &json!({ "hex": "830182020304", "at_offset": 99 }),
        )
        .expect_err("no item there");
        match error {
            ToolError::Failed(message) => {
                assert!(message.contains("past the end"), "{message}");
                assert!(message.contains("6-byte"), "{message}");
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// A signed artefact is named and its headers decoded, because an outline of a COSE_Sign1 is
    /// four opaque byte strings otherwise.
    #[test]
    fn a_cose_message_is_identified_and_its_headers_decoded() {
        let out = run(
            &config(),
            &json!({ "path": example("flat_tee_claims_signed.cbor") }),
        )
        .expect("inspectable");
        assert!(out.contains("COSE_Sign1"), "{out}");
        assert!(out.contains("signature"), "{out}");
        assert!(out.contains("protected:"), "the full header map: {out}");
    }

    /// The default must not put a private scalar in a transcript.
    #[test]
    fn a_private_key_is_redacted_by_default_and_on_request_is_not() {
        let path = testdata("es256_private.cbor");
        let hidden = run(&config(), &json!({ "path": path })).expect("inspectable");
        assert!(hidden.contains("private material present"), "{hidden}");
        assert!(hidden.contains("<redacted>"), "{hidden}");
        assert!(
            hidden.contains("redact: false"),
            "it must say how: {hidden}"
        );

        let shown = run(&config(), &json!({ "path": path, "redact": false })).expect("inspectable");
        assert!(!shown.contains("<redacted>"), "{shown}");
    }

    #[test]
    fn an_empty_document_is_a_failure_rather_than_an_empty_outline() {
        let error = run(&config(), &json!({ "hex": "" })).expect_err("nothing to inspect");
        assert!(matches!(error, ToolError::Failed(_)));
    }
}
