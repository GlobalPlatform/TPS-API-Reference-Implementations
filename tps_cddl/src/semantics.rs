/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! What [`crate::cbor_check`] actually means by "matches", stated as data.
//!
//! RFC 8610 does not fully determine how a CDDL matcher resolves a group choice, assigns map
//! entries, or settles an occurrence count. Two readings are defensible and they disagree about
//! real schemas: a *search* that may reconsider an earlier assignment, and a *single forward pass*
//! that commits to each decision as it makes it. The difference is observable -- a schema can be
//! satisfiable under one and unsatisfiable under the other -- so a verdict is only as meaningful as
//! the reading behind it.
//!
//! This crate ships both readings, in different engines, and they do not agree:
//!
//! * [`crate::cbor_check`], which every caller of [`crate::check_cbor`] reaches, is the single
//!   forward pass. [`SEMANTICS`] describes it.
//! * `crate::ir::interp`'s `MatchPolicy` defaults to the search reading. Nothing in the shipped
//!   tools calls it.
//!
//! What they now disagree about is only that: `tests/ir_differential.rs` compares them over the
//! whole corpus, and the schemas left where the verdicts differ are the two where RFC 8610 leaves
//! the order of an occurrence's expansion unstated. Every disagreement that was a *defect* in the
//! forward pass rather than a reading of an open question has been fixed, so [`DIVERGENCES`] is
//! empty -- which is a claim about the corpus, not a proof.
//!
//! So a tool reporting a verdict from `check_cbor` should report [`SEMANTICS`] alongside it, which
//! is why this is machine-readable data and not prose in a README. A caller that cannot see which
//! reading produced a verdict has no way to know whether a `valid: false` is about its data or
//! about an undetermined corner of the specification.
//!
//! [`MatchSemantics::to_json`] is the wire form, and is the reason this is in the library rather
//! than in `main.rs`: the `cddl` CLI and the MCP server both report a verdict and both have to
//! describe the same engine, so the description has one home and neither restates it.
//!
//! Everything here was established by reading `cbor_check.rs` rather than from its documentation,
//! and the open questions are the ones put to the CBOR working group. Nothing in this module
//! asserts that the implemented reading is the *correct* one.

use serde_json::{Value, json};

/// A construct where this engine is known to diverge from RFC 8610.
///
/// Not a prediction: each of these has a reproducing test case and a write-up in
/// `CBOR_CHECK_DEFECTS.md` at the repository root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Divergence {
    /// The defect's identifier in `CBOR_CHECK_DEFECTS.md`, such as `D4`.
    pub id: &'static str,
    /// The CDDL construct affected, as it is written in a schema.
    pub construct: &'static str,
    /// What goes wrong, in terms of the verdict a caller receives.
    pub effect: &'static str,
    /// The normative text the behaviour departs from.
    pub reference: &'static str,
    /// Which way the verdict is wrong.
    pub direction: Direction,
}

/// Which way a [`Divergence`] gets the verdict wrong.
///
/// Worth classifying rather than merely counting, because the two directions have completely
/// different consequences. A false rejection is loud: a user sees a failure on data they believe is
/// good and investigates. A false acceptance is silent, and is the one that ships bad data onward
/// under a verdict that said it was fine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Data the schema rejects is accepted.
    AcceptsTooMuch,
    /// Data the schema accepts is rejected.
    RejectsTooMuch,
    /// Both, on different inputs.
    Both,
}

impl Direction {
    /// Whether this direction can produce a false acceptance.
    pub fn can_accept_too_much(self) -> bool {
        matches!(self, Self::AcceptsTooMuch | Self::Both)
    }
}

impl Divergence {
    /// This divergence as JSON.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "construct": self.construct,
            "effect": self.effect,
            "reference": self.reference,
            "direction": self.direction.as_str(),
        })
    }
}

impl Direction {
    /// A stable identifier for this direction, for a caller that branches on it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AcceptsTooMuch => "accepts-too-much",
            Self::RejectsTooMuch => "rejects-too-much",
            Self::Both => "both",
        }
    }
}

/// A question about CDDL's matching semantics that the specification leaves open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenQuestion {
    /// The question's identifier in the working-group submission.
    pub id: &'static str,
    /// The question itself.
    pub question: &'static str,
    /// What this engine does in the absence of an answer.
    pub this_engine: &'static str,
}

impl OpenQuestion {
    /// This question as JSON.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "question": self.question,
            "this_engine": self.this_engine,
        })
    }
}

/// How an engine resolves the decisions RFC 8610 leaves open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchSemantics {
    /// Which matcher this describes, by module path.
    pub engine: &'static str,
    /// A short name for the overall reading, for a caller that wants to branch on it.
    pub policy: &'static str,
    /// How a group choice (`//`) is resolved.
    pub group_choice: &'static str,
    /// How map entries are assigned to CBOR pairs.
    pub map_entries: &'static str,
    /// How an occurrence indicator (`*`, `+`, `?`, `n*m`) settles its count.
    pub occurrences: &'static str,
    /// Constructs where the engine is known to depart from RFC 8610.
    pub divergences: &'static [Divergence],
    /// The specification questions behind the choices above.
    pub open_questions: &'static [OpenQuestion],
}

impl MatchSemantics {
    /// The divergences that can make the engine accept data the schema rejects.
    ///
    /// The ones worth leading with: a caller treating a `valid: true` as authoritative is relying
    /// on exactly these not applying to its schema.
    pub fn silent_divergences(&self) -> impl Iterator<Item = &'static Divergence> {
        self.divergences
            .iter()
            .filter(|d| d.direction.can_accept_too_much())
    }

    /// These semantics as JSON, to accompany a verdict.
    ///
    /// Reported in full rather than as a version tag a caller would have to look up: the whole
    /// point is that a verdict arrives somewhere -- a transcript, a log, a bug report -- where the
    /// engine's reading is no longer at hand, and a tag is only as good as the reader's access to
    /// the table it indexes.
    pub fn to_json(&self) -> Value {
        json!({
            "engine": self.engine,
            "policy": self.policy,
            "group_choice": self.group_choice,
            "map_entries": self.map_entries,
            "occurrences": self.occurrences,
            "divergences": self
                .divergences
                .iter()
                .map(Divergence::to_json)
                .collect::<Vec<_>>(),
            "open_questions": self
                .open_questions
                .iter()
                .map(OpenQuestion::to_json)
                .collect::<Vec<_>>(),
        })
    }
}

/// What [`crate::check_cbor`] and [`crate::check_cbor_traced`] mean by "matches".
///
/// Read off `cbor_check.rs`'s `MatchCtx`, an AST walker. The three readings below are each
/// observable: `self.mismatches.truncate(before)` is the group-choice rollback, the map entry loop
/// is a single forward pass with no reassignment of a claimed pair, and an occurrence `count` only
/// ever increases.
pub const SEMANTICS: MatchSemantics = MatchSemantics {
    engine: "tps_cddl::cbor_check",
    policy: "ONE_PASS (greedy, committed)",
    group_choice: "Ordered, first match wins. Choices are tried left to right and the first that \
                   matches is taken; mismatches recorded by a failed choice are rolled back before \
                   the next is tried. A later choice is never preferred because it would let the \
                   rest of the group match. A group spliced into a map or array offers its arms on \
                   the same terms, and each repetition of it chooses independently.",
    map_entries: "One forward pass over the group's entries. Each entry greedily claims unconsumed \
                  pairs up to its maximum occurrence, and a pair once claimed is never reassigned \
                  to a later entry. So an earlier, more general entry can starve a later, more \
                  specific one. A spliced group claims as a unit: a repetition that cannot be \
                  completed gives back every pair it claimed.",
    occurrences: "Greedy and committed, over whatever the indicator is written on -- an entry or a \
                  whole group. The count increases while the entry or group matches and is never \
                  retried at a lower count, so an occurrence that consumes an element a later part \
                  of the group needed fails the group rather than backing off.",
    divergences: DIVERGENCES,
    open_questions: OPEN_QUESTIONS,
};

/// The conformance defects still open in `CBOR_CHECK_DEFECTS.md`.
///
/// **Empty.** All twelve are fixed, so a `valid: true` from this engine is not qualified by any
/// known departure from RFC 8610. That is a statement about the defects *found*, not a proof: the
/// corpus in `tests/ir_differential.rs` is what backs it, and a construct the corpus does not reach
/// could still be wrong. The block is reported as an empty array rather than omitted, because
/// "there are no known divergences" and "this engine does not say" are different claims and a
/// caller has to be able to tell them apart.
///
/// Their identifiers are retired rather than reused, so a caller reading an archived verdict that
/// lists one can still look the number up in the document -- which is the only reason to keep
/// identifiers stable. What each was:
///
/// * D1, a range not discriminating numeric class; D2, `&group` imposing no constraint; D3, `~`
///   unwrapping; D7, `.size` on a uint read as a length; D8, recursion detected on the rule name
///   alone; and D9, the standard prelude's tag names held in a hand-written table rather than read
///   from Appendix D. Six about what a *name* or an *operator* means.
/// * D4, a cut not committing the pair, and D5, an unclaimed map pair forgiven group-wide -- the
///   pair the write-up called the map-semantics defects. With both fixed, what remains of the map
///   reading is the greedy, first-come-first-served `map_entries` policy above: a policy and not a
///   defect, because RFC 8610 Appendix C fixes no ordering.
/// * D6, D10, D11 and D12, the group defects, which turned out to be one defect in four shapes. An
///   occurrence indicator, a group choice and a `//=` plug list all have to survive a splice, and
///   none of them can survive being flattened into a `Vec<GrpEnt>`. Fixing them meant keeping the
///   group -- `ast::GroupNode` -- and matching an occurrence over it, which is what `group_choice`,
///   `map_entries` and `occurrences` above now describe.
///
/// The group four were reported here before the differential gate could see them -- a caller's
/// reason for wanting this block is to know what the engine gets wrong, and "not yet in our test
/// corpus" was not a reason to withhold it. The corpus caught up before they were fixed, which is
/// why the gate now has nothing left to adjudicate as an oracle defect: the two matchers disagree
/// on exactly the two schemas where RFC 8610 leaves the question open, and those are
/// [`OPEN_QUESTIONS`] rather than defects.
const DIVERGENCES: &[Divergence] = &[];

/// The matching questions put to the CBOR working group.
///
/// Stated as questions because they are open: the entries in `this_engine` are what `cbor_check`
/// does, not what RFC 8610 requires.
const OPEN_QUESTIONS: &[OpenQuestion] = &[
    OpenQuestion {
        id: "S2",
        question: "Does matching a group search over the possible assignments, or is one forward \
                   pass with committed choices sufficient? The interaction with a cut makes this \
                   observable rather than a matter of implementation strategy.",
        this_engine: "One forward pass. Group choices roll back, but map entry assignments and \
                      occurrence counts do not.",
    },
    OpenQuestion {
        id: "S3",
        question: "When several map entries could claim the same pair, which one does? RFC 8610 \
                   gives no ordering rule, so textual order, specificity and cut all have a claim \
                   to being decisive.",
        this_engine: "Textual order of the group's entries, first come first served, with a \
                      spliced group's entries taking their place where the splice is written.",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// No open divergence can produce a false acceptance, because there is no open divergence.
    ///
    /// Pinned as an explicit zero rather than left to the emptiness of the slice: the number that
    /// matters to a caller deciding how far to trust a `valid: true` is how many ways the engine is
    /// known to accept data the schema rejects, and a test that says so fails loudly if an entry
    /// is ever added without the write-up and the gate being brought along with it.
    #[test]
    fn no_open_divergence_can_accept_too_much() {
        assert!(SEMANTICS.divergences.is_empty());
        assert_eq!(SEMANTICS.silent_divergences().count(), 0);
    }

    /// The identifiers are the write-up's, and a retired one is not reused, so this holds
    /// vacuously today and is kept for the next entry rather than deleted with the last one.
    /// Pinned as ascending-and-unique rather than contiguous, because the property that matters is
    /// that an archived verdict's `D4` still names the same defect in the document it was read
    /// from.
    #[test]
    fn every_divergence_is_identified_and_grounded() {
        let mut previous = 0u32;
        for divergence in SEMANTICS.divergences {
            let number: u32 = divergence
                .id
                .strip_prefix('D')
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("`{}` is not a `DN` identifier", divergence.id));
            assert!(
                number > previous,
                "{} is out of order: the ids ascend in the order the write-up numbers them",
                divergence.id
            );
            previous = number;
            assert!(
                divergence.reference.starts_with("RFC 8610"),
                "{}: a divergence names the text it departs from",
                divergence.id
            );
            assert!(!divergence.construct.is_empty());
            assert!(!divergence.effect.is_empty());
        }
    }

    /// The wire form carries every divergence, because a caller that cannot see them has no basis
    /// for deciding how far to trust a verdict -- which is the only reason the block exists.
    ///
    /// With none open, what the wire form must carry is the empty array itself. A caller that sees
    /// no `divergences` key cannot tell "none known" from "this engine does not report them", and
    /// `serde_json` would happily have omitted the field, so the assertion is that the key is
    /// present and the array is empty rather than that the array is absent.
    #[test]
    fn the_wire_form_carries_the_whole_block() {
        let value = SEMANTICS.to_json();

        assert_eq!(value["engine"], "tps_cddl::cbor_check");
        let divergences = value["divergences"]
            .as_array()
            .expect("the key is present even with nothing to report");
        assert_eq!(divergences.len(), SEMANTICS.divergences.len());
        assert!(divergences.is_empty());
        assert_eq!(
            value["open_questions"].as_array().expect("array").len(),
            SEMANTICS.open_questions.len()
        );

        for key in ["policy", "group_choice", "map_entries", "occurrences"] {
            assert!(
                value[key].is_string(),
                "{key} is missing from the wire form"
            );
        }
    }

    #[test]
    fn every_open_question_says_what_this_engine_does() {
        assert!(!SEMANTICS.open_questions.is_empty());
        for question in SEMANTICS.open_questions {
            assert!(!question.this_engine.is_empty(), "{}", question.id);
            assert!(question.question.contains('?'), "{}", question.id);
        }
    }
}
