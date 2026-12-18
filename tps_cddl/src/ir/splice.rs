/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Pass L5 — group inclusion, unwrapping, and `&`-enumeration.
//!
//! After this pass every group entry is a value or a sub-group: no entry still
//! names a rule, and no [`Node::Enum`] or [`Node::Unwrap`] remains.
//!
//! `~` is resolved here, in both of RFC 8610 §3.7's two readings and in both
//! positions it can be written in, because which reading applies depends on the
//! target rather than on the syntax: `~` of a map or an array is a group to
//! splice, `~` of a tag is the type inside it. So a keyless entry's `~` may stop
//! being an inclusion and become a value, and a type-position [`Node::Unwrap`]
//! is rewritten rather than rejected. Only a group target in a type position has
//! no meaning, there being no enclosing map or array, and that is the case this
//! pass reports.
//!
//! # What this pass does not do
//!
//! It does not *flatten* an included group into its parent. The design
//! originally placed flattening here, on the model of what `ast.rs` then did,
//! but flattening is not semantics-preserving and therefore does not belong in
//! lowering -- and `ast.rs` no longer does it either, for these same reasons:
//!
//! * RFC 8610 §3.2 makes an occurrence indicator apply to the included group as
//!   a unit, so `* (a, b)` admits `a, b, a, b` but not `a, a, b`. Flattening it
//!   to `* a, * b` admits the latter, which is a different language.
//! * RFC 8610 §3.5.4 defines the cut operator in terms of the *preceding
//!   entries of a group*. Splicing a sub-group's entries into its parent
//!   changes which entries precede which, so whether flattening preserves cut
//!   behaviour depends on a propagation rule the RFC does not state. That is
//!   `CDDL_IR_DESIGN.md` §12 S2.
//!
//! Flattening is consequently an optimization, applied where the occurrence is
//! exactly one and the interaction with cut has been settled, not a lowering
//! step. Representing the nesting faithfully is also a capability gain: the
//! existing AST-level flattener cannot express `* (a, b)` at all, and
//! approximates it.

use std::collections::HashSet;

use crate::error::{Diagnostic, Level};
use crate::ir::lower::Lowerer;
use crate::ir::node::{
    ChoiceId, Entry, EntryBody, GroupChoice, GroupId, Node, NodeId, RuleBody, RuleId,
};
use crate::ir::prov::Pass;

/// Resolve every [`EntryBody::Include`] to an [`EntryBody::Group`].
pub(super) fn run_splice(lw: &mut Lowerer<'_>) {
    for i in 0..lw.schema_ref().choice_count() {
        let id = ChoiceId(i as u32);
        let Some(choice) = lw.schema_ref().choice(id).cloned() else {
            continue;
        };
        if !choice
            .entries
            .iter()
            .any(|e| matches!(e.body, EntryBody::Include { .. }))
        {
            continue;
        }
        let mut entries = Vec::with_capacity(choice.entries.len());
        for entry in choice.entries.iter() {
            match &entry.body {
                EntryBody::Include { rule, args, unwrap } => {
                    debug_assert!(
                        args.is_empty(),
                        "pass L4 must have monomorphized every inclusion"
                    );
                    let body = resolve_inclusion(lw, *rule, *unwrap, entry);
                    let prov = lw.derive(entry.prov, Pass::L5Splice);
                    entries.push(Entry {
                        occur: entry.occur,
                        key: entry.key.clone(),
                        body,
                        cut: entry.cut,
                        prov,
                    });
                }
                _ => entries.push(entry.clone()),
            }
        }
        lw.schema_mut().replace_choice(
            id,
            GroupChoice {
                entries: entries.into_boxed_slice(),
            },
        );
    }
}

/// What including `rule` at `entry` resolves to.
///
/// A plain inclusion is always a group. An unwrap is whichever of RFC 8610
/// §3.7's two results applies: `~` of a map or array is a group to splice in,
/// but `~` of a *tag* is the tagged type, which makes the entry an ordinary
/// value — `[~posix-time]` with `posix-time = #6.1(int)` is `[int]`.
///
/// Returns the "matches nothing" group on failure, having reported why: an
/// inclusion that cannot be resolved must narrow the language, never widen it,
/// so that a generator built on a broken schema rejects data rather than
/// accepting whatever happens to arrive.
fn resolve_inclusion(lw: &mut Lowerer<'_>, rule: RuleId, unwrap: bool, entry: &Entry) -> EntryBody {
    let Some(def) = lw.schema_ref().rule(rule).cloned() else {
        return EntryBody::Group(crate::ir::GroupId(0));
    };
    if unwrap {
        match unwrap_rule(lw, rule, 0) {
            Unwrapped::Group(g) => EntryBody::Group(g),
            Unwrapped::Value(node) => EntryBody::Value(node),
            Unwrapped::Any => EntryBody::Value(lw.schema_mut().push_node(Node::Any)),
            Unwrapped::Invalid(why) => {
                report(lw, entry, why);
                EntryBody::Group(crate::ir::GroupId(0))
            }
        }
    } else {
        match &def.body {
            RuleBody::Group(g) => EntryBody::Group(*g),
            RuleBody::Type(_) => {
                let name = lw.rule_name(rule).to_owned();
                report(
                    lw,
                    entry,
                    format!("`{name}` is a type, so it cannot be included as a group"),
                );
                EntryBody::Group(crate::ir::GroupId(0))
            }
        }
    }
}

// ─── Unwrapping (`~`, RFC 8610 §3.7) ──────────────────────────────────────────

/// What `~` yields, which depends on the shape of what is being unwrapped.
///
/// RFC 8610 §3.7 is two-valued: unwrapping a map or an array gives a *group*,
/// to be spliced into the enclosing map or array; unwrapping a *tag* gives the
/// tagged *type*, usable anywhere a type is — the RFC's own example being
/// `field4: ~time`, which is `field4: number`.
enum Unwrapped {
    /// `~t` where `t` is a map, array or group rule.
    Group(GroupId),
    /// `~t` where `t = #6.N(T)` — the type `T`.
    Value(NodeId),
    /// `~t` where `t` is a tag with no content type (`#6`, `#6.N`).
    Any,
    /// `~t` is not something §3.7 can unwrap; the string says why.
    Invalid(String),
}

/// How many links [`unwrap_rule`] follows through aliases and nested `~`
/// before giving up, bounding reference cycles.
const MAX_UNWRAP_DEPTH: u32 = 8;

/// Resolve `~rule`. Mirrors [`crate::ast::resolve_unwrap`], which is the same
/// reading applied to the AST by the checkers and the generators.
fn unwrap_rule(lw: &Lowerer<'_>, rule: RuleId, depth: u32) -> Unwrapped {
    if depth >= MAX_UNWRAP_DEPTH {
        let name = lw.rule_name(rule);
        return Unwrapped::Invalid(format!(
            "`~{name}` exceeds the {MAX_UNWRAP_DEPTH}-link unwrap resolution limit \
             (reference cycle?)"
        ));
    }
    let Some(def) = lw.schema_ref().rule(rule) else {
        return Unwrapped::Invalid("unwrap of an unknown rule".to_string());
    };
    match &def.body {
        // Unwrapping a group rule is a no-op rather than an error: the target
        // already is a group, which is what `~` would have produced.
        RuleBody::Group(g) => Unwrapped::Group(*g),
        RuleBody::Type(node) => unwrap_node(lw, rule, *node, depth),
    }
}

/// Resolve `~` applied to the type at `node`; `rule` names it for diagnostics.
fn unwrap_node(lw: &Lowerer<'_>, rule: RuleId, node: NodeId, depth: u32) -> Unwrapped {
    if depth >= MAX_UNWRAP_DEPTH {
        let name = lw.rule_name(rule);
        return Unwrapped::Invalid(format!(
            "`~{name}` exceeds the {MAX_UNWRAP_DEPTH}-link unwrap resolution limit \
             (reference cycle?)"
        ));
    }
    let name = lw.rule_name(rule).to_owned();
    match lw.schema_ref().resolve(node) {
        Some((_, Node::Map(g))) | Some((_, Node::Array(g))) => Unwrapped::Group(*g),
        Some((_, Node::Tag { inner, .. })) => Unwrapped::Value(*inner),
        // `#6` / `#6.N` with no content type.
        Some((_, Node::Major { major: 6, .. })) => Unwrapped::Any,
        // `~b` where `b = ~c`: unwrap `c`, then unwrap its result again.
        Some((_, Node::Unwrap { rule: inner, args })) if args.is_empty() => {
            let inner = *inner;
            match unwrap_rule(lw, inner, depth + 1) {
                Unwrapped::Value(node) => unwrap_node(lw, inner, node, depth + 1),
                other => other,
            }
        }
        Some((_, Node::Unwrap { .. })) | Some((_, Node::Inst { .. })) => Unwrapped::Invalid(
            format!("`~{name}`: unwrapping a generic instantiation is not supported"),
        ),
        Some((_, Node::Choice { .. })) => Unwrapped::Invalid(format!(
            "`~{name}`: `{name}` is a type choice; RFC 8610 §3.7 unwraps a single \
             map, array or tag"
        )),
        Some(_) => Unwrapped::Invalid(format!(
            "`~{name}`: `{name}` is not a map, an array or a tag, so there is nothing \
             to unwrap"
        )),
        None => Unwrapped::Invalid(format!("`~{name}`: `{name}` cannot be resolved")),
    }
}

fn report(lw: &mut Lowerer<'_>, entry: &Entry, message: String) {
    let span = lw
        .schema_ref()
        .span_of(entry.prov)
        .unwrap_or_else(|| crate::ast::Span::new(0, 0));
    lw.push_diagnostic(Diagnostic {
        level: Level::Error,
        span,
        message,
    });
}

// ─── `&`-enumeration ──────────────────────────────────────────────────────────

/// Rewrite every [`Node::Enum`] into a [`Node::Choice`] over the group's
/// entries' value types, and report every [`Node::Unwrap`] that survived.
///
/// RFC 8610 §2.2.2.1: `&` yields "the set of values that the values of the
/// group given can take". Keys and occurrence indicators are therefore
/// irrelevant here — only the value types matter — which is why an enumeration
/// over `( red: 0, green: 1 )` is `0 / 1`.
pub(super) fn run_enums(lw: &mut Lowerer<'_>) {
    for i in 0..lw.schema_ref().node_count() {
        let id = NodeId(i as u32);
        match lw.schema_ref().node(id).cloned() {
            Some(Node::Enum(group)) => {
                let mut arms = Vec::new();
                let mut seen = HashSet::new();
                collect_values(lw, group, &mut arms, &mut seen, 0);
                // An empty `arms` matches nothing, which is the right answer
                // for `& $$unplugged-socket`. The node is rewritten in place
                // rather than collapsed to its single arm, because references
                // to it are already issued.
                lw.schema_mut().replace_node(
                    id,
                    Node::Choice {
                        arms: arms.into_boxed_slice(),
                    },
                );
            }
            Some(Node::Unwrap { rule, .. }) => resolve_unwrap_node(lw, id, rule),
            _ => {}
        }
    }
}

/// Resolve a [`Node::Unwrap`] written in a *type* position.
///
/// This is RFC 8610 §3.7's tag case — `field4: ~time` is `field4: number` —
/// so the node is rewritten to the tagged type. Only the group case has no
/// meaning here, there being no enclosing map or array to splice it into.
///
/// The rewrite is a one-arm [`Node::Choice`] rather than a copy of the inner
/// node, so that a chain like `b = #6.1(~c)` still resolves: the inner node is
/// reached by this same pass in its own right instead of being cloned while
/// still unresolved.
fn resolve_unwrap_node(lw: &mut Lowerer<'_>, id: NodeId, rule: RuleId) {
    match unwrap_rule(lw, rule, 0) {
        Unwrapped::Value(inner) => {
            lw.schema_mut().replace_node(
                id,
                Node::Choice {
                    arms: Box::new([inner]),
                },
            );
        }
        Unwrapped::Any => {
            lw.schema_mut().replace_node(id, Node::Any);
        }
        Unwrapped::Group(_) => {
            let name = lw.rule_name(rule).to_owned();
            report_at_rule(
                lw,
                rule,
                format!(
                    "`{name}` is a map, an array or a group, so `~{name}` is a group \
                     (RFC 8610 §3.7) and can only appear as a group entry"
                ),
            );
            lw.schema_mut()
                .replace_node(id, Node::Choice { arms: Box::new([]) });
        }
        Unwrapped::Invalid(why) => {
            report_at_rule(lw, rule, why);
            lw.schema_mut()
                .replace_node(id, Node::Choice { arms: Box::new([]) });
        }
    }
}

/// Report `message` against `rule`'s own source location.
fn report_at_rule(lw: &mut Lowerer<'_>, rule: RuleId, message: String) {
    let prov = lw.schema_ref().rule(rule).map(|r| r.prov);
    let span = prov
        .and_then(|p| lw.schema_ref().span_of(p))
        .unwrap_or_else(|| crate::ast::Span::new(0, 0));
    lw.push_diagnostic(Diagnostic {
        level: Level::Error,
        span,
        message,
    });
}

/// Gather the value types of `group`'s entries, descending into sub-groups.
///
/// `seen` guards against a group that includes itself, which is representable
/// after L5 precisely because inclusions are handles rather than copies.
fn collect_values(
    lw: &Lowerer<'_>,
    group: GroupId,
    out: &mut Vec<NodeId>,
    seen: &mut HashSet<GroupId>,
    depth: u32,
) {
    const MAX_DEPTH: u32 = 64;
    if depth >= MAX_DEPTH || !seen.insert(group) {
        return;
    }
    let Some(g) = lw.schema_ref().group(group) else {
        return;
    };
    let choices: Vec<ChoiceId> = g.choices.to_vec();
    for cid in choices {
        let Some(choice) = lw.schema_ref().choice(cid) else {
            continue;
        };
        let bodies: Vec<EntryBody> = choice.entries.iter().map(|e| e.body.clone()).collect();
        for body in bodies {
            match body {
                EntryBody::Value(node) => out.push(node),
                EntryBody::Group(sub) => collect_values(lw, sub, out, seen, depth + 1),
                // L5 has already run, so this is unreachable in a well-formed
                // schema; ignoring it keeps the walk total.
                EntryBody::Include { .. } => {}
            }
        }
    }
}
