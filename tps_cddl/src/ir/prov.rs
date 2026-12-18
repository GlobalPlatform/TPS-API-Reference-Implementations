/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Provenance: what source text, and what chain of passes, produced a node.
//!
//! An optimizer that cannot explain itself is unusable for a schema compiler,
//! because every diagnostic a generated decoder or a validator emits has to
//! point at CDDL the author actually wrote. Nodes, however, do not survive the
//! pipeline unchanged: monomorphization copies them, group splicing relocates
//! them, constant folding replaces them. Provenance is therefore recorded
//! out-of-line and as a *chain* — "this literal was folded by O1 from this
//! `.plus` application, which came from these byte offsets".
//!
//! Spans are stored as `u32` pairs rather than [`crate::ast::Span`] so that the
//! table is `Copy`, hashable, and serializes without fixups; the conversion
//! happens only at the diagnostic boundary. A CDDL document larger than 4 GiB
//! is not a case this crate supports.
//!
//! See `CDDL_IR_DESIGN.md` §7.3.

use crate::ast::Span;
use crate::ir::node::ProvId;

// ─── Passes ───────────────────────────────────────────────────────────────────

/// A pipeline pass, named so that provenance can say which one synthesized a
/// node.
///
/// The identifiers match the pass numbering in `CDDL_IR_DESIGN.md` §8–§10, so
/// a diagnostic mentioning `L4` can be traced to the design document and to
/// the module that implements it.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Pass {
    /// L1 — interning.
    L1Intern,
    /// L2 — rule-extension collection (`/=`, `//=`).
    L2Extend,
    /// L3 — type/group kind inference.
    L3Kind,
    /// L4 — generic monomorphization.
    L4Mono,
    /// L5 — group splicing.
    L5Splice,
    /// L6 — prelude lowering.
    L6Prelude,
    /// L7 — shape normalization.
    L7Normalize,
    /// An optimization pass, identified by its design-document number.
    Opt(u8),
}

impl Pass {
    /// The pass's short name, as used in `CDDL_IR_DESIGN.md`.
    pub fn name(&self) -> &'static str {
        match self {
            Pass::L1Intern => "L1",
            Pass::L2Extend => "L2",
            Pass::L3Kind => "L3",
            Pass::L4Mono => "L4",
            Pass::L5Splice => "L5",
            Pass::L6Prelude => "L6",
            Pass::L7Normalize => "L7",
            Pass::Opt(_) => "O",
        }
    }
}

// ─── Provenance entries ───────────────────────────────────────────────────────

/// How a node came to exist.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum ProvOrigin {
    /// Lowered directly from source text.
    Source,
    /// Synthesized by a pass, from an earlier provenance entry.
    Derived {
        /// The entry this one was derived from.
        from: ProvId,
        /// The pass responsible.
        pass: Pass,
    },
    /// Part of the RFC 8610 Appendix D standard prelude, which has no location
    /// in the user's document.
    Prelude,
    /// Synthesized with no meaningful source location at all.
    Synthetic(Pass),
}

/// One provenance record.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct Prov {
    /// Byte offset of the first character, inclusive.
    pub start: u32,
    /// Byte offset just past the last character, exclusive.
    pub end: u32,
    /// How the node came to exist.
    pub origin: ProvOrigin,
}

impl Prov {
    /// Whether this record points at real source text.
    pub fn has_location(&self) -> bool {
        self.end > self.start
    }

    /// This record as an AST span, for use in a [`crate::error::Diagnostic`].
    pub fn span(&self) -> Span {
        Span::new(self.start as usize, self.end as usize)
    }
}

// ─── The table ────────────────────────────────────────────────────────────────

/// Out-of-line provenance for every node, group, choice, entry, and rule.
///
/// Entry 0 is always [`ProvenanceTable::NOWHERE`], so a caller that has no
/// location to hand can use a valid handle rather than an `Option`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceTable {
    entries: Vec<Prov>,
}

impl Default for ProvenanceTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ProvenanceTable {
    /// The always-present "no location" handle.
    pub const NOWHERE: ProvId = ProvId(0);

    /// A table containing only [`ProvenanceTable::NOWHERE`].
    pub fn new() -> Self {
        Self {
            entries: vec![Prov {
                start: 0,
                end: 0,
                origin: ProvOrigin::Source,
            }],
        }
    }

    /// Record a span lowered directly from source.
    pub fn source(&mut self, span: &Span) -> ProvId {
        self.push(Prov {
            start: span.start as u32,
            end: span.end as u32,
            origin: ProvOrigin::Source,
        })
    }

    /// Record a prelude location, keeping the span within the prelude text for
    /// debugging the prelude itself.
    pub fn prelude(&mut self, span: &Span) -> ProvId {
        self.push(Prov {
            start: span.start as u32,
            end: span.end as u32,
            origin: ProvOrigin::Prelude,
        })
    }

    /// Record a node derived from `from` by `pass`, inheriting `from`'s span so
    /// that diagnostics still point at the author's text.
    pub fn derive(&mut self, from: ProvId, pass: Pass) -> ProvId {
        let (start, end) = match self.get(from) {
            Some(p) => (p.start, p.end),
            None => (0, 0),
        };
        self.push(Prov {
            start,
            end,
            origin: ProvOrigin::Derived { from, pass },
        })
    }

    /// Record a node with no source location, synthesized by `pass`.
    pub fn synthetic(&mut self, pass: Pass) -> ProvId {
        self.push(Prov {
            start: 0,
            end: 0,
            origin: ProvOrigin::Synthetic(pass),
        })
    }

    /// The record behind `id`, or `None` if `id` is out of range.
    pub fn get(&self, id: ProvId) -> Option<Prov> {
        self.entries.get(id.0 as usize).copied()
    }

    /// The source span behind `id`, following `Derived` links back to the
    /// nearest record that has a real location.
    ///
    /// A derived record inherits its ancestor's span, so following the chain is
    /// normally unnecessary; it matters when a pass synthesized a node from one
    /// that itself had no location, in which case the walk finds the first real
    /// span in the chain or gives up at the root.
    pub fn resolve_span(&self, id: ProvId) -> Option<Span> {
        let mut cur = id;
        // The chain is built by appending, so `from` is always a lower index
        // than the record holding it, which bounds the walk. The explicit
        // counter guards against a hand-built or deserialized table that
        // violates that.
        for _ in 0..self.entries.len() {
            let prov = self.get(cur)?;
            if prov.has_location() {
                return Some(prov.span());
            }
            match prov.origin {
                ProvOrigin::Derived { from, .. } if from != cur => cur = from,
                _ => return None,
            }
        }
        None
    }

    /// The chain of passes that produced `id`, outermost first.
    pub fn pass_chain(&self, id: ProvId) -> Vec<Pass> {
        let mut out = Vec::new();
        let mut cur = id;
        for _ in 0..self.entries.len() {
            let Some(prov) = self.get(cur) else { break };
            match prov.origin {
                ProvOrigin::Derived { from, pass } => {
                    out.push(pass);
                    if from == cur {
                        break;
                    }
                    cur = from;
                }
                ProvOrigin::Synthetic(pass) => {
                    out.push(pass);
                    break;
                }
                ProvOrigin::Source | ProvOrigin::Prelude => break,
            }
        }
        out
    }

    /// The number of records held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Always false: the table always holds [`ProvenanceTable::NOWHERE`].
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Every record, in handle order.
    pub fn entries(&self) -> &[Prov] {
        &self.entries
    }

    /// Rebuild a table from `entries`.
    ///
    /// Unlike the interning arenas this takes the records verbatim rather than
    /// replaying the constructors, because [`ProvenanceTable::derive`] computes
    /// a derived record's span by following its parent — replaying it would
    /// recompute, not restore.
    ///
    /// Returns `None` if `entries` is empty, since
    /// [`ProvenanceTable::NOWHERE`] must always resolve.
    pub(crate) fn from_entries(entries: Vec<Prov>) -> Option<Self> {
        if entries.is_empty() {
            return None;
        }
        Some(Self { entries })
    }

    fn push(&mut self, prov: Prov) -> ProvId {
        let id = ProvId(self.entries.len() as u32);
        self.entries.push(prov);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nowhere_is_always_present() {
        let t = ProvenanceTable::new();
        assert_eq!(t.len(), 1);
        assert!(!t.is_empty());
        let p = t.get(ProvenanceTable::NOWHERE).expect("entry 0 exists");
        assert!(!p.has_location());
    }

    #[test]
    fn source_spans_round_trip() {
        let mut t = ProvenanceTable::new();
        let id = t.source(&Span::new(10, 20));
        assert_eq!(t.resolve_span(id), Some(Span::new(10, 20)));
        assert!(t.pass_chain(id).is_empty());
    }

    #[test]
    fn derived_nodes_inherit_the_authors_span() {
        let mut t = ProvenanceTable::new();
        let src = t.source(&Span::new(4, 9));
        let mono = t.derive(src, Pass::L4Mono);
        let folded = t.derive(mono, Pass::Opt(1));
        assert_eq!(
            t.resolve_span(folded),
            Some(Span::new(4, 9)),
            "a folded literal still points at the CDDL that was written"
        );
        assert_eq!(t.pass_chain(folded), vec![Pass::Opt(1), Pass::L4Mono]);
    }

    #[test]
    fn synthetic_nodes_have_no_span_but_name_their_pass() {
        let mut t = ProvenanceTable::new();
        let id = t.synthetic(Pass::L5Splice);
        assert_eq!(t.resolve_span(id), None);
        assert_eq!(t.pass_chain(id), vec![Pass::L5Splice]);
    }

    #[test]
    fn deriving_from_a_synthetic_node_walks_to_the_root() {
        let mut t = ProvenanceTable::new();
        let synth = t.synthetic(Pass::L5Splice);
        let derived = t.derive(synth, Pass::Opt(2));
        assert_eq!(t.resolve_span(derived), None);
        assert_eq!(t.pass_chain(derived), vec![Pass::Opt(2), Pass::L5Splice]);
    }

    #[test]
    fn out_of_range_handles_do_not_panic() {
        let t = ProvenanceTable::new();
        assert_eq!(t.get(ProvId(7)), None);
        assert_eq!(t.resolve_span(ProvId(7)), None);
        assert!(t.pass_chain(ProvId(7)).is_empty());
    }

    #[test]
    fn prelude_entries_are_distinguishable() {
        let mut t = ProvenanceTable::new();
        let id = t.prelude(&Span::new(1, 5));
        let p = t.get(id).expect("just pushed");
        assert_eq!(p.origin, ProvOrigin::Prelude);
        assert_eq!(t.resolve_span(id), Some(Span::new(1, 5)));
    }
}
