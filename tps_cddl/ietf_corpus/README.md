# IETF CDDL corpus

CDDL extracted from published RFCs and active Internet-Drafts, for use as test
input to `tps_cddl`. **This is third-party content, not source code written for
this repository.** See [Licensing and attribution](#licensing-and-attribution).

The corpus exists because `tps_cddl`'s hand-written fixtures were all written to
provoke a specific construct, which makes them a poor measure of anything. Every
schema here was written by somebody else, for a real protocol, without regard
for what this tool happens to support — so it tests what the hand-written
corpus cannot: our blind spots.

## Current contents

| | |
|---|---|
| Source documents with CDDL | **69** — 55 RFCs, 14 Internet-Drafts |
| Blocks extracted | **662** |
| ↳ author-tagged in XML | 418 |
| ↳ sniffed from untyped XML | 15 |
| ↳ recovered from paginated text | 229 |
| `.cddl` files written | **670** (605 blocks + 65 concatenations) |
| Total size | ~360 KiB of CDDL, ~275 KiB of manifest |

Blocks by classification:

| Tier | Count | Meaning |
|---|---|---|
| `closed` | 262 | Parses and validates with no errors. Usable as a schema on its own. |
| `fragment` | 343 | Parses; every error is an unresolved reference to a rule defined elsewhere in the same document. The normal case — an RFC introduces a schema a few rules at a time. |
| `not-cddl` | 48 | Does not lex or parse. Either a false positive of the text heuristic or a defect; see [`../CORPUS_FINDINGS.md`](../CORPUS_FINDINGS.md), where all 48 are accounted for. |
| `unexpanded-include` | 9 | The source document shipped a literal `{::include ...}` directive. Nothing to extract; a defect in the document. |
| `invalid` | 0 | Parses but fails validation for some other reason. |
| `tool-limit` | 0 | Rejected by one of this tool's depth ceilings rather than by the grammar. **Nothing in the corpus hits them**, which retires a limitation we expected to find. |

Only `closed` and `fragment` blocks are written to disk. The rest exist as
entries in `manifest.json`, because a block that looks like CDDL and will not
parse is a finding, not something to discard quietly.

## Layout

```
ietf_corpus/
  fetch.sh         populates the download cache (the documents it fetches are not committed)
  candidates.txt   every RFC whose text mentions CDDL — the enumeration result
  drafts.txt       the draft revisions that were pinned, with their working group
  manifest.json    provenance and classification for every block
  rfc9052/
    block-01.cddl  one tagged or recovered block, numbered in document order
    ...
    all.cddl       the document's blocks concatenated
  draft-ietf-rats-corim-12/
    ...
```

Block numbering is over *all* blocks in the document, so a gap in the sequence
means a block at that position was not usable. `manifest.json` says which and
why.

`all.cddl` is how a closed schema is recovered from fragments that reference
each other. It is built greedily, in document order, skipping any block that
would redefine a rule already defined — a modern RFC commonly ends with a
"collected CDDL" appendix restating every earlier fragment, and a naive
concatenation would be nothing but redefinitions. 88 blocks are omitted from
concatenations on that basis; each document's `concatenation.skipped_blocks` in
the manifest lists its own. 33 of the 65 concatenations are `closed`, the other 32 `fragment`
(they reference rules defined in *other* documents, typically COSE or CBOR
prelude types).

## Regenerating

```sh
./fetch.sh                                       # ~2200 GETs, 10-20 minutes
cargo run -p tps_cddl --example extract_corpus   # ~6 seconds
```

`fetch.sh` writes downloaded documents to `tps_cddl/cddl/`, which is gitignored,
and copies `candidates.txt` and `drafts.txt` here. It skips anything already
cached, so a re-run is cheap. `--force` refetches. `./fetch.sh rfcs` and
`./fetch.sh drafts` run the phases separately.

Naming a document restricts the extractor to it and switches off writing, which
is how a single document is examined without disturbing the committed corpus:

```sh
cargo run -p tps_cddl --example extract_corpus -- rfc9528
```

Regeneration must be a no-op diff. If it is not, either a source document
changed, a draft revision moved, or the parser's behaviour changed — all three
are things a reviewer should see rather than have folded into an unrelated
commit.

## How documents are found, and the one thing that cannot be automated

Enumeration is a case-insensitive text search for "CDDL" across every RFC from
7900 to the latest. That is complete by construction and catches documents that
predate RFC 8610 and cited the draft instead — RFC 8152 says "CDDL" 37 times.
The index's own keyword metadata mentions CDDL in only five entries and is
useless for this. Drafts come from the datatracker's active-document list for
the `cbor`, `rats`, `scitt` and `cose` working groups, with the revision pinned
so the corpus is reproducible even though drafts move.

Both results are committed, so "what was considered" is reviewable without
repeating the sweep. `candidates.txt` holds the **65** RFCs that mention CDDL
and `drafts.txt` the **28** pinned draft revisions. Comparing them against the
manifest: 55 of the 65 RFCs and 14 of the 28 drafts actually contain CDDL. The
ten RFCs that mention it and yield nothing are 8747, 8778, 8949, 8991, 9031,
9200, 9254, 9485, 9782 and 9804 — RFC 8949 is CBOR itself, which cites
CDDL throughout and defines its structures in prose. Those are the enumeration
working correctly, not a gap: a document that discusses CDDL without containing
any is the expected majority case.

Extraction then takes one of two paths. **RFC XML only exists from RFC 8650
onwards**, so the text path is mandatory rather than a fallback. In XML, blocks
are tagged — `<sourcecode type="cddl">`, `<sourcecode type="CDDL">` (RFC 8746)
or `<artwork type="cddl">` (RFC 8710), so the match must be case-insensitive
across both element names. In paginated text there is no such marker, and
indentation does not help: RFC body prose is indented three spaces and RFC
8152's CDDL is indented three spaces. So the text path de-paginates, splits on
blank lines, keeps paragraphs containing a rule-definition line, and lets the
parser decide.

Using our own parser as the classifier is what makes the corpus
self-validating. It also means the one false-positive class the parser *cannot*
remove has to be handled another way: **a simple ABNF alternation is also valid
CDDL.** RFC 8610's own Appendix B contains `assignt = "=" / "/="`, which parses
cleanly as a choice of two text literals. Sections whose headings advertise
another grammar (`ABNF`, `ASN.1`, `YANG`, `JSON Schema`, `Collected … Grammar`)
are therefore skipped outright. That is a heuristic over section titles and
nothing more; if a document hides a foreign grammar under a heading that does
not say so, it will be extracted as CDDL. This is why every block records
*how* it was found — `xml-tagged`, `xml-sniffed` or `text-heuristic` — and why a
consumer that cares should prefer them in that order.

`xml-sniffed` is the untyped-XML path, and it is deliberately the strictest of
the three about what it admits: a block must sit outside a foreign-grammar
section, define a rule, *and* parse and validate, or it is dropped without a
trace. The other two paths record a failure to parse as a `not-cddl` finding;
this one cannot, because `<artwork>` with no `type` is also where a document
puts its ASCII diagrams and its prose placeholders —
`draft-ietf-cbor-serialization-12` has two blocks reading `stuff = ...` and
`my-protocol = ...`, which satisfy the rule-line test and are not CDDL.
Admitting those as findings would bury the real ones. It exists because tagging
is a convention and authors skip it: all three CDDL blocks in that same draft
are bare `<artwork>`, so the document that declares the prelude's
`bigint`/`biguint` unfit for describing bignums was absent from the corpus
entirely.

RFC 8792 line folding is undone where present (both the single- and
double-backslash strategies), because a folded block otherwise fails to lex for
a reason that has nothing to do with its CDDL.

## Licensing and attribution

These files are extracts from IETF documents, reproduced here under the IETF
Trust Legal Provisions (TLP). TLP §4.c and §4.e additionally license **Code
Components** of IETF documents under the Revised BSD License, and *request*
attribution to the IETF and to the source document. `BSD-3-Clause` is on the
allowlist in both this repository's `deny.toml` files, and `tps_cddl/CLAUDE.md`
lists BSD3 as acceptable for this project.

Attribution is in `manifest.json`: every block carries its document slug, title
and the URL it came from.

Two honest qualifications:

1. **Not every block here is a Code Component.** In the XML era a
   `<sourcecode>` element is the marker the TLP relies on, so `xml-tagged`
   blocks are on firm ground. `text-heuristic` blocks generally carry no
   `<CODE BEGINS>` marker, and `xml-sniffed` blocks are by definition untyped
   `<artwork>`, so neither is formally marked as a Code Component; both are
   reproduced as short extracts, attributed to their RFC either way.
2. **No `SPDX-License-Identifier` headers are added to corpus `.cddl` files.**
   They are third-party extracts, not this repository's source, and stamping
   them with our own MIT header would misstate their provenance. `fetch.sh` and
   the extractor *are* ours and carry the usual MIT header.

If you are redistributing this corpus rather than using it as test input, read
the TLP yourself — <https://trustee.ietf.org/documents/trust-legal-provisions/>
— rather than relying on this summary.
