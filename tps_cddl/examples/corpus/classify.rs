/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Classification of a candidate CDDL block, shared by the corpus extractor and
//! the corpus test.
//!
//! This is a module rather than part of either, because the extractor records a
//! tier in `manifest.json` and `tests/ietf_corpus.rs` re-derives it to check
//! that nothing has drifted. If the two had separate copies of this logic the
//! check would be vacuous.
//!
//! It lives under `examples/corpus/` because Cargo auto-discovers `examples/*.rs`
//! and `examples/*/main.rs` as targets but nothing else, so a module here needs
//! no entry in `Cargo.toml` and does not become an example in its own right.
//! Both users reach it with `#[path]`.
//!
//! # Why our own parser is the classifier
//!
//! There is no reliable way to recognise CDDL by inspection. In the XML era a
//! block is tagged, but below RFC 8650 there is no XML at all, and in the text
//! era CDDL sits at the same indentation as the surrounding prose, so no layout
//! rule separates them. What does separate them is whether `tps_cddl` can parse
//! them.
//!
//! That makes the corpus self-validating, and it turns every block that looks
//! like CDDL but will not parse into a finding: either a defect in this tool or
//! a defect in the source document. Both are worth knowing about, so such
//! blocks are recorded rather than quietly discarded.

#![allow(dead_code)]

use std::cell::Cell;
use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use tps_cddl::{Config, Level, build_cddl, lex, validate_with_config_ex};

// ─── Classification ──────────────────────────────────────────────────────────

/// How a block was located in its source document.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// The author tagged it: `<sourcecode type="cddl">` or `<artwork type="cddl">`.
    XmlTagged,
    /// An XML block the author left untyped, recovered by sniffing it.
    ///
    /// Tagging is a convention, not a requirement, and a document that skips it
    /// is invisible to [`Method::XmlTagged`] no matter how much CDDL it
    /// contains. `draft-ietf-cbor-serialization-12` is the case that prompted
    /// this: all three of its CDDL blocks are bare `<artwork>`, so the document
    /// that redefines how bignums are serialized contributed nothing to the
    /// corpus at all.
    XmlSniffed,
    /// Recovered from paginated text by the paragraph heuristic below.
    TextHeuristic,
    /// The concatenation of a document's blocks, in document order.
    Concatenation,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::XmlTagged => "xml-tagged",
            Method::XmlSniffed => "xml-sniffed",
            Method::TextHeuristic => "text-heuristic",
            Method::Concatenation => "concatenation",
        }
    }
}

/// Which stage rejected a block.
#[derive(Clone, Copy)]
pub enum Stage {
    Lex,
    Parse,
    /// `build_cddl` panicked. Its own doc comment warns that it does this on
    /// malformed-but-grammatical input, so over a thousand blocks it will.
    Panic,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Lex => "lex",
            Stage::Parse => "parse",
            Stage::Panic => "panic",
        }
    }
}

/// The verdict on one block.
pub enum Tier {
    /// Neither lexes nor parses: not CDDL, or CDDL this tool cannot read.
    NotCddl {
        stage: Stage,
        message: String,
        span: Range<usize>,
        /// The offending line, with its 1-based line and column.
        ///
        /// A rejected block is not written out, so without this the manifest
        /// would name a problem that could only be investigated by re-running
        /// the extractor. Carrying the one line that matters makes the manifest
        /// a findings report in its own right, which is what the triage pass
        /// works from.
        context: Option<(usize, usize, String)>,
    },
    /// The source document's own build left an include directive unexpanded,
    /// so the block names CDDL that the published document does not contain.
    ///
    /// `draft-ietf-rats-epoch-markers-08` is the case that prompted this: all
    /// nine of its tagged blocks are a bare `{::include cddl/....cddl}`, in
    /// both the XML and the text rendering on the archive. The CDDL lives in
    /// separate files in the authors' repository and never made it into the
    /// draft. There is nothing to extract and nothing wrong with this tool, so
    /// it is neither a usable block nor a finding against us — it is a defect
    /// in the source document, recorded as such.
    Unexpanded { directives: Vec<String> },
    /// Rejected by one of this tool's own depth ceilings rather than by the
    /// grammar. `lex` caps bracket nesting at 12 and `build_cddl` caps AST
    /// depth at 128; real CDDL may legitimately exceed either. These are
    /// defects in `tps_cddl`, not in the document, and are kept apart so they
    /// cannot be mistaken for invalid input.
    ToolLimit { stage: Stage, message: String },
    /// Parses, but every error is an unresolved reference: a genuine fragment
    /// whose other rules are defined elsewhere in the same document. This is
    /// the common case in an RFC, which introduces a schema a few rules at a
    /// time across several sections.
    Fragment { undefined: Vec<String> },
    /// Parses, but fails validation for some reason other than an unresolved
    /// reference — a duplicate rule, a generic arity mismatch. Worth triaging:
    /// either the document is wrong or we are.
    Invalid { messages: Vec<String> },
    /// Parses and validates with no errors. Directly usable as a schema.
    Closed,
}

impl Tier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Tier::NotCddl { .. } => "not-cddl",
            Tier::Unexpanded { .. } => "unexpanded-include",
            Tier::ToolLimit { .. } => "tool-limit",
            Tier::Fragment { .. } => "fragment",
            Tier::Invalid { .. } => "invalid",
            Tier::Closed => "closed",
        }
    }

    /// Whether the block is written out as a `.cddl` file.
    ///
    /// Only blocks this tool can actually read are written. The rest exist in
    /// the manifest as findings.
    pub fn is_usable(&self) -> bool {
        matches!(self, Tier::Fragment { .. } | Tier::Closed)
    }
}

/// Both depth ceilings phrase themselves this way — `lexer.rs:55` says
/// "bracket/angle-bracket nesting exceeds the maximum supported depth (12)"
/// and `parser.rs:31` says "type/group nesting exceeds the maximum supported
/// depth (128)". Matching the shared tail distinguishes a tool ceiling from a
/// grammar rejection without duplicating either number here.
const DEPTH_CAP_MESSAGE: &str = "nesting exceeds the maximum supported depth";

/// The prefix of the one validator diagnostic that means "defined elsewhere".
///
/// `validator.rs:520` is the only site that emits it, and it already exempts
/// prelude names, generic parameters and `$`-prefixed sockets, so a fragment
/// that relies on any of those does not come through here as an error.
const UNDEFINED_PREFIX: &str = "undefined name `";

/// Count of blocks that panicked the parser, so the suppressed hook cannot
/// hide a regression completely.
static PANICS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Set only while [`classify`] is inside its `catch_unwind`, so the hook
    /// [`silence_panics`] installs suppresses the parser's panics and nothing
    /// else.
    static IN_CLASSIFY: Cell<bool> = const { Cell::new(false) };
}

/// The line containing `offset`, with its 1-based line and column.
///
/// Columns are counted in bytes, matching `ast::offset_to_line_col` and the
/// spans the parser reports, so a column can be compared against the message
/// without a second convention to keep straight.
pub fn line_at(text: &str, offset: usize) -> Option<(usize, usize, String)> {
    let offset = offset.min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    let line = text[..start].matches('\n').count() + 1;
    Some((line, offset - start + 1, text[start..end].to_string()))
}

/// Classify one candidate block.
///
/// Mirrors `tps_cbor_core/src/cddl/validate.rs`'s `guarded` + `check`, ported
/// rather than reused: `tps_cbor_core` depends on `tps_cddl`, so taking it as a
/// dev-dependency would be a dependency cycle and would pull `ring` into
/// `cargo test -p tps_cddl`.
pub fn classify(text: &str) -> Tier {
    // Checked before parsing, because an unexpanded include is a statement
    // about the source document rather than about the text's grammar.
    let directives: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("{::include") && l.ends_with('}'))
        .map(str::to_string)
        .collect();
    if !directives.is_empty()
        && text.lines().all(|l| {
            l.trim().is_empty() || (l.trim().starts_with("{::") && l.trim().ends_with('}'))
        })
    {
        return Tier::Unexpanded { directives };
    }

    IN_CLASSIFY.with(|f| f.set(true));
    let parsed = panic::catch_unwind(AssertUnwindSafe(|| match lex(text) {
        Err(e) => Err((Stage::Lex, e.message(), e.span())),
        Ok(pairs) => match build_cddl(pairs) {
            Err(e) => Err((Stage::Parse, e.message(), e.span())),
            Ok(cddl) => Ok(cddl),
        },
    }));
    // `catch_unwind` has already stopped the unwind, so this runs on both
    // paths and no drop guard is needed.
    IN_CLASSIFY.with(|f| f.set(false));

    let cddl = match parsed {
        Err(_) => {
            PANICS.fetch_add(1, Ordering::Relaxed);
            return Tier::NotCddl {
                stage: Stage::Panic,
                message: "the parser panicked on this input".to_string(),
                span: 0..text.len(),
                context: None,
            };
        }
        Ok(Err((stage, message, span))) => {
            if message.contains(DEPTH_CAP_MESSAGE) {
                return Tier::ToolLimit { stage, message };
            }
            let context = line_at(text, span.start);
            return Tier::NotCddl {
                stage,
                message,
                span,
                context,
            };
        }
        Ok(Ok(cddl)) => cddl,
    };

    // `Config::all()` because RFC CDDL legitimately uses RFC 9165 and RFC 9682
    // syntax, and because with `rfc9165` set the validator accepts control
    // operators it does not know — which is what we want when reading documents
    // that may postdate this tool.
    let (diagnostics, _features) = validate_with_config_ex(&cddl, &Config::all());

    let mut undefined = Vec::new();
    let mut other = Vec::new();
    for d in &diagnostics {
        if d.level != Level::Error {
            continue;
        }
        if let Some(rest) = d.message.strip_prefix(UNDEFINED_PREFIX) {
            // `undefined name `foo`` — take the text up to the closing tick.
            let name = rest.split('`').next().unwrap_or(rest);
            undefined.push(name.to_string());
        } else if d
            .message
            .contains("`.default` is only meaningful in an optional")
        {
            // A local tooling ruling rather than an RFC requirement — the
            // comment at `validator.rs:585` says as much. Real RFC CDDL can
            // trip it, so it does not disqualify a block here.
            continue;
        } else {
            other.push(d.message.clone());
        }
    }

    if !other.is_empty() {
        return Tier::Invalid { messages: other };
    }
    if !undefined.is_empty() {
        undefined.sort();
        undefined.dedup();
        return Tier::Fragment { undefined };
    }
    Tier::Closed
}

/// Suppress panic output from [`classify`]'s guarded parse, and only from
/// there.
///
/// `build_cddl`'s own doc comment warns that it panics on
/// malformed-but-grammatical input, and both callers feed it hundreds of
/// candidate blocks. Without this, a run prints hundreds of backtraces and the
/// result is unreadable. [`panics()`] reports the count afterwards so a surge
/// cannot pass unnoticed.
///
/// The hook is global but the suppression is not: it defers to whatever hook
/// was installed before unless [`IN_CLASSIFY`] is set, which it is only for the
/// duration of the `catch_unwind` below. An unconditional empty hook would also
/// swallow the panic messages of the test harness that calls this — a failing
/// `assert!` in `tests/ietf_corpus.rs` would report only "FAILED" with no
/// reason, because the tests share one process. Installed once, so repeated
/// calls from several tests do not stack hooks.
pub fn silence_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !IN_CLASSIFY.with(Cell::get) {
                previous(info);
            }
        }));
    });
}

/// How many blocks have panicked the parser so far.
pub fn panics() -> usize {
    PANICS.load(Ordering::Relaxed)
}
