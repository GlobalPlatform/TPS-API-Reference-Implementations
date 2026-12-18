/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Extract CDDL from cached IETF documents into `tps_cddl/ietf_corpus/`.
//!
//! Run `ietf_corpus/fetch.sh` first to populate the cache, then:
//!
//! ```text
//! cargo run -p tps_cddl --example extract_corpus
//! ```
//!
//! # Why this is an example target rather than a `cddl` subcommand
//!
//! Building the corpus is a maintenance task performed by whoever refreshes it,
//! not a feature of the shipped `cddl` binary. As an example it is still
//! compiled and clippy-checked by the ordinary `cargo test` / `cargo clippy`
//! run, so it cannot rot unnoticed, but it adds nothing to the binary and needs
//! no feature gate and no new dependency.
//!
//! # Why our own parser is the classifier
//!
//! There is no reliable way to recognise CDDL by inspection. In the XML era a
//! block is *usually* tagged, but below RFC 8650 there is no XML at all, and in
//! the text era CDDL sits at the same indentation as the surrounding prose
//! (RFC 8152's blocks and RFC 8152's paragraphs are both indented three
//! spaces), so no layout rule separates them. What does separate them is
//! whether `tps_cddl` can parse them.
//!
//! "Usually" is doing work there. `type="cddl"` is a convention and authors
//! skip it: all three CDDL blocks in `draft-ietf-cbor-serialization-12` are
//! bare `<artwork>`, so a document that redefines bignum serialization and
//! declares the CDDL prelude's `bigint`/`biguint` unfit for purpose was absent
//! from the corpus entirely. Untyped blocks are therefore sniffed — see
//! [`sniffed_is_cddl`] — and recorded with a `method` of `xml-sniffed` so a
//! consumer can tell an author's label from our inference.
//!
//! That makes the corpus self-validating, and it turns every block that looks
//! like CDDL but will not parse into a finding: either a defect in this tool or
//! a defect in the source document. Both are worth knowing about, so such
//! blocks are recorded in the manifest rather than quietly discarded.
//!
//! One false-positive class the parser cannot remove: a simple ABNF alternation
//! is also valid CDDL. RFC 8610's own Appendix B contains `assignt = "=" / "/="`,
//! which parses cleanly as a choice of two text literals. Sections whose
//! headings advertise another grammar are therefore skipped outright, and every
//! block records whether it was tagged by the author or recovered heuristically
//! so that a consumer can weigh it accordingly.

use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::panic;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

// Classification lives in a module shared with `tests/ietf_corpus.rs`, which
// re-derives every tier to confirm the committed manifest has not drifted.
// `examples/corpus/` is not auto-discovered as a target, so this needs no
// entry in `Cargo.toml`.
#[path = "corpus/classify.rs"]
mod classify;

use classify::{Method, Tier, classify, panics, silence_panics};

// ─── A located block ─────────────────────────────────────────────────────────

struct Block {
    index: usize,
    method: Method,
    /// 1-based line range in the source actually scanned. For the text path
    /// that is the de-paginated and unfolded text, not the file on disk,
    /// because the page furniture has to go before anything else can be
    /// believed.
    lines: Range<usize>,
    section: Option<String>,
    text: String,
    tier: Tier,
}

// ─── XML extraction ──────────────────────────────────────────────────────────

/// Decode XML character data to the text the author wrote.
///
/// Both forms occur and both must be handled, because CDDL's own syntax uses
/// the characters XML escapes:
///
/// * RFC 9052's 23 blocks contain 13 `&gt;` — every one of them the `=>` of a
///   map entry. `&lt;` and `&amp;` appear wherever generics and `&group`
///   enumerations are used.
/// * `draft-ietf-rats-corim-11` wraps its blocks in `<![CDATA[ ... ]]>`
///   instead, 114 times. Inside CDATA the text is already literal and must not
///   be decoded again, or a schema containing `&amp;` as data would be
///   corrupted.
fn unescape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(start) = rest.find("<![CDATA[") {
        decode_entities(&rest[..start], &mut out);
        let after = &rest[start + "<![CDATA[".len()..];
        match after.find("]]>") {
            // CDATA content is literal: copied through without decoding.
            Some(end) => {
                out.push_str(&after[..end]);
                rest = &after[end + "]]>".len()..];
            }
            // Unterminated CDATA. Take the remainder literally rather than
            // dropping it; a truncated block will fail to parse and be
            // reported, which is better than silently losing it.
            None => {
                out.push_str(after);
                return out;
            }
        }
    }
    decode_entities(rest, &mut out);
    out
}

/// Decode the five predefined XML entities plus numeric references.
fn decode_entities(src: &str, out: &mut String) {
    let mut rest = src;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let Some(semi) = tail[..tail.len().min(12)].find(';') else {
            // A bare `&` that is not an entity. CDDL has no such syntax, but
            // copying it through is the honest thing to do.
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        match entity {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                let decoded = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32);
                match decoded {
                    Some(c) => out.push(c),
                    None => out.push_str(&tail[..=semi]),
                }
            }
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
}

/// Pull the value of `attr` out of a start tag's attribute text.
fn attr_value<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(pos) = rest.find(attr) {
        let after = &rest[pos + attr.len()..];
        // Guard against `type` matching inside another attribute's name or
        // value by requiring the next non-space character to be `=`.
        let trimmed = after.trim_start();
        if let Some(v) = trimmed.strip_prefix('=') {
            let v = v.trim_start();
            let quote = v.chars().next()?;
            if quote == '"' || quote == '\'' {
                let body = &v[1..];
                if let Some(end) = body.find(quote) {
                    return Some(&body[..end]);
                }
            }
        }
        rest = after;
    }
    None
}

/// Extract every CDDL-tagged block from an RFC or draft in v3 XML.
///
/// A tag scan rather than XML parsing, deliberately: no crate in this
/// workspace depends on an XML parser, and adding one for this would be the
/// first such dependency. The scan is sufficient — matching `<sourcecode>` and
/// `<artwork>` case-insensitively reproduces independently measured block
/// counts exactly (RFC 9052 → 23, `draft-ietf-rats-corim-11` → 87).
///
/// Case-insensitivity is not optional: RFC 8746 writes `type="CDDL"` in
/// uppercase, and RFC 8710 uses `<artwork type="cddl">` rather than
/// `<sourcecode>`.
///
/// # Untyped blocks
///
/// `type="cddl"` is a convention and not every author follows it, so a block
/// with no `type` attribute at all is also offered to the sniffer below. A
/// block whose `type` says something else is not: the author has stated what it
/// is, and second-guessing that would read `type="abnf"` as a CDDL candidate
/// precisely where the module docs say the parser cannot tell the difference.
fn extract_xml(src: &str) -> Vec<Block> {
    let lower = src.to_ascii_lowercase();
    let mut blocks = Vec::new();
    let mut section: Option<String> = None;
    let mut cursor = 0usize;

    while cursor < lower.len() {
        let Some(rel) = lower[cursor..].find('<') else {
            break;
        };
        let open = cursor + rel;
        let Some(rel_end) = lower[open..].find('>') else {
            break;
        };
        let close = open + rel_end;
        let tag = &lower[open..=close];

        // Track the most recent `<name>` element, which in v3 XML is a
        // section's title, so each block can record where it came from.
        if tag.starts_with("<name>") {
            if let Some(rel_end) = lower[close..].find("</name>") {
                let title = unescape_xml(&src[close + 1..close + rel_end]);
                let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                if !title.is_empty() {
                    section = Some(title);
                }
            }
        }

        let element = if tag.starts_with("<sourcecode") {
            Some("sourcecode")
        } else if tag.starts_with("<artwork") {
            Some("artwork")
        } else {
            None
        };

        let declared = attr_value(tag, "type");
        let method = match element {
            Some(_) if tag.ends_with("/>") => None,
            Some(_) if declared.is_some_and(|t| t.eq_ignore_ascii_case("cddl")) => {
                Some(Method::XmlTagged)
            }
            Some(_) if declared.is_none() => Some(Method::XmlSniffed),
            _ => None,
        };

        if let (Some(element), Some(method)) = (element, method) {
            let end_tag = format!("</{element}>");
            if let Some(rel_end) = lower[close..].find(&end_tag) {
                let body = &src[close + 1..close + rel_end];
                let raw = unescape_xml(body);
                // Counted on the raw text, not the normalised one: this range
                // names lines in the source document, and `normalise` drops the
                // surrounding blank lines that an XML block almost always has.
                let start_line = src[..open].lines().count().max(1);
                let end_line = start_line + raw.lines().count();
                let text = normalise(&raw);
                // A tagged block is taken on the author's word and tiered in
                // `main`, findings and all. A sniffed one has to earn its place
                // here, because the decision to admit it *is* the tier — see
                // `sniffed_is_cddl`.
                let tier = match method {
                    Method::XmlTagged => Tier::Closed, // replaced in `main`
                    _ => {
                        let tier = sniffed_is_cddl(&text, section.as_deref());
                        match tier {
                            Some(tier) => tier,
                            None => {
                                cursor = close + rel_end + end_tag.len();
                                continue;
                            }
                        }
                    }
                };
                blocks.push(Block {
                    index: blocks.len() + 1,
                    method,
                    lines: start_line..end_line,
                    section: section.clone(),
                    text,
                    tier,
                });
                cursor = close + rel_end + end_tag.len();
                continue;
            }
        }
        cursor = close + 1;
    }
    blocks
}

/// Decide whether an untyped XML block is CDDL, returning its tier if so.
///
/// Three filters, in increasing cost, and each one is load-bearing:
///
/// 1. The section heading must not advertise another grammar. This is the one
///    discrimination the parser cannot make — see [`is_foreign_grammar`] — and
///    the untyped path needs it more than the text path does, because an
///    `<artwork>` is exactly where a document puts its ABNF.
/// 2. Some line must define a rule, by [`is_rule_line`]. This is what the text
///    path uses, and it is cheap enough to run on every untyped block in the
///    cache.
/// 3. The block must *parse and validate* — `Tier::Fragment` or `Tier::Closed`.
///
/// The third filter is where this deliberately differs from the text path. A
/// text-path candidate that fails to parse is recorded as a `not-cddl` finding,
/// because a blank-line-delimited paragraph containing `name = ...` is already
/// a strong signal and a failure is worth triaging. An untyped `<artwork>` is
/// not: it is the element a document uses for ASCII diagrams, example output
/// and protocol sketches, any of which can contain a line that looks like a
/// rule definition. `draft-ietf-cbor-serialization-12`'s own
/// `stuff = ...`/`my-protocol = ...` illustrations are the pattern — prose
/// placeholders, not CDDL. Admitting those as findings would bury the real ones.
///
/// So the cost of the stricter filter is that an untyped block which is CDDL
/// but which this tool misreads stays invisible, and that is accepted: such a
/// block is already findable through the tagged and text paths in every
/// document that labels its CDDL, which is almost all of them.
fn sniffed_is_cddl(text: &str, section: Option<&str>) -> Option<Tier> {
    if section.is_some_and(is_foreign_grammar) {
        return None;
    }
    if !text.lines().any(is_rule_line) {
        return None;
    }
    let tier = classify(text);
    tier.is_usable().then_some(tier)
}

// ─── Text extraction ─────────────────────────────────────────────────────────

/// Strip the page furniture from a paginated RFC.
///
/// This must happen before anything else looks at the text. RFC 8152 has 121
/// form feeds, and each one carries a `[Page N]` footer, the form feed itself,
/// an `RFC NNNN  Title  Date` header and blank lines on both sides. A CDDL
/// block that happens to straddle a page boundary is otherwise silently
/// interleaved with that furniture and will never parse.
fn depaginate(src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Rust has no `\f` escape; U+000C is the form feed that paginates an RFC.
    const FORM_FEED: char = '\u{0c}';
    for (i, page) in src.replace('\r', "").split(FORM_FEED).enumerate() {
        let mut lines: Vec<&str> = page.split('\n').collect();

        if i > 0 {
            while lines.first().is_some_and(|l| l.trim().is_empty()) {
                lines.remove(0);
            }
            if lines.first().is_some_and(|l| is_running_header(l)) {
                lines.remove(0);
            }
        }
        while lines.first().is_some_and(|l| l.trim().is_empty()) && out.is_empty() {
            lines.remove(0);
        }
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        if lines.last().is_some_and(|l| is_running_footer(l)) {
            lines.pop();
        }
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        out.extend(lines.iter().map(|l| l.trim_end().to_string()));
    }
    // Folding is undone at the document level because RFC 8792 mandates a blank
    // line between the header and the body, which means the header always lands
    // in a paragraph of its own and a per-paragraph unfold would never see it.
    unfold_rfc8792(&out)
}

/// `RFC 8152        CBOR Object Signing and Encryption (COSE)      July 2017`
fn is_running_header(line: &str) -> bool {
    line.starts_with("RFC ") || line.starts_with("Internet-Draft")
}

/// `Schaad                       Standards Track                   [Page 38]`
fn is_running_footer(line: &str) -> bool {
    let t = line.trim_end();
    t.ends_with(']') && t.contains("[Page ")
}

/// Whether a column-0 line is a section heading, and if so its text.
///
/// Matches `1.`, `4.6.2.` and `Appendix B.` forms, which is how the text-era
/// RFC format writes them. Used both to record provenance and to skip
/// sections that advertise a grammar other than CDDL.
fn section_heading(line: &str) -> Option<String> {
    if line.starts_with(char::is_whitespace) || line.trim().is_empty() {
        return None;
    }
    let rest = if let Some(r) = line.strip_prefix("Appendix ") {
        r.trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '.')
    } else {
        let digits_dots = line
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .count();
        if digits_dots == 0 || !line[..digits_dots].contains(char::is_numeric) {
            return None;
        }
        &line[digits_dots..]
    };
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let title = rest.trim();
    // The table of contents is a run of headings with dot leaders; excluding
    // them keeps the recorded section names clean.
    if title.is_empty() || title.contains("....") {
        return None;
    }
    Some(line.trim().to_string())
}

/// Whether a section's heading says it contains a grammar that is not CDDL.
///
/// This is the one discrimination the parser cannot make for us. RFC 8610
/// Appendix B is "ABNF Grammar", and several of its productions — `assignt =
/// "=" / "/="` for one — are syntactically valid CDDL. No amount of parsing
/// will reveal that they are ABNF, so the section heading has to.
fn is_foreign_grammar(heading: &str) -> bool {
    let h = heading.to_ascii_lowercase();
    h.contains("abnf")
        || h.contains("asn.1")
        || h.contains("yang")
        || h.contains("json schema")
        || (h.contains("collected") && h.contains("grammar"))
}

/// Whether a line defines a CDDL rule: `name = ...`, `name /= ...`,
/// `name //= ...`, optionally with generic parameters.
///
/// The name charset is RFC 8610's: a leading letter, `@`, `_` or `$`, then
/// those plus digits, `.` and `-`.
fn is_rule_line(line: &str) -> bool {
    let s = line.trim_start();
    let mut chars = s.char_indices();
    let Some((_, first)) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || matches!(first, '@' | '_' | '$')) {
        return false;
    }
    let mut end = first.len_utf8();
    for (i, c) in chars {
        if c.is_ascii_alphanumeric() || matches!(c, '@' | '_' | '$' | '.' | '-') {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    let mut rest = &s[end..];

    // An optional generic parameter list, `name<a, b> = ...`.
    if let Some(open) = rest.strip_prefix('<') {
        match open.find('>') {
            Some(close) => rest = &open[close + 1..],
            None => return false,
        }
    }
    rest = rest.trim_start();

    // `=`, `/=` or `//=`, and not `=>` or `==`.
    let after = if let Some(a) = rest.strip_prefix("//=") {
        a
    } else if let Some(a) = rest.strip_prefix("/=") {
        a
    } else if let Some(a) = rest.strip_prefix('=') {
        if a.starts_with('>') || a.starts_with('=') {
            return false;
        }
        a
    } else {
        return false;
    };
    after.is_empty() || after.starts_with(char::is_whitespace)
}

/// Recover CDDL blocks from a de-paginated text RFC.
///
/// Three detectors were tried against real documents; the first two are dead
/// ends and are recorded here so they are not tried again:
///
/// * Indentation deeper than the body text finds nothing. RFC body prose is
///   indented three spaces and RFC 8152's CDDL is indented three spaces, so
///   requiring a deeper indent found one block in RFC 8152 and it was a false
///   positive.
/// * Any indentation matches everything, because the whole body is indented.
///   Maximal indented runs are whole 70-line prose sections.
/// * Blank-line-delimited paragraphs containing a rule-definition line works.
///   RFC 8152 yields 38 candidates from 1003 paragraphs, of which about 32 are
///   real; the rest are prose pseudo-code such as
///   `signature = Sign(message content, key)`, which cannot parse. RFC 8949
///   yields 3 candidates and no CDDL, which is correct — it has none.
fn extract_text(lines: &[String]) -> Vec<Block> {
    let mut paragraphs: Vec<(usize, Vec<String>)> = Vec::new();
    let mut section_of: Vec<Option<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut section: Option<String> = None;
    let mut in_foreign = false;
    let mut in_code_marker = false;

    for (n, line) in lines.iter().enumerate() {
        if let Some(h) = section_heading(line) {
            in_foreign = is_foreign_grammar(&h);
            section = Some(h);
        }
        // `<CODE BEGINS>` / `<CODE ENDS>` mark a Code Component explicitly, and
        // the content between them is one unit regardless of blank lines.
        if line.contains("<CODE BEGINS>") {
            in_code_marker = true;
            continue;
        }
        if line.contains("<CODE ENDS>") {
            in_code_marker = false;
            if !current.is_empty() {
                paragraphs.push((start, std::mem::take(&mut current)));
                section_of.push(section.clone());
            }
            continue;
        }

        if in_foreign {
            current.clear();
            continue;
        }

        if line.trim().is_empty() && !in_code_marker {
            if !current.is_empty() {
                paragraphs.push((start, std::mem::take(&mut current)));
                section_of.push(section.clone());
            }
        } else {
            if current.is_empty() {
                start = n + 1;
            }
            current.push(line.clone());
        }
    }
    if !current.is_empty() {
        paragraphs.push((start, current));
        section_of.push(section.clone());
    }

    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < paragraphs.len() {
        let (start, para) = &paragraphs[i];
        if !para.iter().any(|l| is_rule_line(l)) {
            i += 1;
            continue;
        }

        let text = normalise(&para.join("\n"));
        let mut tier = classify(&text);
        let mut text = text;
        let mut end = start + para.len();
        let mut consumed = 1usize;

        // A single CDDL block is sometimes written with a blank line inside it,
        // which splits it across paragraphs. When a candidate does not parse on
        // its own, try absorbing the paragraphs that follow; if that makes it
        // parse, the block really was one unit.
        //
        // Deliberately narrow: only a candidate that failed is extended, so
        // blocks that already parse are never merged into their neighbours and
        // cannot be double-counted.
        if matches!(tier, Tier::NotCddl { .. }) {
            for extra in 1..=3usize {
                let Some((_, next)) = paragraphs.get(i + extra) else {
                    break;
                };
                let merged = normalise(
                    &paragraphs[i..=i + extra]
                        .iter()
                        .map(|(_, p)| p.join("\n"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                let merged_tier = classify(&merged);
                if !matches!(merged_tier, Tier::NotCddl { .. }) {
                    end = paragraphs[i + extra].0 + next.len();
                    text = merged;
                    tier = merged_tier;
                    consumed = extra + 1;
                    break;
                }
            }
        }

        blocks.push(Block {
            index: blocks.len() + 1,
            method: Method::TextHeuristic,
            lines: *start..end,
            section: section_of[i].clone(),
            text,
            tier,
        });
        i += consumed;
    }
    blocks
}

// ─── RFC 8792 line folding ───────────────────────────────────────────────────

/// The 36-character header of the single-backslash strategy (RFC 8792 §7.1.1).
/// It "MAY be surrounded by any number of printable characters", so it is
/// matched as a substring — in RFC 10013 it arrives wrapped in `=` signs.
const FOLD_SINGLE: &str = r"NOTE: '\' line wrapping per RFC 8792";

/// The same for the double-backslash strategy (RFC 8792 §8.1.1), which is used
/// when the content itself has lines ending in a backslash. Tested for first,
/// since neither header is a substring of the other but the distinction decides
/// how the continuation is read.
const FOLD_DOUBLE: &str = r"NOTE: '\\' line wrapping per RFC 8792";

/// Undo RFC 8792 line folding, and remove the headers that announce it.
///
/// Modern RFCs wrap over-long lines in artwork using this convention, and CDDL
/// with deep generics or long control arguments hits it. RFC 10013's eighth
/// block is folded; without this it does not lex, for a reason that has nothing
/// to do with the CDDL and would have been recorded as a false finding.
///
/// Unfolding follows RFC 8792 §7.2.2 and §8.2.2. For the single-backslash
/// strategy a trailing `\` is removed along with the line ending and the
/// following line's leading spaces. For the double-backslash strategy the fold
/// is only taken when the next line's first non-space character is also a `\`,
/// which is what lets that strategy carry content that genuinely ends in a
/// backslash; both backslashes are then removed.
///
/// Lines before the first header are passed through untouched, and a document
/// with no header is returned unchanged. The specification gives no terminator
/// for a folded region, so the mode stays in force until the next header — safe
/// in practice because unfolding only acts on a line ending in `\`, which prose
/// does not do.
fn unfold_rfc8792(lines: &[String]) -> Vec<String> {
    if !lines
        .iter()
        .any(|l| l.contains(FOLD_SINGLE) || l.contains(FOLD_DOUBLE))
    {
        return lines.to_vec();
    }

    let mut out = Vec::with_capacity(lines.len());
    let mut double: Option<bool> = None;
    let mut i = 0usize;

    while i < lines.len() {
        if lines[i].contains(FOLD_DOUBLE) || lines[i].contains(FOLD_SINGLE) {
            double = Some(lines[i].contains(FOLD_DOUBLE));
            i += 1;
            // The second header line is empty, and exists only for readability.
            if lines.get(i).is_some_and(|l| l.trim().is_empty()) {
                i += 1;
            }
            continue;
        }

        let Some(double) = double else {
            out.push(lines[i].clone());
            i += 1;
            continue;
        };

        let mut acc = lines[i].clone();
        // A line may be folded repeatedly, so keep joining until it is whole.
        while acc.ends_with('\\') {
            let Some(next) = lines.get(i + 1) else { break };
            let cont = next.trim_start_matches(' ');
            let cont = if double {
                match cont.strip_prefix('\\') {
                    Some(c) => c,
                    // Trailing `\` with no `\` on the next line is content, not
                    // a fold. That is the whole purpose of this strategy.
                    None => break,
                }
            } else {
                cont
            };
            acc.pop();
            acc.push_str(cont);
            i += 1;
        }
        out.push(acc);
        i += 1;
    }
    out
}

/// Trim trailing whitespace, drop a common leading indent, undo RFC 8792
/// folding, and end with one newline.
///
/// The common-indent removal matters: text-era blocks arrive indented to the
/// RFC body margin, and leaving that in place would make every committed file
/// start three columns in for no reason.
fn normalise(text: &str) -> String {
    let unfolded = unfold_rfc8792(&text.lines().map(str::to_string).collect::<Vec<_>>());
    let lines: Vec<&str> = unfolded.iter().map(|l| l.trim_end()).collect();
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out = String::new();
    for line in &lines {
        if line.trim().is_empty() {
            out.push('\n');
        } else {
            out.push_str(&line[indent..]);
            out.push('\n');
        }
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

// ─── Source documents ────────────────────────────────────────────────────────

struct Document {
    /// `rfc9052`, or `draft-ietf-rats-corim-11`.
    slug: String,
    title: String,
    url: String,
    blocks: Vec<Block>,
}

/// Titles for the RFC series, read out of the cached index.
fn rfc_titles(index: &str) -> BTreeMap<u32, String> {
    let mut titles = BTreeMap::new();
    for entry in index.split("<rfc-entry>").skip(1) {
        let Some(id) = between(entry, "<doc-id>", "</doc-id>") else {
            continue;
        };
        let Some(number) = id.trim().strip_prefix("RFC").and_then(|n| n.parse().ok()) else {
            continue;
        };
        if let Some(title) = between(entry, "<title>", "</title>") {
            let mut out = String::new();
            decode_entities(title.trim(), &mut out);
            titles.insert(number, out);
        }
    }
    titles
}

fn between<'a>(haystack: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = haystack.find(open)? + open.len();
    let end = haystack[start..].find(close)? + start;
    Some(&haystack[start..end])
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cache = crate_dir.join("cddl");
    let out_dir = crate_dir.join("ietf_corpus");

    // Document slugs given on the command line restrict the run to those
    // documents and switch off writing, so that
    //
    //     cargo run -p tps_cddl --example extract_corpus -- rfc9052 rfc8152
    //
    // reports what would be extracted without touching the committed corpus.
    // That is how the extractor is checked against independently measured block
    // counts, and how a single document is examined during triage.
    let only: Vec<String> = std::env::args().skip(1).collect();
    let report_only = !only.is_empty();

    if !report_only && !cache.join("candidates.txt").exists() {
        eprintln!(
            "no cache at {}\nrun ietf_corpus/fetch.sh first",
            cache.display()
        );
        std::process::exit(1);
    }

    silence_panics();

    let index = fs::read_to_string(cache.join("index/rfc-index.xml")).unwrap_or_default();
    let titles = rfc_titles(&index);

    let mut documents = Vec::new();

    // ─── RFCs ───
    //
    // In a restricted run the numbers come from the command line, so a document
    // can be examined before the sweep that would have nominated it has
    // finished.
    let numbers: Vec<u32> = if report_only {
        only.iter()
            .filter_map(|s| s.strip_prefix("rfc").and_then(|n| n.parse().ok()))
            .collect()
    } else {
        fs::read_to_string(cache.join("candidates.txt"))?
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    };

    for number in numbers {
        let xml = cache.join(format!("rfc/rfc{number}.xml"));
        let txt = cache.join(format!("rfc/rfc{number}.txt"));

        let (mut blocks, url) = if xml.exists() {
            let src = fs::read_to_string(&xml)?;
            (
                extract_xml(&src),
                format!("https://www.rfc-editor.org/rfc/rfc{number}.xml"),
            )
        } else {
            let src = fs::read_to_string(&txt)?;
            (
                extract_text(&depaginate(&src)),
                format!("https://www.rfc-editor.org/rfc/rfc{number}.txt"),
            )
        };
        // Tagged XML blocks are tiered after extraction. The text path and the
        // untyped-XML sniffer both have to do it during extraction, because
        // there the tier is what decides the extraction: whether to absorb the
        // next paragraph, and whether the block is CDDL at all.
        for b in &mut blocks {
            if b.method == Method::XmlTagged {
                b.tier = classify(&b.text);
            }
        }
        if blocks.is_empty() && !report_only {
            continue;
        }
        documents.push(Document {
            slug: format!("rfc{number}"),
            title: titles.get(&number).cloned().unwrap_or_default(),
            url,
            blocks,
        });
    }

    // ─── Drafts ───
    if let Ok(drafts) = fs::read_to_string(cache.join("drafts.txt")) {
        for line in drafts.lines() {
            let mut fields = line.split('\t');
            let (Some(name), Some(rev)) = (fields.next(), fields.next()) else {
                continue;
            };
            let slug = format!("{name}-{rev}");
            if report_only && !only.iter().any(|s| s == &slug || s == name) {
                continue;
            }
            let path = cache.join(format!("draft/{slug}.xml"));
            if !path.exists() {
                continue;
            }
            let src = fs::read_to_string(&path)?;
            let mut blocks = extract_xml(&src);
            for b in &mut blocks {
                if b.method == Method::XmlTagged {
                    b.tier = classify(&b.text);
                }
            }
            if blocks.is_empty() && !report_only {
                continue;
            }
            let title = between(&src, "<title", "</title>")
                .and_then(|t| t.split_once('>').map(|(_, v)| v.trim().to_string()))
                .unwrap_or_default();
            documents.push(Document {
                slug: slug.clone(),
                title,
                url: format!("https://www.ietf.org/archive/id/{slug}.xml"),
                blocks,
            });
        }
    }

    let _ = panic::take_hook();

    // ─── Write ───
    //
    // Existing document directories are removed first so that a block which
    // disappears from a source document also disappears from the corpus. The
    // hand-maintained files beside them are left alone. A restricted run skips
    // this entirely: it has only looked at some of the documents, so it is in no
    // position to say what the corpus should contain.
    if !report_only {
        if out_dir.exists() {
            for entry in fs::read_dir(&out_dir)? {
                let p = entry?.path();
                if p.is_dir() {
                    fs::remove_dir_all(&p)?;
                }
            }
        }
        fs::create_dir_all(&out_dir)?;
    }

    let mut manifest_docs = Vec::new();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut written = 0usize;

    for doc in &documents {
        let dir = out_dir.join(&doc.slug);
        let mut entries = Vec::new();
        let mut usable = Vec::new();
        let mut usable_index = Vec::new();
        let mut per_doc: BTreeMap<&str, usize> = BTreeMap::new();

        for b in &doc.blocks {
            *counts.entry(b.tier.as_str()).or_default() += 1;
            *per_doc.entry(b.tier.as_str()).or_default() += 1;
            let file = if b.tier.is_usable() {
                let name = format!("block-{:02}.cddl", b.index);
                if !report_only {
                    fs::create_dir_all(&dir)?;
                    fs::write(dir.join(&name), &b.text)?;
                    written += 1;
                }
                usable.push(b.text.as_str());
                usable_index.push(b.index);
                Some(name)
            } else {
                None
            };
            entries.push(block_json(b, file));
        }

        // The concatenation, in document order. This is how a closed schema is
        // recovered from fragments that reference each other: an RFC introduces
        // its rules a few at a time, and only the whole set resolves.
        //
        // Built greedily, skipping any block that would introduce a rule
        // already defined. A modern RFC commonly ends with a "collected CDDL"
        // appendix restating every earlier fragment — RFC 10013's eighth block
        // does exactly that — and a naive concatenation is then nothing but
        // redefinitions. Greedy accumulation keeps whichever statement of a
        // rule comes first and records what it left out, so the omission is
        // visible rather than being a silent merge of two possibly different
        // texts.
        let mut all = None;
        if !usable.is_empty() {
            let mut joined = String::new();
            let mut taken = 0usize;
            let mut skipped = Vec::new();
            for (n, text) in usable.iter().enumerate() {
                let candidate = if joined.is_empty() {
                    (*text).to_string()
                } else {
                    format!("{joined}\n{text}")
                };
                match classify(&candidate) {
                    Tier::Invalid { .. } | Tier::NotCddl { .. } | Tier::ToolLimit { .. } => {
                        skipped.push(usable_index[n]);
                    }
                    _ => {
                        joined = candidate;
                        taken += 1;
                    }
                }
            }
            let tier = classify(&joined);
            if !report_only {
                fs::create_dir_all(&dir)?;
                fs::write(dir.join("all.cddl"), &joined)?;
                written += 1;
            }
            all = Some(json!({
                "file": "all.cddl",
                "method": Method::Concatenation.as_str(),
                "blocks": taken,
                "skipped_blocks": skipped,
                "tier": tier.as_str(),
                "detail": tier_detail(&tier),
            }));
        }

        if report_only {
            let summary: Vec<String> = per_doc.iter().map(|(t, n)| format!("{t} {n}")).collect();
            let all_tier = all
                .as_ref()
                .and_then(|a| a["tier"].as_str())
                .unwrap_or("none");
            println!(
                "{:28} {:3} blocks  [{}]  all.cddl: {}",
                doc.slug,
                doc.blocks.len(),
                summary.join(", "),
                all_tier,
            );
            // Everything that is not usable is a finding, so a restricted run
            // shows it: that is the whole point of looking at one document.
            for b in &doc.blocks {
                match &b.tier {
                    Tier::NotCddl { stage, message, .. } | Tier::ToolLimit { stage, message } => {
                        println!(
                            "    block-{:02} {} lines {}..{} [{}/{}]: {}",
                            b.index,
                            b.method.as_str(),
                            b.lines.start,
                            b.lines.end,
                            b.tier.as_str(),
                            stage.as_str(),
                            message,
                        );
                        if let Tier::NotCddl {
                            context: Some((line, col, text)),
                            ..
                        } = &b.tier
                        {
                            println!("      {line}:{col} | {text}");
                        }
                    }
                    Tier::Invalid { messages } => {
                        println!("    block-{:02} invalid: {}", b.index, messages.join("; "));
                    }
                    _ => {}
                }
            }
            if let Some(a) = &all
                && a["tier"] == "invalid"
            {
                println!("    all.cddl invalid: {}", a["detail"]["messages"]);
            }
        }

        manifest_docs.push(json!({
            "slug": doc.slug,
            "title": doc.title,
            "url": doc.url,
            "blocks": entries,
            "concatenation": all,
        }));
    }

    if !report_only {
        let manifest = json!({
            "generated_by": "cargo run -p tps_cddl --example extract_corpus",
            "document_count": manifest_docs.len(),
            "files_written": written,
            "tier_counts": counts.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>(),
            "parser_panics": panics(),
            "tiers": {
                "closed": "parses and validates with no errors; usable as a schema",
                "fragment": "parses; every error is an unresolved reference to a rule defined elsewhere",
                "invalid": "parses but fails validation for another reason — triage needed",
                "not-cddl": "does not lex or parse; a false positive of the heuristic, or a defect",
                "unexpanded-include": "the source document shipped an unexpanded `{::include}` directive; nothing to extract",
                "tool-limit": "rejected by one of this tool's depth ceilings, not by the grammar",
            },
            "documents": manifest_docs,
        });
        write_json(&out_dir.join("manifest.json"), &manifest)?;
    }

    println!();
    println!("documents: {}", documents.len());
    if report_only {
        println!("report only; nothing written");
    } else {
        println!("files written: {written}");
    }
    for (tier, n) in &counts {
        println!("  {tier:12} {n}");
    }
    println!("parser panics: {}", panics());
    Ok(())
}

fn tier_detail(tier: &Tier) -> Value {
    match tier {
        Tier::NotCddl {
            stage,
            message,
            span,
            context,
        } => json!({
            "stage": stage.as_str(),
            "message": message,
            "span": [span.start, span.end],
            "line": context.as_ref().map(|c| c.0),
            "column": context.as_ref().map(|c| c.1),
            "context": context.as_ref().map(|c| c.2.as_str()),
        }),
        Tier::ToolLimit { stage, message } => {
            json!({ "stage": stage.as_str(), "message": message })
        }
        Tier::Unexpanded { directives } => json!({ "directives": directives }),
        Tier::Fragment { undefined } => json!({ "undefined": undefined }),
        Tier::Invalid { messages } => json!({ "messages": messages }),
        Tier::Closed => Value::Null,
    }
}

fn block_json(b: &Block, file: Option<String>) -> Value {
    json!({
        "index": b.index,
        "file": file,
        "method": b.method.as_str(),
        "lines": [b.lines.start, b.lines.end],
        "section": b.section,
        "tier": b.tier.as_str(),
        "detail": tier_detail(&b.tier),
    })
}

/// Write pretty JSON with a trailing newline, so the manifest is reviewable in
/// a diff rather than being one long line.
fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    fs::write(path, text)
}
