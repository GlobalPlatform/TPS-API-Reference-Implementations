/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Interning arenas for the IR.
//!
//! Every variable-length payload in the IR — identifiers, string literals, byte
//! strings — lives in one of these arenas, and nodes refer to it by a `u32`
//! index. Two properties follow, and both are requirements rather than
//! conveniences:
//!
//! * **Comparison is cheap.** Deciding whether two member keys collide, or
//!   whether two choice arms are the same type, is an integer comparison.
//!   Analyses that run to a fixpoint do this constantly.
//! * **Serialization needs no pointer fixups.** The arenas are contiguous byte
//!   and index vectors, so a serialized schema can be mapped into flash and
//!   used in place on a `no_std` target.
//!
//! See `CDDL_IR_DESIGN.md` §7.1 and §7.5.

use std::collections::HashMap;

use crate::ir::node::{Lit, LitId, StrId, Symbol};

// ─── Byte arena ───────────────────────────────────────────────────────────────

/// A contiguous arena of byte payloads, deduplicated.
///
/// Holds both text and byte-string literals: a text literal's bytes are its
/// UTF-8 encoding. Keeping one arena rather than two means `"a"` and `'a'`
/// share storage, and makes [`crate::ir::node::Lit::Text`] and
/// [`crate::ir::node::Lit::Bytes`] differ only in how the same bytes are
/// interpreted — which is exactly their relationship in CBOR.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ByteArena {
    /// All payloads, concatenated.
    bytes: Vec<u8>,
    /// `(offset, len)` into `bytes`, indexed by [`StrId`].
    spans: Vec<(u32, u32)>,
    /// Deduplication index, not serialized.
    dedup: HashMap<Vec<u8>, StrId>,
}

impl ByteArena {
    /// An empty arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `bytes`, returning its handle. Identical payloads share a handle.
    pub fn intern(&mut self, bytes: &[u8]) -> StrId {
        if let Some(&id) = self.dedup.get(bytes) {
            return id;
        }
        let offset = self.bytes.len() as u32;
        self.bytes.extend_from_slice(bytes);
        let id = StrId(self.spans.len() as u32);
        self.spans.push((offset, bytes.len() as u32));
        self.dedup.insert(bytes.to_vec(), id);
        id
    }

    /// Intern a string's UTF-8 bytes.
    pub fn intern_str(&mut self, s: &str) -> StrId {
        self.intern(s.as_bytes())
    }

    /// The bytes behind `id`, or `None` if `id` is out of range.
    pub fn get(&self, id: StrId) -> Option<&[u8]> {
        let &(offset, len) = self.spans.get(id.0 as usize)?;
        let start = offset as usize;
        self.bytes.get(start..start + len as usize)
    }

    /// The bytes behind `id` as a string, or `None` if `id` is out of range or
    /// its payload is not valid UTF-8.
    ///
    /// A byte-string literal need not be UTF-8, so this is fallible even for an
    /// in-range handle. Callers that know they hold a text literal still have
    /// to cope with that, because nothing stops a source document from writing
    /// `h'ff' .cat "x"`.
    pub fn get_str(&self, id: StrId) -> Option<&str> {
        std::str::from_utf8(self.get(id)?).ok()
    }

    /// The number of distinct payloads interned.
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Whether no payload has been interned.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Total bytes held, which is the arena's contribution to a serialized
    /// schema's size.
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// Every payload, in handle order.
    ///
    /// Only the payloads are needed to reconstruct the arena: offsets and the
    /// deduplication index are both consequences of interning order, so a
    /// serialized form that stores them would be storing the same information
    /// twice and inviting the two copies to disagree.
    pub fn payloads(&self) -> impl Iterator<Item = &[u8]> {
        (0..self.spans.len()).filter_map(|i| self.get(StrId(i as u32)))
    }

    /// Rebuild an arena by interning `payloads` in order.
    ///
    /// Returns `None` if any payload repeats, which cannot happen in an arena
    /// this crate built — interning deduplicates — and therefore means the
    /// input is corrupt. Rejecting it matters because a repeat would shift
    /// every later handle, silently remapping the schema.
    pub(crate) fn from_payloads<'p>(payloads: impl Iterator<Item = &'p [u8]>) -> Option<Self> {
        let mut arena = Self::new();
        for (i, payload) in payloads.enumerate() {
            if arena.intern(payload).0 as usize != i {
                return None;
            }
        }
        Some(arena)
    }
}

// ─── Symbol arena ─────────────────────────────────────────────────────────────

/// An arena of interned identifiers.
///
/// Separate from [`ByteArena`] because identifiers and literals have different
/// lifetimes in the pipeline — monomorphization mints new identifiers for
/// instantiated rules (`Foo<uint>`) long after the last literal is interned —
/// and because keeping them apart means a [`Symbol`] can never be confused for
/// a [`StrId`] at a call site.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolArena {
    names: Vec<String>,
    dedup: HashMap<String, Symbol>,
}

impl SymbolArena {
    /// An empty arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `name`, returning its handle. Identical names share a handle.
    pub fn intern(&mut self, name: &str) -> Symbol {
        if let Some(&sym) = self.dedup.get(name) {
            return sym;
        }
        let sym = Symbol(self.names.len() as u32);
        self.names.push(name.to_owned());
        self.dedup.insert(name.to_owned(), sym);
        sym
    }

    /// The name behind `sym`, or `None` if `sym` is out of range.
    pub fn get(&self, sym: Symbol) -> Option<&str> {
        self.names.get(sym.0 as usize).map(String::as_str)
    }

    /// The name behind `sym`, or a placeholder if it is out of range.
    ///
    /// For use in diagnostic formatting, where a dangling handle is a bug in
    /// this crate but must not panic in a user's build.
    pub fn name(&self, sym: Symbol) -> &str {
        self.get(sym).unwrap_or("<invalid-symbol>")
    }

    /// Look up `name` without interning it.
    pub fn lookup(&self, name: &str) -> Option<Symbol> {
        self.dedup.get(name).copied()
    }

    /// The number of distinct identifiers interned.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether no identifier has been interned.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Every identifier, in handle order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Rebuild an arena by interning `names` in order.
    ///
    /// Returns `None` on a repeat, for the reason given on
    /// [`ByteArena::from_payloads`].
    pub(crate) fn from_names<'n>(names: impl Iterator<Item = &'n str>) -> Option<Self> {
        let mut arena = Self::new();
        for (i, name) in names.enumerate() {
            if arena.intern(name).0 as usize != i {
                return None;
            }
        }
        Some(arena)
    }
}

// ─── Literal arena ────────────────────────────────────────────────────────────

/// An arena of interned literal values.
///
/// Interning literals is what makes constant folding composable: `.plus` and
/// `.cat` both produce a literal, and the result of folding `(1 .plus 2)` is
/// indistinguishable from a written `3`, so later passes see one node shape
/// rather than two.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LitArena {
    lits: Vec<Lit>,
    dedup: HashMap<Lit, LitId>,
}

impl LitArena {
    /// An empty arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `lit`, returning its handle. Equal literals share a handle.
    pub fn intern(&mut self, lit: Lit) -> LitId {
        if let Some(&id) = self.dedup.get(&lit) {
            return id;
        }
        let id = LitId(self.lits.len() as u32);
        self.lits.push(lit);
        self.dedup.insert(lit, id);
        id
    }

    /// The literal behind `id`, or `None` if `id` is out of range.
    pub fn get(&self, id: LitId) -> Option<Lit> {
        self.lits.get(id.0 as usize).copied()
    }

    /// The number of distinct literals interned.
    pub fn len(&self) -> usize {
        self.lits.len()
    }

    /// Whether no literal has been interned.
    pub fn is_empty(&self) -> bool {
        self.lits.is_empty()
    }

    /// Every literal, in handle order.
    pub fn lits(&self) -> &[Lit] {
        &self.lits
    }

    /// Rebuild an arena by interning `lits` in order.
    ///
    /// Returns `None` on a repeat, for the reason given on
    /// [`ByteArena::from_payloads`].
    pub(crate) fn from_lits(lits: impl Iterator<Item = Lit>) -> Option<Self> {
        let mut arena = Self::new();
        for (i, lit) in lits.enumerate() {
            if arena.intern(lit).0 as usize != i {
                return None;
            }
        }
        Some(arena)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_arena_deduplicates() {
        let mut a = ByteArena::new();
        let x = a.intern_str("hello");
        let y = a.intern_str("hello");
        assert_eq!(x, y);
        assert_eq!(a.len(), 1);
        assert_eq!(a.byte_len(), 5);
    }

    #[test]
    fn byte_arena_shares_text_and_bytes() {
        let mut a = ByteArena::new();
        let t = a.intern_str("ab");
        let b = a.intern(&[0x61, 0x62]);
        assert_eq!(t, b, "a text literal and the same bytes share storage");
    }

    #[test]
    fn byte_arena_round_trips_payloads() {
        let mut a = ByteArena::new();
        let one = a.intern(&[1, 2, 3]);
        let two = a.intern(&[4, 5]);
        assert_eq!(a.get(one), Some(&[1u8, 2, 3][..]));
        assert_eq!(a.get(two), Some(&[4u8, 5][..]));
        assert_eq!(a.get(StrId(99)), None);
    }

    #[test]
    fn byte_arena_rejects_non_utf8_as_str() {
        let mut a = ByteArena::new();
        let id = a.intern(&[0xff, 0xfe]);
        assert_eq!(a.get_str(id), None);
    }

    #[test]
    fn symbol_arena_deduplicates_and_resolves() {
        let mut s = SymbolArena::new();
        let a = s.intern("uint");
        let b = s.intern("tstr");
        assert_eq!(s.intern("uint"), a);
        assert_eq!(s.get(a), Some("uint"));
        assert_eq!(s.get(b), Some("tstr"));
        assert_eq!(s.lookup("nope"), None);
        assert_eq!(s.name(Symbol(42)), "<invalid-symbol>");
    }

    #[test]
    fn lit_arena_deduplicates_by_value() {
        let mut l = LitArena::new();
        let a = l.intern(Lit::Int(7));
        assert_eq!(l.intern(Lit::Int(7)), a);
        assert_ne!(l.intern(Lit::Int(8)), a);
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn lit_arena_distinguishes_text_from_bytes() {
        let mut bytes = ByteArena::new();
        let s = bytes.intern_str("a");
        let mut l = LitArena::new();
        let text = l.intern(Lit::Text(s));
        let byte = l.intern(Lit::Bytes(s));
        assert_ne!(
            text, byte,
            "\"a\" and 'a' share a payload but are different values"
        );
    }

    #[test]
    fn lit_arena_interns_floats_by_bits() {
        let mut l = LitArena::new();
        let a = l.intern(Lit::Float(1.5f64.to_bits()));
        assert_eq!(l.intern(Lit::Float(1.5f64.to_bits())), a);
        // -0.0 and 0.0 compare equal as floats but are distinct CBOR values.
        let zero = l.intern(Lit::Float(0.0f64.to_bits()));
        let neg_zero = l.intern(Lit::Float((-0.0f64).to_bits()));
        assert_ne!(zero, neg_zero);
    }
}
