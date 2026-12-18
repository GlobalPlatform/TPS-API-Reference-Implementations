/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Drafting advice: which CDDL constructions generate efficient code.
//!
//! The first lint is about deterministic encoding (RFC 8949 section 4.2). A map
//! whose member keys are all generation-time literals can be emitted in
//! canonical order by the generator, so a deterministic encoder needs only a
//! linear order check over adjacent keys and no scratch buffer at all. A map
//! whose keys are not known until run time forces the encoder to sort: a scratch
//! buffer the size of the output, and a quadratic walk over the encoded bytes.
//!
//! Both schemas are correct CDDL and both produce correct output. The
//! difference is entirely in how the schema was drafted, which is why it belongs
//! in a lint rather than in the validator: there is nothing to reject.
//!
//! Findings are advice. They do not make a run fail.

use crate::ast::{
    Cddl, GenericArg, Group, GrpChoice, GrpEnt, GrpEntBody, MemberKey, Rule, RuleBody, Span, Type,
    Type2, Value, generic_bindings, substitute_generic_grpent, substitute_generic_type,
};
use crate::gen_common::{is_opaque_rust_type, map_key_repr, type2_to_rust_type};
use std::borrow::Cow;

/// What a map costs a deterministic encoder, worst case first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Determinism {
    /// Every member key is a generation-time literal and every value is
    /// modelled. Zero-cost determinism: the generator emits the members in
    /// canonical order and the encoder verifies the order as it goes.
    Clean,
    /// At least one member's value is not modelled — `any`, a type choice, or a
    /// construction the generator does not cover — so it is carried through as
    /// an opaque item. A deterministic encoder has to re-encode such a subtree
    /// structurally to reach the nested maps inside it, which costs a walk and
    /// may normalise non-preferred headers.
    PassThroughValue,
    /// At least one member key is only known at run time, so the encoder must
    /// sort. Every key in the map is literal apart from those, but there is no
    /// useful middle ground: one unknown key means the whole map is sorted.
    RuntimeSort,
    /// Literal and run-time keys in the same map. The worst case, because a
    /// run-time key can sort between two literal ones, so not even the literal
    /// part can be pre-ordered.
    MixedKeys,
}

impl Determinism {
    /// A stable tag for machine consumers. Shorter-lived than the prose.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::PassThroughValue => "pass-through-value",
            Self::RuntimeSort => "runtime-sort",
            Self::MixedKeys => "mixed-keys",
        }
    }

    /// Whether this verdict is worth a reader's attention.
    #[must_use]
    pub const fn is_finding(self) -> bool {
        !matches!(self, Self::Clean)
    }

    /// One line saying what the map costs.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Clean => "zero-cost deterministic encoding: every member key is a literal",
            Self::PassThroughValue => {
                "a deterministic encoder must re-encode this map's pass-through values \
                 structurally, which may normalise their headers"
            }
            Self::RuntimeSort => {
                "a deterministic encoder must sort this map at run time: scratch memory the \
                 size of the output, and a quadratic walk over the encoded bytes"
            }
            Self::MixedKeys => {
                "this map mixes literal and run-time member keys, so not even the literal \
                 keys can be pre-ordered: a run-time key can sort between two of them"
            }
        }
    }

    /// What to change, or `None` when there is nothing to change.
    #[must_use]
    pub const fn remedy(self) -> Option<&'static str> {
        match self {
            Self::Clean => None,
            Self::PassThroughValue => Some(
                "give the member a definite type; if the bytes must survive unchanged, \
                 declare it `bstr` and carry the nested encoding inside it, as COSE does",
            ),
            Self::RuntimeSort => Some(
                "replace the type-based key (`* tstr => ...`) with literal keys where the set \
                 of keys is known",
            ),
            Self::MixedKeys => Some(
                "move the type-based entries into a map of their own, held as the value of one \
                 literal key; the literal members then pre-order and only the small map sorts",
            ),
        }
    }
}

/// One map's verdict, with enough context to point a reader at it.
#[derive(Debug, Clone)]
pub struct MapVerdict {
    /// The rule the map was found in. Nested maps report the enclosing rule.
    pub rule: String,
    /// Source span of the map's group.
    pub span: Span,
    /// The verdict itself.
    pub determinism: Determinism,
    /// Member keys that are generation-time literals.
    pub literal_keys: usize,
    /// Member keys that are not known until run time.
    pub runtime_keys: usize,
    /// Members whose value is carried through opaquely.
    pub pass_through_values: usize,
}

/// Lint every map in `cddl` for what it costs a deterministic encoder.
///
/// One verdict per map group choice, in source order. A map written with `//`
/// alternatives gets one verdict per alternative, because each alternative is a
/// separate set of members and sorts independently of the others.
#[must_use]
pub fn lint_determinism(cddl: &Cddl) -> Vec<MapVerdict> {
    let mut verdicts = Vec::new();
    for rule in &cddl.rules {
        walk_rule(rule, cddl, &mut verdicts);
    }
    verdicts
}

fn walk_rule(rule: &Rule, cddl: &Cddl, out: &mut Vec<MapVerdict>) {
    // A rule with generic parameters is a template rather than a type: its body
    // describes no data until an instantiation binds the parameters, and a bare
    // parameter name resolves to nothing at all here — `entity-map`'s
    // `* extension-socket` looked like an unresolvable splice, which is a
    // run-time key, and made the template a finding its instantiations do not
    // deserve. `walk_type2` walks the body at each instantiation site instead,
    // with the arguments substituted in and under the instantiating rule's
    // name, so `entity-map`'s map is linted twice: once as `corim-entity-map`
    // and once as `comid-entity-map`. See `LINT_DEFECTS.md` L2.
    if rule.generic_parm.is_some() {
        return;
    }
    match &rule.body {
        RuleBody::Type(ty) => walk_type(ty, &rule.name, cddl, 0, out),
        RuleBody::Group(ent) => walk_entry_body(&ent.entry, &rule.name, cddl, 0, out),
    }
}

fn walk_type(ty: &Type, rule: &str, cddl: &Cddl, depth: u8, out: &mut Vec<MapVerdict>) {
    for t1 in &ty.choices {
        walk_type2(&t1.base, rule, cddl, depth, out);
    }
}

fn walk_type2(t2: &Type2, rule: &str, cddl: &Cddl, depth: u8, out: &mut Vec<MapVerdict>) {
    match t2 {
        Type2::Map(group) => {
            for choice in &group.choices {
                out.push(verdict_for(choice, rule, cddl));
            }
            // Members of this map may themselves be maps.
            walk_group(group, rule, cddl, depth, out);
        }
        Type2::Array(group) | Type2::EnumGroup(group) => walk_group(group, rule, cddl, depth, out),
        Type2::ParenType(ty) => walk_type(ty, rule, cddl, depth, out),
        Type2::Tagged { inner, .. } => walk_type(inner, rule, cddl, depth, out),
        Type2::Typename {
            name,
            args: Some(args),
            ..
        } => walk_instantiation(name, args, rule, cddl, depth, out),
        // `~ name<…>` and `& name<…>` can also instantiate a template, and are
        // not followed. Both were already unfollowed when the target was a
        // plain name, on the grounds that the target rule is walked in its own
        // right, and `&` must not report its group as a map at all — `&` yields
        // the group's values, so the group is never encoded as a map there.
        // Neither appears in the corpus with arguments.
        _ => {}
    }
}

/// How many generic instantiations [`walk_instantiation`] follows. `a<T> =
/// a<T>` is legal syntax and substituting into that body yields another
/// instantiation, so the bound is what terminates it.
const MAX_GENERIC_DEPTH: u8 = 8;

/// Walk the maps a generic instantiation such as `non-empty<{ … }>`
/// contributes, reported under `rule` — the instantiating rule, not the
/// template, because that is the name a reader can find the map by.
///
/// The template's body is walked with the arguments substituted into it rather
/// than the arguments being walked on their own, because the map can be in
/// either place. `non-empty<{ … }>` writes it as an argument; `entity-map<a,
/// b>` has it in the template and passes the plugs in. Substituting reaches
/// both and reports neither twice.
///
/// `non-empty<M> = M .and ({+ any => any})`'s own `{+ any => any}` is not
/// reported, which was the reason `LINT_DEFECTS.md` L2 gave for not walking the
/// body at all. It turns out not to be the reason: that map is the target of a
/// control operator, and [`walk_type`] walks a type choice's base and never a
/// constraint's target, so the template's body was already harmless. The
/// template is skipped in [`walk_rule`] for the other reason L2 gives — an
/// unbound parameter is not a run-time key.
fn walk_instantiation(
    name: &str,
    args: &GenericArg,
    rule: &str,
    cddl: &Cddl,
    depth: u8,
    out: &mut Vec<MapVerdict>,
) {
    if depth >= MAX_GENERIC_DEPTH {
        return;
    }
    // More than one rule of the name is a `/=` type choice, which gives no one
    // body to substitute into.
    let mut named = cddl.rules.iter().filter(|r| r.name == name);
    let bound = match (named.next(), named.next()) {
        (Some(template), None) => template
            .generic_parm
            .as_ref()
            .and_then(|parm| generic_bindings(parm, args))
            .map(|bindings| (template, bindings)),
        _ => None,
    };

    let Some((template, bindings)) = bound else {
        // No such rule, or the argument count does not match the parameter
        // count. Walk the arguments on their own, so a map written as one is
        // still linted: nothing else in this walk can reach it.
        for arg in &args.args {
            walk_type2(&arg.base, rule, cddl, depth + 1, out);
        }
        return;
    };

    match &template.body {
        RuleBody::Type(ty) => {
            let substituted = substitute_generic_type(ty, &bindings);
            walk_type(&substituted, rule, cddl, depth + 1, out);
        }
        RuleBody::Group(ent) => {
            let substituted = substitute_generic_grpent(ent, &bindings);
            walk_entry_body(&substituted.entry, rule, cddl, depth + 1, out);
        }
    }
}

fn walk_group(group: &Group, rule: &str, cddl: &Cddl, depth: u8, out: &mut Vec<MapVerdict>) {
    for choice in &group.choices {
        for entry in &choice.entries {
            // A type-based member key can itself contain a map (`{tstr} => ...`
            // is legal CDDL), and such a map is encoded like any other.
            if let Some(MemberKey::Type { key, .. }) = &entry.key {
                walk_type2(&key.base, rule, cddl, depth, out);
            }
            walk_entry_body(&entry.entry, rule, cddl, depth, out);
        }
    }
}

fn walk_entry_body(
    body: &GrpEntBody,
    rule: &str,
    cddl: &Cddl,
    depth: u8,
    out: &mut Vec<MapVerdict>,
) {
    match body {
        GrpEntBody::Type(ty) => walk_type(ty, rule, cddl, depth, out),
        GrpEntBody::InlineGroup(group) => walk_group(group, rule, cddl, depth, out),
        // A generic group template is skipped in `walk_rule`, so unlike a plain
        // group reference this one is reached nowhere else.
        GrpEntBody::GroupRef {
            name,
            args: Some(args),
            ..
        } => walk_instantiation(name, args, rule, cddl, depth, out),
        GrpEntBody::GroupRef { .. } => {
            // The referenced rule is walked in its own right, so following the
            // reference here would report the same map twice — and would not
            // terminate on a recursive schema.
        }
    }
}

fn verdict_for(choice: &GrpChoice, rule: &str, cddl: &Cddl) -> MapVerdict {
    let mut counts = Counts::default();
    count_members(&choice.entries, cddl, 0, &mut counts);
    let Counts {
        literal_keys,
        runtime_keys,
        pass_through_values,
    } = counts;

    let determinism = if runtime_keys > 0 && literal_keys > 0 {
        Determinism::MixedKeys
    } else if runtime_keys > 0 {
        Determinism::RuntimeSort
    } else if pass_through_values > 0 {
        Determinism::PassThroughValue
    } else {
        Determinism::Clean
    };

    MapVerdict {
        rule: rule.to_owned(),
        span: choice.span.clone(),
        determinism,
        literal_keys,
        runtime_keys,
        pass_through_values,
    }
}

/// What one map's members cost, accumulated across group splices.
#[derive(Debug, Default)]
struct Counts {
    literal_keys: usize,
    runtime_keys: usize,
    pass_through_values: usize,
}

/// How many nested group splices [`count_members`] follows before giving up.
/// Mirrors the flatteners' own `MAX_DEPTH`; `g = (g)` is legal syntax.
const MAX_SPLICE_DEPTH: u8 = 8;

/// Count `entries` as members of one map, descending into group splices.
///
/// A member with no key splices a group into the enclosing map, and its keys
/// are that group's keys — which are usually literals. Counting the splice
/// itself as one run-time key, as this used to, made every CoRIM map a finding
/// (`LINT_DEFECTS.md` L1).
fn count_members(entries: &[GrpEnt], cddl: &Cddl, depth: u8, out: &mut Counts) {
    for entry in entries {
        match &entry.key {
            Some(key) => {
                if key_is_generation_time(key, cddl) {
                    out.literal_keys += 1;
                } else {
                    out.runtime_keys += 1;
                }
                if is_pass_through(&entry.entry, cddl) {
                    out.pass_through_values += 1;
                }
            }
            None => count_splice(entry, cddl, depth, out),
        }
    }
}

/// Count the members a keyless entry splices into the enclosing map.
fn count_splice(entry: &GrpEnt, cddl: &Cddl, depth: u8, out: &mut Counts) {
    if depth >= MAX_SPLICE_DEPTH {
        out.runtime_keys += 1;
        return;
    }
    match spliced_group(&entry.entry, cddl) {
        Splice::Entries(entries) => {
            for choice in entries {
                count_members(choice.as_ref(), cddl, depth + 1, out);
            }
        }
        // An unplugged socket contributes no members at all, so it cannot make
        // a map mix literal and run-time keys. RFC 8610 §3.9 is explicit that a
        // socket with no plugs "is not a valid group", and a schema is read here
        // as it stands rather than as it might be extended.
        Splice::Unplugged => {}
        // The pessimistic answer the whole function used to give: a key this
        // lint cannot see might sort anywhere, so it is reported as run-time.
        Splice::Unresolved => out.runtime_keys += 1,
    }
}

/// What a keyless map member splices in.
enum Splice<'a> {
    /// The spliced group's entries, one list per group choice and per `//=`
    /// statement that built the socket. Borrowed from the document, except for
    /// a generic instantiation, whose entries are built by substituting the
    /// arguments into the template and so have no home in the AST.
    Entries(Vec<Cow<'a, [GrpEnt]>>),
    /// A socket name (`$$ext`, `$key`) with no plug in this document.
    Unplugged,
    /// A name or construction this lint does not resolve.
    Unresolved,
}

/// Resolve what a keyless member splices into its enclosing map.
///
/// Every choice of every matching rule is returned, not just the first of each,
/// because the count wanted here is "which keys could appear in this map" rather
/// than "which reading of the splice is right". That makes this deliberately
/// *not* a caller of `ast::resolve_map_group`, whose job is the second question
/// and which therefore returns one arm per repetition rather than every key that
/// could appear. Over-counting a choice's keys is pessimistic in the direction
/// this lint already errs, and under-counting them would not be.
fn spliced_group<'a>(body: &'a GrpEntBody, cddl: &'a Cddl) -> Splice<'a> {
    let name = match body {
        GrpEntBody::InlineGroup(group) => {
            return Splice::Entries(
                group
                    .choices
                    .iter()
                    .map(|c| Cow::Borrowed(c.entries.as_slice()))
                    .collect(),
            );
        }
        GrpEntBody::GroupRef {
            name, args: None, ..
        } => name,
        // A generic invocation's entries mean nothing until its arguments are
        // substituted in, which is the keyless half of `LINT_DEFECTS.md` L2.
        GrpEntBody::GroupRef {
            name,
            args: Some(args),
            ..
        } => return instantiated_group(name, args, cddl),
        // A bare name in group-entry position is ambiguous in CDDL between a
        // type and a group, and the grammar's `type` alternative preempts
        // `groupname` — so a splice usually arrives looking like a typename,
        // and `g<1>` like a generic type invocation.
        // `ast::resolve_map_group` makes the same disambiguation.
        GrpEntBody::Type(ty) => match one_choice(ty) {
            Some(Type2::Typename {
                name,
                args: Some(args),
                ..
            }) => return instantiated_group(name, args, cddl),
            _ => match spliced_name(ty) {
                Some(name) => name,
                None => return Splice::Unresolved,
            },
        },
    };

    let mut entries: Vec<Cow<'_, [GrpEnt]>> = Vec::new();
    let mut named = false;
    for rule in cddl.rules.iter().filter(|r| r.name == *name) {
        named = true;
        if let RuleBody::Group(grp_ent) = &rule.body
            && let GrpEntBody::InlineGroup(group) = &grp_ent.entry
        {
            entries.extend(
                group
                    .choices
                    .iter()
                    .map(|c| Cow::Borrowed(c.entries.as_slice())),
            );
        }
    }
    if !entries.is_empty() {
        Splice::Entries(entries)
    } else if named {
        // The name is defined, but as something other than a group — a type
        // rule, or a group this lint does not take apart. Not "a group with no
        // members", which would silently contribute nothing.
        Splice::Unresolved
    } else if name.starts_with('$') {
        Splice::Unplugged
    } else {
        Splice::Unresolved
    }
}

/// The entries a generic group instantiation such as `g<1>` splices in, with
/// its arguments substituted into the template.
///
/// Returns [`Splice::Unresolved`] rather than nothing when the template is not
/// a group or cannot be bound, for the same reason the named case does: a
/// splice this lint cannot take apart might hold any key at all.
fn instantiated_group<'a>(name: &str, args: &GenericArg, cddl: &Cddl) -> Splice<'a> {
    let mut named = cddl.rules.iter().filter(|r| r.name == name);
    let (Some(template), None) = (named.next(), named.next()) else {
        return Splice::Unresolved;
    };
    let Some(bindings) = template
        .generic_parm
        .as_ref()
        .and_then(|parm| generic_bindings(parm, args))
    else {
        return Splice::Unresolved;
    };
    let RuleBody::Group(grp_ent) = &template.body else {
        return Splice::Unresolved;
    };
    match substitute_generic_grpent(grp_ent, &bindings).entry {
        GrpEntBody::InlineGroup(group) => Splice::Entries(
            group
                .choices
                .into_iter()
                .map(|c| Cow::Owned(c.entries))
                .collect(),
        ),
        _ => Splice::Unresolved,
    }
}

/// The name a keyless type-position member splices in, looking through any
/// parentheses around it.
///
/// Parentheses are not decoration here: `ast::substitute_generic_type` wraps a
/// bound parameter in a [`Type2::ParenType`] to keep its constraints and
/// precedence, so `entity-map`'s `* extension-socket` arrives at the
/// instantiation site as `* ($$corim-entity-map-extension)`. Without this the
/// socket would not be recognised and the map would come back `mixed-keys`,
/// which is the finding `LINT_DEFECTS.md` L2 says the instantiations do not
/// deserve.
fn spliced_name(ty: &Type) -> Option<&str> {
    match one_choice(ty)? {
        Type2::Typename {
            name, args: None, ..
        } => Some(name),
        Type2::ParenType(inner) => spliced_name(inner),
        _ => None,
    }
}

/// Whether a member key is fixed when the encoder is *generated*, so that the
/// generator can place the member in canonical order and the encoder need only
/// check the order as it goes.
///
/// Deliberately a wider question than [`map_key_repr`]'s, which this calls
/// first. That function answers "can codegen name a struct field for this
/// key?", and for `&(name: 0)` or a `key = 0` alias the answer is no — but both
/// denote one literal and both pre-order perfectly well. Conflating the two
/// questions is `LINT_DEFECTS.md` L1, and widening `map_key_repr` instead would
/// change what the encoder and decoder generators emit, which is a different
/// change with different tests.
///
/// A float key is *not* counted, because `map_key_repr` declines one and the two
/// must agree on what a literal key is. Whether a float key should be a
/// determinism finding at all is a separate question, not settled here.
fn key_is_generation_time(key: &MemberKey, cddl: &Cddl) -> bool {
    if map_key_repr(key).is_some() {
        return true;
    }
    match key {
        // A constraint (`1..4 =>`, `tstr .size 4 =>`) describes a set of keys
        // rather than one key, whatever its base is.
        MemberKey::Type { key, .. } if key.constraint.is_none() => {
            denotes_one_literal(&key.base, cddl, 0)
        }
        _ => false,
    }
}

/// How many alias links [`denotes_one_literal`] follows. `a = b`, `b = a` is
/// legal syntax, so the bound is what terminates it.
const MAX_KEY_ALIAS_DEPTH: u8 = 8;

/// Whether a type expression denotes exactly one literal value, resolved
/// through `cddl`.
///
/// "Exactly one" is the whole of it: a key drawn at run time from a known set of
/// two literals still cannot be given a fixed position in the encoded map, so an
/// enumeration or a type choice of several literals is a run-time key.
fn denotes_one_literal(t2: &Type2, cddl: &Cddl, depth: u8) -> bool {
    if depth >= MAX_KEY_ALIAS_DEPTH {
        return false;
    }
    match t2 {
        // Matching `map_key_repr`, which declines a float.
        Type2::Value(v) => !matches!(v, Value::Float(_)),
        Type2::ParenType(ty) => {
            one_choice(ty).is_some_and(|t2| denotes_one_literal(t2, cddl, depth))
        }
        // `ka =>`, with `ka = 0` elsewhere. More than one rule of the name is a
        // `/=` type choice, so not one value; a generic rule needs arguments.
        Type2::Typename {
            name, args: None, ..
        } => {
            let mut rules = cddl.rules.iter().filter(|r| &r.name == name);
            match (rules.next(), rules.next()) {
                (Some(rule), None) if rule.generic_parm.is_none() => match &rule.body {
                    RuleBody::Type(ty) => {
                        one_choice(ty).is_some_and(|t2| denotes_one_literal(t2, cddl, depth + 1))
                    }
                    RuleBody::Group(_) => false,
                },
                _ => false,
            }
        }
        // `&(name: 0)` — RFC 8610 §2.2.2.2's enumeration over a group, which
        // denotes the group's *values*. CoRIM writes almost every member key
        // this way; the bareword is a name for the reader and the key is the
        // literal beside it.
        Type2::EnumGroup(group) => {
            sole_entry(group).is_some_and(|entry| entry_value_is_one_literal(entry, cddl, depth))
        }
        Type2::EnumRef {
            name, args: None, ..
        } => {
            let mut groups = cddl
                .rules
                .iter()
                .filter(|r| &r.name == name)
                .filter_map(|r| match &r.body {
                    RuleBody::Group(grp_ent) => match &grp_ent.entry {
                        GrpEntBody::InlineGroup(group) => Some(group),
                        _ => None,
                    },
                    _ => None,
                });
            match (groups.next(), groups.next()) {
                (Some(group), None) => sole_entry(group)
                    .is_some_and(|entry| entry_value_is_one_literal(entry, cddl, depth + 1)),
                _ => false,
            }
        }
        _ => false,
    }
}

/// The base of a type with exactly one choice and no constraint on it.
fn one_choice(ty: &Type) -> Option<&Type2> {
    match ty.choices.as_slice() {
        [t1] if t1.constraint.is_none() => Some(&t1.base),
        _ => None,
    }
}

/// The one entry of a group written as a single choice of a single entry.
fn sole_entry(group: &Group) -> Option<&GrpEnt> {
    match group.choices.as_slice() {
        [choice] => match choice.entries.as_slice() {
            [entry] if entry.occur.is_none() => Some(entry),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a group entry's *value* is one literal — the question an enumeration
/// asks of the group it enumerates.
fn entry_value_is_one_literal(entry: &GrpEnt, cddl: &Cddl, depth: u8) -> bool {
    match &entry.entry {
        GrpEntBody::Type(ty) => {
            one_choice(ty).is_some_and(|t2| denotes_one_literal(t2, cddl, depth + 1))
        }
        GrpEntBody::GroupRef { .. } | GrpEntBody::InlineGroup(_) => false,
    }
}

/// Whether a member's value is carried through the generated codec opaquely.
///
/// Asked of the generator itself rather than restated here, so that the lint's
/// claim about what the generated code will do cannot drift from what it does.
fn is_pass_through(body: &GrpEntBody, cddl: &Cddl) -> bool {
    match body {
        // More than one choice has no single Rust type, so the generators fall
        // back to an opaque item.
        GrpEntBody::Type(ty) if ty.choices.len() != 1 => true,
        GrpEntBody::Type(ty) => {
            let (rust_type, _) = type2_to_rust_type(&ty.choices[0].base, cddl);
            is_opaque_rust_type(&rust_type)
        }
        // Asked only of an entry that has a key. A keyless entry splices a
        // group, and `count_members` descends into it and asks this of each of
        // the members it brings.
        GrpEntBody::GroupRef { .. } | GrpEntBody::InlineGroup(_) => false,
    }
}

// ─── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer::lex, parser::build_cddl};

    fn lint(src: &str) -> Vec<MapVerdict> {
        let pairs = lex(src).unwrap_or_else(|e| panic!("lex: {e}"));
        let cddl = build_cddl(pairs).unwrap_or_else(|e| panic!("build: {e}"));
        lint_determinism(&cddl)
    }

    fn verdicts(src: &str) -> Vec<Determinism> {
        lint(src).into_iter().map(|v| v.determinism).collect()
    }

    #[test]
    fn lint_all_literal_keys_is_clean() {
        assert_eq!(
            verdicts("foo = { 1 => tstr, \"b\" => uint, ? 3 => bool }"),
            vec![Determinism::Clean]
        );
    }

    #[test]
    fn lint_a_wildcard_key_forces_a_runtime_sort() {
        assert_eq!(
            verdicts("foo = { * tstr => uint }"),
            vec![Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_mixing_literal_and_wildcard_keys_is_the_worst_case() {
        let v = lint("foo = { 1 => tstr, * tstr => uint }");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].determinism, Determinism::MixedKeys);
        assert_eq!(v[0].literal_keys, 1);
        assert_eq!(v[0].runtime_keys, 1);
    }

    #[test]
    fn lint_an_any_valued_member_is_a_pass_through() {
        let v = lint("foo = { 1 => any }");
        assert_eq!(v[0].determinism, Determinism::PassThroughValue);
        assert_eq!(v[0].pass_through_values, 1);
    }

    #[test]
    fn lint_a_type_choice_valued_member_is_a_pass_through() {
        // Two choices have no single Rust type, so the generators fall back to
        // an opaque item — the same cost as `any`.
        assert_eq!(
            verdicts("foo = { 1 => tstr / uint }"),
            vec![Determinism::PassThroughValue]
        );
    }

    #[test]
    fn lint_a_runtime_key_outranks_a_pass_through_value() {
        assert_eq!(
            verdicts("foo = { * tstr => any }"),
            vec![Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_a_spliced_groups_literal_keys_pre_order_like_any_other() {
        // `LINT_DEFECTS.md` L1. This used to report `MixedKeys`, on the reading
        // that a spliced group's keys are "not known here" — but they are known,
        // by reading the group, and 9 and 1 pre-order exactly as well as two
        // keys written inline.
        let v = lint("base = ( 9 => uint )\nfoo = { base, 1 => tstr }");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::Clean);
        assert_eq!((foo.literal_keys, foo.runtime_keys), (2, 0));
    }

    #[test]
    fn lint_reaches_a_nested_map() {
        // The outer map's own verdict is `PassThroughValue`, because an
        // anonymous inline map is not generated as a struct — the generator
        // falls back to an opaque item for that member. The nested map is still
        // linted in its own right.
        let v = verdicts("foo = { 1 => { * tstr => uint } }");
        assert_eq!(
            v,
            vec![Determinism::PassThroughValue, Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_a_named_nested_map_leaves_the_outer_one_clean() {
        // Naming the inner map gives it a generated struct, so the outer map's
        // member is modelled and the outer map keeps zero-cost determinism.
        let v = lint("inner = { 1 => uint }\nouter = { 1 => inner }");
        let outer = v.iter().find(|v| v.rule == "outer").expect("outer linted");
        assert_eq!(outer.determinism, Determinism::Clean);
    }

    #[test]
    fn lint_reaches_a_map_inside_an_array() {
        assert_eq!(
            verdicts("foo = [* { * tstr => uint }]"),
            vec![Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_reaches_a_map_inside_a_tag() {
        assert_eq!(
            verdicts("foo = #6.18({ * tstr => uint })"),
            vec![Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_reports_each_group_choice_separately() {
        // Each alternative is its own set of members and sorts independently.
        assert_eq!(
            verdicts("foo = { 1 => tstr // * tstr => uint }"),
            vec![Determinism::Clean, Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_a_group_reference_is_not_followed_twice() {
        // `inner` is walked as a rule in its own right. Following the reference
        // from `outer` as well would report it twice, and would not terminate
        // on a recursive schema.
        let v = lint("inner = { * tstr => uint }\nouter = { 1 => inner }");
        assert_eq!(v.len(), 2);
        assert_eq!(v.iter().filter(|v| v.rule == "inner").count(), 1);
    }

    #[test]
    fn lint_a_recursive_schema_terminates() {
        let v = lint("tree = { 1 => uint, ? 2 => tree }");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].determinism, Determinism::Clean);
    }

    #[test]
    fn lint_a_schema_with_no_maps_has_nothing_to_say() {
        assert!(verdicts("foo = [uint, tstr]").is_empty());
    }

    #[test]
    fn lint_verdicts_order_worst_last() {
        // `Ord` is relied on for "the worst verdict in the schema".
        assert!(Determinism::Clean < Determinism::PassThroughValue);
        assert!(Determinism::PassThroughValue < Determinism::RuntimeSort);
        assert!(Determinism::RuntimeSort < Determinism::MixedKeys);
    }

    // ─── L1: a generation-time literal key is a literal key ─────────────────
    //
    // The probe schema in `LINT_DEFECTS.md`, one rule per test. Three of its six
    // maps were reported as findings on the reading that only the spellings
    // codegen can name a field for are literal keys.

    #[test]
    fn lint_an_enumerated_single_entry_group_is_a_literal_key() {
        // `&(a: 0)` is RFC 8610 §2.2.2.2's enumeration over a group, and the
        // group holds one value: the literal 0. It is the spelling CoRIM uses
        // for almost every member key, and the bareword is for the reader.
        let v = lint("amped = { &(a: 0) => int, ? &(b: 1) => int }");
        assert_eq!(v[0].determinism, Determinism::Clean);
        assert_eq!((v[0].literal_keys, v[0].runtime_keys), (2, 0));
    }

    #[test]
    fn lint_a_named_group_enumeration_is_a_literal_key() {
        assert_eq!(
            verdicts("enr = { &k => int }\nk = (x: 7)"),
            vec![Determinism::Clean]
        );
    }

    #[test]
    fn lint_a_name_that_resolves_to_a_literal_is_a_literal_key() {
        let v = lint("named = { ka => int, ? kb => int }\nka = 0\nkb = 1");
        assert_eq!(v[0].determinism, Determinism::Clean);
        assert_eq!((v[0].literal_keys, v[0].runtime_keys), (2, 0));
    }

    #[test]
    fn lint_an_alias_chain_to_a_literal_is_followed_and_a_cycle_is_not() {
        assert_eq!(
            verdicts("foo = { a => int }\na = b\nb = c\nc = 0"),
            vec![Determinism::Clean]
        );
        // `a = b`, `b = a` is legal syntax and resolves to nothing.
        assert_eq!(
            verdicts("foo = { a => int }\na = b\nb = a"),
            vec![Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_a_name_that_resolves_to_a_type_is_still_a_runtime_key() {
        // The case the lint is actually about, reached through a name rather
        // than written inline. `cose-label => ` is a run-time key however it is
        // spelled.
        assert_eq!(
            verdicts("foo = { 0 => int, label => int }\nlabel = int / tstr"),
            vec![Determinism::MixedKeys]
        );
    }

    #[test]
    fn lint_a_constrained_literal_key_is_a_runtime_key() {
        // `0..4 =>` and `1 .size 1 =>` describe a set of keys, not one key,
        // whatever their base is. `map_key_repr` declines them for the same
        // reason and the two readings must not drift apart.
        assert_eq!(
            verdicts("foo = { 0..4 => int }"),
            vec![Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_a_multi_valued_enumeration_is_a_runtime_key() {
        // `&(a: 0, b: 1)` denotes two keys. The set is known at generation time
        // and the member's position in it is not, so it cannot be pre-ordered.
        assert_eq!(
            verdicts("foo = { &(a: 0, b: 1) => int }"),
            vec![Determinism::RuntimeSort]
        );
    }

    #[test]
    fn lint_a_splice_contributing_a_runtime_key_still_says_so() {
        let v = lint("base = ( * tstr => any )\nfoo = { base, 1 => tstr }");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::MixedKeys);
        assert_eq!((foo.literal_keys, foo.runtime_keys), (1, 1));
    }

    #[test]
    fn lint_a_splice_carries_its_pass_through_values_out_with_it() {
        // The spliced member's value is a member of the enclosing map, so the
        // cost it imposes is the enclosing map's. Reading the splice for its
        // keys and not for its values would have reported this `Clean`.
        let v = lint("base = ( 9 => any )\nfoo = { base, 1 => tstr }");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::PassThroughValue);
        assert_eq!(foo.pass_through_values, 1);
    }

    #[test]
    fn lint_an_unplugged_socket_contributes_no_keys() {
        // §3.9's socket with no plug adds no members, so it cannot make a map
        // mix literal and run-time keys. This was most of the 29 `runtime-sort`
        // verdicts the lint reported on CoRIM.
        let v = lint("foo = { 0 => int, * $$ext }");
        assert_eq!(v[0].determinism, Determinism::Clean);
        assert_eq!((v[0].literal_keys, v[0].runtime_keys), (1, 0));
    }

    #[test]
    fn lint_a_plugged_socket_contributes_its_plugs_keys() {
        let v = lint("foo = { 0 => int, * $$ext }\n$$ext //= (1 => int)\n$$ext //= (2 => int)");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::Clean);
        // Every plug's keys are counted, because the question is which keys
        // could appear rather than which reading of the splice is right.
        assert_eq!((foo.literal_keys, foo.runtime_keys), (3, 0));
    }

    #[test]
    fn lint_an_unresolvable_splice_keeps_the_pessimistic_answer() {
        // A name with no group behind it in this document: the keys really are
        // not known here, so the old reading is the right one.
        assert_eq!(
            verdicts("foo = { 0 => int, nowhere }"),
            vec![Determinism::MixedKeys]
        );
    }

    #[test]
    fn lint_a_nested_splice_is_followed_and_a_cycle_is_not() {
        let v =
            lint("inner = ( 2 => int )\nouter = ( 1 => int, inner )\nfoo = { 0 => int, outer }");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::Clean);
        assert_eq!((foo.literal_keys, foo.runtime_keys), (3, 0));

        // A group that splices itself is legal syntax; the depth bound is what
        // stops it, and it stops at the pessimistic answer rather than at a
        // panic or a silent `Clean`.
        let v = lint("g = ( 1 => int, g )\nfoo = { 0 => int, g }");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::MixedKeys);
    }

    // ─── L2: a map inside a generic argument ────────────────────────────────

    /// The L2 probe schema's `viagen` rule. `non-empty<{…}>` is CoRIM's idiom
    /// for "a map with at least one member" and hid five of its 34 named map
    /// rules, the 21-member `measurement-values-map` among them.
    #[test]
    fn lint_a_map_written_as_a_generic_argument_is_linted() {
        let v = lint(
            "viagen = non-empty<{ 0 => int, * int => any }>\nnon-empty<M> = M .and ({+ any => any})",
        );
        assert_eq!(v.len(), 1, "one map, reported once");
        assert_eq!(
            v[0].rule, "viagen",
            "the instantiating rule, not `non-empty`"
        );
        assert_eq!(v[0].determinism, Determinism::MixedKeys);
        assert_eq!((v[0].literal_keys, v[0].runtime_keys), (1, 1));
    }

    /// `non-empty`'s own `{+ any => any}` exists to express a cardinality
    /// constraint and describes no map a schema author drafted. It must not be
    /// reported — and is not, both because the template is skipped and because
    /// it sits in a control operator's target, which the walk never visits.
    #[test]
    fn lint_a_generic_template_is_not_reported_in_its_own_right() {
        let v = lint("non-empty<M> = M .and ({+ any => any})");
        assert!(v.is_empty(), "{v:?}");
    }

    /// The template's map, linted at the instantiation site because that is the
    /// only place its parameters have a meaning. This is CoRIM's `entity-map`,
    /// whose `* extension-socket` binds to an unplugged socket at both of its
    /// instantiations — so the map pre-orders, where linting the template
    /// reported a run-time key it does not have.
    #[test]
    fn lint_a_template_map_is_linted_once_per_instantiation() {
        let v = lint(
            "entity = entity-map<$$entity-ext>\nother = entity-map<$$other-ext>\n\
             entity-map<ext> = { &(name: 0) => tstr, ? &(reg: 1) => uint, * ext }",
        );
        assert_eq!(v.len(), 2, "once per instantiation, not once per template");
        let mut rules: Vec<&str> = v.iter().map(|v| v.rule.as_str()).collect();
        rules.sort_unstable();
        assert_eq!(rules, ["entity", "other"]);
        for verdict in &v {
            assert_eq!(verdict.determinism, Determinism::Clean, "{verdict:?}");
            assert_eq!((verdict.literal_keys, verdict.runtime_keys), (2, 0));
        }
    }

    /// A plugged socket passed as a generic argument still contributes its
    /// plug's keys, which is the case a profile extension creates.
    #[test]
    fn lint_a_socket_argument_carries_its_plug_through_the_instantiation() {
        let v = lint(
            "entity = entity-map<$$entity-ext>\n$$entity-ext //= (2 => int)\n\
             entity-map<ext> = { 0 => int, * ext }",
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].determinism, Determinism::Clean);
        assert_eq!((v[0].literal_keys, v[0].runtime_keys), (2, 0));

        // And a type-keyed plug moves the map into the expensive class, which is
        // `CORIM_REVIEW.md` §6's argument for profiles plugging literal keys.
        let v = lint(
            "entity = entity-map<$$entity-ext>\n$$entity-ext //= (* int => any)\n\
             entity-map<ext> = { 0 => int, * ext }",
        );
        assert_eq!(v[0].determinism, Determinism::MixedKeys);
    }

    /// A generic *group* rule, which `walk_entry_body` has to instantiate for
    /// the same reason: the template is skipped, so a plain group reference's
    /// "it is walked in its own right" no longer holds.
    #[test]
    fn lint_a_generic_group_instantiation_is_followed() {
        let v = lint("foo = { 0 => int, g<1> }\ng<K> = ( K => int )");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::Clean);
        assert_eq!((foo.literal_keys, foo.runtime_keys), (2, 0));

        // A generic group that splices itself: each substitution wraps the
        // argument in another layer of parentheses, so it never repeats and
        // `MAX_SPLICE_DEPTH` is what stops it — at the pessimistic answer.
        let v = lint("foo = { 0 => int, g<1> }\ng<K> = ( K => int, g<K> )");
        let foo = v.iter().find(|v| v.rule == "foo").expect("foo linted");
        assert_eq!(foo.determinism, Determinism::MixedKeys);
    }

    #[test]
    fn lint_an_instantiation_that_cannot_be_bound_still_lints_its_arguments() {
        // Wrong argument count, so there is no body to substitute into — but a
        // map written as an argument is reachable nowhere else, so it is linted
        // on its own rather than dropped.
        let v = lint("foo = pair<{ * int => any }>\npair<a, b> = [a, b]");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].rule, "foo");
        assert_eq!(v[0].determinism, Determinism::RuntimeSort);

        // No such rule at all: same reasoning.
        let v = lint("foo = nowhere<{ 0 => int }>");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].determinism, Determinism::Clean);
    }

    #[test]
    fn lint_a_self_instantiating_generic_rule_terminates() {
        // `a<T> = a<T>` is legal syntax, and substituting into its body yields
        // another instantiation; the depth bound is what stops it.
        let v = lint("foo = a<int>\na<T> = a<T>");
        assert!(v.is_empty(), "{v:?}");

        // The same, with a map at the bottom: the bound stops the walk, and
        // what it reported before stopping is still reported.
        let v = lint("foo = a<{ 0 => int }>\na<T> = a<T>");
        assert!(v.len() <= MAX_GENERIC_DEPTH as usize, "{v:?}");
    }

    #[test]
    fn lint_every_finding_has_a_remedy() {
        for d in [
            Determinism::PassThroughValue,
            Determinism::RuntimeSort,
            Determinism::MixedKeys,
        ] {
            assert!(d.is_finding(), "{d:?}");
            assert!(d.remedy().is_some(), "{d:?}");
        }
        assert!(!Determinism::Clean.is_finding());
        assert!(Determinism::Clean.remedy().is_none());
    }
}
