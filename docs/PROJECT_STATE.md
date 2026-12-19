# Project state

Compact checkpoint for agent handoffs. Canonical contracts live in the source,
tests and user-facing documentation; update this file at meaningful boundaries.

## Current release line

- **NeoLint v1.3.0 is published** (2026-11-29):
  [GitHub Release](https://github.com/mindwork64/neolint/releases/tag/v1.3.0).
  The `v1.3.0` tag points to `39aba1088475a2bddb669cf32474e1e9c0759c61`
  (`Prepare v1.3.0 CLI, LSP and VS Code release`, 2026-11-28).
- The release provides CLI and `neolint-lsp` binaries for Linux x86_64 and
  Windows x86_64, plus the `neolint-vscode-0.2.0.vsix` extension package.
  The six release assets include a SHA-256 sidecar for each distributable.
- `ast` is the default CLI and `LintConfig::default()` engine.
- `legacy` remains available through `--engine legacy` or `engine = legacy`;
  it is not deprecated or removed. `compare` remains opt-in and is intended
  for maintainers.
- Normal CLI and LSP analysis is local and offline-by-default. The language
  server is an adapter over the same Rust analysis API, not a second analyzer.
- The VS Code extension provides live diagnostics, hover, definition,
  completion and rule-provided safe fixes (currently the `SEM041` quick fix).
  Marketplace publication is not
  configured; distribution is through the release VSIX.

## CI migration — current state (2026-12-04)

- PR [#160](https://github.com/mindwork64/neolint/pull/160), `ci: migrate Linux checks to Jenkins and split release runners`, is merged. Merge commit: `44acca087fd6a99b4527d7b5e0ba64c675fb3e3d`.
- Local Jenkins on `eqstream` is the routine Linux quality gate and the Linux CLI/LSP release builder. The live controller is `https://jenkins.aeroflot2.ru/`, Jenkins home `/mnt/data_d/jenkins`.
- Jenkins uses Node.js 24.22.1 with npm/npx 12.2.3. The bootstrap enforces Node 24.15+ within the 24.x line and npm/npx 12.x.
- Jenkins commit statuses: `continuous-integration/jenkins/pr-head` for PR head revisions and `continuous-integration/jenkins/branch` for branch builds. The `main` PR ruleset requires the strict PR-head context.
- The active ruleset is `Protect main — require CI`; deletion, non-fast-forward and pull-request protections remain enabled. The required check is `continuous-integration/jenkins/pr-head`; the bypass actor list is empty.
- The Jenkins Organization Folder `mindwork64` currently indexes only `neolint` (`^neolint$`) and creates its Multibranch job from the root `Jenkinsfile`. Do not expand repository discovery without explicit authorization.
- GitHub Actions retains only Pages deployment and tag-only Windows release packaging on the Windows self-hosted runner. Routine Linux CI, Linux release packaging and experimental CI are retired.
- On 2026-12-04, 295 historical runs belonging to retired workflows were deleted (102 Rust CI, 12 Release artifacts, 181 Experimental Preprocessor AST CI). History for Pages and Windows release workflows was preserved. The published v1.3.0 Release and all six assets remain intact.
- PR #160's final PR-head and branch statuses were successful; Jenkins `main` build #1 on merge commit `44acca0` also completed successfully.
- Full operational detail: [`ci.md`](ci.md).

## Completed implementation

- Phases 1–5 and 6A–6H: SourceManager/SourceMap, LSL and Firestorm
  preprocessing, include handling, macro expansion, typed AST parser, semantic
  engine selection, and AST default.
- Phase 7: AST-native `SEM024` (unread variables), `SEM025` (unread parameters)
  and `SEM026` (unreachable user functions).
- Follow-up semantic coverage: AST-only `SEM027` validates simple assignable
  values in global variable initializers, plus Firestorm switch diagnostics
  `SEM028`–`SEM033` and switch-aware return-flow analysis. The follow-up
  `SEM034`/`SEM035` adds AST-only Mono state-change context checks. A further
  AST-only control-flow slice adds `SEM036` (event value-return errors) and
  `SEM037` (conservative unreachable-statement warnings). The LSL state/list
  follow-up adds `SEM038` (empty states), `SEM039` (nested lists), and `SEM040`
  (list equality/inequality hazards), `SEM041` (bare assignments in `if`
  conditions), `SEM042` (detection-context-only calls), and `SEM043`
  (zero divisors, invalid `llSqrt`/`llPow`/`llAcos`/`llAsin` domains and
  non-positive `llLog`/`llLog10` arguments). `SEM044` warns on populated
  states with no transition path from `default`, and `SEM045` validates known
  operand types for unary, logical, bitwise/shift and increment/decrement operators;
  `SEM046` validates known-incompatible arithmetic and comparison operand
  pairs using the shared LSL type matrix. The LSLint compatibility follow-up adds
  `SEM053` (transition to current state), `SEM054` (multiple LSO jump sites),
  `SEM055` (empty if), `SEM056` (constant condition, including guarded
  local/global constant propagation), `SEM057` (`print()`), and
  `SEM058` (God Mode-only calls, guarded by explicit `--god-mode`). These are
  AST-only diagnostics; the Legacy engine remains frozen.
- Phase 8: reproducible benchmark harness, resource-limit reconciliation and
  profile-guided fixes.
- Phase 8 follow-ups #108–#111 are integrated and closed:
  - JSON v1 preprocessor `origin` and `related` locations are additive.
  - Boost.Wave `#pragma once` behavior is source-audited and tested.
  - AST/Legacy numeric resource-limit policy parity is regression-tested.
  - CLI help documents implemented preprocessing options.
- Firestorm Lazy Lists are represented structurally in the AST when their independent
  `lazy_lists` gate is enabled: single-index writes, typed extraction for
  integer/float/string/key/vector/rotation, two-index list ranges, one optional
  parenthesis pair, nested index/RHS expressions, and Firestorm's `quaternion`
  alias for rotation extraction. The alias does not extend the seven LSL value
  types; it is accepted only for the Firestorm lazy-list form. Bare reads,
  compound indexed writes and invalid arities fail closed. Parser/semantic
  regression tests are in `tests/ast_firestorm.rs` and
  `tests/ast_semantic_rules.rs`. A real Firestorm-Releasex64 6.6.17.70368
  (Mono) compile/runtime smoke test confirmed the supported forms in a live
  region; the malformed one-index list extraction failed compilation as
  expected. This test does not verify the separate `#pragma once` inventory
  integration.
- Target profiles separate platform/runtime from preprocessing dialect. Selectors: second-life-mono (default), second-life-lso, second-life-luau, opensim-xengine, opensim-yengine. OpenSim additionally selects a pinned API version: 0.9.2.2/API20, 0.9.3.0/API22, 0.9.3.1/API23, or master-2026-11-25/API24. YEngine defaults to API24; XEngine is restricted to API20.
- Pinned catalogues cover LSL function signatures/overloads, OSSL signatures, event handlers and constants. XEngine API20: 425 LL functions / 425 signatures, 231 OSSL names / 258 signatures, 35 events, 770 constants. YEngine API20/API22/API23/API24: 425/434/457/473 LL names, 425/434/458/474 signatures, 231/231/258/265 OSSL names, 258/258/289/296 OSSL signatures, 36/36/37/37 events, 770/780/815/888 constants.
- XEngine events come from its own lexer/parser event productions; YEngine events come from the event-code enum intersected with handler declarations. SEM047 reports standard SL functions absent from OpenSim; SEM049 reports missing canonical SL events; SEM050 reports missing canonical SL constants.
- OSSL is separate and is not assumed enabled on a region. OsslAllowlist supports strict-empty mode (ossl_allowlist = strict / --strict-ossl) and repeatable expected-enabled functions; SEM048 warns outside that allowlist. Live permissions are not queried.
- The selected catalogue flows through overload/arity/type checks, return-type inference, event/constant checking, call graph, namespace and reachability. The Second Life/OpenSim target-profile catalogues are pinned snapshots and are not claimed to have been exercised against every live runtime; OSSL permissions are not queried. The Lazy List smoke test above is a separate, explicitly verified Firestorm case.
- Issue #157 compatibility work adds an eight-row target/API matrix, eight focused fixtures with explicit applicable target-row IDs (39 relevant static combinations), a baseline runner (`scripts/run_target_compatibility.py`), a detailed Second Life/OpenSim in-world runbook, and a live-result record template. All target-wide live statuses remain `not_run` until exact runtime/compiler versions and per-case outcomes are recorded. See [`target-compatibility.md`](target-compatibility.md).

- Legacy and AST remain independent implementations. Compare fingerprints
  semantic diagnostics `SEM001`–`SEM023`; `SEM024`–`SEM058` are AST-only.

## Architecture

Rule-provided safe fixes (#154): diagnostic rules attach typed `PreparedFix`
edits to their finding; `AnalysisUnit` resolves each edit through a strict
direct source-map check and produces a `Fix` in original-source coordinates.
Only `Safe` fixes reach the LSP (`textDocument/codeAction` with versioned
`WorkspaceEdit.documentChanges`) and the CLI (`--fix-dry-run` preview or
`--fix` apply). `SEM041` is the first rule migrated; its "Mark assignment as
intentional" action inserts parentheses and never rewrites `=` to `==`. The LSP
offers no unversioned fallback; the CLI is read-only without fix flags, rejects
stdin/legacy/compare fix modes, refuses stale or conflicting file packages, and
writes atomically before reanalyzing the changed inputs.

LSP incremental AST reuse: per-root retained clean top-level items; exact
prepared bytes + token boundaries + parser options are the reuse key, and all
upstream/semantic/index work is recomputed. Full parsing remains the fallback.
See [`architecture/lsp-incremental-analysis.md`](architecture/lsp-incremental-analysis.md).

CLI/config target profile + preprocessing dialect → `AnalysisRun` → `AnalysisUnit` → SourceManager / optional preprocessor →
PreparedSource + SourceMap → Legacy, AST or Compare → source-map diagnostic
rendering → suppression and bounded display (`PRE039`).

Plain no-preprocess Legacy retains its historical direct path. AST uses identity
preparation even when preprocessing is disabled. All preprocessed engine modes
share the same prepared source and source map.

## Verified implementation evidence

- Final Phase 8 source and documentation state is recorded in
  [`preprocessor-ast.md`](architecture/preprocessor-ast.md).
- Benchmark methodology and limitations are recorded in
  [`ast-stabilization.md`](architecture/ast-stabilization.md).
- The v1.3.0 release was published on 2026-11-29 after Linux/Windows package,
  VSIX, checksum/archive and release smoke validation. The old combined
  `Release artifacts` Actions workflow was retired during the CI migration;
  its historical run record was intentionally removed on 2026-12-04. The
  published release assets remain on the GitHub Release page.
- The published Windows archive was also verified on the target Windows
  machine: checksum, CLI smoke test, LSP JSON-RPC lifecycle and archive
  validation passed. A later self-hosted verification build in run
  [46218115733](https://github.com/mindwork64/neolint/actions/runs/46218115733)
  passed all build and smoke-test steps; it is a separate rebuild, not a
  replacement for the published release archive.
- Real-script save-and-lint experiment used a 1,234-line Firestorm script:
  median save+lint 9.328 ms Legacy, 9.916 ms AST and 10.944 ms Compare on a
  Ryzen 5 2600X. This is a fresh-process CLI measurement, not an incremental
  language-server benchmark.

## Multi-script project model

The manifest-driven CLI project mode is integrated on `main`. Every listed
root script receives its own AnalysisUnit, preprocessor, parser, symbol table,
semantic state and diagnostic stream. Project defaults, per-script config
overlays, invocation-wide config overlays and CLI options are merged
deterministically. Includes remain scoped to their own root script; no
project-wide symbol table or cross-script name resolution is created. Script
and diagnostic order follows the manifest. See [project-model.md](project-model.md).

## Language server and VS Code client

- `neolint-lsp` is an optional Cargo binary enabled by the `lsp` feature.
  The CLI's default build does not pull in the LSP dependency set.
- The server provides standard LSP diagnostics, full-text synchronization,
  initialization/shutdown, cancellation-aware background analysis,
  dependency-scoped invalidation, multi-root workspace configuration, hover,
  definition, completion and rule-provided safe fixes (currently SEM041).
- Each open `.lsl` root has an independent analysis/configuration snapshot.
  Hover, definition and completion are scoped to that current root; there is no
  cross-file include navigation or workspace-wide symbol index.
- Incremental **AST parsing** reuse is implemented (#151). A per-root, bounded
  cache retains clean top-level items from the latest successful analysis and
  moves them into the next AST when their exact prepared bytes, token boundaries
  and parser options match; unchanged items skip parsing and span relocation.
  Parser cleanliness is tracked per item, including diagnostics reported at the
  following token outside that item's AST span. Preprocessing, lexing,
  whole-program semantics, source mapping and the editor index are always
  recomputed, so target/config/macro/include changes cannot reuse stale results.
  The full-analysis fallback remains for misses, invalidation, malformed/
  ambiguous regions, cancellation and budget eviction.
- AST semantic analysis and editor indexing now share one parse product; the
  previous second lex/parse for the symbol index is removed for the `ast` and
  `compare` engines.
- Architecture, invalidation matrix, memory budgets and benchmark evidence:
  [`architecture/lsp-incremental-analysis.md`](architecture/lsp-incremental-analysis.md).
  Release benchmark on the canonical host (pinned core, 20 warm-ups/100 samples)
  proves repeated reuse (~362 unchanged items per plain revision; estimated
  retained state ~105–190 KiB per root), but end-to-end latency is noisy: the
  original three-run series showed a modest plain-workload gain, while three
  post-fix revalidation runs were effectively flat on plain and ~3.4% slower on
  the include workload. Do not treat this as a reliable whole-LSP speedup; the
  optimization avoids parsing unchanged AST items and removes a duplicate parse
  for the `ast`/`compare` editor index. No wall-clock threshold is enforced in CI.
- The VS Code extension is in `editors/vscode`. It includes the production
  `vscode-languageclient` runtime dependency in its VSIX. The release package
  is installed from VSIX; Marketplace publishing is not configured.
- The LSP initialize response follows LSP 3.17 `InitializeResult` shape:
  capabilities are nested under `result.capabilities`, and `serverInfo`
  reports the server name and compiled package version.

## Planned development — not implemented

The current planning baseline is `main` at
`30736a1c595e4e3905a9acfdb82220ee11aa05ed`. The roadmap separates
human-operated P0 evidence collection from offline automated development.
P0 does not block implementation work that can be validated with deterministic
static tests.

- [Development roadmap](roadmap.md) is the priority source of truth for
  candidate LSL caveat rules, analyzer milestones and their dependencies.
- [Manual P0 checklist](manual-p0-checklist.md) contains only real compiler,
  simulator and viewer work. Existing manual compatibility and state-change
  tasks remain tracked in issues [#157](https://github.com/mindwork64/neolint/issues/157)
  and [#158](https://github.com/mindwork64/neolint/issues/158).
- [Particle System Analyzer design](architecture/particle-system-analysis.md)
  is a planned API-specific analyzer, not implemented functionality.
  Canonical metadata already contains the particle ruleset, but the current
  import path does not yet preserve its structured fields.

All roadmap entries are proposals/backlog items until implemented, tested,
merged and documented. No new diagnostic code is reserved by this planning
update.

## Release policy and known limitations

- `main` is the stable release branch; changes enter it through dedicated
  branches and pull requests.
- v1.3.0 is the current published stable release. Future releases must use
  a dedicated preparation PR, validated version tag and explicit publication
  step as documented in [releasing.md](releasing.md).
- PR #149 (`fix/windows-runner-git-bash-path`) was merged into `main` on
  2026-11-29 as commit `4c6362f7539f`. The self-hosted Windows release workflow
  passed its build, CLI/LSP smoke tests, archive validation and checksum
  verification. The workflow remains a manual release-only job; it is not part
  of the v1.3.0 tagged source or published package.
- Legacy retirement is not part of v1.3.0 and requires a separate decision.
- Known evidence limits: benchmark timings are single-host/Linux measurements;
  sub-10 ms rows include process-startup and scheduler noise; peak RSS was
  measured only on Linux. `MAX_TYPE_DEPTH` remains a defensive guard that is
  unreachable through the current parser. Firestorm `#pragma once` inventory/
  asset integration remains unverified even though the separate Lazy List
  compile/runtime smoke test passed.
- A clean lint result does not guarantee acceptance by the official compiler
  or any simulator.
