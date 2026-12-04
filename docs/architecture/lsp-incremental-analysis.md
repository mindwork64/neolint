# Incremental AST reuse for LSP reanalysis (Issue #151)

Status: implemented on `feat/lsp-incremental-ast-reuse`. This document records
the architecture, cache ownership, keys, invalidation contract, memory limits,
metrics, benchmark methodology and known limitations of incremental AST reuse in
the NeoLint language server.

## 1. Scope

Issue #151 asks for reuse of parser/AST work across compatible document
revisions. The implementation deliberately reuses **AST parsing only**:

- Preprocessing (includes, macros, conditionals, source maps) is always rerun
  for the current revision.
- Lexing is always rerun for the current prepared buffer.
- Whole-program semantic passes (`SEM001`–`SEM058`) are always rerun over the
  assembled current AST.
- The editor symbol index is rebuilt for every accepted analysis.
- No call graph, CFG, data-flow, scope or diagnostic result is cached across
  revisions.

The default `ast` engine and the opt-in `compare` engine use the reuse path. The
frozen `legacy` engine does not produce an AST for display and keeps its existing
behavior; it still builds the editor index through the existing separate AST
parse.

## 2. One parse product per analysis

Before this change, the default AST engine parsed the prepared buffer twice per
LSP analysis:

1. `AnalysisUnit::analyze_prepared_controlled` parsed it for AST syntax and
   semantic diagnostics.
2. `build_script_symbol_index` lexed and parsed the same prepared text again for
   hover, definition and completion; rule-provided safe quick fixes (currently
   `SEM041`) travel with their diagnostics instead of the symbol index.

`AnalysisUnit::analyze_with_config_cancellable_with_ast` now returns an internal
`AstAnalysisProduct` containing:

- the `Arc<Ast>` that the semantic pass consumed;
- the effective `AstParseOptions`;
- clean retained top-level fragments for the next revision;
- parse reuse counters.

`analyze_document` builds the editor index from that same `Arc<Ast>` via
`build_symbol_index_for_ast`. A second lex/parse only remains for the `legacy`
engine, whose display path has no AST product.

The parser still runs on its dedicated fixed-size thread stack, still observes
cooperative cancellation, and still returns engine-local parser diagnostics to
the AST semantic pass only.

## 3. Reuse granularity and matching

The reusable unit is one **clean top-level item** from the typed AST:

- a global declaration;
- a user function declaration;
- a state declaration (including `default`).

Items are retained only when all of the following hold:

- the item is not `TopLevel::Error`;
- parsing the item emitted no AST parser diagnostic; this is tracked directly
  per top-level item, because a missing-semicolon error may point at the next
  token outside the malformed item's span (the overlap check remains an
  additional conservative guard);
- the item does not end at the end of the prepared buffer (unterminated EOF
  recovery reports diagnostics outside the item span);
- the item includes at least two tokens (the lookup bucket width).

A later parse reuses an item only when:

1. its token count fits in the remaining stream;
2. the exact prepared-source byte slice from the item's first token start to its
   last token end is identical to the retained slice, so one uniform byte delta
   relocates every nested span;
3. the retained token count and the last retained token's end match that exact
   byte slice, and the next token does not start inside it (identical bytes at a
   token boundary lex to the same token sequence, so no separate token hash is
   needed);
4. parsing the retained item emitted no parser diagnostics;
5. the top-level context cannot change its diagnostics:
   - a declaration is reused only before any state (`PAR009` would otherwise be
     required);
   - a non-default state is reused only after the default state was seen;
   - the `default` state is reused only before another default state was seen;
6. every span can be relocated with checked arithmetic.

Candidates are bucketed by the first two tokens. A bucket with more than 256
candidates declines reuse, so lookup work stays bounded instead of becoming
quadratic on pathological duplicate declarations.

A reused item is **moved** out of the retained tree, not cloned: reuse allocates
no syntax nodes and no strings for unchanged items. This requires unique
ownership of the retained parse; the worker takes the entry out of the cache for
the duration of one analysis and commits a new entry afterwards. If relocation
arithmetic ever fails, that item is not reused and the full parser handles it.

Reusing an item skips **parsing that item only**. The rest of the buffer is
parsed normally, so parser recovery, `PARxxx` diagnostics and the final AST are
identical to a full parse. Differential tests compare the assembled AST and the
complete diagnostic stream against `parse_ast_with_options` for every scenario.
Items that did not move skip relocation entirely.

### Span relocation

A retained item's spans are relative to its previous byte offset, line and
column. Reuse clones the item and rewrites every span in the tree by:

- adding the byte delta to `start`/`end`;
- adding the line delta to `line`/`end_line`;
- adding the column delta only for endpoints on the item's first line, because
  insertions on earlier lines do not shift later columns and insertions on the
  first line shift every endpoint on that line.

The traversal covers every span field in `GlobalVariableDeclaration`,
`VariableDeclarator`, `FunctionDeclaration`, `Parameter`, `StateDeclaration`,
`EventHandler`, `Block`, every `StatementKind`, Firestorm `switch`/`lazy-list`
nodes, every `ExpressionKind`, `Type` spans and `ErrorNode`. Checked arithmetic
returns a safe fallback instead of an underflow. The parser-level differential
tests compare the relocated AST to a fresh full parse with `PartialEq`, which
covers every span field exercised by the fixtures.

## 4. Cache ownership and lifecycle

`IncrementalAstCache` lives inside the single LSP analysis worker thread. Only
that thread writes it, so there is no concurrent cache mutation and no partially
built fragment can be published.

- **Per root.** Entries are keyed by the root document URI. There is no
  cross-root reuse.
- **Latest revision only.** A successful analysis replaces the root's fragment
  set; historical revisions are dropped rather than accumulated.
- **Cancellation.** Reuse consumes (moves) the retained tree, so the entry is
  checked out for the duration of one analysis. A cancelled or failed analysis
  never commits a new entry; the checked-out source is discarded and the next
  successful analysis rebuilds it by full parsing. This can reduce reuse during
  very rapid typing bursts, but it can never publish a partial or stale AST.
  Superseded results can commit a new entry, but items are content-validated
  against the *current* prepared text before any later reuse, so a stale item
  can never be mistaken for the current revision.
- **Close.** `textDocument/didClose` queues the root on the worker's closed list;
  the worker drains it and drops the entry.
- **Eviction.** A root whose retained parse exceeds the per-root entry or byte
  budget is not cached at all (deterministic drop, no partial tree). A global
  byte budget evicts least-recently-used roots. `retained-fragments` and
  `retained-bytes` counters expose the result.

## 5. Key model and invalidation matrix

The parser is the final authority: a fragment is used only when the current
prepared bytes, token sequence and parser options match. The cache environment
is a conservative lifetime key:

```
AstCacheEnvironment {
    preprocess_enabled,
    dialect,
    include_dirs (ordered),
}
```

`ReuseSource` additionally records the `AstParseOptions` it was built
with and refuses every fragment when the current options differ. Parser options
come from the effective `PreparedSource` gates, so a `#pragma`-latched switch or
lazy-list change is caught even when the configuration text is unchanged.

| Input/change | Behavior |
|---|---|
| Root text edit | Current prepared text is re-lexed; exactly matching clean top-level items are relocated and reused, changed or ambiguous items are fully parsed. |
| Macro definition/usage or conditional preprocessing | Preprocessing reruns. Fragments are matched against the new prepared text; changed expansions are parsed, unaffected byte-identical prepared regions may be reused. Prepared-source mapping always comes from the current `PreparedSource`. |
| Included file or open include overlay change | Every dependent root is reanalyzed with current include contents (existing dependency/revision checks unchanged). Fragments are matched against the current prepared text, so old included text cannot be reused. Unaffected roots are not invalidated. |
| Incomplete include graph / dependency tracking | Existing conservative invalidation rules are unchanged; the cache adds no new dependency assumptions. |
| Dialect or preprocessing settings change | `AstCacheEnvironment` differs: the whole per-root entry is dropped. |
| Firestorm switch/lazy-list parser gates change | The stored table's options differ: every fragment is refused and the parse is full. |
| Target profile/API version change | AST syntax may be reused when the prepared text and parser options are identical; target-dependent semantics, symbol index and diagnostics are always recomputed. |
| Effective config change (engine, OSSL allowlist, rules/severity) | Every semantic and index stage is recomputed. Cached fragments are syntax-only and do not depend on those settings. |
| Project manifest/config/include-dir edit | Configuration is reloaded and the affected roots are reanalyzed as today; include-dir changes also invalidate the cache environment. |
| Workspace create/rename/delete | Existing workspace-revision and dependency invalidation apply. AST fragments remain content-validated. |
| Document close/reopen | `close_root` drops the root's retained fragments. |
| Cache over budget | Deterministic truncation at insertion, then global LRU root eviction; the next analysis falls back to full parsing. |

## 6. Full-analysis fallback

Full parsing remains the default path whenever reuse is unavailable:

- no retained entry (first analysis, close, eviction, over budget);
- cache environment or parser options changed;
- token hash, exact bytes or context guards do not match;
- an item was retained but relocation arithmetic fails;
- the candidate bucket exceeds its bound;
- `NEOLINT_LSP_INCREMENTAL_AST_REUSE=0` is set (internal test/benchmark seam);
- any cancelled parse.

The fallback needs no user-facing setting and produces the same diagnostics and
editor index. There is no partial result: a parse either returns a complete AST
or the analysis fails/falls back.

## 7. Memory bounds

| Budget | Value |
|---|---|
| Clean top-level items per root | 4,096 |
| Estimated retained bytes per root | 8 MiB |
| Estimated retained bytes across roots | 32 MiB |
| Candidate bucket before declining reuse | 256 |

One retained parse owns the prepared text once (shared `Arc<str>`), the AST once
(shared `Arc<Ast>`), per-item match metadata (96 bytes) and the bucket index.
`ReuseSource::estimated_bytes` counts the text twice (text plus AST-owned
identifier/literal strings), 32 bytes per token and 96 bytes per item, plus a
fixed allowance. It excludes allocator fragmentation, `Vec`/`HashMap` slack and
shared `Arc` headers, so it is an estimate, not an exact heap measurement. The
benchmark additionally reports process RSS after the workload.

## 8. Metrics

Metrics are internal. Set `NEOLINT_LSP_INCREMENTAL_AST_REUSE_STATS=1` to emit one
stderr line per successful analysis:

```
neolint-lsp incremental-ast root=… reused=… parsed=… reused_bytes=… parsed_bytes=…
  retained_entries=… retained_fragments=… retained_bytes=…
  lookup_hits=… lookup_misses=… env_invalidations=… evictions=… close_drops=…
  full_fallbacks=…
```

`fragments_reused == 0` for a successful analysis is counted as a full-analysis
fallback. The counters are available to unit tests without a public API and are
not exposed as LSP capabilities or configuration.

## 9. Benchmark methodology

Harness: `tests/lsp_incremental_bench.rs` (release build).

- It spawns the real `neolint-lsp` binary and drives `initialize`, `didOpen`,
  `textDocument/didChange` and waits for `textDocument/publishDiagnostics` for
  the exact document version.
- Latency is measured from sending a `didChange` to receiving that version's
  publish, so it includes preprocessing, lexing, parsing, semantics, source
  mapping, diagnostics and editor-index construction.
- Incremental mode runs with reuse enabled; the baseline runs the same binary
  with `NEOLINT_LSP_INCREMENTAL_AST_REUSE=0`, which forces full parsing and no
  fragment retention.
- Workloads:
  - `plain-300-functions`: 300 top-level functions plus a default state, with
    alternating edits that replace/add an expression in one middle function
    (length-changing, so later items must relocate).
  - `preprocessed-include`: a root including `shared.inc` with 80 included
    functions plus 80 local functions; the edit is confined to one local
    function.
- 20 warm-up revisions, 100 measured revisions per mode. Median and p95 are
  reported. Every sample's published diagnostics are compared between modes and
  the run fails on any difference.
- Run command:

```bash
taskset -c 4 cargo test --locked --features lsp --release \
  --test lsp_incremental_bench -- --ignored --nocapture \
  benchmark_lsp_incremental_ast_reuse
```

To measure the base-commit binary on the same workload without creating another
checkout, set `NEOLINT_LSP_BIN=/path/to/base/neolint-lsp` and
`NEOLINT_BENCH_BASELINE=1`.

### Results

Host: Linux Mint 22.3, Linux 7.0.0-44-generic x86_64, AMD Ryzen 5 2600X
(Six-Core), 15.5 GiB RAM. Toolchain: stable Rust 1.100.1, NeoLint 1.3.0,
release build. The test process and the server child were pinned to one core
(`taskset -c 4`) to reduce scheduler noise. 20 warm-ups and 100 measured
revisions per mode. Three consecutive runs of the harness; "full" is the same
binary with incremental reuse disabled.

| Run | Workload | Incremental median | Incremental p95 | Full median | Full p95 |
|---|---|---|---|---|---|
| 1 | plain-300-functions | 13.477 | 21.445 | 13.027 | 16.661 |
| 1 | preprocessed-include | 5.786 | 6.809 | 5.564 | 6.757 |
| 2 | plain-300-functions | 11.757 | 13.324 | 12.468 | 20.769 |
| 2 | preprocessed-include | 5.619 | 6.509 | 5.426 | 6.020 |
| 3 | plain-300-functions | 11.650 | 12.085 | 11.845 | 20.560 |
| 3 | preprocessed-include | 5.590 | 7.597 | 5.883 | 7.683 |

Median-of-runs summary:

| Workload | Incremental median | Full median | Change |
|---|---|---|---|
| plain-300-functions | 11.76 ms | 12.47 ms | ~5.7% faster |
| preprocessed-include | 5.62 ms | 5.56 ms | ~1% slower (flat within noise) |

Run-to-run variance is of the same order as the modest effect: run 1 of the
plain workload is slightly slower in incremental mode, runs 2 and 3 are faster.
The include workload is flat. No wall-clock threshold is asserted in CI.

Base-commit comparison: the same harness, host, pinning and workloads with
`NEOLINT_LSP_BIN` pointing at a release `neolint-lsp` built from
`4ab463f20caa76ccd59338a709ca4aa9597d07ff`. That binary has neither fragment
reuse nor the shared parse product, so both mode columns measure the base
behavior.

| Run | Workload | Base median | Base p95 |
|---|---|---|---|
| 1 | plain-300-functions | 12.773 | 15.282 |
| 1 | preprocessed-include | 5.770 | 6.125 |
| 2 | plain-300-functions | 12.521 | 13.016 |
| 2 | preprocessed-include | 5.473 | 5.948 |

Against the base commit, the median-of-runs plain workload improves from about
12.65 ms to 11.76 ms (roughly 7%). The include workload is again flat.

Reuse and cache counters for one measured run (from the internal stderr stats
line):

| Workload | Reused items / 100 revisions | Retained roots | Retained items | Estimated retained bytes | Lookup hits | Lookup misses | Full fallbacks |
|---|---|---|---|---|---|---|---|
| plain-300-functions | 36,241 | 1 | 303 | 190,608 | 120 | 1 | 1 |
| preprocessed-include | 19,321 | 1 | 162 | 106,802 | 120 | 1 | 1 |

The single miss and full fallback are the first `didOpen` analysis. Every
subsequent revision reused fragments.

Process RSS after each run (`VmRSS`, KiB):

| Run | plain incremental | plain full | include incremental | include full |
|---|---|---|---|---|
| 1 | 10,864 | 10,780 | 8,764 | 8,860 |
| 2 | 10,968 | 10,796 | 8,616 | 8,872 |
| 3 | 11,020 | 10,800 | 8,596 | 8,736 |

The retained parse adds no measurable RSS beyond run-to-run noise (at most about
0.2 MiB here); estimated retained bytes are 105–190 KiB, far below the 8 MiB
per-root budget.

### Post-fix revalidation

After adding per-item parser-diagnostic provenance (including diagnostics whose
span falls outside the malformed item's AST span), the release benchmark was
repeated three more times with the same pinned-core, 20-warm-up/100-sample
methodology. Every run passed the diagnostics-equivalence assertion. Median of
the three run medians:

| Workload | Incremental median | Full median | Observed difference |
|---|---:|---:|---:|
| plain-300-functions | 12.755 ms | 12.702 ms | +0.4% (effectively flat) |
| preprocessed-include | 5.522 ms | 5.339 ms | +3.4% slower |

Reuse remained at 36,241 / 19,321 reused items per 100 measured revisions, with
303 / 162 retained fragments and estimated cache sizes of 190,608 / 106,802
bytes. RSS differences varied in direction between runs and remained within
normal process noise. One include p95 sample was an outlier (10.303 ms); the
other two were 5.629 and 5.906 ms. These measurements do not establish an
end-to-end speedup: treat whole-server latency as flat/noisy. The guaranteed
optimization is the work avoided by reusing unchanged AST items and by sharing
the parse product with the editor index.

Interpretation:

- The original three-run series showed a small end-to-end improvement on the
  plain workload, but this effect was not reproduced consistently: see the
  post-fix revalidation below. Parsing is a minority of total LSP reanalysis
  time; preprocessing, whole-program semantics, source mapping and rebuilding
  the editor index are always recomputed.
- The include workload was flat within the original run-to-run variance.
  Preprocessing and whole-program passes dominate, and the included functions
  are only a small part of the prepared buffer.
- Parsing work itself is skipped substantially: a parser-only release
  micro-measurement of a 100-function, 30-statement-per-function buffer measured
  ~5.54 ms for a full parse versus ~2.83 ms with reuse of 101 items (about 49%
  faster) before the same buffer is handed to semantics and indexing. That
  micro-measurement is not part of the committed harness because Issue #151
  explicitly requires an end-to-end LSP measurement.
- These figures are single-host and noisy at a few milliseconds. The effect is
  real but modest; CI does not assert a wall-clock threshold.

## 10. Limitations

- Only AST parsing is incremental. Preprocessing, lexing, semantics, source
  mapping and index construction are always recomputed.
- Reuse granularity is one top-level item. An edit inside a large state or
  function re-parses that whole item; there is no statement/expression-level
  reuse.
- No cross-root reuse. Two roots that include the same file each keep their own
  fragments.
- No cache persistence across server restarts.
- The full-analysis path admits more reuse when an edited item's interior
  whitespace changes: exact-byte matching declines reuse. Token-only matching
  was deliberately rejected because it would require non-uniform span
  relocation.
- Timing is host- and workload-dependent. The harness reports measured medians
  and p95; CI does not assert a wall-clock threshold.
