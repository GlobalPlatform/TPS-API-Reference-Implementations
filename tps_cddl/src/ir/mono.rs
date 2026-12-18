/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Pass L4 — monomorphization of generic rules.
//!
//! RFC 8610 §3.10 defines generics by substitution: `messages = message<"reboot">`
//! means the body of `message` with its parameter replaced by `"reboot"`. That
//! is exactly monomorphization, so this pass is semantics-preserving by the
//! RFC's own definition rather than by an argument of ours.
//!
//! Each distinct `(template, arguments)` pair becomes one new rule. The memo is
//! keyed on argument *handles* rather than on structure, so two structurally
//! equal arguments that happen to be separate nodes instantiate twice; hash
//! consing (optimization O9) collapses the duplicates later, and until it runs
//! the duplication costs arena space but changes nothing semantically.
//!
//! # Termination
//!
//! RFC 8610 says nothing about generic recursion, and
//!
//! ```cddl
//! a<t> = [a<[t]>]
//! b = a<int>
//! ```
//!
//! is a well-formed document whose expansion never terminates: each round wraps
//! the argument in one more array. A real bound is therefore unavoidable, and
//! this pass imposes [`crate::ir::LowerOptions::max_instantiations`] and
//! [`crate::ir::LowerOptions::max_instantiation_depth`], reporting an error
//! when either is reached rather than failing silently. Which of several
//! possible rules the language should adopt — a depth cap, a
//! strictly-decreasing-argument condition, or an outright ban on recursion
//! through a generic argument — is `CDDL_IR_DESIGN.md` §12 S8.

use crate::error::{Diagnostic, Level};
use crate::ir::GroupId;
use crate::ir::lower::Lowerer;
use crate::ir::node::{
    Entry, EntryBody, Group, GroupChoice, HeadSel, Key, Node, NodeId, Origin, RuleBody, RuleDef,
    RuleId,
};
use crate::ir::prov::Pass;

/// Replace every [`Node::Inst`] and every parameterized
/// [`EntryBody::Include`] with a reference to a monomorphic rule.
pub(super) fn run(lw: &mut Lowerer<'_>) {
    // Instantiating appends nodes, groups, and choices, any of which may hold
    // further instantiations, so each arena is scanned with a cursor that keeps
    // up with its own growth. The loop ends when every cursor reaches the end
    // of its arena, which the instantiation budget guarantees it will.
    let mut node_cursor = 0usize;
    let mut choice_cursor = 0usize;

    loop {
        let mut progressed = false;

        while node_cursor < lw.schema_ref().node_count() {
            let id = NodeId(node_cursor as u32);
            node_cursor += 1;
            let Some(Node::Inst { rule, args }) = lw.schema_ref().node(id).cloned() else {
                continue;
            };
            if !args_are_concrete(lw, &args) {
                continue;
            }
            let prov = rule_prov(lw, rule);
            let target = instantiate(lw, rule, &args, 0, prov);
            lw.schema_mut().replace_node(id, Node::Ref(target));
            progressed = true;
        }

        while choice_cursor < lw.schema_ref().choice_count() {
            let id = crate::ir::ChoiceId(choice_cursor as u32);
            choice_cursor += 1;
            let Some(choice) = lw.schema_ref().choice(id).cloned() else {
                continue;
            };
            if !choice.entries.iter().any(|e| {
                matches!(&e.body, EntryBody::Include { args, .. }
                    if !args.is_empty() && args_are_concrete(lw, args))
            }) {
                continue;
            }
            let entries: Vec<Entry> = choice
                .entries
                .iter()
                .map(|e| match &e.body {
                    EntryBody::Include { rule, args, unwrap }
                        if !args.is_empty() && args_are_concrete(lw, args) =>
                    {
                        let target = instantiate(lw, *rule, args, 0, e.prov);
                        Entry {
                            body: EntryBody::Include {
                                rule: target,
                                args: Box::new([]),
                                unwrap: *unwrap,
                            },
                            prov: lw.derive(e.prov, Pass::L4Mono),
                            ..e.clone()
                        }
                    }
                    _ => e.clone(),
                })
                .collect();
            lw.schema_mut().replace_choice(
                id,
                GroupChoice {
                    entries: entries.into_boxed_slice(),
                },
            );
            progressed = true;
        }

        if !progressed
            && node_cursor >= lw.schema_ref().node_count()
            && choice_cursor >= lw.schema_ref().choice_count()
        {
            break;
        }
    }
}

/// Whether an argument list can be monomorphized where it stands, rather than
/// having to wait for substitution to reach it.
///
/// The node scan above walks the whole arena, so it reaches an instantiation
/// sitting inside a generic template's *own* body, whose arguments are that
/// template's parameters:
///
/// ```cddl
/// a = JC<1>
/// JC<C> = CO<C>
/// CO<Y> = Y
/// ```
///
/// Monomorphizing `CO<Param(0)>` eagerly would create a rule that declares no
/// parameters — so [`RuleDef::is_template`] is false, so
/// `validate::compute_live` counts it live — whose body still holds
/// [`Node::Param`]. `validate(Strictness::Lowered)` then correctly reports a
/// parameter as having survived this pass. The exclusion that makes a retained
/// `Param` legitimate applies to templates, and an eager instantiation
/// manufactures a non-template copy of exactly that situation.
///
/// Such an instantiation needs no special handling beyond being left alone:
/// when the enclosing template is itself instantiated with real arguments,
/// [`subst_node`]'s [`Node::Inst`] arm expands it with those arguments
/// substituted in. If the enclosing template is never instantiated, the
/// `Node::Inst` stays, unreachable from any matchable rule and therefore inert
/// by the same liveness rule.
///
/// Concrete arguments inside a template body (`JC<C> = CO<int>`) are still
/// monomorphized here, which is both correct and necessary: the instantiation
/// does not depend on `C`, so nothing later would substitute into it.
fn args_are_concrete(lw: &Lowerer<'_>, args: &[NodeId]) -> bool {
    !args.iter().any(|&a| mentions_param(lw, a, 0))
}

/// Whether `node`'s subtree mentions a generic parameter.
///
/// Stops where [`subst_node`] stops. In particular a [`Node::Ref`] is not
/// followed: a parameter reached through a rule boundary belongs to that rule,
/// not to the one being instantiated, and substitution would not reach it
/// either.
fn mentions_param(lw: &Lowerer<'_>, node: NodeId, depth: u32) -> bool {
    const MAX_SCAN_DEPTH: u32 = 256;
    if depth >= MAX_SCAN_DEPTH {
        // Conservative in the direction that fails loudly. Declining to
        // monomorphize leaves a `Node::Inst` that `validate` reports if it is
        // reachable; monomorphizing a parameter produces the quietly-wrong rule
        // this guard exists to prevent.
        return true;
    }
    let Some(n) = lw.schema_ref().node(node) else {
        return false;
    };
    let next = depth + 1;
    match n {
        Node::Param(_) => true,
        Node::Ref(_) | Node::Any | Node::Lit(_) | Node::Unresolved(_) => false,
        Node::Major { ai, .. } => head_mentions_param(lw, ai, next),
        Node::Range { lo, hi, .. } => {
            mentions_param(lw, *lo, next) || mentions_param(lw, *hi, next)
        }
        Node::Tag { number, inner } => {
            head_mentions_param(lw, number, next) || mentions_param(lw, *inner, next)
        }
        Node::Choice { arms } => arms.iter().any(|&a| mentions_param(lw, a, next)),
        Node::Map(group) | Node::Array(group) | Node::Enum(group) => {
            group_mentions_param(lw, *group, next)
        }
        Node::Control {
            target, controller, ..
        } => mentions_param(lw, *target, next) || mentions_param(lw, *controller, next),
        Node::Unwrap { args, .. } | Node::Inst { args, .. } => {
            args.iter().any(|&a| mentions_param(lw, a, next))
        }
    }
}

fn head_mentions_param(lw: &Lowerer<'_>, sel: &HeadSel, depth: u32) -> bool {
    match sel {
        HeadSel::Dynamic(node) => mentions_param(lw, *node, depth),
        HeadSel::Set(items) => items.iter().any(|i| head_mentions_param(lw, i, depth)),
        HeadSel::Absent | HeadSel::Exact(_) | HeadSel::Range(_, _) => false,
    }
}

fn group_mentions_param(lw: &Lowerer<'_>, group: GroupId, depth: u32) -> bool {
    if depth >= 256 {
        return true;
    }
    let Some(g) = lw.schema_ref().group(group) else {
        return false;
    };
    let next = depth + 1;
    g.choices.iter().any(|&cid| {
        let Some(choice) = lw.schema_ref().choice(cid) else {
            return false;
        };
        choice.entries.iter().any(|e| {
            let key = match &e.key {
                Key::Type(node) => mentions_param(lw, *node, next),
                Key::None | Key::Lit(_) => false,
            };
            key || match &e.body {
                EntryBody::Value(node) => mentions_param(lw, *node, next),
                EntryBody::Group(inner) => group_mentions_param(lw, *inner, next),
                EntryBody::Include { args, .. } => {
                    args.iter().any(|&a| mentions_param(lw, a, next))
                }
            }
        })
    })
}

/// Instantiate `template` with `args`, returning the monomorphic rule.
///
/// Returns `template` unchanged when the arity is wrong or a budget is
/// exhausted, so that the caller still has a valid handle; the accompanying
/// diagnostic is what tells the user the schema is not usable.
fn instantiate(
    lw: &mut Lowerer<'_>,
    template: RuleId,
    args: &[NodeId],
    depth: u32,
    prov: crate::ir::ProvId,
) -> RuleId {
    let key = (template, args.to_vec());
    if let Some(&existing) = lw.mono_memo().get(&key) {
        return existing;
    }

    let Some(def) = lw.schema_ref().rule(template).cloned() else {
        return template;
    };
    if def.params.len() != args.len() {
        let span = lw.pending_span(template);
        let name = lw.rule_name(template).to_owned();
        lw.push_diagnostic(Diagnostic {
            level: Level::Error,
            span,
            message: format!(
                "`{name}` takes {} generic argument(s) but {} were supplied",
                def.params.len(),
                args.len()
            ),
        });
        return template;
    }
    if def.params.is_empty() {
        // Not generic: nothing to instantiate, and `name<>` is not valid CDDL,
        // so this can only be reached through a malformed argument list.
        return template;
    }
    if depth >= lw.opts().max_instantiation_depth || !lw.bump_instantiations() {
        let span = lw.pending_span(template);
        let name = lw.rule_name(template).to_owned();
        lw.report_limit_once(
            span,
            format!(
                "generic instantiation of `{name}` exceeded this build's limit \
                 ({} instantiations, depth {}); the schema may instantiate without bound",
                lw.opts().max_instantiations,
                lw.opts().max_instantiation_depth
            ),
        );
        return template;
    }

    let name = mangled_name(lw, template, args);
    let sym = lw.intern(&name);
    let new_prov = lw.derive(prov, Pass::L4Mono);

    // The new rule is registered, and memoized, *before* its body is built, so
    // that a template referring to its own instantiation finds the handle
    // rather than recursing into building it again.
    let id = lw.schema_mut().push_rule(RuleDef {
        name: sym,
        kind: def.kind,
        params: Box::new([]),
        body: def.body.clone(),
        origin: Origin::Instantiated(template),
        prov: new_prov,
    });
    lw.mono_memo().insert(key, id);

    let body = match def.body {
        RuleBody::Type(node) => RuleBody::Type(subst_node(lw, node, args, depth, 0)),
        RuleBody::Group(group) => RuleBody::Group(subst_group(lw, group, args, depth, 0)),
    };
    lw.schema_mut().set_rule_body(id, body);
    id
}

/// A readable name for an instantiation, so diagnostics can say `message<int>`
/// rather than naming an arena index.
fn mangled_name(lw: &Lowerer<'_>, template: RuleId, args: &[NodeId]) -> String {
    let mut out = String::from(lw.rule_name(template));
    out.push('<');
    for (i, &arg) in args.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&render_arg(lw, arg));
    }
    out.push('>');
    out
}

fn render_arg(lw: &Lowerer<'_>, arg: NodeId) -> String {
    match lw.schema_ref().node(arg) {
        Some(Node::Ref(rule)) => lw.rule_name(*rule).to_owned(),
        Some(Node::Any) => "#".to_owned(),
        Some(Node::Major { major, ai }) => match ai {
            HeadSel::Exact(n) => format!("#{major}.{n}"),
            _ => format!("#{major}"),
        },
        Some(Node::Lit(lit)) => match lw.schema_ref().lit(*lit) {
            Some(crate::ir::Lit::Int(i)) => i.to_string(),
            Some(crate::ir::Lit::Float(bits)) => f64::from_bits(bits).to_string(),
            Some(crate::ir::Lit::Text(s)) => match lw.schema_ref().text(s) {
                Some(text) => format!("\"{text}\""),
                None => "?".to_owned(),
            },
            Some(crate::ir::Lit::Bytes(_)) => "bytes".to_owned(),
            None => "?".to_owned(),
        },
        // Anything structural gets its handle, which is unique and therefore
        // keeps instantiated names distinct even when it is not informative.
        _ => format!("#{}", arg.0),
    }
}

// ─── Substitution ─────────────────────────────────────────────────────────────

/// Copy `node`, replacing [`Node::Param`] with the corresponding argument.
///
/// A node containing no parameter is returned as-is rather than copied: most of
/// a generic template is parameter-free, and copying it would multiply arena
/// size by the number of instantiations for no benefit. `copy_depth` bounds the
/// structural walk; it is separate from the instantiation depth, which bounds
/// how many times a generic may expand through itself.
fn subst_node(
    lw: &mut Lowerer<'_>,
    node: NodeId,
    args: &[NodeId],
    depth: u32,
    copy_depth: u32,
) -> NodeId {
    const MAX_COPY_DEPTH: u32 = 256;
    if copy_depth >= MAX_COPY_DEPTH {
        return node;
    }
    let Some(original) = lw.schema_ref().node(node).cloned() else {
        return node;
    };
    let next = copy_depth + 1;
    let replacement = match &original {
        Node::Param(i) => return args.get(*i as usize).copied().unwrap_or(node),
        // A `Ref` crosses a rule boundary, and the referenced rule has its own
        // parameters (or none), so substitution stops here. This is what keeps
        // the copy finite in the presence of recursion.
        Node::Ref(_) | Node::Any | Node::Lit(_) | Node::Unresolved(_) => return node,
        Node::Major { major, ai } => match subst_head(lw, ai, args, depth, next) {
            Some(ai) => Node::Major { major: *major, ai },
            None => return node,
        },
        Node::Range { lo, hi, inclusive } => {
            let (nlo, nhi) = (
                subst_node(lw, *lo, args, depth, next),
                subst_node(lw, *hi, args, depth, next),
            );
            if nlo == *lo && nhi == *hi {
                return node;
            }
            Node::Range {
                lo: nlo,
                hi: nhi,
                inclusive: *inclusive,
            }
        }
        Node::Tag { number, inner } => {
            let ninner = subst_node(lw, *inner, args, depth, next);
            let nnumber = subst_head(lw, number, args, depth, next);
            if ninner == *inner && nnumber.is_none() {
                return node;
            }
            Node::Tag {
                number: nnumber.unwrap_or_else(|| number.clone()),
                inner: ninner,
            }
        }
        Node::Choice { arms } => {
            let narms: Vec<NodeId> = arms
                .iter()
                .map(|&a| subst_node(lw, a, args, depth, next))
                .collect();
            if narms.as_slice() == arms.as_ref() {
                return node;
            }
            Node::Choice {
                arms: narms.into_boxed_slice(),
            }
        }
        Node::Map(group) => match subst_group_if_changed(lw, *group, args, depth, next) {
            Some(g) => Node::Map(g),
            None => return node,
        },
        Node::Array(group) => match subst_group_if_changed(lw, *group, args, depth, next) {
            Some(g) => Node::Array(g),
            None => return node,
        },
        Node::Enum(group) => match subst_group_if_changed(lw, *group, args, depth, next) {
            Some(g) => Node::Enum(g),
            None => return node,
        },
        Node::Control {
            op,
            target,
            controller,
        } => {
            let (nt, nc) = (
                subst_node(lw, *target, args, depth, next),
                subst_node(lw, *controller, args, depth, next),
            );
            if nt == *target && nc == *controller {
                return node;
            }
            Node::Control {
                op: op.clone(),
                target: nt,
                controller: nc,
            }
        }
        Node::Unwrap { rule, args: iargs } => {
            let nargs: Vec<NodeId> = iargs
                .iter()
                .map(|&a| subst_node(lw, a, args, depth, next))
                .collect();
            if nargs.as_slice() == iargs.as_ref() {
                return node;
            }
            Node::Unwrap {
                rule: *rule,
                args: nargs.into_boxed_slice(),
            }
        }
        Node::Inst { rule, args: iargs } => {
            // A nested instantiation inside a template: substitute its
            // arguments and expand it now, counting against the nesting budget
            // that bounds `a<t> = [a<[t]>]`.
            let nargs: Vec<NodeId> = iargs
                .iter()
                .map(|&a| subst_node(lw, a, args, depth, next))
                .collect();
            let prov = rule_prov(lw, *rule);
            let target = instantiate(lw, *rule, &nargs, depth + 1, prov);
            Node::Ref(target)
        }
    };
    lw.schema_mut().push_node(replacement)
}

fn subst_head(
    lw: &mut Lowerer<'_>,
    sel: &HeadSel,
    args: &[NodeId],
    depth: u32,
    copy_depth: u32,
) -> Option<HeadSel> {
    match sel {
        HeadSel::Dynamic(node) => {
            let n = subst_node(lw, *node, args, depth, copy_depth);
            (n != *node).then_some(HeadSel::Dynamic(n))
        }
        _ => None,
    }
}

fn subst_group_if_changed(
    lw: &mut Lowerer<'_>,
    group: GroupId,
    args: &[NodeId],
    depth: u32,
    copy_depth: u32,
) -> Option<GroupId> {
    let g = subst_group(lw, group, args, depth, copy_depth);
    (g != group).then_some(g)
}

fn subst_group(
    lw: &mut Lowerer<'_>,
    group: GroupId,
    args: &[NodeId],
    depth: u32,
    copy_depth: u32,
) -> GroupId {
    const MAX_COPY_DEPTH: u32 = 256;
    if copy_depth >= MAX_COPY_DEPTH {
        return group;
    }
    let Some(original) = lw.schema_ref().group(group).cloned() else {
        return group;
    };
    let next = copy_depth + 1;
    let mut changed = false;
    let mut choices = Vec::with_capacity(original.choices.len());
    for &cid in original.choices.iter() {
        let Some(choice) = lw.schema_ref().choice(cid).cloned() else {
            choices.push(cid);
            continue;
        };
        let mut entry_changed = false;
        let mut entries = Vec::with_capacity(choice.entries.len());
        for entry in choice.entries.iter() {
            let (new_entry, moved) = subst_entry(lw, entry, args, depth, next);
            entry_changed |= moved;
            entries.push(new_entry);
        }
        if entry_changed {
            changed = true;
            choices.push(lw.schema_mut().push_choice(GroupChoice {
                entries: entries.into_boxed_slice(),
            }));
        } else {
            choices.push(cid);
        }
    }
    if !changed {
        return group;
    }
    lw.schema_mut().push_group(Group {
        choices: choices.into_boxed_slice(),
    })
}

fn subst_entry(
    lw: &mut Lowerer<'_>,
    entry: &Entry,
    args: &[NodeId],
    depth: u32,
    copy_depth: u32,
) -> (Entry, bool) {
    let new_key = match &entry.key {
        Key::Type(node) => {
            let n = subst_node(lw, *node, args, depth, copy_depth);
            (n != *node).then_some(Key::Type(n))
        }
        _ => None,
    };
    let new_body = match &entry.body {
        EntryBody::Value(node) => {
            let n = subst_node(lw, *node, args, depth, copy_depth);
            (n != *node).then_some(EntryBody::Value(n))
        }
        EntryBody::Group(group) => {
            subst_group_if_changed(lw, *group, args, depth, copy_depth).map(EntryBody::Group)
        }
        EntryBody::Include {
            rule,
            args: iargs,
            unwrap,
        } => {
            let nargs: Vec<NodeId> = iargs
                .iter()
                .map(|&a| subst_node(lw, a, args, depth, copy_depth))
                .collect();
            (nargs.as_slice() != iargs.as_ref()).then(|| EntryBody::Include {
                rule: *rule,
                args: nargs.into_boxed_slice(),
                unwrap: *unwrap,
            })
        }
    };
    if new_key.is_none() && new_body.is_none() {
        return (entry.clone(), false);
    }
    let prov = lw.derive(entry.prov, Pass::L4Mono);
    (
        Entry {
            occur: entry.occur,
            key: new_key.unwrap_or_else(|| entry.key.clone()),
            body: new_body.unwrap_or_else(|| entry.body.clone()),
            cut: entry.cut,
            prov,
        },
        true,
    )
}

fn rule_prov(lw: &Lowerer<'_>, rule: RuleId) -> crate::ir::ProvId {
    lw.schema_ref()
        .rule(rule)
        .map(|r| r.prov)
        .unwrap_or(crate::ir::ProvenanceTable::NOWHERE)
}
