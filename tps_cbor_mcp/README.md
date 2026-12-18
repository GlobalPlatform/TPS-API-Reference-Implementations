# tps_cbor_mcp

Provides `cbor-mcp`, a [Model Context Protocol](https://modelcontextprotocol.io) server exposing
CBOR, CDDL and COSE work over `tps_cbor_core` — the same domain layer behind `tps_cbor_tui` and
`tps_cbor_ide`, so all three frontends give the same answers.

It exists to fix two specific things about working on these artifacts from a command line.

**No offsets.** `cddl check-cbor`'s prose output reports this, and nothing more:

```
mismatch at Report: expected map matching schema, got map of 3 keys
```

No path, no byte offset, no failing rule — while the TUI and the IDE both consume
`tps_cbor_core::cddl::trace` and show byte offsets with jump-to-position. A byte offset is
precisely the thing a caller cannot work out for itself.

That gap has since been closed on the CLI as well: `cddl check-cbor --json` reports the same
`failures` events this server does, deepest first, each with the absolute byte range of the input
it was matching and the span in the schema it was matching against, plus the `semantics` block.
The two were built from one decision and report the same thing, so the argument for this server is
now the other one — bounding — together with what `cddl_check` adds around the verdict: the EDN
excerpt at the failing offset, and a reply sized for a context window rather than a terminal.

**Unbounded output.** CBOR extended diagnostic notation runs close to twice the size of the CBOR
it describes. Measured on this repository's own examples:

| Input | CBOR | EDN | Ratio |
|---|---|---|---|
| `examples/large_uint_array.cbor` | 196,333 B | 382,107 B | 1.95× |
| `examples/flat_tee_claims_signed.cbor` | 349 B | 698 B | 2.00× |

The larger of those is around 95,000 tokens, and a caller cannot tell which case it has before
looking. Every tool here is bounded and reports what it elided.

Those are `edn-tool decode`'s output. `cbor_inspect` quotes a larger EDN size for the same file —
578,716 bytes for `large_uint_array.cbor`, a ratio of 2.95× rather than 1.95× — and the difference
is **indentation**, not annotation: `edn-tool decode` calls
`write_diagnostic_all_fmt`, which emits one line, while `cbor_inspect` goes through
`tps_cbor_core::SpanMap`, whose text is byte-identical to `convert::cbor_to_edn` — the
pretty-printed rendering both the IDE and the TUI display. Both numbers are real, and the one in a
reply is the one that reply is bounding.

This paragraph used to say the larger figure was "`SpanMap`'s span-annotated render", as though
carrying the span table made the text bigger. It does not: `SpanMap::build` and `cbor_to_edn` both
call `write_diagnostic_pretty_all_fmt`, and `tps_cbor_core`'s
`the_reported_edn_length_matches_the_plain_conversion` test pins them equal. The giveaway was
that a pretty-printed rendering cannot be smaller than the flat one it indents.

## Not for embedded targets

Unlike most crates here, this one is deliberately exempt from the workspace's `no_std` and
cross-compilation requirements, on the same basis as `tps_cbor_core` and `tps_cbor_tui`. It is a
developer tool, it is filesystem- and stdio-bound throughout, and it is `publish = false`. `std`
is required and no cross-compilation guarantees are made.

The libraries underneath it — `tps_minicbor`, `tps_cddl`, `tps_cose` — remain `no_std`-capable.

## The tool set

| Tool | Answers |
|---|---|
| `cbor_inspect` | What is in this document, to a bounded depth, at which byte offsets? |
| `cddl_check` | Does this CBOR match this schema, and if not, exactly where and why? |
| `cddl_corpus_search` | How is this construction used in real IETF CDDL? |
| `cose_sign` | Sign this payload with a stored key, by alias |
| `cose_verify` | Does this COSE_Sign1 verify, with which key, identified how? |

Five, not thirty, because a tool's schema is spent on *every* request of a session whether or not
the tool is called. What is missing is missing on purpose: `cbor_wellformed`, `edn_to_cbor`,
`cddl_validate`, `cddl_generate` and COSE encryption are all reachable from `cddl`, `edn-tool` and
`cose-tool` with `--json`, which costs nothing until invoked. The survivors are the three things
no CLI here can do at all, plus the two COSE operations that must hold key material — which is
the whole reason they are not CLI calls, since a CLI needs `--key <file>` and handing out the path
to a private key is what the key store gate exists to prevent.

### What the set costs

Measured, not estimated, from `tools/list` on this revision:

| | Bytes |
|---|---|
| `cbor_inspect` | 1,448 |
| `cddl_check` | 1,602 |
| `cddl_corpus_search` | 1,054 |
| `cose_sign` | 1,099 |
| `cose_verify` | 1,138 |
| **Whole `tools/list` result** | **6,357** |

At a rule-of-thumb four bytes per token — stated rather than implied, since there is no tokenizer
in this repository and the real figure depends on the client's model — that is roughly **1,600
tokens** of fixed per-request overhead, about 320 per tool. A unit test
(`tools.rs::the_schema_set_stays_within_its_budget`) pins the serialised size under 6,500 bytes so
that growth is a decision rather than a drift; the set above is 143 bytes inside that, so the next
description that grows will have to argue for the budget as well.

That is more than double the 700 tokens this crate was planned at, and the difference is all
description text: each tool says what it is *for* and what it refuses to do, because a tool
chosen wrongly costs more than its schema. For scale, one unbounded decode of
`large_uint_array.cbor` costs sixty times the whole tool set.

## Key stores

Two stores, and the agent's own is the only one it can see by default.

| Flag | Effect |
|---|---|
| `--agent-keys <DIR>` | The agent's own keys, freely readable and writable. Default `<config>/tps-cbor/agent-keys` |
| *(no `--user-keys`)* | Your key store is **hidden**: not listed, not usable, not counted, and not named in any error |
| `--user-keys=allow:a,b` | Exactly aliases `a` and `b` are visible and usable; every sibling stays hidden |
| `--user-keys-dir <DIR>` | Where your store is, if not `<config>/tps-cbor/keys`. Read only for the aliases `--user-keys` names; without that it is neither read nor created |

`KeyStore::open` creates its directory and an empty index if they are absent, which is why a
hidden store is refused *before* it is opened rather than opened and then filtered: the gate must
not leave a trace in a directory it was told to stay out of.

There is deliberately no `all`. An operator who wants the agent to have a key can name it.
Aliases are matched exactly, with no prefix or case folding, and each one is checked through
`tps_cbor_core::keystore::validate_alias` at launch as well as on every operation, so a typo in a
client configuration is reported at startup instead of surfacing as "key not found" hours into a
transcript.

A non-allowlisted alias never appears in any response, not even a count, because an alias can
itself name a customer or a product: its existence is the secret, not just its bytes. That rule is
unqualified, so a missing key in the *agent's* store is reported without echoing the alias either —
the agent can read its own store, so nothing actionable is lost, and the invariant stays checkable
over a whole session's output rather than message by message.

### Making a key

Key *creation* is a subcommand rather than a sixth tool, so that mutation runs through your shell
where the permission prompt shows you the literal command:

```bash
cbor-mcp key generate --alias es256 --alg ec2-p256   # also ec2-p384, ec2-p521, okp-ed25519, okp-x25519
cbor-mcp key list
cbor-mcp key import --alias vendor --key ./vendor.cbor
```

`--json` on any of the three gives one object, including on failure, so an agent calling them
through a shell has one thing to parse. `--force` is needed to replace an existing alias, because
the key that is there now cannot be reconstructed afterwards. `--agent-keys` works before or after
the subcommand.

These act on the agent's store and no other. There is no `--store user`: `key list --store user`
would answer exactly the question the gate refuses to answer — which of your aliases exist — and
one rule with no exceptions is easier to rely on than one rule with a carve-out. For the same
reason `key import --key <FILE>` refuses a file inside your key store, since `<store>/<alias>.cbor`
is a guessable name and a file copy would otherwise make the allowlist irrelevant.

The policy is fixed at launch, in your MCP client's configuration, because **an MCP server cannot
prompt its operator**. There are exactly two gates available — this one, and your client's own
per-call permission prompt.

### The honest limit

**If the agent also has shell or file access, your key store is already readable** at
`<config>/tps-cbor/keys/*.cbor`, and this gate does not change that. What it does is prevent
*accidental* disclosure into a transcript and make the boundary explicit and auditable. It is a
true boundary only under sandboxing. Overselling it would be worse than not having it.

What the gate does enforce unconditionally: `--agent-keys` pointing at your own key store is
refused at startup, since the gate is void if the agent's freely writable store is that same
directory; a tool's `path` argument inside the store is refused by `source.rs`; and
`key import --key` inside the store is refused before the file is read.

## Running it

The transport is newline-delimited JSON-RPC 2.0 on stdin and stdout, so a session can be driven
by hand with no client at all:

```bash
cargo build -p tps_cbor_mcp
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
              '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  | ./target/debug/cbor-mcp --agent-keys /tmp/agent-keys
```

```
cbor-mcp: agent keys /tmp/agent-keys
cbor-mcp: user keys hidden (no --user-keys given)
cbor-mcp: artifacts /tmp/cbor-mcp/51234
{"id":1,"jsonrpc":"2.0","result":{"capabilities":{"tools":{}},"protocolVersion":"2025-06-18",…}}
{"id":2,"jsonrpc":"2.0","result":{"tools":[…]}}
```

The three lines of policy go to **stderr**; stdout carries nothing but protocol messages. That
split is load-bearing rather than tidy: one stray line on stdout is an unparseable message, and
the client abandons the server. The banner is printed because a server started by a client, out
of sight, from a configuration file edited weeks ago is otherwise running a policy nobody can
read back.

Registering it with a client:

```bash
claude mcp add cbor -- /abs/path/to/target/debug/cbor-mcp --agent-keys /home/you/.config/tps-cbor/agent-keys
claude mcp get cbor     # Status: ✔ Connected
```

Both paths must be absolute and already expanded. The client does not run the command through a
shell, so a `~` stays a literal directory name, and a relative binary path resolves against
whatever directory the client happened to start in — which is not necessarily this checkout, and
stops existing the first time anyone runs `cargo clean`.

The tools appear at the *next* client start, because an MCP client launches its servers when it
starts. `claude mcp get` connecting is a health check against a freshly spawned process, not
evidence that the current session can call the tools.

`initialize` answers with whichever of `2025-06-18`, `2025-03-26` or `2024-11-05` the client asked
for, and with the first of those if it asked for something else. Only the `tools` capability is
declared: a capability declared and not implemented is worse than one not declared, because a
client will call it.

Two more flags: `--artefact-dir <DIR>` is where `cose_sign` writes, defaulting to
`<temp>/cbor-mcp/<pid>`, and `--corpus-dir <DIR>` points `cddl_corpus_search` at the extracted
IETF corpus, defaulting to the copy in this checkout.

### What an answer looks like

`cddl_check` against this repository's own example. The offsets are now also available from `cddl
check-cbor --json`; what is only here is the shape — the start rule named with its reason, the
innermost explaining values picked out of the trace, and the diagnostic notation quoted around the
failing bytes, all inside a bounded reply:

```
valid: no
start rule: Report at line 15 (the schema's first rule; no root was given)
mismatch at Report: expected map matching schema, got map of 3 keys
  cbor 0..53, edn 0..176 (line 1)

the innermost values that explain it (1 of them; a mismatch is reported only at the start rule, so this is where to look):
Report.2[1].3 in rule uint
  cbor 47..51, edn 148..153 (line 12)

diagnostic notation around it:
    10 |       1: "kernel",
    11 |       2: h'1a1b1c1d',
>   12 |       3: "two"
    13 |     }
    14 |   ],

expected/got is reported only at the start rule: tps_cddl records no per-level expectation, so the pinpoints say where, not what was wanted there.
```

That is the whole reply with `semantics: "none"` — 668 bytes. The default adds a four-line block
naming the engine, reporting that it has no known divergences from RFC 8610, and listing the open
specification questions behind its reading, for 1,025 bytes in total.

`cddl check-cbor`'s prose output prints its `mismatch` lines and nothing positional.
`check-cbor --json` does report the offsets, from the same `Trace::pinpoints` this reply uses —
the two were built together. What a caller still cannot work out for itself is the EDN around the
offset, which is why that is quoted here rather than left to a second call.

## Design notes

**No async runtime.** stdio gives exactly one peer and MCP sends one message per line, so there
is nothing to multiplex and nothing to await; the server is a blocking loop over
`stdin().lock().lines()`. The alternative, `rmcp`, is tokio-based and would be the first executor
ever in this workspace's `members`, changing the dependency character of every
`cargo build --workspace` and bringing a large subtree under `cargo deny`. `serde_json` was
already declared in `tps_cbor_core` in the house style, so the transport needs no licence policy
change at all.

**All domain logic stays in `tps_cbor_core`.** This crate is JSON-RPC contact, the key store gate
and output bounding, and nothing else. A validation rule or a span calculation written here
instead would be a second implementation of it, and this is the third frontend over that layer.

**An application failure is not a protocol error.** A file that will not parse or a document that
does not match its schema comes back as a successful `tools/call` carrying `isError: true`, not as
a JSON-RPC error: the request was well formed and was answered. The `-327xx` codes are reserved
for messages that were genuinely malformed.

## Status

Complete, and registered with Claude Code. In place: the transport, the launch-time policy, all
five tools, the key store gate with its own test matrix, and `cbor-mcp key generate|list|import` —
so an allowlisted alias is usable, every other one stays invisible, and the agent can mint its own
keys without one being handed to it. See `PLAN.md` for the step-by-step record.

The end-to-end pass, run against the registered command line:

| Check | Result |
|---|---|
| `cddl_check` on `examples/trace_demo{.cddl,_bad.cbor}` | 1,025 bytes: `cbor 47..51`, the failing rule, the EDN excerpt and the `semantics` block. It was 1,141 bytes when this row was first measured, at `065796d7`, where the `semantics` block still had eight open divergences to summarise |
| `cbor_inspect` on `examples/large_uint_array.cbor` | 732 bytes for a 196 KB document, naming the 65,504 children it elided and how to open them |
| No `--user-keys`, real default store directory | Its path appears in no reply; the directory is neither created nor written |

Two limits worth knowing before relying on an answer:

- **`cddl_check`'s verdict is as strong as the engine behind it.** `tps_cddl`'s CBOR matcher reads
  group choices with backtracking but map entries and occurrences greedily and committed, which is
  not the RFC 8610 reading. `CBOR_CHECK_DEFECTS.md` lists no open divergence — all twelve it has
  recorded are fixed — so what is left is the one-pass policy itself, on the two points where
  RFC 8610 is silent. Every reply carries a `semantics` block saying so; `semantics: "full"` gives
  the readings, effects and references, and it is static, so once per investigation is enough.
- **A file path argument reads whatever the server process can read**, except inside the user key
  store, which `source.rs` refuses by path as well as by alias. This is not a sandbox.

## License

`tps_cbor_mcp` is MIT licensed.
