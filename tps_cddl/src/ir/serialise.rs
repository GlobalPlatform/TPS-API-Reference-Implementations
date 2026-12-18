/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! A binary form of a lowered [`Schema`].
//!
//! The IR exists so that the expensive work — name resolution, generic
//! expansion, group splicing, discriminability analysis — happens once. That
//! only pays off if the result can be kept: cached between runs of the tool,
//! handed from the compiler to a separate generator, checked in as a golden
//! file, or compiled into a device image.
//!
//! # Why a hand-written format
//!
//! The IR is already index-addressed: every reference between arena entries is
//! a `u32`, never a pointer. Writing the arenas out therefore needs no graph
//! traversal, no cycle detection, and no relocation on the way back in, and
//! round-tripping is an equality test on flat vectors rather than on a graph.
//! A derive-based serializer would work, but it would add a dependency to a
//! crate that is meant to stay buildable for embedded targets, and it would
//! hide exactly the property this format is for — that the bytes are a direct
//! image of the arenas.
//!
//! # What the format is and is not
//!
//! It is versioned, little-endian, and self-delimiting, and it is the
//! compiler's own interchange form. It is **not** yet the in-place
//! flash-resident form described in `CDDL_IR_DESIGN.md` §7.5: decoding builds
//! owned `Vec`s and `Box<[T]>`s. The design admits a zero-copy variant over
//! the same layout, but it needs fixed-width entry records, and the entry
//! record is still changing while the optimizer is being written. Committing to
//! a wire layout now would mean committing to entry shapes that passes O3–O7
//! are expected to alter.
//!
//! Deduplication indexes and derived [`crate::ir::Facts`] are the only things
//! not stored verbatim: the indexes are rebuilt by replaying interning in
//! handle order, because they are a function of that order and storing them
//! separately would let two copies of the same fact disagree.

use std::collections::HashMap;
use std::fmt;

use crate::ir::intern::{ByteArena, LitArena, SymbolArena};
use crate::ir::node::{
    ChoiceId, CmpOp, CtlOp, Entry, EntryBody, Group, GroupChoice, GroupId, HeadSel, Key, Kind, Lit,
    LitId, Node, NodeId, Occur, Origin, ProvId, RuleBody, RuleDef, RuleId, StrId, Symbol,
};
use crate::ir::prov::{Pass, Prov, ProvOrigin, ProvenanceTable};
use crate::ir::{Facts, FirstSet, Layout, MajorSet, Repr, Schema, SizeHint};

/// Identifies the format, so that a stale cache file is rejected rather than
/// misread.
const MAGIC: &[u8; 8] = b"CDDLIR\x00\x01";

/// The format version.
///
/// Bumped on any layout change. There is deliberately no compatibility
/// shim: this is a cache and interchange format, and regenerating it from
/// source is cheap, so accepting an old version would mean carrying decode
/// paths for shapes the rest of the crate no longer has.
const VERSION: u32 = 2;

/// Sentinel for "no component assigned", the serialized form of
/// `usize::MAX` in [`Facts::scc_of`].
const NO_COMPONENT: u32 = u32::MAX;

/// Why a schema could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialiseError {
    /// The input does not start with this format's magic.
    BadMagic,
    /// The input is a version this build does not decode.
    UnsupportedVersion {
        /// The version found in the input.
        found: u32,
        /// The version this build writes.
        expected: u32,
    },
    /// The input ended in the middle of a record.
    Truncated {
        /// What was being decoded.
        context: &'static str,
    },
    /// A discriminant byte does not name any variant.
    BadTag {
        /// What was being decoded.
        context: &'static str,
        /// The byte found.
        tag: u8,
    },
    /// An identifier was not valid UTF-8.
    BadUtf8,
    /// An interning arena did not rebuild to the recorded length, meaning the
    /// input holds duplicate payloads and every later handle would shift.
    InconsistentArena {
        /// Which arena.
        arena: &'static str,
    },
    /// A count would not fit this build's address space, or the schema is
    /// larger than the format can express.
    TooLarge,
}

impl fmt::Display for SerialiseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => write!(f, "not a serialized CDDL IR schema"),
            Self::UnsupportedVersion { found, expected } => write!(
                f,
                "schema is format version {found}, but this build reads version {expected}"
            ),
            Self::Truncated { context } => write!(f, "input ended while decoding {context}"),
            Self::BadTag { context, tag } => {
                write!(f, "byte {tag} is not a valid {context} discriminant")
            }
            Self::BadUtf8 => write!(f, "an identifier was not valid UTF-8"),
            Self::InconsistentArena { arena } => {
                write!(f, "the {arena} arena holds duplicate payloads")
            }
            Self::TooLarge => write!(f, "schema is too large for this format"),
        }
    }
}

impl std::error::Error for SerialiseError {}

/// Serialize `schema`.
pub fn to_bytes(schema: &Schema) -> Vec<u8> {
    let mut w = Writer {
        out: Vec::with_capacity(estimate(schema)),
    };
    w.out.extend_from_slice(MAGIC);
    w.u32(VERSION);
    write_schema(&mut w, schema);
    w.out
}

/// Deserialize a schema written by [`to_bytes`].
pub fn from_bytes(bytes: &[u8]) -> Result<Schema, SerialiseError> {
    let mut r = Reader { bytes, pos: 0 };
    if r.take(MAGIC.len(), "magic")? != MAGIC.as_slice() {
        return Err(SerialiseError::BadMagic);
    }
    let version = r.u32("version")?;
    if version != VERSION {
        return Err(SerialiseError::UnsupportedVersion {
            found: version,
            expected: VERSION,
        });
    }
    read_schema(&mut r)
}

/// A rough output size, to avoid repeatedly growing the buffer on a large
/// schema. Deliberately an underestimate of the string arenas rather than a
/// precise figure; being wrong only costs a reallocation.
fn estimate(schema: &Schema) -> usize {
    MAGIC.len()
        + 4
        + schema.node_count() * 16
        + schema.group_count() * 8
        + schema.choice_count() * 32
        + schema.rule_count() * 24
        + schema.byte_arena().byte_len()
        + schema.provenance().len() * 12
}

// ─── Writer ───────────────────────────────────────────────────────────────────

struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }

    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    fn i64(&mut self, v: i64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    /// A 128-bit signed integer, for [`FirstSet::Ints`].
    ///
    /// Sixteen bytes rather than a varint because CDDL's integer majors cover
    /// `-2**64 ..= 2**64 - 1`, which neither 64-bit bound holds, and because a
    /// fixed-width field is what the zero-copy variant in
    /// `CDDL_IR_DESIGN.md` §7.5 would need.
    fn i128(&mut self, v: i128) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    /// A length, as a `u32`. Saturating rather than panicking: a schema with
    /// more than four billion of anything cannot be produced by this crate on
    /// any machine it targets, and the decoder's own bounds checks catch a
    /// truncated count.
    fn len(&mut self, v: usize) {
        self.u32(u32::try_from(v).unwrap_or(u32::MAX));
    }

    fn bytes(&mut self, v: &[u8]) {
        self.len(v.len());
        self.out.extend_from_slice(v);
    }

    fn opt_u64(&mut self, v: Option<u64>) {
        match v {
            Some(n) => {
                self.u8(1);
                self.u64(n);
            }
            None => self.u8(0),
        }
    }
}

// ─── Reader ───────────────────────────────────────────────────────────────────

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize, context: &'static str) -> Result<&'a [u8], SerialiseError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(SerialiseError::Truncated { context })?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(SerialiseError::Truncated { context })?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self, context: &'static str) -> Result<u8, SerialiseError> {
        Ok(self.take(1, context)?[0])
    }

    fn u32(&mut self, context: &'static str) -> Result<u32, SerialiseError> {
        let b = self.take(4, context)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self, context: &'static str) -> Result<u64, SerialiseError> {
        let b = self.take(8, context)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn i64(&mut self, context: &'static str) -> Result<i64, SerialiseError> {
        Ok(self.u64(context)? as i64)
    }

    fn i128(&mut self, context: &'static str) -> Result<i128, SerialiseError> {
        let b = self.take(16, context)?;
        let mut buf = [0u8; 16];
        buf.copy_from_slice(b);
        Ok(i128::from_le_bytes(buf))
    }

    /// A count, checked against the remaining input before it is used to
    /// reserve.
    ///
    /// The check is what stops a corrupt length from turning into a
    /// multi-gigabyte allocation: no record in this format is smaller than one
    /// byte, so a count larger than the bytes left cannot be honest.
    fn count(&mut self, context: &'static str) -> Result<usize, SerialiseError> {
        let n = self.u32(context)? as usize;
        if n > self.bytes.len() - self.pos.min(self.bytes.len()) {
            return Err(SerialiseError::Truncated { context });
        }
        Ok(n)
    }

    fn bytes(&mut self, context: &'static str) -> Result<&'a [u8], SerialiseError> {
        let n = self.count(context)?;
        self.take(n, context)
    }

    fn opt_u64(&mut self, context: &'static str) -> Result<Option<u64>, SerialiseError> {
        match self.u8(context)? {
            0 => Ok(None),
            1 => Ok(Some(self.u64(context)?)),
            tag => Err(SerialiseError::BadTag { context, tag }),
        }
    }

    /// Read exactly `n` records.
    fn repeat<T>(
        &mut self,
        context: &'static str,
        mut f: impl FnMut(&mut Self) -> Result<T, SerialiseError>,
    ) -> Result<Vec<T>, SerialiseError> {
        let n = self.count(context)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(f(self)?);
        }
        Ok(out)
    }
}

// ─── Schema ───────────────────────────────────────────────────────────────────

fn write_schema(w: &mut Writer, schema: &Schema) {
    // Identifiers and payloads first, so that a decoder holds the interning
    // arenas before it meets a handle into them. Nothing depends on the order
    // for correctness — handles are indices, not offsets — but it makes a
    // partial read useful when diagnosing a corrupt file.
    w.len(schema.symbols().names().len());
    for name in schema.symbols().names() {
        w.bytes(name.as_bytes());
    }

    w.len(schema.byte_arena().len());
    for payload in schema.byte_arena().payloads() {
        w.bytes(payload);
    }

    w.len(schema.literals().lits().len());
    for lit in schema.literals().lits() {
        write_lit(w, *lit);
    }

    w.len(schema.provenance().entries().len());
    for prov in schema.provenance().entries() {
        write_prov(w, prov);
    }

    w.len(schema.nodes().len());
    for node in schema.nodes() {
        write_node(w, node);
    }

    w.len(schema.groups().len());
    for group in schema.groups() {
        w.len(group.choices.len());
        for &c in group.choices.iter() {
            w.u32(c.0);
        }
    }

    w.len(schema.choices().len());
    for choice in schema.choices() {
        w.len(choice.entries.len());
        for entry in choice.entries.iter() {
            write_entry(w, entry);
        }
    }

    w.len(schema.rule_count());
    for (_, rule) in schema.rules() {
        write_rule(w, rule);
    }

    // Sorted so that two schemas that are equal produce equal bytes. A
    // `HashMap` iterates in an order that depends on its history, and a format
    // whose bytes depend on insertion order cannot be used for golden files.
    let mut bindings: Vec<(Symbol, RuleId)> = schema.name_bindings().collect();
    bindings.sort_unstable_by_key(|&(sym, _)| sym.0);
    w.len(bindings.len());
    for (sym, rule) in bindings {
        w.u32(sym.0);
        w.u32(rule.0);
    }

    match schema.root() {
        Some(r) => {
            w.u8(1);
            w.u32(r.0);
        }
        None => w.u8(0),
    }

    write_facts(w, schema.facts());
}

fn read_schema(r: &mut Reader<'_>) -> Result<Schema, SerialiseError> {
    let names = r.repeat("symbol", |r| {
        std::str::from_utf8(r.bytes("symbol")?).map_err(|_| SerialiseError::BadUtf8)
    })?;
    let symbols = SymbolArena::from_names(names.iter().copied())
        .ok_or(SerialiseError::InconsistentArena { arena: "symbol" })?;

    let payloads = r.repeat("payload", |r| r.bytes("payload"))?;
    let bytes = ByteArena::from_payloads(payloads.iter().copied())
        .ok_or(SerialiseError::InconsistentArena { arena: "byte" })?;

    let lit_list = r.repeat("literal", read_lit)?;
    let lits = LitArena::from_lits(lit_list.into_iter())
        .ok_or(SerialiseError::InconsistentArena { arena: "literal" })?;

    let prov_list = r.repeat("provenance", read_prov)?;
    let prov = ProvenanceTable::from_entries(prov_list).ok_or(SerialiseError::Truncated {
        context: "provenance",
    })?;

    let nodes = r.repeat("node", read_node)?;

    let groups = r.repeat("group", |r| {
        let choices = r.repeat("group choice list", |r| Ok(ChoiceId(r.u32("choice id")?)))?;
        Ok(Group {
            choices: choices.into_boxed_slice(),
        })
    })?;

    let choices = r.repeat("group choice", |r| {
        let entries = r.repeat("entry", read_entry)?;
        Ok(GroupChoice {
            entries: entries.into_boxed_slice(),
        })
    })?;

    let rules = r.repeat("rule", read_rule)?;

    let binding_list = r.repeat("name binding", |r| {
        Ok((
            Symbol(r.u32("binding name")?),
            RuleId(r.u32("binding rule")?),
        ))
    })?;
    let by_name: HashMap<Symbol, RuleId> = binding_list.into_iter().collect();

    let root = match r.u8("root")? {
        0 => None,
        1 => Some(RuleId(r.u32("root")?)),
        tag => {
            return Err(SerialiseError::BadTag {
                context: "root",
                tag,
            });
        }
    };

    let facts = read_facts(r)?;

    Ok(Schema::from_parts(
        nodes, groups, choices, rules, by_name, symbols, lits, bytes, prov, root, facts,
    ))
}

// ─── Literals ─────────────────────────────────────────────────────────────────

fn write_lit(w: &mut Writer, lit: Lit) {
    match lit {
        Lit::Int(v) => {
            w.u8(0);
            w.i64(v);
        }
        // Written as raw bits rather than as a float: `Lit::Float` holds bits
        // precisely so that NaN payloads and the two zeroes stay distinct,
        // which is what makes literals hashable and `0.0` distinguishable from
        // `-0.0` as a CBOR value.
        Lit::Float(bits) => {
            w.u8(1);
            w.u64(bits);
        }
        Lit::Text(s) => {
            w.u8(2);
            w.u32(s.0);
        }
        Lit::Bytes(s) => {
            w.u8(3);
            w.u32(s.0);
        }
    }
}

fn read_lit(r: &mut Reader<'_>) -> Result<Lit, SerialiseError> {
    match r.u8("literal")? {
        0 => Ok(Lit::Int(r.i64("literal")?)),
        1 => Ok(Lit::Float(r.u64("literal")?)),
        2 => Ok(Lit::Text(StrId(r.u32("literal")?))),
        3 => Ok(Lit::Bytes(StrId(r.u32("literal")?))),
        tag => Err(SerialiseError::BadTag {
            context: "literal",
            tag,
        }),
    }
}

// ─── Provenance ───────────────────────────────────────────────────────────────

fn write_prov(w: &mut Writer, prov: &Prov) {
    w.u32(prov.start);
    w.u32(prov.end);
    match &prov.origin {
        ProvOrigin::Source => w.u8(0),
        ProvOrigin::Prelude => w.u8(1),
        ProvOrigin::Derived { from, pass } => {
            w.u8(2);
            w.u32(from.0);
            write_pass(w, *pass);
        }
        ProvOrigin::Synthetic(pass) => {
            w.u8(3);
            write_pass(w, *pass);
        }
    }
}

fn read_prov(r: &mut Reader<'_>) -> Result<Prov, SerialiseError> {
    let start = r.u32("provenance span")?;
    let end = r.u32("provenance span")?;
    let origin = match r.u8("provenance origin")? {
        0 => ProvOrigin::Source,
        1 => ProvOrigin::Prelude,
        2 => ProvOrigin::Derived {
            from: ProvId(r.u32("provenance parent")?),
            pass: read_pass(r)?,
        },
        3 => ProvOrigin::Synthetic(read_pass(r)?),
        tag => {
            return Err(SerialiseError::BadTag {
                context: "provenance origin",
                tag,
            });
        }
    };
    Ok(Prov { start, end, origin })
}

fn write_pass(w: &mut Writer, pass: Pass) {
    match pass {
        Pass::L1Intern => w.u8(0),
        Pass::L2Extend => w.u8(1),
        Pass::L3Kind => w.u8(2),
        Pass::L4Mono => w.u8(3),
        Pass::L5Splice => w.u8(4),
        Pass::L6Prelude => w.u8(5),
        Pass::L7Normalize => w.u8(6),
        Pass::Opt(n) => {
            w.u8(7);
            w.u8(n);
        }
    }
}

fn read_pass(r: &mut Reader<'_>) -> Result<Pass, SerialiseError> {
    match r.u8("pass")? {
        0 => Ok(Pass::L1Intern),
        1 => Ok(Pass::L2Extend),
        2 => Ok(Pass::L3Kind),
        3 => Ok(Pass::L4Mono),
        4 => Ok(Pass::L5Splice),
        5 => Ok(Pass::L6Prelude),
        6 => Ok(Pass::L7Normalize),
        7 => Ok(Pass::Opt(r.u8("optimization number")?)),
        tag => Err(SerialiseError::BadTag {
            context: "pass",
            tag,
        }),
    }
}

// ─── Head selectors ───────────────────────────────────────────────────────────

fn write_head(w: &mut Writer, sel: &HeadSel) {
    match sel {
        HeadSel::Absent => w.u8(0),
        HeadSel::Exact(n) => {
            w.u8(1);
            w.u64(*n);
        }
        HeadSel::Range(lo, hi) => {
            w.u8(2);
            w.u64(*lo);
            w.u64(*hi);
        }
        HeadSel::Set(items) => {
            w.u8(3);
            w.len(items.len());
            for item in items.iter() {
                write_head(w, item);
            }
        }
        HeadSel::Dynamic(node) => {
            w.u8(4);
            w.u32(node.0);
        }
    }
}

fn read_head(r: &mut Reader<'_>) -> Result<HeadSel, SerialiseError> {
    match r.u8("head selector")? {
        0 => Ok(HeadSel::Absent),
        1 => Ok(HeadSel::Exact(r.u64("head selector")?)),
        2 => Ok(HeadSel::Range(
            r.u64("head selector")?,
            r.u64("head selector")?,
        )),
        3 => {
            let items = r.repeat("head selector set", read_head)?;
            Ok(HeadSel::Set(items.into_boxed_slice()))
        }
        4 => Ok(HeadSel::Dynamic(NodeId(r.u32("head selector")?))),
        tag => Err(SerialiseError::BadTag {
            context: "head selector",
            tag,
        }),
    }
}

// ─── Control operators ────────────────────────────────────────────────────────

fn write_ctlop(w: &mut Writer, op: &CtlOp) {
    match op {
        CtlOp::Size => w.u8(0),
        CtlOp::Bits => w.u8(1),
        CtlOp::Regexp => w.u8(2),
        CtlOp::Cbor => w.u8(3),
        CtlOp::CborSeq => w.u8(4),
        CtlOp::Within => w.u8(5),
        CtlOp::And => w.u8(6),
        CtlOp::Default => w.u8(7),
        CtlOp::Plus => w.u8(8),
        CtlOp::Cat => w.u8(9),
        CtlOp::Det => w.u8(10),
        CtlOp::Abnf => w.u8(11),
        CtlOp::Abnfb => w.u8(12),
        CtlOp::Feature => w.u8(13),
        CtlOp::Cmp(cmp) => {
            w.u8(14);
            w.u8(match cmp {
                CmpOp::Lt => 0,
                CmpOp::Le => 1,
                CmpOp::Gt => 2,
                CmpOp::Ge => 3,
                CmpOp::Eq => 4,
                CmpOp::Ne => 5,
            });
        }
        // An operator this build does not know is carried through by name, so
        // that a schema using a registered-but-unimplemented operator survives
        // a round trip instead of being silently dropped. RFC 8610 §3.8 makes
        // the operator set extensible, so an unknown name is not an error.
        CtlOp::Other(sym) => {
            w.u8(15);
            w.u32(sym.0);
        }
    }
}

fn read_ctlop(r: &mut Reader<'_>) -> Result<CtlOp, SerialiseError> {
    match r.u8("control operator")? {
        0 => Ok(CtlOp::Size),
        1 => Ok(CtlOp::Bits),
        2 => Ok(CtlOp::Regexp),
        3 => Ok(CtlOp::Cbor),
        4 => Ok(CtlOp::CborSeq),
        5 => Ok(CtlOp::Within),
        6 => Ok(CtlOp::And),
        7 => Ok(CtlOp::Default),
        8 => Ok(CtlOp::Plus),
        9 => Ok(CtlOp::Cat),
        10 => Ok(CtlOp::Det),
        11 => Ok(CtlOp::Abnf),
        12 => Ok(CtlOp::Abnfb),
        13 => Ok(CtlOp::Feature),
        14 => Ok(CtlOp::Cmp(match r.u8("comparison")? {
            0 => CmpOp::Lt,
            1 => CmpOp::Le,
            2 => CmpOp::Gt,
            3 => CmpOp::Ge,
            4 => CmpOp::Eq,
            5 => CmpOp::Ne,
            tag => {
                return Err(SerialiseError::BadTag {
                    context: "comparison",
                    tag,
                });
            }
        })),
        15 => Ok(CtlOp::Other(Symbol(r.u32("control operator name")?))),
        tag => Err(SerialiseError::BadTag {
            context: "control operator",
            tag,
        }),
    }
}

// ─── Nodes ────────────────────────────────────────────────────────────────────

fn write_node(w: &mut Writer, node: &Node) {
    match node {
        Node::Any => w.u8(0),
        Node::Major { major, ai } => {
            w.u8(1);
            w.u8(*major);
            write_head(w, ai);
        }
        Node::Lit(lit) => {
            w.u8(2);
            w.u32(lit.0);
        }
        Node::Range { lo, hi, inclusive } => {
            w.u8(3);
            w.u32(lo.0);
            w.u32(hi.0);
            w.u8(u8::from(*inclusive));
        }
        Node::Tag { number, inner } => {
            w.u8(4);
            write_head(w, number);
            w.u32(inner.0);
        }
        Node::Choice { arms } => {
            w.u8(5);
            w.len(arms.len());
            for &arm in arms.iter() {
                w.u32(arm.0);
            }
        }
        Node::Map(g) => {
            w.u8(6);
            w.u32(g.0);
        }
        Node::Array(g) => {
            w.u8(7);
            w.u32(g.0);
        }
        Node::Enum(g) => {
            w.u8(8);
            w.u32(g.0);
        }
        Node::Unwrap { rule, args } => {
            w.u8(9);
            w.u32(rule.0);
            write_args(w, args);
        }
        Node::Control {
            op,
            target,
            controller,
        } => {
            w.u8(10);
            write_ctlop(w, op);
            w.u32(target.0);
            w.u32(controller.0);
        }
        Node::Ref(rule) => {
            w.u8(11);
            w.u32(rule.0);
        }
        Node::Inst { rule, args } => {
            w.u8(12);
            w.u32(rule.0);
            write_args(w, args);
        }
        Node::Param(pos) => {
            w.u8(13);
            w.u32(u32::from(*pos));
        }
        Node::Unresolved(sym) => {
            w.u8(14);
            w.u32(sym.0);
        }
    }
}

fn read_node(r: &mut Reader<'_>) -> Result<Node, SerialiseError> {
    match r.u8("node")? {
        0 => Ok(Node::Any),
        1 => Ok(Node::Major {
            major: r.u8("major type")?,
            ai: read_head(r)?,
        }),
        2 => Ok(Node::Lit(LitId(r.u32("node literal")?))),
        3 => Ok(Node::Range {
            lo: NodeId(r.u32("range bound")?),
            hi: NodeId(r.u32("range bound")?),
            inclusive: read_bool(r, "range inclusivity")?,
        }),
        4 => Ok(Node::Tag {
            number: read_head(r)?,
            inner: NodeId(r.u32("tag content")?),
        }),
        5 => {
            let arms = r.repeat("choice arm", |r| Ok(NodeId(r.u32("choice arm")?)))?;
            Ok(Node::Choice {
                arms: arms.into_boxed_slice(),
            })
        }
        6 => Ok(Node::Map(GroupId(r.u32("map group")?))),
        7 => Ok(Node::Array(GroupId(r.u32("array group")?))),
        8 => Ok(Node::Enum(GroupId(r.u32("enumeration group")?))),
        9 => Ok(Node::Unwrap {
            rule: RuleId(r.u32("unwrap target")?),
            args: read_args(r)?,
        }),
        10 => Ok(Node::Control {
            op: read_ctlop(r)?,
            target: NodeId(r.u32("control target")?),
            controller: NodeId(r.u32("controller")?),
        }),
        11 => Ok(Node::Ref(RuleId(r.u32("reference")?))),
        12 => Ok(Node::Inst {
            rule: RuleId(r.u32("instantiation target")?),
            args: read_args(r)?,
        }),
        13 => {
            let pos = r.u32("parameter position")?;
            Ok(Node::Param(
                u16::try_from(pos).map_err(|_| SerialiseError::TooLarge)?,
            ))
        }
        14 => Ok(Node::Unresolved(Symbol(r.u32("unresolved name")?))),
        tag => Err(SerialiseError::BadTag {
            context: "node",
            tag,
        }),
    }
}

fn write_args(w: &mut Writer, args: &[NodeId]) {
    w.len(args.len());
    for &arg in args {
        w.u32(arg.0);
    }
}

fn read_args(r: &mut Reader<'_>) -> Result<Box<[NodeId]>, SerialiseError> {
    let args = r.repeat("generic argument", |r| {
        Ok(NodeId(r.u32("generic argument")?))
    })?;
    Ok(args.into_boxed_slice())
}

fn read_bool(r: &mut Reader<'_>, context: &'static str) -> Result<bool, SerialiseError> {
    match r.u8(context)? {
        0 => Ok(false),
        1 => Ok(true),
        tag => Err(SerialiseError::BadTag { context, tag }),
    }
}

// ─── Group entries ────────────────────────────────────────────────────────────

fn write_entry(w: &mut Writer, entry: &Entry) {
    w.u64(entry.occur.lo);
    w.opt_u64(entry.occur.hi);
    match &entry.key {
        Key::None => w.u8(0),
        Key::Lit(lit) => {
            w.u8(1);
            w.u32(lit.0);
        }
        Key::Type(node) => {
            w.u8(2);
            w.u32(node.0);
        }
    }
    match &entry.body {
        EntryBody::Value(node) => {
            w.u8(0);
            w.u32(node.0);
        }
        EntryBody::Group(group) => {
            w.u8(1);
            w.u32(group.0);
        }
        EntryBody::Include { rule, args, unwrap } => {
            w.u8(2);
            w.u32(rule.0);
            write_args(w, args);
            w.u8(u8::from(*unwrap));
        }
    }
    w.u8(u8::from(entry.cut));
    w.u32(entry.prov.0);
}

fn read_entry(r: &mut Reader<'_>) -> Result<Entry, SerialiseError> {
    let occur = Occur {
        lo: r.u64("occurrence")?,
        hi: r.opt_u64("occurrence")?,
    };
    let key = match r.u8("member key")? {
        0 => Key::None,
        1 => Key::Lit(LitId(r.u32("member key")?)),
        2 => Key::Type(NodeId(r.u32("member key")?)),
        tag => {
            return Err(SerialiseError::BadTag {
                context: "member key",
                tag,
            });
        }
    };
    let body = match r.u8("entry body")? {
        0 => EntryBody::Value(NodeId(r.u32("entry value")?)),
        1 => EntryBody::Group(GroupId(r.u32("entry group")?)),
        2 => EntryBody::Include {
            rule: RuleId(r.u32("inclusion target")?),
            args: read_args(r)?,
            unwrap: read_bool(r, "inclusion unwrap flag")?,
        },
        tag => {
            return Err(SerialiseError::BadTag {
                context: "entry body",
                tag,
            });
        }
    };
    Ok(Entry {
        occur,
        key,
        body,
        cut: read_bool(r, "cut flag")?,
        prov: ProvId(r.u32("entry provenance")?),
    })
}

// ─── Rules ────────────────────────────────────────────────────────────────────

fn write_rule(w: &mut Writer, rule: &RuleDef) {
    w.u32(rule.name.0);
    w.u8(match rule.kind {
        Kind::Unknown => 0,
        Kind::Type => 1,
        Kind::Group => 2,
        Kind::Either => 3,
    });
    w.len(rule.params.len());
    for &p in rule.params.iter() {
        w.u32(p.0);
    }
    match &rule.body {
        RuleBody::Type(node) => {
            w.u8(0);
            w.u32(node.0);
        }
        RuleBody::Group(group) => {
            w.u8(1);
            w.u32(group.0);
        }
    }
    match &rule.origin {
        Origin::Prelude => w.u8(0),
        Origin::Document => w.u8(1),
        Origin::Instantiated(from) => {
            w.u8(2);
            w.u32(from.0);
        }
    }
    w.u32(rule.prov.0);
}

fn read_rule(r: &mut Reader<'_>) -> Result<RuleDef, SerialiseError> {
    let name = Symbol(r.u32("rule name")?);
    let kind = match r.u8("rule kind")? {
        0 => Kind::Unknown,
        1 => Kind::Type,
        2 => Kind::Group,
        3 => Kind::Either,
        tag => {
            return Err(SerialiseError::BadTag {
                context: "rule kind",
                tag,
            });
        }
    };
    let params = r.repeat("rule parameter", |r| Ok(Symbol(r.u32("rule parameter")?)))?;
    let body = match r.u8("rule body")? {
        0 => RuleBody::Type(NodeId(r.u32("rule body")?)),
        1 => RuleBody::Group(GroupId(r.u32("rule body")?)),
        tag => {
            return Err(SerialiseError::BadTag {
                context: "rule body",
                tag,
            });
        }
    };
    let origin = match r.u8("rule origin")? {
        0 => Origin::Prelude,
        1 => Origin::Document,
        2 => Origin::Instantiated(RuleId(r.u32("instantiation source")?)),
        tag => {
            return Err(SerialiseError::BadTag {
                context: "rule origin",
                tag,
            });
        }
    };
    Ok(RuleDef {
        name,
        kind,
        params: params.into_boxed_slice(),
        body,
        origin,
        prov: ProvId(r.u32("rule provenance")?),
    })
}

// ─── Facts ────────────────────────────────────────────────────────────────────

/// Facts are written verbatim rather than recomputed on load.
///
/// Recomputing would be smaller and could not disagree with the schema, and it
/// is still wrong: an *un-analysed* schema is a representable state — lowering
/// produces one, and every call to [`Schema::replace_node`] returns to one — and
/// a format that recomputed on load could not round-trip it. `round_trips`
/// asserts `original == decoded`, and [`Facts`] is part of that equality.
fn write_facts(w: &mut Writer, facts: &Facts) {
    w.len(facts.sccs.len());
    for component in &facts.sccs {
        w.len(component.len());
        for &rule in component {
            w.u32(rule.0);
        }
    }
    w.len(facts.scc_of.len());
    for &c in &facts.scc_of {
        w.u32(u32::try_from(c).unwrap_or(NO_COMPONENT));
    }
    w.len(facts.recursive.len());
    for &b in &facts.recursive {
        w.u8(u8::from(b));
    }
    w.len(facts.refs.len());
    for &n in &facts.refs {
        w.u32(n);
    }
    w.len(facts.major.len());
    for &m in &facts.major {
        w.u8(m.bits());
    }
    w.len(facts.first.len());
    for set in &facts.first {
        write_first(w, set);
    }
    w.len(facts.nullable.len());
    for &b in &facts.nullable {
        w.u8(u8::from(b));
    }
    w.len(facts.unsatisfiable.len());
    for &b in &facts.unsatisfiable {
        w.u8(u8::from(b));
    }
    w.len(facts.borrows.len());
    for &b in &facts.borrows {
        w.u8(u8::from(b));
    }
    w.len(facts.layout.len());
    for layout in &facts.layout {
        w.u8(u8::from(layout.borrows));
        w.u8(match layout.repr {
            Repr::Unit => 0,
            Repr::Scalar => 1,
            Repr::Bytes => 2,
            Repr::Text => 3,
            Repr::Seq => 4,
            Repr::Struct => 5,
            Repr::Enum => 6,
            Repr::Opaque => 7,
        });
    }
    w.len(facts.size.len());
    for size in &facts.size {
        w.u32(size.nodes);
        // `depth` is a `u16` in the struct and a `u32` here: there is no `u16`
        // writer, and widening costs two bytes a node in a cache file nothing
        // reads in bulk.
        w.u32(u32::from(size.depth));
    }
}

fn read_facts(r: &mut Reader<'_>) -> Result<Facts, SerialiseError> {
    let sccs = r.repeat("component", |r| {
        r.repeat("component member", |r| {
            Ok(RuleId(r.u32("component member")?))
        })
    })?;
    let scc_of = r.repeat("component index", |r| {
        let c = r.u32("component index")?;
        Ok(if c == NO_COMPONENT {
            usize::MAX
        } else {
            c as usize
        })
    })?;
    let recursive = r.repeat("recursion flag", |r| read_bool(r, "recursion flag"))?;
    let refs = r.repeat("reference count", |r| r.u32("reference count"))?;
    let major = r.repeat("major set", |r| Ok(MajorSet::from_bits(r.u8("major set")?)))?;
    let first = r.repeat("first set", read_first)?;
    let nullable = r.repeat("nullability flag", |r| read_bool(r, "nullability flag"))?;
    let unsatisfiable = r.repeat("emptiness flag", |r| read_bool(r, "emptiness flag"))?;
    let borrows = r.repeat("borrow flag", |r| read_bool(r, "borrow flag"))?;
    let layout = r.repeat("layout", |r| {
        let borrows = read_bool(r, "layout borrow flag")?;
        let repr = match r.u8("representation")? {
            0 => Repr::Unit,
            1 => Repr::Scalar,
            2 => Repr::Bytes,
            3 => Repr::Text,
            4 => Repr::Seq,
            5 => Repr::Struct,
            6 => Repr::Enum,
            7 => Repr::Opaque,
            tag => {
                return Err(SerialiseError::BadTag {
                    context: "representation",
                    tag,
                });
            }
        };
        Ok(Layout { borrows, repr })
    })?;
    let size = r.repeat("size hint", |r| {
        let nodes = r.u32("size hint")?;
        let depth = u16::try_from(r.u32("size hint")?).map_err(|_| SerialiseError::TooLarge)?;
        Ok(SizeHint { nodes, depth })
    })?;
    Ok(Facts {
        sccs,
        scc_of,
        recursive,
        refs,
        major,
        first,
        nullable,
        unsatisfiable,
        borrows,
        layout,
        size,
    })
}

fn write_first(w: &mut Writer, set: &FirstSet) {
    match set {
        FirstSet::Majors(m) => {
            w.u8(0);
            w.u8(m.bits());
        }
        FirstSet::Ints { ranges } => {
            w.u8(1);
            w.len(ranges.len());
            for &(lo, hi) in ranges.iter() {
                w.i128(lo);
                w.i128(hi);
            }
        }
        FirstSet::Texts { exact, open } => {
            w.u8(2);
            write_payload_set(w, exact, *open);
        }
        FirstSet::Bytes { exact, open } => {
            w.u8(3);
            write_payload_set(w, exact, *open);
        }
        FirstSet::Tags { sel, inner } => {
            w.u8(4);
            write_head(w, sel);
            write_first(w, inner);
        }
        FirstSet::Simple { values } => {
            w.u8(5);
            w.len(values.len());
            for &v in values.iter() {
                w.u8(v);
            }
        }
        FirstSet::Any => w.u8(6),
    }
}

fn write_payload_set(w: &mut Writer, exact: &[StrId], open: bool) {
    w.len(exact.len());
    for &s in exact {
        w.u32(s.0);
    }
    w.u8(u8::from(open));
}

fn read_first(r: &mut Reader<'_>) -> Result<FirstSet, SerialiseError> {
    match r.u8("first set")? {
        0 => Ok(FirstSet::Majors(MajorSet::from_bits(r.u8("first set")?))),
        1 => {
            let ranges = r.repeat("integer range", |r| {
                Ok((r.i128("integer range")?, r.i128("integer range")?))
            })?;
            Ok(FirstSet::Ints {
                ranges: ranges.into_boxed_slice(),
            })
        }
        2 => {
            let (exact, open) = read_payload_set(r)?;
            Ok(FirstSet::Texts { exact, open })
        }
        3 => {
            let (exact, open) = read_payload_set(r)?;
            Ok(FirstSet::Bytes { exact, open })
        }
        4 => Ok(FirstSet::Tags {
            sel: read_head(r)?,
            inner: Box::new(read_first(r)?),
        }),
        5 => {
            let values = r.repeat("simple value", |r| r.u8("simple value"))?;
            Ok(FirstSet::Simple {
                values: values.into_boxed_slice(),
            })
        }
        6 => Ok(FirstSet::Any),
        tag => Err(SerialiseError::BadTag {
            context: "first set",
            tag,
        }),
    }
}

fn read_payload_set(r: &mut Reader<'_>) -> Result<(Box<[StrId]>, bool), SerialiseError> {
    let exact = r.repeat("payload handle", |r| Ok(StrId(r.u32("payload handle")?)))?;
    let open = read_bool(r, "open payload set flag")?;
    Ok((exact.into_boxed_slice(), open))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{self, Strictness};
    use crate::{build_cddl, lex};

    fn schema_of(src: &str) -> Schema {
        let pairs = lex(src).expect("test source must lex");
        let cddl = build_cddl(pairs).expect("test source must parse");
        ir::lower(&cddl).schema
    }

    /// The property this format exists for.
    fn round_trips(src: &str) {
        let original = schema_of(src);
        let bytes = to_bytes(&original);
        let decoded =
            from_bytes(&bytes).unwrap_or_else(|e| panic!("decode failed for {src:?}: {e}"));
        assert_eq!(
            original, decoded,
            "round trip changed the schema for {src:?}"
        );
        // And encoding is a function of the schema, not of its construction
        // history, which is what golden files depend on.
        assert_eq!(bytes, to_bytes(&decoded), "re-encoding differs for {src:?}");
        decoded.assert_valid(Strictness::Lowered);
    }

    #[test]
    fn the_prelude_alone_round_trips() {
        round_trips("");
    }

    #[test]
    fn literals_and_ranges_round_trip() {
        round_trips("a = 1 / -2 / 3.5 / \"t\" / h'00ff' / 1..10 / 1...10");
    }

    #[test]
    fn maps_arrays_and_occurrences_round_trip() {
        round_trips("a = {b: int, ? c: tstr, * d => bstr}\ne = [* (x: int, y: int)]");
    }

    #[test]
    fn generics_round_trip_with_their_templates() {
        round_trips("m = p<int, tstr>\np<a, b> = [a, b]");
    }

    #[test]
    fn control_operators_round_trip() {
        round_trips("a = tstr .size 3\nb = uint .lt 10\nc = any .feature \"f\"");
    }

    #[test]
    fn major_types_and_tags_round_trip() {
        round_trips("a = #6.32(tstr)\nb = #7.25\nc = #0\nd = #1.2\ne = #");
    }

    #[test]
    fn recursion_and_its_facts_round_trip() {
        round_trips("tree = [any, * tree]\nx = [y]\ny = [x]");
    }

    #[test]
    fn cuts_and_sockets_round_trip() {
        round_trips("a = {b: int, * tstr => any}\nc = {$$ext}\n$$ext //= (d: int)");
    }

    #[test]
    fn an_unknown_control_operator_survives_by_name() {
        let schema = schema_of("a = tstr .mysterious 3");
        let decoded = from_bytes(&to_bytes(&schema)).expect("decode");
        assert_eq!(schema, decoded);
        let found = decoded.nodes().iter().any(|n| {
            matches!(n, Node::Control { op: CtlOp::Other(s), .. }
                if decoded.name(*s) == "mysterious")
        });
        assert!(found, "the operator's name must survive the round trip");
    }

    #[test]
    fn bad_magic_is_rejected() {
        assert_eq!(
            from_bytes(b"not a schema at all"),
            Err(SerialiseError::BadMagic)
        );
    }

    #[test]
    fn a_wrong_version_is_rejected_rather_than_misread() {
        let mut bytes = to_bytes(&schema_of(""));
        bytes[MAGIC.len()] = 0xff;
        match from_bytes(&bytes) {
            Err(SerialiseError::UnsupportedVersion { expected, .. }) => {
                assert_eq!(expected, VERSION);
            }
            other => panic!("expected a version error, got {other:?}"),
        }
    }

    #[test]
    fn truncation_at_every_length_is_an_error_not_a_panic() {
        // Every prefix of a valid encoding must be rejected cleanly. This is
        // the property that lets the format be read from a file that another
        // process may still be writing, or from a corrupted flash page.
        let bytes = to_bytes(&schema_of(
            "a = {b: int, * c => [1, 2]}\nd = p<int>\np<t> = [t]",
        ));
        for n in 0..bytes.len() {
            match from_bytes(&bytes[..n]) {
                Err(_) => {}
                Ok(_) => panic!("prefix of length {n} decoded as a whole schema"),
            }
        }
        assert!(from_bytes(&bytes).is_ok(), "the full encoding must decode");
    }

    #[test]
    fn an_empty_schema_round_trips() {
        let schema = Schema::new();
        let decoded = from_bytes(&to_bytes(&schema)).expect("decode");
        assert_eq!(schema, decoded);
    }
}
