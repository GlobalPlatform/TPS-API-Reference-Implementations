/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! A bounded structural view of a CBOR document.
//!
//! EDN is the right rendering for a human looking at a screen, which is why both frontends show it.
//! It is the wrong rendering for anything with a fixed budget, because its size is a property of the
//! data rather than of the question being asked. Measured on this repo's own examples,
//! `examples/large_uint_array.cbor` is 196,333 bytes of CBOR and 578,716 bytes of EDN, while
//! `examples/flat_tee_claims_signed.cbor` is 349 bytes and 711 bytes. A caller cannot tell which
//! case it has before rendering, so "render it and see" is a gamble on two orders of magnitude.
//!
//! Those are [`crate::convert::cbor_to_edn`]'s figures, which is what the frontends display, and
//! they are what [`Outline::edn_len`] reports: [`SpanMap`]'s rendering is byte-identical to
//! `cbor_to_edn`'s, as [`SpanMap::build`] says, because both call
//! `write_diagnostic_pretty_all_fmt` and `cbor_to_edn` has done so since this crate's first
//! commit.
//!
//! **Correction.** This paragraph used to give 382,108 and 699 bytes, attribute them to
//! `cbor_to_edn`, and then explain that [`SpanMap`]'s 578,716 was a separate and larger
//! span-annotated pass -- "both numbers are right; they are not the same measurement". The
//! explanation was of a difference that does not exist. 382,107 and 698 are the *flat*
//! `write_diagnostic_all_fmt` rendering, which is what `edn-tool decode` emits and what
//! `tps_cbor_mcp/README.md` tabulates (its 382,107 against a `wc -c` of 382,108 is the trailing
//! newline the tool adds); nothing in this crate produces it. Taking a figure from a sibling tool
//! and labelling it with this crate's function is the error, and the giveaway was there to be
//! read: a pretty-printed rendering cannot be *smaller* than the flat one it indents.
//!
//! [`outline`] answers instead with a tree pruned to a [`Budget`]: the shape, the byte offsets, and
//! an honest count of what was left out. Eliding without saying so would be worse than dumping
//! everything, so every [`Node`] carries [`Node::elided_children`] and
//! [`Node::elided_descendants`], and [`Outline::shown`] against [`Outline::items`] gives the whole
//! document's ratio at a glance.
//!
//! # Where the structure comes from
//!
//! Nothing here decodes CBOR. [`SpanMap`] already pairs every decoded item's CBOR byte range with
//! the byte range of its rendered text, and emits those pairs in **post-order** -- a container
//! follows everything it contains, and the outermost item is last ([`SpanMap::entries`], pinned by
//! that module's `the_last_entry_covers_the_whole_buffer` test). Nesting is therefore recoverable
//! by containment alone, which is what `tree` does with a single stack and one pass. The item
//! kinds come from re-reading each range's CBOR head, not from a second decode.
//!
//! One consequence worth stating: [`SpanMap::build`] renders the entire document to a `String`
//! before any of this runs, so memory is O(document) even though the *output* is bounded. That is
//! the right trade here -- 579 KB of transient `String` is nothing, and the budget exists to
//! protect a context window or a terminal, not RAM.
//!
//! # Limitation inherited from the decoder
//!
//! Indefinite-length items are rejected before this module sees them. `tps_minicbor`'s diagnostic
//! writer returns `DecodeError::IndefiniteLength`, so [`crate::convert::cbor_to_edn`],
//! [`crate::convert::check_well_formed`] and [`SpanMap::build`] all fail identically on, say,
//! `9f 01 02 ff`. RFC 8949 §3.2 makes that input well-formed, so this is a decoder limitation
//! rather than a judgement about the data, and it affects all three frontends equally.

use std::fmt::Write as _;
use std::ops::Range;

use crate::error::Result;
use crate::spans::SpanMap;

/// The placeholder written in place of a redacted value.
pub const REDACTED: &str = "<redacted>";

/// How much of the document [`outline`] may describe.
///
/// The defaults are chosen for an automated caller with a context window to protect: deep enough to
/// show a COSE message's headers and payload shape, wide enough for a realistic claims map, and
/// narrow enough that a pathological document cannot blow the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// How many levels below the root to keep. `0` keeps the root alone.
    pub depth: usize,
    /// How many direct children to keep per container.
    pub max_children: usize,
    /// How many bytes of rendered text to keep per leaf.
    pub max_text: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            depth: 3,
            max_children: 32,
            max_text: 120,
        }
    }
}

impl Budget {
    /// A budget that keeps everything, for a caller that has already decided it wants the lot.
    ///
    /// Costly on a large document, and deliberately so rather than by oversight. [`Node::line`] is
    /// resolved through [`SpanMap::edn_lines`], which goes through the crate's one offset-to-line
    /// conversion and therefore counts newlines from the start of the text on each call. That is
    /// paid once per *surviving* node, so a real budget makes it negligible, while this one makes
    /// it the product of the item count and the EDN length -- around 10^10 byte comparisons for
    /// `examples/large_uint_array.cbor`. A second, indexed line table here would be faster and
    /// would also be the duplicate copy of line conversion that this crate exists to avoid.
    pub const UNBOUNDED: Self = Self {
        depth: usize::MAX,
        max_children: usize::MAX,
        max_text: usize::MAX,
    };
}

/// What a [`Node`] is, with the part of the CBOR head worth reporting.
///
/// The lengths are the head's declared argument, not a count of what survived the budget, so an
/// `Array { len: 4096 }` with two children is unambiguous about having been pruned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Major type 0.
    Uint,
    /// Major type 1.
    Nint,
    /// Major type 2, with its length in bytes.
    Bstr { len: u64 },
    /// Major type 3, with its length in bytes.
    Tstr { len: u64 },
    /// Major type 4, with its declared element count.
    Array { len: u64 },
    /// Major type 5, with its declared entry count.
    Map { len: u64 },
    /// Major type 6, with the tag number.
    Tag { number: u64 },
    /// Major type 7, simple value 20 or 21.
    Bool,
    /// Major type 7, simple value 22.
    Null,
    /// Major type 7, simple value 23.
    Undefined,
    /// Major type 7, a half, single or double.
    Float,
    /// Major type 7, any other simple value.
    Simple { value: u64 },
    /// A head this module could not read, which should not happen for a buffer the decoder accepted.
    Unknown,
}

impl Kind {
    /// The short name used in a rendered outline.
    pub fn name(self) -> &'static str {
        match self {
            Self::Uint => "uint",
            Self::Nint => "nint",
            Self::Bstr { .. } => "bstr",
            Self::Tstr { .. } => "tstr",
            Self::Array { .. } => "array",
            Self::Map { .. } => "map",
            Self::Tag { .. } => "tag",
            Self::Bool => "bool",
            Self::Null => "null",
            Self::Undefined => "undefined",
            Self::Float => "float",
            Self::Simple { .. } => "simple",
            Self::Unknown => "unknown",
        }
    }

    /// Whether this kind holds other items, and so has children worth descending into.
    pub fn is_container(self) -> bool {
        matches!(
            self,
            Self::Array { .. } | Self::Map { .. } | Self::Tag { .. }
        )
    }
}

/// One item of the document, with its coordinates in both views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// What this item is.
    pub kind: Kind,
    /// Absolute byte range in the CBOR buffer. This is the coordinate a caller cannot compute for
    /// itself, and the one [`crate::cddl::trace`] reports failures against.
    pub cbor: Range<usize>,
    /// Byte range in the rendered EDN.
    pub edn: Range<usize>,
    /// 1-based line of [`Node::edn`] within the rendered EDN, for a caller that scrolls a view.
    ///
    /// Resolved only for the nodes that survive the budget -- see [`Budget::UNBOUNDED`] for why.
    pub line: usize,
    /// The rendered text, truncated to [`Budget::max_text`], for a leaf. `None` for a container,
    /// whose structure *is* its text, and for a redacted value.
    pub text: Option<String>,
    /// Whether this node's value was withheld by [`outline`]'s `redact` argument.
    pub redacted: bool,
    /// The children that survived the budget. For [`Kind::Map`] these alternate key, value, key,
    /// value -- see [`Node::map_entries`]. For [`Kind::Tag`] there is exactly one.
    pub children: Vec<Node>,
    /// Direct children dropped by [`Budget::max_children`] or [`Budget::depth`]. For a map this is
    /// always even, so an entry is never shown with half of itself missing.
    pub elided_children: usize,
    /// Every item below this one that the budget dropped, counting the elided children themselves
    /// and everything beneath them.
    pub elided_descendants: usize,
    /// Items in this subtree before pruning, including this node.
    pub items: usize,
}

impl Node {
    /// The key/value pairs of a [`Kind::Map`], from the alternating [`Node::children`].
    ///
    /// Empty for any other kind. A trailing unpaired child cannot occur -- the decoder rejects an
    /// odd map and the budget elides pairs together -- but is dropped rather than panicked on.
    pub fn map_entries(&self) -> impl Iterator<Item = (&Node, &Node)> {
        let pairs = if matches!(self.kind, Kind::Map { .. }) {
            self.children.as_slice()
        } else {
            &[]
        };
        pairs.chunks_exact(2).map(|pair| (&pair[0], &pair[1]))
    }

    /// The smallest node whose CBOR range fully contains `target`, if any.
    ///
    /// This is how a byte offset from elsewhere -- a [`crate::cddl::trace::Mismatch`], a hex-view
    /// cursor -- becomes a place in the structure.
    pub fn find(&self, target: &Range<usize>) -> Option<&Node> {
        if self.cbor.start > target.start || self.cbor.end < target.end {
            return None;
        }
        Some(
            self.children
                .iter()
                .find_map(|child| child.find(target))
                .unwrap_or(self),
        )
    }

    /// Items in this subtree after pruning, including this node.
    pub fn shown(&self) -> usize {
        1 + self.children.iter().map(Node::shown).sum::<usize>()
    }
}

/// A pruned view of a whole document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outline {
    /// The outermost item, or the focus if [`outline`] was given one.
    pub root: Node,
    /// Length of the CBOR buffer.
    pub cbor_len: usize,
    /// Length of the rendered EDN, so a caller can see what it avoided rendering.
    pub edn_len: usize,
    /// Items in the whole document, whether or not they are under [`Outline::root`].
    pub items: usize,
}

impl Outline {
    /// Items present in [`Outline::root`].
    pub fn shown(&self) -> usize {
        self.root.shown()
    }

    /// Whether anything was left out, either by the budget or by focusing.
    pub fn is_complete(&self) -> bool {
        self.shown() == self.items
    }

    /// Render as an indented text outline, one item per line.
    ///
    /// The format is for a human reading a terminal and for a diff in a test; a caller serialising
    /// to JSON should walk [`Outline::root`] instead of parsing this.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{} bytes CBOR, {} bytes EDN, {} items, {} shown",
            self.cbor_len,
            self.edn_len,
            self.items,
            self.shown()
        );
        render_node(&mut out, &self.root, 0);
        out
    }
}

fn render_node(out: &mut String, node: &Node, indent: usize) {
    let pad = "  ".repeat(indent);
    let _ = write!(out, "{pad}@{} {}", node.cbor.start, node.kind.name());
    match node.kind {
        Kind::Array { len } | Kind::Map { len } => {
            let _ = write!(out, "({len})");
        }
        Kind::Tag { number } => {
            let _ = write!(out, "({number})");
        }
        Kind::Bstr { len } | Kind::Tstr { len } => {
            let _ = write!(out, "[{len}]");
        }
        _ => {}
    }
    if node.redacted {
        let _ = write!(out, " {REDACTED}");
    } else if let Some(text) = &node.text {
        let _ = write!(out, " {text}");
    }
    if node.elided_children > 0 {
        let _ = write!(
            out,
            "  ... {} of {} children elided, {} items",
            node.elided_children,
            node.elided_children + node.children.len(),
            node.elided_descendants
        );
    }
    out.push('\n');
    for child in &node.children {
        render_node(out, child, indent + 1);
    }
}

/// Build a bounded outline of `cbor`.
///
/// `focus`, when given, roots the result at the smallest item containing that CBOR byte range, so a
/// failure offset from [`crate::cddl::trace`] can be inspected directly without walking down from
/// the document. `redact` names integer map labels whose *values* are withheld: pass
/// [`crate::cose::describe::redact_labels`] to keep a private key out of the output. The label set
/// has to come from the caller, because which label is secret depends on what the document is --
/// `-1` is the key `k` on a COSE_Key Symmetric and the public `crv` on an EC2.
///
/// # Errors
///
/// Propagates [`SpanMap::build`], so malformed and indefinite-length CBOR both fail here.
pub fn outline(
    cbor: &[u8],
    budget: &Budget,
    focus: Option<&Range<usize>>,
    redact: &[i64],
) -> Result<Outline> {
    let map = SpanMap::build(cbor)?;
    let mut root = tree(cbor, &map);
    let items = root.items;

    if let Some(found) = focus.and_then(|target| root.find(target)).cloned() {
        root = found;
    }
    if !redact.is_empty() {
        apply_redaction(cbor, &mut root, redact);
    }
    prune(&mut root, budget, 0);
    fill_lines(&mut root, &LineIndex::of(map.edn()));

    Ok(Outline {
        root,
        cbor_len: cbor.len(),
        edn_len: map.edn().len(),
        items,
    })
}

/// Assemble the unpruned tree from a span table.
///
/// One pass with one stack, relying on [`SpanMap::entries`] being post-order: when an entry
/// arrives, every node still on the stack whose range it contains is one of its direct children,
/// because any deeper descendant was already claimed by the child that contains it.
///
/// Those children are the stack's top *n*, contiguously -- post-order puts a container immediately
/// after the last of its children, and anything below them on the stack is an earlier sibling at
/// some outer level, which by definition it does not contain. So the scan walks down from the top
/// and stops at the first node that is not contained. Scanning up from the bottom instead would be
/// quadratic: a leaf contains nothing, so each of the 49,152 elements of
/// `examples/large_uint_array.cbor` would scan the whole stack before concluding it has no
/// children.
fn tree(cbor: &[u8], map: &SpanMap) -> Node {
    let mut stack: Vec<Node> = Vec::new();

    for (cbor_range, edn_range) in map.entries() {
        let mut split = stack.len();
        while split > 0
            && stack[split - 1].cbor.start >= cbor_range.start
            && stack[split - 1].cbor.end <= cbor_range.end
        {
            split -= 1;
        }
        let children: Vec<Node> = stack.split_off(split);
        let items = 1 + children.iter().map(|child| child.items).sum::<usize>();
        let kind = kind_at(cbor, cbor_range.start);

        stack.push(Node {
            kind,
            cbor: cbor_range.clone(),
            edn: edn_range.clone(),
            // Filled by `fill_lines` once pruning has decided which nodes are worth the cost.
            line: 0,
            text: (!kind.is_container()).then(|| map.edn()[edn_range.clone()].to_owned()),
            redacted: false,
            children,
            elided_children: 0,
            elided_descendants: 0,
            items,
        });
    }

    // The table's last entry covers the whole buffer, so exactly one node remains. An empty buffer
    // cannot reach here: `SpanMap::build` rejects it.
    stack.pop().unwrap_or(Node {
        kind: Kind::Unknown,
        cbor: 0..cbor.len(),
        edn: 0..0,
        line: 1,
        text: None,
        redacted: false,
        children: Vec::new(),
        elided_children: 0,
        elided_descendants: 0,
        items: 1,
    })
}

/// Withhold the value of any map entry whose key is an integer in `labels`.
///
/// A generic mechanism with the policy supplied by the caller, so this module needs to know nothing
/// about COSE. The value's children go too: a redacted key that still showed its own `x` and `y`
/// coordinates would be no protection at all.
fn apply_redaction(cbor: &[u8], node: &mut Node, labels: &[i64]) {
    if matches!(node.kind, Kind::Map { .. }) {
        for pair in node.children.chunks_exact_mut(2) {
            let (key, value) = pair.split_at_mut(1);
            if integer_at(cbor, &key[0]).is_some_and(|label| labels.contains(&label)) {
                value[0].redacted = true;
                value[0].text = None;
                value[0].children.clear();
                value[0].elided_children = 0;
                value[0].elided_descendants = 0;
            }
        }
    }
    for child in &mut node.children {
        apply_redaction(cbor, child, labels);
    }
}

/// The signed value of a node, where it is an integer small enough to be a COSE label.
fn integer_at(cbor: &[u8], node: &Node) -> Option<i64> {
    let head = head_at(cbor, node.cbor.start)?;
    let argument = i64::try_from(head.argument).ok()?;
    match head.major {
        0 => Some(argument),
        1 => Some(-1 - argument),
        _ => None,
    }
}

/// Apply the budget in place, recording what was dropped.
fn prune(node: &mut Node, budget: &Budget, depth: usize) {
    if let Some(text) = &mut node.text {
        truncate_text(text, budget.max_text);
    }

    if depth >= budget.depth && !node.children.is_empty() {
        node.elided_children = node.children.len();
        node.elided_descendants = node.items - 1;
        node.children.clear();
        return;
    }

    let mut keep = budget.max_children.min(node.children.len());
    // A map's children alternate key, value; dropping half an entry would render a key with no
    // value and a count that does not add up.
    if matches!(node.kind, Kind::Map { .. }) {
        keep -= keep % 2;
    }
    if keep < node.children.len() {
        let dropped: Vec<Node> = node.children.split_off(keep);
        node.elided_children = dropped.len();
        node.elided_descendants = dropped.iter().map(|child| child.items).sum();
    }

    for child in &mut node.children {
        prune(child, budget, depth + 1);
    }
}

/// Byte offsets of the start of every line of some text.
///
/// [`SpanMap::edn_lines`] answers one query by scanning the EDN from the start, which is right for
/// the handful of queries a diagnostics pane makes and wrong here: [`fill_lines`] asks once per
/// surviving node, so a view that survives with thousands of nodes costs
/// *nodes x EDN length*. A caller is allowed to ask for that -- [`Budget::max_children`] applies
/// to each container independently, so `depth = 8` over a four-wide tree keeps 87,381 nodes under
/// any width at all -- and 87,381 scans of a megabyte of EDN is minutes of CPU for an answer that
/// is supposed to be cheap. Built once, queried by binary search.
struct LineIndex {
    /// Offset of the first byte of each line, so index `i` holds line `i + 1`.
    starts: Vec<usize>,
}

impl LineIndex {
    fn of(text: &str) -> Self {
        let mut starts = vec![0usize];
        starts.extend(
            text.bytes()
                .enumerate()
                .filter(|(_, byte)| *byte == b'\n')
                .map(|(at, _)| at + 1),
        );
        Self { starts }
    }

    /// The 1-based line containing `offset`.
    fn line(&self, offset: usize) -> usize {
        // `partition_point` gives the count of starts at or before `offset`, which is the line
        // number directly: line 1 starts at 0, so an offset in line 1 counts exactly one start.
        self.starts.partition_point(|start| *start <= offset).max(1)
    }
}

/// Resolve [`Node::line`] for the nodes that survived the budget.
///
/// After pruning, not during the build: all but a few dozen of the answers for a 49,152-element
/// array would be computed and then discarded.
fn fill_lines(node: &mut Node, index: &LineIndex) {
    node.line = index.line(node.edn.start);
    for child in &mut node.children {
        fill_lines(child, index);
    }
}

/// Truncate `text` to at most `limit` bytes on a character boundary, marking that it was cut.
fn truncate_text(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    const MARK: &str = "...";
    let room = limit.saturating_sub(MARK.len());
    let mut cut = room.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str(MARK);
}

/// A CBOR head: its major type and the argument its additional information encodes.
struct Head {
    major: u8,
    /// The additional information nibble, which for major type 7 is the value itself.
    info: u8,
    /// The decoded argument: a value, a length, a count or a tag number depending on `major`.
    argument: u64,
}

/// Read the CBOR head at `at`, or `None` for a reserved or indefinite-length one.
fn head_at(cbor: &[u8], at: usize) -> Option<Head> {
    let first = *cbor.get(at)?;
    let major = first >> 5;
    let info = first & 0x1f;
    let argument = match info {
        0..=23 => u64::from(info),
        24 => u64::from(*cbor.get(at + 1)?),
        25 => u64::from(u16::from_be_bytes(
            cbor.get(at + 1..at + 3)?.try_into().ok()?,
        )),
        26 => u64::from(u32::from_be_bytes(
            cbor.get(at + 1..at + 5)?.try_into().ok()?,
        )),
        27 => u64::from_be_bytes(cbor.get(at + 1..at + 9)?.try_into().ok()?),
        // 28..=30 are reserved and 31 is indefinite-length, which the decoder already rejected.
        _ => return None,
    };
    Some(Head {
        major,
        info,
        argument,
    })
}

/// Classify the item whose head is at `at`.
fn kind_at(cbor: &[u8], at: usize) -> Kind {
    let Some(head) = head_at(cbor, at) else {
        return Kind::Unknown;
    };
    match head.major {
        0 => Kind::Uint,
        1 => Kind::Nint,
        2 => Kind::Bstr { len: head.argument },
        3 => Kind::Tstr { len: head.argument },
        4 => Kind::Array { len: head.argument },
        5 => Kind::Map { len: head.argument },
        6 => Kind::Tag {
            number: head.argument,
        },
        _ => match head.info {
            20 | 21 => Kind::Bool,
            22 => Kind::Null,
            23 => Kind::Undefined,
            25..=27 => Kind::Float,
            _ => Kind::Simple {
                value: head.argument,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared example documents, reached the way `cddl::chain`'s tests reach them.
    const EXAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../examples");

    /// `{1: [2, 3], "k": h'ff'}`
    const NESTED: &[u8] = &[0xa2, 0x01, 0x82, 0x02, 0x03, 0x61, b'k', 0x41, 0xff];

    fn full(cbor: &[u8]) -> Outline {
        outline(cbor, &Budget::UNBOUNDED, None, &[]).expect("outline")
    }

    #[test]
    fn the_tree_recovers_the_nesting_from_the_span_table() {
        let out = full(NESTED);
        assert_eq!(out.root.kind, Kind::Map { len: 2 });
        assert_eq!(out.root.cbor, 0..NESTED.len());
        // Two entries, so four alternating children.
        assert_eq!(out.root.children.len(), 4);
        assert!(out.is_complete());

        let entries: Vec<_> = out.root.map_entries().collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0.kind, Kind::Uint);
        assert_eq!(entries[0].1.kind, Kind::Array { len: 2 });
        assert_eq!(entries[0].1.children.len(), 2);
        assert_eq!(entries[1].0.kind, Kind::Tstr { len: 1 });
        assert_eq!(entries[1].1.kind, Kind::Bstr { len: 1 });
    }

    /// Every item, counted once. The span table has 7 entries for this document and the tree must
    /// not invent or lose any.
    #[test]
    fn every_item_is_counted_exactly_once() {
        let out = full(NESTED);
        assert_eq!(out.items, 7);
        assert_eq!(out.shown(), 7);
    }

    #[test]
    fn a_tag_has_exactly_one_child() {
        // 1(1363896240)
        let out = full(&[0xc1, 0x1a, 0x51, 0x4b, 0x67, 0xb0]);
        assert_eq!(out.root.kind, Kind::Tag { number: 1 });
        assert_eq!(out.root.children.len(), 1);
        assert_eq!(out.root.children[0].kind, Kind::Uint);
    }

    #[test]
    fn major_seven_is_classified_by_simple_value() {
        // [true, null, 1.5]
        let out = full(&[0x83, 0xf5, 0xf6, 0xf9, 0x3e, 0x00]);
        let kinds: Vec<Kind> = out.root.children.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, vec![Kind::Bool, Kind::Null, Kind::Float]);
    }

    #[test]
    fn an_empty_container_has_no_children() {
        let out = full(&[0xa0]);
        assert_eq!(out.root.kind, Kind::Map { len: 0 });
        assert!(out.root.children.is_empty());
        assert_eq!(out.items, 1);
    }

    #[test]
    fn a_scalar_document_is_its_own_root() {
        let out = full(&[0x18, 0x2a]);
        assert_eq!(out.root.kind, Kind::Uint);
        assert_eq!(out.root.text.as_deref(), Some("42"));
        assert_eq!(out.items, 1);
    }

    #[test]
    fn the_depth_limit_elides_and_says_so() {
        let out = outline(
            NESTED,
            &Budget {
                depth: 1,
                ..Budget::UNBOUNDED
            },
            None,
            &[],
        )
        .expect("outline");
        let entries: Vec<_> = out.root.map_entries().collect();
        let array = entries[0].1;
        assert_eq!(array.kind, Kind::Array { len: 2 });
        assert!(array.children.is_empty(), "depth 1 stops below the entries");
        assert_eq!(array.elided_children, 2);
        assert_eq!(array.elided_descendants, 2);
        assert!(!out.is_complete());
        // The declared length still says what the array really holds.
        assert_eq!(out.items - out.shown(), 2);
    }

    #[test]
    fn a_map_never_elides_half_an_entry() {
        // {1: 1, 2: 2, 3: 3} -- six children, so an odd child budget must round down.
        let cbor = &[0xa3, 0x01, 0x01, 0x02, 0x02, 0x03, 0x03];
        let out = outline(
            cbor,
            &Budget {
                max_children: 3,
                ..Budget::UNBOUNDED
            },
            None,
            &[],
        )
        .expect("outline");
        assert_eq!(
            out.root.children.len(),
            2,
            "rounded down to one whole entry"
        );
        assert_eq!(out.root.elided_children, 4);
        assert_eq!(out.root.map_entries().count(), 1);
    }

    #[test]
    fn the_child_limit_counts_what_it_dropped() {
        // An array of six uints, budgeted to two.
        let cbor = &[0x86, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06];
        let out = outline(
            cbor,
            &Budget {
                max_children: 2,
                ..Budget::UNBOUNDED
            },
            None,
            &[],
        )
        .expect("outline");
        assert_eq!(out.root.children.len(), 2);
        assert_eq!(out.root.elided_children, 4);
        assert_eq!(out.root.elided_descendants, 4);
        assert_eq!(out.items, 7);
        assert_eq!(out.shown(), 3);
    }

    #[test]
    fn long_text_is_truncated_on_a_character_boundary() {
        // A tstr of 40 multi-byte characters, so a naive byte cut would split one.
        let text = "é".repeat(40);
        let mut cbor = vec![0x78, u8::try_from(text.len()).expect("fits")];
        cbor.extend_from_slice(text.as_bytes());
        let out = outline(
            &cbor,
            &Budget {
                max_text: 20,
                ..Budget::UNBOUNDED
            },
            None,
            &[],
        )
        .expect("outline");
        let rendered = out.root.text.expect("a tstr renders");
        assert!(rendered.len() <= 20, "{} bytes", rendered.len());
        assert!(rendered.ends_with("..."));
    }

    #[test]
    fn focusing_roots_the_outline_at_an_offset() {
        let out = outline(NESTED, &Budget::UNBOUNDED, Some(&(3..4)), &[]).expect("outline");
        // Byte 3 is the `2` inside the nested array.
        assert_eq!(out.root.kind, Kind::Uint);
        assert_eq!(out.root.cbor, 3..4);
        // `items` still describes the whole document, so the caller can see what it skipped.
        assert_eq!(out.items, 7);
        assert_eq!(out.shown(), 1);
        assert!(!out.is_complete());
    }

    #[test]
    fn a_focus_spanning_an_entry_lands_on_the_container() {
        // Bytes 1..5 are a key and its value together, which no single item owns.
        let out = outline(NESTED, &Budget::UNBOUNDED, Some(&(1..5)), &[]).expect("outline");
        assert_eq!(out.root.kind, Kind::Map { len: 2 });
    }

    #[test]
    fn find_returns_the_innermost_containing_node() {
        let out = full(NESTED);
        let found = out.root.find(&(7..9)).expect("the byte string");
        assert_eq!(found.kind, Kind::Bstr { len: 1 });
        assert!(out.root.find(&(0..100)).is_none(), "outside the document");
    }

    #[test]
    fn redaction_withholds_the_value_and_its_children() {
        // {-4: [1, 2], 1: 2} -- label -4 is a COSE_Key private scalar.
        let cbor = &[0xa2, 0x23, 0x82, 0x01, 0x02, 0x01, 0x02];
        let out = outline(cbor, &Budget::UNBOUNDED, None, &[-4]).expect("outline");
        let entries: Vec<_> = out.root.map_entries().collect();
        assert_eq!(entries.len(), 2);

        let (key, value) = entries[0];
        assert_eq!(integer_at(cbor, key), Some(-4));
        assert!(value.redacted, "the private value must be withheld");
        assert_eq!(value.text, None);
        assert!(
            value.children.is_empty(),
            "its contents must go with it, or redaction protects nothing"
        );

        // The sibling entry is untouched.
        assert!(!entries[1].1.redacted);
        assert_eq!(entries[1].1.text.as_deref(), Some("2"));
    }

    #[test]
    fn redaction_shows_in_the_rendered_outline() {
        let cbor = &[0xa1, 0x23, 0x01];
        let out = outline(cbor, &Budget::UNBOUNDED, None, &[-4]).expect("outline");
        assert!(out.render().contains(REDACTED), "{}", out.render());
    }

    /// The rendered format in full, spelled out, because it is the surface a reader and an
    /// automated caller both see and a silent change to it is a change to an interface.
    #[test]
    fn the_rendered_format_is_exactly_this() {
        let out = full(NESTED);
        assert_eq!(
            out.render(),
            concat!(
                // 41 bytes, not 9: the EDN is indented and one item per line.
                "9 bytes CBOR, 41 bytes EDN, 7 items, 7 shown\n",
                "@0 map(2)\n",
                "  @1 uint 1\n",
                "  @2 array(2)\n",
                "    @3 uint 2\n",
                "    @4 uint 3\n",
                "  @5 tstr[1] \"k\"\n",
                "  @7 bstr[1] h'ff'\n",
            )
        );
    }

    #[test]
    fn the_render_reports_the_whole_document_size() {
        let out = outline(
            NESTED,
            &Budget {
                depth: 0,
                ..Budget::UNBOUNDED
            },
            None,
            &[],
        )
        .expect("outline");
        let text = out.render();
        assert!(text.contains("9 bytes CBOR"), "{text}");
        assert!(text.contains("7 items, 1 shown"), "{text}");
        assert!(text.contains("children elided"), "{text}");
    }

    /// The reason this module exists: a document whose EDN is two orders of magnitude larger than
    /// its CBOR must still produce a small answer.
    #[test]
    fn a_large_array_stays_bounded() {
        // 2000 two-byte uints: ~4 KB of CBOR, and far more EDN once one-per-line.
        let mut cbor = vec![0x99, 0x07, 0xd0];
        for _ in 0..2000 {
            cbor.extend_from_slice(&[0x18, 0x2a]);
        }
        let out = outline(&cbor, &Budget::default(), None, &[]).expect("outline");
        assert_eq!(out.root.kind, Kind::Array { len: 2000 });
        assert_eq!(out.items, 2001);
        assert_eq!(out.root.children.len(), 32);
        assert_eq!(out.root.elided_children, 1968);
        assert_eq!(out.root.elided_descendants, 1968);

        let rendered = out.render();
        assert!(rendered.len() < 2000, "{} bytes of outline", rendered.len());
        assert!(out.edn_len > 10_000, "the EDN really is large");
    }

    /// The measurement that motivated the module, against the real file: 196 KB of CBOR renders to
    /// 382 KB of EDN through [`crate::convert::cbor_to_edn`] and 579 KB through [`SpanMap`] --
    /// roughly 95,000 and 145,000 tokens -- and the default budget must answer in under 2 KB while
    /// saying how much it left out.
    #[test]
    fn the_large_example_answers_within_two_kilobytes() {
        let cbor = std::fs::read(format!("{EXAMPLES}/large_uint_array.cbor")).expect("read");
        let out = outline(&cbor, &Budget::default(), None, &[]).expect("outline");

        assert!(out.edn_len > 300_000, "{} bytes of EDN", out.edn_len);
        let rendered = out.render();
        assert!(rendered.len() < 2048, "{} bytes of outline", rendered.len());

        assert!(!out.is_complete());
        assert_eq!(out.root.children.len(), Budget::default().max_children);
        assert_eq!(
            out.root.elided_children + out.root.children.len(),
            out.items - 1,
            "every item is either shown or counted as elided"
        );
        assert!(rendered.contains("children elided"), "{rendered}");
    }

    /// [`LineIndex`] replaced a per-node scan, so it has to give the same numbers the one sanctioned
    /// conversion gives -- `tps_cddl::ast::offset_to_line_col`, per this crate's `CLAUDE.md`.
    /// Checked at every boundary that can differ: offset 0, a newline byte itself, the byte after
    /// one, the last byte, and one past the end.
    #[test]
    fn the_line_index_agrees_with_the_sanctioned_conversion() {
        for text in ["", "abc", "ab\ncd", "\n", "a\n\nb\n", "x\ny\nz"] {
            let index = LineIndex::of(text);
            for offset in 0..=text.len() {
                assert_eq!(
                    index.line(offset),
                    tps_cddl::ast::offset_to_line_col(text, offset).0,
                    "{text:?} at {offset}"
                );
            }
        }
    }

    /// Every node's line must be the line its EDN span starts on, over a document big enough that
    /// the old per-node scan was the dominant cost of the call.
    #[test]
    fn every_nodes_line_is_the_line_its_edn_starts_on() {
        let cbor = std::fs::read(format!("{EXAMPLES}/large_uint_array.cbor")).expect("read");
        let budget = Budget {
            depth: 4,
            max_children: 64,
            ..Budget::default()
        };
        let out = outline(&cbor, &budget, None, &[]).expect("outline");
        // The same text `outline` indexed, so the comparison is exact rather than approximate:
        // `SpanMap`'s render is not byte-identical to `cbor_to_edn`'s and its lines do not align.
        let map = SpanMap::build(&cbor).expect("spans");

        fn check(node: &Node, edn: &str) {
            assert_eq!(
                node.line,
                tps_cddl::ast::offset_to_line_col(edn, node.edn.start).0,
                "EDN offset {}",
                node.edn.start
            );
            for child in &node.children {
                check(child, edn);
            }
        }
        check(&out.root, map.edn());
    }

    /// `outline` must not perturb the EDN, which both frontends render and whose byte-for-byte
    /// identity with [`crate::convert::cbor_to_edn`] is the gate in [`crate::spans`].
    #[test]
    fn the_reported_edn_length_matches_the_plain_conversion() {
        let cbor = std::fs::read(format!("{EXAMPLES}/flat_tee_claims_signed.cbor")).expect("read");
        let out = outline(&cbor, &Budget::default(), None, &[]).expect("outline");
        let edn = crate::convert::cbor_to_edn(&cbor).expect("convert");
        assert_eq!(out.edn_len, edn.len());
        assert_eq!(out.cbor_len, cbor.len());
    }

    /// A COSE_Sign1 is a four-element array, and the outline must show it as one without knowing
    /// anything about COSE. This example is untagged -- RFC 9052 §2 makes the tag optional when the
    /// type is known from context -- which is itself worth pinning: a caller cannot rely on the tag
    /// to tell it what it has, which is why [`crate::cose::sniff`] exists.
    #[test]
    fn a_signed_message_shows_its_cose_shape() {
        let cbor = std::fs::read(format!("{EXAMPLES}/flat_tee_claims_signed.cbor")).expect("read");
        let out = outline(&cbor, &Budget::default(), None, &[]).expect("outline");
        assert_eq!(out.root.kind, Kind::Array { len: 4 }, "COSE_Sign1");
        // protected, unprotected, payload, signature
        assert!(matches!(out.root.children[0].kind, Kind::Bstr { .. }));
        assert!(matches!(out.root.children[1].kind, Kind::Map { .. }));
        assert!(matches!(out.root.children[2].kind, Kind::Bstr { .. }));
        assert!(matches!(out.root.children[3].kind, Kind::Bstr { .. }));
    }

    #[test]
    fn malformed_cbor_fails_rather_than_guessing() {
        assert!(outline(&[0x83, 0x01], &Budget::default(), None, &[]).is_err());
    }

    /// Indefinite-length input is rejected by the decoder before this module sees it. Pinned so
    /// that if `tps_minicbor` ever grows support, this test fails and the module doc gets fixed.
    #[test]
    fn indefinite_length_is_rejected_by_the_decoder() {
        assert!(outline(&[0x9f, 0x01, 0x02, 0xff], &Budget::default(), None, &[]).is_err());
    }
}
