# Manual P0 checklist — Second Life and OpenSim evidence

- **Owner:** project owner / human tester
- **Status at creation:** not run as a consolidated checklist
- **Updated:** 2026-12-19

This document contains only work that requires a human-operated Viewer, an actual Second Life region, or a provisioned OpenSim runtime. It is intentionally separate from implementation tasks. Completing it produces evidence; it does not implement NeoLint rules.

**Tracking issues:** [#157 — compiler/runtime matrix](https://github.com/mindwork64/neolint/issues/157), [#158 — state-change target behavior](https://github.com/mindwork64/neolint/issues/158), [#168 — Particle System probes](https://github.com/mindwork64/neolint/issues/168), [#191 — blocked LSL-on-Luau state-change validation](https://github.com/mindwork64/neolint/issues/191).

P0 manual validation runs **in parallel** with automated development. It is not a gate for metadata importer work, static analyzer implementation, unit tests or documentation. It is a gate for claiming target-specific behavior and enabling target-specific diagnostics.

## 1. Session preparation

- [ ] Use a disposable test object and a parcel/private region where scripts and effects are allowed.
- [ ] Do not use production objects or a public parcel without permission.
- [ ] Record the date, viewer name/version, OS, grid/runtime, region simulator channel/version, and selected compiler label.
- [ ] For OpenSim, record exact source commit/build, engine setting and API version.
- [ ] Record the exact NeoLint commit/version and command line used for the static run.
- [ ] Preserve fixture source and SHA-256; do not retype or modify test fixtures during a run.
- [ ] Keep compile outcome separate from runtime behavior and viewer rendering.
- [ ] Capture full compiler output, runtime errors/warnings and the actual observed effect.
- [ ] Mark unavailable targets/cases as BLOCKED/UNTESTABLE with a reason; never count them as PASS.

**Suggested result values:** `PASS`, `FAIL`, `BLOCKED`, `NOT RUN`, `NOT APPLICABLE`.

## 2. P0-A — Target compiler/runtime matrix (issue #157)

Run the existing [target compatibility corpus and runbook](target-compatibility.md). The machine-readable matrix is `compatibility/target-profiles/matrix.json`.

| Target row | Compiler/runtime | Manual status | Evidence file |
|---|---|---|---|
| `sl-mono` | Second Life / Mono | ☐ NOT RUN | `compatibility/target-profiles/results/sl-mono.json` |
| `sl-lso` | Second Life / LSO | ☐ NOT RUN | `compatibility/target-profiles/results/sl-lso.json` |
| `sl-luau` | Second Life / LSL-on-Luau | ☐ NOT RUN | `compatibility/target-profiles/results/sl-luau.json` |
| `opensim-xengine-api20` | OpenSim 0.9.2.2 / XEngine | ☐ NOT RUN | `compatibility/target-profiles/results/opensim-xengine-api20.json` |
| `opensim-yengine-api20` | OpenSim 0.9.2.2 / YEngine | ☐ NOT RUN | `compatibility/target-profiles/results/opensim-yengine-api20.json` |
| `opensim-yengine-api22` | OpenSim 0.9.3.0 / YEngine | ☐ NOT RUN | `compatibility/target-profiles/results/opensim-yengine-api22.json` |
| `opensim-yengine-api23` | OpenSim 0.9.3.1 / YEngine | ☐ NOT RUN | `compatibility/target-profiles/results/opensim-yengine-api23.json` |
| `opensim-yengine-api24` | Pinned 2026-11-25 YEngine snapshot | ☐ NOT RUN | `compatibility/target-profiles/results/opensim-yengine-api24.json` |

For each available target:

- [ ] Run every fixture assigned to that target in the compatibility manifest.
- [ ] Capture compile acceptance/rejection and complete diagnostics.
- [ ] Run only fixtures marked for runtime testing; capture actual output/errors.
- [ ] Record the exact target metadata and corpus hashes in the JSON run record.
- [ ] Compare the live result with the NeoLint static baseline.
- [ ] Create a separate corrective issue for every confirmed mismatch.

For Second Life, do not confuse **LSL on Lua** with the separate **Lua/SLua** compiler. If LSL-on-Luau is unavailable in the region, mark it blocked rather than substituting another language.

For OpenSim, XEngine is a historical target and may not be provisionable. Do not alter production grid settings to obtain a result.

## 3. P0-B — Target-specific state-change behavior (issue #158)

**Completed for publicly testable Second Life targets — 2026-12-19.**

- [x] Compile the direct global-function state-change probe on Second Life Mono and LSO; both reject it with `Global functions can't change state`.
- [x] Test the historical direct `if (condition) state target;` no-else form **inside a global user-defined function** on Mono and LSO; both accept and execute the transition.
- [x] Capture the compile rejection and runtime marker sequence independently.
- [x] Record Viewer, OS, grid, simulator build and compiler labels.

**Reported environment:** Firestorm Viewer 7.2.5, Windows 10, Second Life Agni, Second Life Server `2026-11-24.45447161591`, compiler targets Mono and LSO. The conditional probe emitted `NEOLINT-IF-STATE-FAILED` followed by `NEOLINT-IF-STATE-OK`; the first marker means execution continued after the function call, and the second confirms entry into the target state.

OpenSim state-change behavior was not tested and remains explicitly unverified; no OpenSim diagnostics are enabled by this evidence.

**LSL-on-Luau is not part of #158's acceptance criteria** because it is not broadly available for public testing. Its state-change probes are tracked separately as [#191 — blocked LSL-on-Luau state-change validation](https://github.com/mindwork64/neolint/issues/191).

Issue: [#158 — Verify and refine target-specific state-change diagnostics](https://github.com/mindwork64/neolint/issues/158).

## 4. P0-C — Particle System behavior probes

This is the manual evidence required for the planned Particle System Analyzer. The static analyzer can be developed before these tests are complete; target-specific claims must wait for the corresponding evidence.

### Test object setup

- [ ] Prepare one disposable emitter prim.
- [ ] For `llLinkParticleSystem`, prepare at least one child prim and a known texture in the target prim's inventory.
- [ ] Prepare two scripts in the same prim to test shared emitter state.
- [ ] Use a simple, known-good texture and a minimal baseline effect.
- [ ] Keep one behavior under test per script/fixture where practical.
- [ ] Record Viewer particle preference/limit and whether particles are globally disabled.

### Structural and compiler probes

For each available compiler target, record the result. Do not assume a malformed or out-of-range configuration is rejected unless the compiler actually demonstrates it.

- [ ] Compile a valid minimal `llParticleSystem` configuration.
- [ ] Compile a valid minimal `llLinkParticleSystem` configuration.
- [ ] Compile an empty list; run it and verify that it removes/stops the emitter.
- [ ] Probe a rule list with an odd number of elements.
- [ ] Probe a selector that is not a known `PSYS_*` parameter.
- [ ] Probe a known selector with a wrong value type.
- [ ] Probe a duplicate selector; record behavior without assuming first-wins/last-wins.
- [ ] Probe unknown flag bits and enum values.
- [ ] Probe every documented numeric boundary and values just outside each boundary.
- [ ] Record whether acceptance differs between Mono, LSO, LSL-on-Luau and each tested OpenSim engine.

### Visual and cross-parameter probes

- [ ] **Interpolation:** compare END_COLOR/END_ALPHA with and without `PSYS_PART_INTERP_COLOR_MASK`.
- [ ] **Scale interpolation:** compare END_SCALE with and without `PSYS_PART_INTERP_SCALE_MASK`.
- [ ] **DROP:** set non-zero burst radius and speeds, then confirm that DROP emits particles as if those values were zero.
- [ ] **FOLLOW_SRC:** set a non-zero burst radius and compare behavior with and without `PSYS_PART_FOLLOW_SRC_MASK`.
- [ ] **TARGET_LINEAR:** compare a configuration with non-DROP pattern/motion settings against the same target-linear configuration without those settings.
- [ ] **TARGET_POS:** test a valid target, missing target and invalid/out-of-range target; record whether particles fall back to the emitter.
- [ ] **FOLLOW_VELOCITY:** test DROP/zero initial velocity without other forces; then repeat with acceleration, wind or target motion. Record whether particles render.
- [ ] **RIBBON:** test horizontal movement and movement only along local Z; record orientation, segment length and visibility behavior.
- [ ] **ANGLE_CONE_EMPTY:** compare its actual behavior to DROP; record target-specific implementation.
- [ ] **OMEGA:** test rotation relative to region axes, then reset with ZERO_VECTOR long enough for the viewer to render; compare observations across viewers if possible.
- [ ] **Finite emitter age:** set non-zero `PSYS_SRC_MAX_AGE`, update another prim property and observe whether the emitter restarts.
- [ ] **Texture lookup:** verify that a named texture must be in the target emitter prim for `llLinkParticleSystem`; repeat using a texture UUID.
- [ ] **Link targeting:** test a child prim, root prim, `LINK_THIS`, `LINK_SET` and the single-prim `LINK_ROOT` caveat.
- [ ] **Shared emitter state:** call `llParticleSystem` from two scripts in the same prim and record that the later configuration replaces the prior emitter.
- [ ] **Culling/starvation:** observe small-emitter culling, particle-distance culling and scene-load starvation. Record Viewer settings; do not interpret a nominal 4096 preference as a per-script hard limit.

### Particle result record

For each probe, record:

| Field | Value |
|---|---|
| Target/compiler/runtime | |
| Viewer version | |
| Simulator channel/version or OpenSim commit/engine | |
| Fixture ID and SHA-256 | |
| Compile result and full output | |
| Runtime result and full output | |
| Visual observation | |
| Viewer particle preference/limit | |
| Deviations from documented behavior | |
| Evidence attachment/screenshot/log | |

Use a separate record per target where behavior differs. A clean compile does not prove that the visual effect rendered correctly.

## 5. P0-D — Close-out rules

- [ ] Every tested target has exact environment metadata and reproducible fixture hashes.
- [ ] Compiler and runtime results are reported separately.
- [ ] Visual observations identify the viewer version and particle settings.
- [ ] Unavailable targets have explicit BLOCKED/UNTESTABLE reasons.
- [ ] Mismatches become isolated regression fixtures and separate corrective issues.
- [ ] Target-specific diagnostics remain disabled where evidence is absent.
- [ ] No rule is promoted from advisory to warning/error solely because a Wiki caveat sounds plausible.

## 6. What this checklist does not block

The following work can proceed without completing P0:

- Structured YAML metadata import and generator tests.
- Static AST analysis of literal particle parameter lists.
- Type, enum, flag and metadata-backed range checks.
- Positive/negative/boundary regression fixtures for deterministic contracts.
- Rule documentation and diagnostic design.

P0 is required before claiming live compatibility, enabling behavior-specific checks on unverified targets, or describing viewer-dependent behavior as guaranteed.
