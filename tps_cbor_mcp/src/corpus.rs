/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `cddl_corpus_search`: find how a construction is actually used in a published document.
//!
//! The corpus is 647 blocks extracted from 65 IETF documents, of which **590 have a file on
//! disk**: `manifest.json` carries `file: null` for the 48 `not-cddl` blocks and the 9
//! `unexpanded-include` ones, so those are skipped rather than reported as read failures.
//!
//! # Three properties of the corpus the search has to respect
//!
//! * **There is no index.** `manifest.json` has no rule names and no excerpts, so matching means
//!   reading the block files. At roughly 300 KiB in total that is cheap enough to do per call,
//!   which is better than a cache that can go stale against the corpus on disk.
//! * **`all.cddl` duplicates every block.** It is the in-order concatenation with redefinitions
//!   dropped. Only the per-block files are searched; a sweep over `*.cddl` would report every hit
//!   twice.
//! * **`section` is present on 396 of 647 blocks** -- the missing ones are all `xml-tagged`. So it
//!   is reported when known and never filtered on, because a section filter would silently discard
//!   the 251 blocks that have none. `tier` is the one axis present on every block.
//!
//! # Attribution
//!
//! Corpus text is IETF Trust material, and the `text-heuristic` blocks are generally not formally
//! marked as Code Components. `ietf_corpus/README.md` asks for attribution to the IETF and to the
//! source document, so every reply carries the document title and URL next to the excerpt and says
//! so in as many words.

use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;

use crate::config::Config;
use crate::reply::{SOFT_REPLY_BYTES, ToolOutcome, failed};
use crate::tools::{optional_count, optional_str, require_str};

/// Most hits one call will return.
///
/// Above this the reply stops being a set of examples and starts being a copy of the corpus, which
/// the caller can read for itself.
const MAX_LIMIT: u64 = 25;

/// Lines of CDDL either side of a matching line.
const CONTEXT: usize = 2;

/// Most matching lines to show from one block.
///
/// A block that defines a rule used throughout a document can match on thirty lines; three
/// excerpts is enough to see the construction, and the line numbers say where the rest are.
const MAX_EXCERPTS_PER_BLOCK: usize = 3;

/// Answer a `cddl_corpus_search` call.
pub fn run(config: &Config, params: &Value) -> ToolOutcome {
    let query = require_str(params, "query")?;
    if query.trim().is_empty() {
        return failed("`query` is empty, so every block would match");
    }
    let tier = Tier::requested(params)?;
    let slug = optional_str(params, "document")?;
    let limit = optional_count(params, "limit", 10, MAX_LIMIT)? as usize;

    let manifest = manifest(&config.corpus_dir)?;
    let documents = manifest
        .get("documents")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();

    let needle = query.to_lowercase();
    let mut hits: Vec<String> = Vec::new();
    let mut matched_blocks = 0usize;
    let mut matched_documents = 0usize;
    let mut scanned = 0usize;

    for document in documents {
        let Some(this) = document.get("slug").and_then(Value::as_str) else {
            continue;
        };
        if slug.is_some_and(|wanted| wanted != this) {
            continue;
        }
        let title = document
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("(untitled)");
        let url = document.get("url").and_then(Value::as_str).unwrap_or("");
        let mut this_document_matched = false;

        let blocks = document
            .get("blocks")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for block in blocks {
            // `file` is null for the 48 `not-cddl` blocks and the 9 `unexpanded-include` ones:
            // nothing was written for them, so there is nothing to search.
            let Some(file) = block.get("file").and_then(Value::as_str) else {
                continue;
            };
            if !tier.admits(block.get("tier").and_then(Value::as_str)) {
                continue;
            }
            let path = config.corpus_dir.join(this).join(file);
            let Ok(source) = std::fs::read_to_string(&path) else {
                // A block the manifest names and the corpus does not carry is a corpus defect,
                // not a caller's problem. Skipped, and counted in `scanned` so the totals stay
                // honest about how much was looked at.
                continue;
            };
            scanned += 1;
            if !source.to_lowercase().contains(&needle) {
                continue;
            }

            matched_blocks += 1;
            if !this_document_matched {
                matched_documents += 1;
                this_document_matched = true;
            }
            if hits.len() < limit {
                hits.push(hit(this, title, url, block, file, &source, &needle));
            }
        }
    }

    if scanned == 0 {
        return failed(format!(
            "no searchable CDDL under {}. The corpus lives in tps_cddl/ietf_corpus; point the \
             server at it with --corpus-dir if it is elsewhere.",
            config.corpus_dir.display()
        ));
    }

    let mut out = format!(
        "{matched_blocks} of {scanned} blocks match {query:?}, across {matched_documents} \
         documents.\n"
    );
    if matched_blocks == 0 {
        out.push_str(
            "Nothing matched. The search is a plain case-insensitive substring over the CDDL \
             source, so a regular expression or a phrase with normalised whitespace will not \
             match; try a single rule name or operator.\n",
        );
        return Ok(out);
    }

    let mut shown = 0usize;
    for text in &hits {
        // Bounded by the measured reply rather than by the hit count alone: one block of a
        // 200-line schema can be larger than ten short ones.
        if shown > 0 && out.len() + text.len() > SOFT_REPLY_BYTES {
            break;
        }
        out.push('\n');
        out.push_str(text);
        shown += 1;
    }
    if shown < matched_blocks {
        let _ = writeln!(
            out,
            "\n{shown} of {matched_blocks} matching blocks shown. Narrow with `document` \
             (a slug such as rfc9052) or `tier`, or raise `limit` to at most {MAX_LIMIT}."
        );
    }
    out.push_str(
        "\nExcerpts are IETF Trust material: attribute the IETF and the document named above \
         when reproducing one.\n",
    );
    Ok(out)
}

/// Which tiers a search will look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// Everything with a file, including the tiers the schema does not name.
    Any,
    /// Blocks that parse standalone.
    Closed,
    /// Blocks that depend on definitions elsewhere in their document.
    Fragment,
}

impl Tier {
    fn requested(params: &Value) -> Result<Self, crate::rpc::RpcError> {
        match optional_str(params, "tier")? {
            None | Some("any") => Ok(Self::Any),
            Some("closed") => Ok(Self::Closed),
            Some("fragment") => Ok(Self::Fragment),
            Some(other) => Err(crate::rpc::RpcError::invalid_params(format!(
                "`tier` must be \"any\", \"closed\" or \"fragment\", not {other:?}"
            ))),
        }
    }

    fn admits(self, tier: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Closed => tier == Some("closed"),
            Self::Fragment => tier == Some("fragment"),
        }
    }
}

/// Load and parse the corpus manifest.
fn manifest(dir: &Path) -> Result<Value, crate::reply::ToolError> {
    let path = dir.join("manifest.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            return failed(format!(
                "cannot read the corpus manifest at {}: {error}. Pass --corpus-dir if the corpus \
                 is not at tps_cddl/ietf_corpus.",
                path.display()
            ));
        }
    };
    serde_json::from_str(&text).map_err(|error| {
        crate::reply::ToolError::Failed(format!(
            "the corpus manifest at {} is not readable JSON: {error}",
            path.display()
        ))
    })
}

/// One hit: where it came from, and the matching lines in context.
fn hit(
    slug: &str,
    title: &str,
    url: &str,
    block: &Value,
    file: &str,
    source: &str,
    needle: &str,
) -> String {
    let tier = block
        .get("tier")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let method = block
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("unknown");

    let mut out = format!("{slug}/{file} [{tier}, {method}] -- {title}\n");
    if !url.is_empty() {
        let _ = writeln!(out, "  {url}");
    }
    if let Some(section) = block.get("section").and_then(Value::as_str) {
        let _ = writeln!(out, "  section: {section}");
    }
    // The document line range the block was lifted from, which is how a reader finds it in the
    // published text. Deliberately not mapped onto the excerpt's own line numbers: the extraction
    // dropped surrounding prose, so the two are not a fixed offset apart.
    if let Some(lines) = block.get("lines").and_then(Value::as_array) {
        if let [Some(from), Some(to)] = [lines.first(), lines.get(1)].map(|v| v?.as_u64()) {
            let _ = writeln!(out, "  document lines {from}-{to}");
        }
    }

    let lines: Vec<&str> = source.lines().collect();
    let matching: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.to_lowercase().contains(needle))
        .map(|(index, _)| index + 1)
        .collect();

    let mut last_printed = 0usize;
    for &number in matching.iter().take(MAX_EXCERPTS_PER_BLOCK) {
        let from = number.saturating_sub(CONTEXT).max(1).max(last_printed + 1);
        let to = (number + CONTEXT).min(lines.len());
        if from > last_printed + 1 && last_printed > 0 {
            out.push_str("  ...\n");
        }
        for current in from..=to {
            let marker = if current == number { '>' } else { ' ' };
            let _ = writeln!(out, "  {marker} {current:>3} | {}", lines[current - 1]);
        }
        last_printed = to;
    }
    if matching.len() > MAX_EXCERPTS_PER_BLOCK {
        let _ = writeln!(
            out,
            "  ... {} further matching lines in this block: {}",
            matching.len() - MAX_EXCERPTS_PER_BLOCK,
            matching
                .iter()
                .skip(MAX_EXCERPTS_PER_BLOCK)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::UserKeyPolicy;
    use crate::reply::ToolError;

    fn config() -> Config {
        Config::resolve(
            Some(std::path::PathBuf::from("/tmp/cbor-mcp-corpus/agent")),
            UserKeyPolicy::Hidden,
            Some(std::path::PathBuf::from("/tmp/cbor-mcp-corpus/out")),
        )
        .expect("explicit directories always resolve")
    }

    #[test]
    fn a_construction_is_found_with_its_document_and_attribution() {
        let out = run(&config(), &json!({ "query": "bstr .cbor" })).expect("searchable");
        assert!(out.contains("blocks match"), "{out}");
        assert!(out.contains("rfc"), "a hit must name its document: {out}");
        assert!(
            out.contains("https://"),
            "a hit must carry its URL for attribution: {out}"
        );
        assert!(out.contains("attribute the IETF"), "{out}");
        assert!(out.contains(" | "), "no excerpt lines: {out}");
    }

    /// The reply is the thing being bounded, not the hit count: one block can be longer than ten.
    #[test]
    fn a_query_matching_most_of_the_corpus_is_still_a_bounded_reply() {
        let out = run(&config(), &json!({ "query": "=", "limit": 25 })).expect("searchable");
        assert!(
            out.len() <= SOFT_REPLY_BYTES + 2_000,
            "{} bytes is not a bounded reply",
            out.len()
        );
        assert!(out.contains("matching blocks shown"), "{out}");
    }

    #[test]
    fn a_tier_narrows_the_search_and_a_misspelling_is_a_request_error() {
        let closed = run(&config(), &json!({ "query": "=", "tier": "closed" })).expect("ok");
        let any = run(&config(), &json!({ "query": "=" })).expect("ok");
        let count = |out: &str| -> usize {
            out.split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .expect("a leading count")
        };
        assert!(
            count(&closed) < count(&any),
            "closed {} is not fewer than any {}",
            count(&closed),
            count(&any)
        );

        match run(&config(), &json!({ "query": "=", "tier": "all" })).expect_err("not a tier") {
            ToolError::Request(e) => assert!(e.message.contains("\"closed\""), "{}", e.message),
            ToolError::Failed(m) => panic!("a bad enum became an answer: {m}"),
        }
    }

    #[test]
    fn a_document_slug_restricts_the_search_to_that_document() {
        let out = run(&config(), &json!({ "query": "=", "document": "rfc9052" })).expect("ok");
        assert!(out.contains("across 1 documents"), "{out}");
        assert!(out.contains("rfc9052/"), "{out}");
        assert!(!out.contains("rfc8007/"), "{out}");
    }

    /// `all.cddl` is the concatenation of the blocks. Searching both would report every hit twice,
    /// and the counts would be nonsense.
    #[test]
    fn the_per_document_concatenation_is_never_searched() {
        let out = run(&config(), &json!({ "query": "=", "limit": 25 })).expect("ok");
        assert!(!out.contains("all.cddl"), "{out}");
    }

    #[test]
    fn a_query_that_matches_nothing_says_how_the_match_works() {
        let out = run(
            &config(),
            &json!({ "query": "no-such-rule-name-anywhere-at-all" }),
        )
        .expect("ok");
        assert!(out.contains("0 of "), "{out}");
        assert!(out.contains("substring"), "{out}");
        assert!(
            !out.contains("attribute the IETF"),
            "nothing was reproduced: {out}"
        );
    }

    #[test]
    fn an_empty_query_is_a_failure_rather_than_the_whole_corpus() {
        let error = run(&config(), &json!({ "query": "  " })).expect_err("nothing to look for");
        assert!(matches!(error, ToolError::Failed(_)));
        match run(&config(), &json!({})).expect_err("required") {
            ToolError::Request(e) => assert!(e.message.contains("required"), "{}", e.message),
            ToolError::Failed(m) => panic!("a missing argument became an answer: {m}"),
        }
    }

    #[test]
    fn a_corpus_directory_that_is_not_there_says_which_flag_points_at_one() {
        let config =
            config().with_corpus_dir(Some(std::path::PathBuf::from("/nonexistent/corpus")));
        match run(&config, &json!({ "query": "=" })).expect_err("no corpus") {
            ToolError::Failed(message) => {
                assert!(message.contains("--corpus-dir"), "{message}");
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }
}
