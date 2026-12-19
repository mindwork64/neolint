# NeoLint development roadmap

- **Planning baseline:** `main` at `30736a1c595e4e3905a9acfdb82220ee11aa05ed`
- **Updated:** 2026-12-19
- **Status:** planning document; items below are not claims of implemented behavior.

This roadmap prioritizes semantic value for experienced LSL authors. It separates manual evidence collection from implementation work. The separation is deliberate: manual compiler/viewer validation must not become a blocker for code that can already be developed and tested statically.

## Priority terminology

- **P0 — manual evidence.** Work that requires a human-operated Second Life Viewer, a real region, or a separately provisioned OpenSim runtime. It produces observations and evidence; it is not an implementation milestone and is not delegated to automated coding.
- **P1 — next automated development.** Bounded, deterministic, offline analysis and tests that can be implemented in the repository. Target-specific rules remain gated until their behavior is evidenced.
- **P2 — deeper semantic analysis.** Cross-event, lifecycle, asynchronous and permission-state analyses that need call-graph/data-flow extensions.
- **P3 — advisory/research.** Heuristics and environment-dependent performance guidance. These must not pollute the default diagnostic stream without strong evidence.

P0 and P1 proceed in parallel. A missing manual result may block enabling or claiming a target-specific rule, but it does not block building a metadata importer, writing unit tests, or implementing a rule whose contract is already sufficiently documented.

## Current baseline

NeoLint already has substantial static coverage:

- LEX/PAR/AST parsing, preprocessing, target API catalogues and signature/type checks.
- Control-flow and state checks, including conservative CFG and local constant propagation.
- `SEM042` for detection-context misuse, `SEM043` for statically provable math-domain hazards, and `SEM039`/`SEM040` for selected list hazards.
- Second Life and versioned OpenSim target profiles, plus a static compatibility corpus and live-runbook.

The important gap is not a lack of constants. The canonical definitions already describe structured parameter sets for several LSL APIs. The import path currently flattens much of that information into signatures and constant declarations, so the analyzer does not understand parameterized-list contracts such as particle-system rules.

See [diagnostics](diagnostics.md), [target compatibility](target-compatibility.md), [metadata provenance](../data/README.md), and the [Particle System Analyzer design](architecture/particle-system-analysis.md).

## P0 — manual evidence collection

The owner-operated checklist is maintained separately in [Manual P0 checklist](manual-p0-checklist.md).

### P0.1. Complete target compiler/runtime evidence — existing issue #157

The eight-row target matrix must distinguish static catalogue coverage from actual compiler/runtime observations. The project already records an owner-reported successful in-world pass from 2026-12-05, but the committed matrix remains `not_run` until exact per-target metadata and per-fixture run records are present.

Required evidence includes:

- Second Life Mono, LSO and LSL-on-Luau where the region exposes that target.
- OpenSim XEngine/YEngine rows only where the exact historical/current build can be provisioned.
- Exact compiler/runtime/viewer versions, source fixture hashes, configuration, compile output and runtime observations recorded separately.
- Unavailable/retired targets marked blocked or untestable, never silently counted as passed.

Issue: [#157 — Validate target profiles against real Second Life and OpenSim runtimes](https://github.com/mindwork64/neolint/issues/157).

### P0.2. Verify target-specific state-change behavior — existing issue #158

Run the isolated global-function state-change and historical Mono workaround probes against obtainable targets. Compile acceptance and runtime behavior are separate observations. Keep diagnostics gated to the targets for which evidence exists.

Issue: [#158 — Verify and refine target-specific state-change diagnostics](https://github.com/mindwork64/neolint/issues/158).

### P0.3. Particle-system compiler and viewer observations

The Particle System Analyzer can be implemented statically from the published schema and documented contracts. Manual checks are still required to confirm compiler/runtime differences and viewer-dependent effects before enabling claims outside the verified target.

The owner checklist covers:

- Both `llParticleSystem` and `llLinkParticleSystem`.
- Parameter-pair parsing, wrong types, unknown selectors, duplicate selectors and malformed lists.
- Numeric boundaries and enum/flag acceptance.
- Interpolation, DROP, FOLLOW_SRC, TARGET_POS/TARGET_LINEAR, FOLLOW_VELOCITY and RIBBON interactions.
- Target fallback, texture inventory resolution and link selection.
- Emitter replacement/shared state, finite emitter age, prim-property updates, omega orientation, culling and viewer particle limits.

Do not turn viewer-dependent observations or low-confidence historical notes into hard errors.

## P1 — automated implementation roadmap

### P1.1. Preserve structured LSL parameter metadata

Extend the upstream metadata ingestion so the generated repository data retains, at minimum:

- Parameter-set/ruleset identity.
- Parameter selector name and numeric ID.
- Expected value type.
- Enum domain and flag domain.
- Numeric/vector ranges and defaults where supplied.
- Deprecated/private/unimplemented markers and source provenance.
- Function-argument binding to the relevant ruleset.

The source is the pinned official `secondlife/lsl-definitions/lsl_definitions.yaml`, not an ad-hoc hand-written PSYS table. The `ParticleParam`, `ParticleFlag`, `ParticleBlendFunc`, `ParticleSourcePattern` groups and `particle-params` ruleset already describe most of the required structure. The particle section in the repository's pinned snapshot (upstream commit `eb8354a3984ea31123ea3f69259ed99b9edb3f05`) was compared with upstream `main` at `680dd394246e35e014c55ead55dc192022c837d9`; the Particle System metadata section is identical.

Generation must remain deterministic, offline at lint time, source-pinned and testable. Do not silently discard unsupported metadata fields.

### P1.2. Add a generic ruleset validator, using Particle System as the first client

Implement shared machinery for arguments that contain parameterized lists. First clients are:

- `llParticleSystem(list rules)`
- `llLinkParticleSystem(integer link, list rules)`

Initial supported input should be deliberately bounded: literal lists and expressions that the existing constant evaluator can prove. For dynamic lists, mutable variables, unresolved function results, malformed expressions or resource-budget exhaustion, fail closed and emit no speculative finding.

The first structural checks should cover:

- Odd number of list elements (a selector without its data value).
- A selector that is statically known but is not part of the selected ruleset.
- A value whose statically known type conflicts with the metadata's `value-type`.
- Invalid statically known enum values.
- Invalid statically known flag bits where the metadata defines the supported mask.

Do not assume duplicate selectors are invalid or define last-write/first-write behavior until the compiler contract is verified. Record duplicates as a research case first.

The `link` argument of `llLinkParticleSystem` is separate from the rules list and should use the existing `Links` enum semantics where available.

### P1.3. Particle parameter ranges and local value semantics

Apply only metadata-backed constraints to statically known values. Initial candidates include:

- Alpha and glow values: `[0, 1]`.
- Particle lifetime: `[0, 30]` seconds.
- Start/end scale X/Y: `[0.03125, 4]` metres; Z is ignored by the documented sprite model.
- Acceleration vector components: `[-100, 100]`.
- Angle values: use the documented `[0, PI]` contract after confirming the exact target behavior.

Do not invent a range for parameters that have no authoritative bound. In particular, the Wiki's 50-metre `PSYS_SRC_BURST_RADIUS` maximum is described as a forum test, not a strong normative contract; keep it out of an error rule until independently confirmed.

### P1.4. Particle cross-parameter analysis

After structural and range validation, add conservative checks for combinations that make supplied settings ineffective or produce a documented non-rendering configuration.

Candidates:

| Condition | Documented effect | Initial diagnostic posture |
|---|---|---|
| END_COLOR / END_ALPHA without `PSYS_PART_INTERP_COLOR_MASK` | End color/alpha are not used | Warning about ineffective settings |
| END_SCALE without `PSYS_PART_INTERP_SCALE_MASK` | End scale is not used | Warning about ineffective setting |
| `PSYS_SRC_PATTERN_DROP` with radius or burst-speed settings | DROP overrides these values to zero | Info/warning about overridden settings |
| `PSYS_PART_FOLLOW_SRC_MASK` with burst radius | FOLLOW_SRC disables burst radius | Info about ignored setting |
| `PSYS_PART_TARGET_LINEAR_MASK` with attributes it explicitly ignores | Those attributes do not affect the linear-target mode | Info/warning about ignored settings |
| Target flags with no explicit target key | Particle target falls back to the emitting prim | Advisory; not an error |
| Target key without either target flag | Target key has no targeting effect | Advisory |
| FOLLOW_VELOCITY with provably zero particle velocity and no force/target movement | Particles are not rendered | Warning only when the full zero-velocity condition is provable |
| `PSYS_SRC_PATTERN_ANGLE_CONE_EMPTY` | Incomplete implementation behaves like DROP | Low-severity compatibility/advisory note |

The analyzer must not report a conflict merely because a value is absent: defaults may be meaningful. It must also distinguish a parameter that is ignored from an invalid parameter.

### P1.5. Other small, evidence-backed LSL rules

After the first Particle System structural slice, implement the following small candidates:

1. Negative constant indices for built-ins whose documented index contract disallows negative values (start with `llDetected*`; add other APIs only with per-function evidence). Do not apply a blanket negative-index rule to list and substring APIs.
2. Decimal integer literals outside signed 32-bit range, with correct unary-minus handling for `-2147483648`; do not predict the implementation-specific wrapped value.
3. Index-returning search functions such as `llListFindList` and `llSubStringIndex` used directly as booleans. Recognize correct comparisons and the documented bitwise-`~` idiom as negative controls.
4. Constant out-of-range arguments for `llSensor`/`llSensorRepeat`, with target scope and exact range backed by the canonical contract.

These are separate rules, with independent specifications and regression fixtures. Do not bundle them into the Particle System analyzer.

### P1.6. Reduce unfixable SEM025 noise

Review the policy for unused parameters of canonical event handlers. Event signatures are fixed by the runtime; deleting an unused event parameter is not a valid fix. Prefer keeping unused-parameter diagnostics for user-defined functions while excluding canonical event parameters by default, or introducing an explicit opt-in setting for event parameters. Preserve malformed/unknown extension-event fail-closed behavior.

## P2 — cross-event and lifecycle analysis

These require more than local AST inspection and should be approached only after P1 proves the value of the shared ruleset/data-flow foundation.

| Candidate | Required analysis | Notes |
|---|---|---|
| `llMessageLinked` self-feedback loops | Event-to-call graph, link receiver semantics and bounded cycle reasoning | Start with obvious self-targeted forwarding from `link_message`; do not claim arbitrary loops are proven |
| Runtime permissions | Permission request/grant/revocation state across events and helper calls | Model permissions as state, not as mere presence of `llRequestPermissions` |
| HTTP request/response correlation | Request-handle assignment and matching `http_response` IDs | Include `NULL_KEY`/throttle path and responses delivered to scripts in the same prim |
| Dataserver request correlation | Query handle matching across requests and `dataserver` | Keep per-request and per-handler boundaries explicit |
| Sensor lifecycle | Active repeating-sensor state and replacements | A second call may be intentional reconfiguration; no blanket multiple-call warning |
| Listener lifecycle | Handle tracking, same-filter reuse, removal and state/reset cleanup | A call count is not a listener count |

## P3 — advisory and performance research

Keep these out of the default error stream. They are either heuristic or dependent on viewer/runtime/scene state:

- Listener accumulation and the 65-listen ceiling (the existing R1/R2 candidates).
- Unfiltered channel-0 listeners (recommendation, not correctness error).
- Viewer-wide particle starvation/culling and the nominal 4096 particle preference/limit.
- Ribbon visibility/orientation caveats that depend on actual motion and viewer rendering.
- Emitter reset behavior after unrelated prim-property updates.
- `PSYS_SRC_OMEGA` viewer-dependent orientation behavior.
- Literal-list out-of-range extraction where the documented result is a normal empty/default value (`llList2String`, etc.).

The initial `llSetTimerEvent` negative-argument proposal remains rejected as a rule until an authoritative behavior contract exists. Do not invent a "minimum timer interval" rule from undocumented assumptions.

## Rule acceptance standard

Every new diagnostic needs a concise rule specification with:

1. Exact source page and revision/commit, retrieval date and immutable evidence.
2. Target/compiler scope and confidence level.
3. Explicit trigger condition, exclusions and uncertainty boundaries.
4. Positive, negative and boundary test fixtures.
5. Existing-rule overlap analysis.
6. Compiler/runtime evidence where the claim is target-dependent.
7. Severity rationale and an explanation developers can act on.

AST/Legacy comparison is not an oracle for expected language behavior: both engines can miss the same issue. Documentation, canonical metadata and isolated compiler/runtime probes provide independent evidence.

## Suggested delivery sequence

1. Merge this documentation baseline.
2. Implement P1.1 metadata preservation with generator tests.
3. Implement P1.2 structural validation for particle parameter lists.
4. Implement P1.3 ranges and enum/flag checks.
5. Implement P1.4 cross-parameter rules in small, independently testable slices.
6. Implement P1.5 rules independently.
7. Resolve P1.6 SEM025 policy.
8. Start P2 only after corpus feedback and false-positive review.

P0 evidence collection runs alongside this sequence. A target-specific rule is enabled only for target profiles with adequate evidence.


## GitHub tracking map

Priority and work-type facets are reflected in issue titles so the queue can be scanned without opening every issue. The repository currently has only the standard `enhancement`, `documentation` and `priority: low` labels; the workflow facets below are therefore also written in each issue body. The intended dedicated labels are `priority: P0`–`priority: P3`, `offline`, `inworld`, `docs`, `compiler`, `viewer`, `metadata`, `analysis`, `performance`, `advisory` and `lifecycle`.

### P0 — manual evidence

- [#157 — target compiler/runtime matrix](https://github.com/mindwork64/neolint/issues/157)
- [#158 — target-specific state-change behavior](https://github.com/mindwork64/neolint/issues/158)
- [#168 — Particle System compiler/runtime/viewer probes](https://github.com/mindwork64/neolint/issues/168)

### P1 — offline implementation

- [#178 — source-pinned LSL caveat evidence catalogue](https://github.com/mindwork64/neolint/issues/178)
- [#169 — preserve structured LSL parameter/ruleset metadata](https://github.com/mindwork64/neolint/issues/169)
- [#170 — generic parameterized-list ruleset validator](https://github.com/mindwork64/neolint/issues/170)
- [#171 — Particle System enum, flag and numeric domains](https://github.com/mindwork64/neolint/issues/171)
- [#172 — Particle System cross-parameter interactions](https://github.com/mindwork64/neolint/issues/172)
- [#173 — negative constant indices](https://github.com/mindwork64/neolint/issues/173)
- [#174 — decimal integer literal range](https://github.com/mindwork64/neolint/issues/174)
- [#175 — search-result functions used as booleans](https://github.com/mindwork64/neolint/issues/175)
- [#176 — `llSensor`/`llSensorRepeat` argument bounds](https://github.com/mindwork64/neolint/issues/176)
- [#177 — `SEM025` event-parameter policy](https://github.com/mindwork64/neolint/issues/177)

### P2 — deeper semantic analysis

- [#179 — `llMessageLinked` self-feedback](https://github.com/mindwork64/neolint/issues/179)
- [#180 — runtime permission grants/revocations](https://github.com/mindwork64/neolint/issues/180)
- [#181 — HTTP request/response correlation](https://github.com/mindwork64/neolint/issues/181)
- [#182 — HTTP URL and option constraints](https://github.com/mindwork64/neolint/issues/182)
- [#183 — dataserver query correlation](https://github.com/mindwork64/neolint/issues/183)
- [#184 — `llSensorRepeat` lifecycle](https://github.com/mindwork64/neolint/issues/184)
- [#185 — `llListen` handles and 65-listen ceiling](https://github.com/mindwork64/neolint/issues/185)

### P3 — optional advisory/research

- [#186 — unfiltered channel-0 listener advisory](https://github.com/mindwork64/neolint/issues/186)
- [#187 — out-of-range `llList2*` advisory evaluation](https://github.com/mindwork64/neolint/issues/187)
- [#188 — viewer-dependent Particle System rendering/performance](https://github.com/mindwork64/neolint/issues/188)
- [#189 — event-queue overflow caveats](https://github.com/mindwork64/neolint/issues/189)

Issues #157 and #158 predate this roadmap and remain the tracking records for
their respective manual P0 tasks; they are not duplicated.
