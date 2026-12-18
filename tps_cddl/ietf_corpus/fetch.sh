#!/usr/bin/env bash
#
# Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
# SPDX-License-Identifier: MIT
#
# Populate the local cache of IETF source documents from which the CDDL corpus
# is extracted. Downloads only; all parsing and extraction is done afterwards by
#
#     cargo run -p tps_cddl --example extract_corpus
#
# The documents this script fetches are not committed. The cache lives in
# `tps_cddl/cddl/`, which is already listed in the repository's root
# `.gitignore`. The two enumeration results — `candidates.txt` and `drafts.txt`
# — are the exception and are copied into this directory; see `CORPUS` below.
#
# Why curl in a shell script rather than a Rust HTTP client: no crate in this
# workspace currently depends on an HTTP stack, and adding one (ureq + rustls +
# ring, say) would be the first such dependency and would need review against
# both `deny.toml` allowlists. The fetch is a handful of GETs against two hosts;
# it does not justify that.
#
# Usage:
#   ./fetch.sh              # all phases, skipping anything already cached
#   ./fetch.sh --force      # refetch everything
#   ./fetch.sh rfcs         # phases A-C only (published RFCs)
#   ./fetch.sh drafts       # phase D only (active Internet-Drafts)
#
set -euo pipefail

CRATE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CACHE="$CRATE_DIR/cddl"

# The two enumeration results — which RFCs mention CDDL, and which draft
# revisions were pinned — are copied out of the cache into the corpus directory
# and committed. Everything else the cache holds is a downloaded document and
# stays out of the repository. Without these two lists, "what was considered"
# would be a property of whoever last ran this script rather than a reviewable
# artifact, and reconstructing it would mean repeating the 2200-GET sweep.
CORPUS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The CDDL draft work began in 2014 and the earliest RFC to use CDDL is RFC 8152
# (July 2017). Starting at 7900 (June 2016) leaves a wide margin without
# sweeping the whole series. Lower it if an earlier document ever turns up.
#
# The two bounds and the delay are overridable from the environment so that a
# change to this script can be exercised over a narrow range before being let
# loose on 2200 requests.
FIRST_RFC="${FIRST_RFC:-7900}"

# The RFC XML archive only goes back to RFC 8650; below that there is no XML at
# all and the text path is the only option.
FIRST_XML_RFC="${FIRST_XML_RFC:-8650}"

# Set to cap the sweep below the latest published RFC, for testing.
LAST_RFC_OVERRIDE="${LAST_RFC_OVERRIDE:-}"

# Working groups whose active drafts are in scope. These are the groups this
# repository targets, and between them they hold the largest modern CDDL.
DRAFT_GROUPS=(cbor rats scitt cose)

UA="tps_cddl-corpus-builder/0.10 (+https://github.com/qualcomm/TPS-API-Reference-Implementations; CDDL corpus for conformance testing)"

# Politeness delay between requests, in seconds. The RFC editor and the
# datatracker are volunteer-funded infrastructure; a full sweep is ~2200 GETs
# and there is no hurry.
DELAY="${DELAY:-0.2}"

FORCE=0
PHASES="all"
for arg in "$@"; do
    case "$arg" in
        --force) FORCE=1 ;;
        rfcs|drafts|all) PHASES="$arg" ;;
        *) echo "unknown argument: $arg" >&2; exit 2 ;;
    esac
done

mkdir -p "$CACHE/index" "$CACHE/rfc" "$CACHE/draft"

# ─── fetch <url> <destination> ───────────────────────────────────────────────
#
# Returns 0 if the file is present afterwards, 1 if the fetch failed. A 404 is
# an ordinary outcome, not an error: unissued RFC numbers exist in the range,
# and only ~1400 RFCs have XML. Partial downloads are written to a temporary
# file and moved into place only on success, so an interrupted run leaves no
# truncated file to be mistaken for a cached one.
fetch() {
    local url="$1" dest="$2"
    if [[ $FORCE -eq 0 && -s "$dest" ]]; then
        return 0
    fi
    local tmp="$dest.part"
    if curl -sSfL --compressed -A "$UA" --max-time 120 -o "$tmp" "$url" 2>/dev/null; then
        mv -f "$tmp" "$dest"
        sleep "$DELAY"
        return 0
    fi
    rm -f "$tmp"
    sleep "$DELAY"
    return 1
}

# ─── Phase A: the index, to learn how far the series now runs ────────────────

phase_a_index() {
    echo "== phase A: RFC index"
    if ! fetch "https://www.rfc-editor.org/rfc/rfc-index.xml" "$CACHE/index/rfc-index.xml"; then
        echo "   FATAL: could not fetch rfc-index.xml" >&2
        exit 1
    fi
    # `<doc-id>RFC10082</doc-id>` — note the number is not fixed-width, so a
    # four-digit pattern silently caps the sweep at RFC 9999.
    LAST_RFC="$(grep -o '<doc-id>RFC[0-9]\+</doc-id>' "$CACHE/index/rfc-index.xml" \
        | grep -o '[0-9]\+' | sort -n | tail -1)"
    if [[ -z "${LAST_RFC:-}" ]]; then
        echo "   FATAL: could not determine the latest RFC number" >&2
        exit 1
    fi
    echo "   latest RFC is $LAST_RFC"
    if [[ -n "$LAST_RFC_OVERRIDE" ]]; then
        LAST_RFC="$LAST_RFC_OVERRIDE"
        echo "   LAST_RFC_OVERRIDE set; capping sweep at $LAST_RFC"
    fi
    echo "   sweeping $FIRST_RFC..$LAST_RFC"
}

# ─── Phase B: sweep the text of every RFC in range ──────────────────────────

phase_b_sweep() {
    echo "== phase B: text sweep ($FIRST_RFC..$LAST_RFC)"
    local n got=0 missing=0
    for ((n = FIRST_RFC; n <= LAST_RFC; n++)); do
        if fetch "https://www.rfc-editor.org/rfc/rfc$n.txt" "$CACHE/rfc/rfc$n.txt"; then
            got=$((got + 1))
        else
            missing=$((missing + 1))
        fi
        if (((n - FIRST_RFC) % 100 == 0)); then
            printf '   rfc%s  (%d fetched, %d absent)\n' "$n" "$got" "$missing"
        fi
    done
    echo "   $got text documents cached, $missing absent"
}

# ─── Phase C: identify the CDDL candidates, then fetch their XML ────────────
#
# A case-insensitive search for "CDDL" in the body text is a sound enumerator.
# It catches documents that predate RFC 8610 and cited the draft instead (RFC
# 8152 says "CDDL" 37 times), and it does not produce false negatives of the
# kind one might fear: RFC 8392 never says "CDDL" and genuinely contains none,
# describing its structures in prose and a registry table instead.
#
# The index's own keyword metadata is useless here by comparison — only five
# entries in the whole index mention CDDL.

phase_c_candidates() {
    echo "== phase C: candidate selection and XML"
    : >"$CACHE/candidates.txt"
    local f n
    for f in "$CACHE"/rfc/rfc*.txt; do
        [[ -e "$f" ]] || continue
        if grep -qil cddl "$f"; then
            n="$(basename "$f" .txt)"
            n="${n#rfc}"
            echo "$n" >>"$CACHE/candidates.txt"
        fi
    done
    sort -n -o "$CACHE/candidates.txt" "$CACHE/candidates.txt"
    cp "$CACHE/candidates.txt" "$CORPUS/candidates.txt"
    echo "   $(wc -l <"$CACHE/candidates.txt") RFCs mention CDDL"

    local xml=0 noxml=0
    while read -r n; do
        if ((n < FIRST_XML_RFC)); then
            noxml=$((noxml + 1))
            continue
        fi
        if fetch "https://www.rfc-editor.org/rfc/rfc$n.xml" "$CACHE/rfc/rfc$n.xml"; then
            xml=$((xml + 1))
        else
            noxml=$((noxml + 1))
        fi
    done <"$CACHE/candidates.txt"
    echo "   $xml with XML, $noxml text-only"
}

# ─── Phase D: active Internet-Drafts in the target working groups ───────────
#
# Draft XML is only published per-revision, so the revision has to be resolved
# first and is then recorded in `drafts.txt` for the extractor to pin. There is
# no unversioned "current" URL under /archive/id/.

phase_d_drafts() {
    echo "== phase D: active drafts (${DRAFT_GROUPS[*]})"
    : >"$CACHE/drafts.txt"
    local g url
    for g in "${DRAFT_GROUPS[@]}"; do
        url="https://datatracker.ietf.org/api/v1/doc/document/?type=draft&states__slug__in=active&group__acronym=$g&limit=0&format=json"
        if ! fetch "$url" "$CACHE/index/drafts-$g.json"; then
            echo "   WARNING: could not list drafts for group $g" >&2
            continue
        fi
        jq -r '.objects[] | "\(.name)\t\(.rev)"' "$CACHE/index/drafts-$g.json" \
            | sed "s/\$/\t$g/" >>"$CACHE/drafts.txt"
        echo "   $g: $(jq -r '.meta.total_count' "$CACHE/index/drafts-$g.json") active"
    done
    sort -u -o "$CACHE/drafts.txt" "$CACHE/drafts.txt"
    cp "$CACHE/drafts.txt" "$CORPUS/drafts.txt"

    local got=0 missing=0 name rev
    while IFS=$'\t' read -r name rev _; do
        [[ -n "$name" ]] || continue
        if fetch "https://www.ietf.org/archive/id/$name-$rev.xml" "$CACHE/draft/$name-$rev.xml"; then
            got=$((got + 1))
        else
            echo "   WARNING: no XML for $name-$rev" >&2
            missing=$((missing + 1))
        fi
    done <"$CACHE/drafts.txt"
    echo "   $got draft documents cached, $missing unavailable"
}

# ─── main ───────────────────────────────────────────────────────────────────

case "$PHASES" in
    rfcs)
        phase_a_index
        phase_b_sweep
        phase_c_candidates
        ;;
    drafts)
        phase_d_drafts
        ;;
    all)
        phase_a_index
        phase_b_sweep
        phase_c_candidates
        phase_d_drafts
        ;;
esac

echo
echo "cache: $CACHE"
echo "next:  cargo run -p tps_cddl --example extract_corpus"
