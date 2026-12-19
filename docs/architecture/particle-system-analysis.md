# Particle System Analyzer — design brief

- **Status:** planned; not implemented.
- **Baseline:** NeoLint `main` at `30736a1c595e4e3905a9acfdb82220ee11aa05ed`.
- **Scope:** `llParticleSystem` and `llLinkParticleSystem`, their structured rule/data lists, and statically provable interactions.

**Tracking:** [#169 metadata ingestion](https://github.com/mindwork64/neolint/issues/169), [#170 structural validation](https://github.com/mindwork64/neolint/issues/170), [#171 domains/ranges](https://github.com/mindwork64/neolint/issues/171), [#172 cross-parameter analysis](https://github.com/mindwork64/neolint/issues/172), [#168 manual P0 probes](https://github.com/mindwork64/neolint/issues/168), [#188 viewer/performance research](https://github.com/mindwork64/neolint/issues/188).

## 1. Why this is a separate analyzer

The two functions accept a list, but that list is not an arbitrary sequence. It is a small declarative configuration language:

```lsl
[
    PSYS_PART_FLAGS, flags,
    PSYS_SRC_PATTERN, pattern,
    PSYS_PART_START_COLOR, <1.0, 0.0, 0.0>,
    PSYS_PART_MAX_AGE, 2.0
]
```

The general LSL signature checker can establish that the call has a `list` argument. The existing list rules (`SEM039`, `SEM040`) cover nested-list and list-comparison hazards. Neither checks the particle rule/value grammar, parameter-specific types, ranges, enums, flags or relationships between settings.

This is therefore not a missing generic type check. It is an API-specific semantic analyzer backed by a reusable ruleset mechanism.

## 2. Upstream metadata already exists

The canonical source is the official [secondlife/lsl-definitions](https://github.com/secondlife/lsl-definitions) repository and its `lsl_definitions.yaml`.

The repository's current canonical LSL snapshot is pinned in [data/README.md](../../data/README.md) to upstream commit:

`eb8354a3984ea31123ea3f69259ed99b9edb3f05` (2026-11-17).

The upstream `main` head inspected on 2026-12-19 was:

`680dd394246e35e014c55ead55dc192022c837d9`.

The Particle System metadata section was byte-for-byte identical between the pinned YAML and the inspected upstream `main`. This does not mean the whole YAML file or the rest of the LSL catalogue is unchanged; it means the source metadata needed for this analyzer is already present in the pinned snapshot.

The relevant schema groups are:

| Metadata group | Meaning |
|---|---|
| `ParticleParam` | Parameter selector dictionary; `PSYS_*` |
| `ParticleFlag` | Bit flags; `PSYS_PART_*` |
| `ParticleBlendFunc` | Blend-function enum; `PSYS_PART_BF_*` |
| `ParticleSourcePattern` | Source-pattern enum; `PSYS_SRC_PATTERN_*` |
| `particle-params` | Ruleset binding for particle parameter lists |

The `particle-params` ruleset declares a table keyed by `ParticleParam`, with `ParticleFlag` as its flag enum, `flags` as the flag field, and `_MASK` as the flag-mask suffix. Individual parameters carry metadata such as selector ID, `value-type`, enum domain, defaults and ranges.

Both canonical function definitions bind their rules argument to this ruleset:

- `llParticleSystem(list rules)`
- `llLinkParticleSystem(integer link, list rules)`

The latter also annotates its `link` argument with `Links` enum semantics.

### Current ingestion gap

At the baseline commit:

- `data/lsl-builtins.txt` contains normalized function signatures and constants.
- `src/builtins.rs` parses those flat definitions into function, event and constant catalogues.
- `scripts/update-lsl-builtins.sh` downloads the canonical YAML as a temporary input for deprecated-function extraction, but does not vendor the structured YAML or generate a ruleset catalogue from it.
- `src/ast_semantic/rules/list_semantics.rs` handles nested lists and list equality, not parameterized API lists.

The importer therefore drops the metadata that would make this analyzer straightforward. P1.1 in the [roadmap](../roadmap.md) is to preserve it, not to hand-maintain a second PSYS table.

## 3. Analysis pipeline

### 3.1. Recognize the call

Resolve the callee to the canonical built-in definition after user-defined-name shadowing and target catalogue selection. Analyze the correct argument only:

- `llParticleSystem`: argument 0.
- `llLinkParticleSystem`: argument 1; argument 0 remains the link selector.

Unknown/shadowed functions, malformed calls, parser errors and unreliable preprocessing must fail closed.

### 3.2. Decode a parameter list

The initial implementation should analyze a literal list whose elements can be inspected independently. Treat it as ordered pairs:

`[selector1, value1, selector2, value2, ...]`.

The first structural checks are:

- Odd element count: last selector has no corresponding value.
- Selector statically resolves to a member of `ParticleParam`.
- Value has a statically known type compatible with that selector's `value-type`.
- Enum-valued parameters resolve to members of their documented enum when statically known.
- Bitfield values use the documented flag set; detect unknown bits only when the value is statically evaluable.

The empty list is valid and disables the emitter. Do not report it as an error.

Do not define duplicate-selector semantics without compiler evidence. The source schema does not by itself establish whether duplicates are rejected, first-wins, last-wins or normalized. Until confirmed, duplicate selectors belong in the manual probe set, not in an enabled diagnostic.

### 3.3. Evaluate only what is provable

Reuse existing constant evaluation for:

- Integer/float literals and side-effect-free constant expressions.
- Known canonical constants, respecting shadowing.
- Vector literals/components whose values are all known.
- Bitwise OR combinations of known flag constants.
- Strings and literal keys where their source value is available.

Do not execute user functions, read inventory, resolve texture assets, infer mutable variables or guess runtime state. If any needed selector/value is dynamic, skip the conclusion for that pair or interaction.

Bound traversal and evaluation work. Budget exhaustion suppresses particle findings rather than emitting partial conclusions.

## 4. Ruleset contract

The analyzer should derive facts from metadata rather than hard-code every selector number and type. The following table illustrates the current schema contract; it is not a separate source of truth.

| Selector family | Expected value type | Additional semantics |
|---|---|---|
| `PSYS_PART_FLAGS` | integer | OR-combined `ParticleFlag` mask |
| `PSYS_SRC_PATTERN` | integer | `ParticleSourcePattern` enum |
| `PSYS_PART_BLEND_FUNC_SOURCE/DEST` | integer | `ParticleBlendFunc` enum |
| `PSYS_PART_START/END_COLOR` | vector | Color values |
| `PSYS_PART_START/END_ALPHA` | float | Range `[0,1]` |
| `PSYS_PART_START/END_GLOW` | float | Range `[0,1]` |
| `PSYS_PART_START/END_SCALE` | vector | X/Y range `[0.03125,4]`; Z ignored for sprite size |
| `PSYS_PART_MAX_AGE` | float | Range `[0,30]` seconds |
| `PSYS_SRC_ACCEL` | vector | Each component `[-100,100]` |
| `PSYS_SRC_ANGLE_BEGIN/END` | float | Wiki documents `[0, PI]`; verify target scope |
| `PSYS_SRC_TARGET_KEY` | key | Target object/prim/avatar key |
| `PSYS_SRC_TEXTURE` | asset/string | Inventory name or texture asset UUID |
| `PSYS_SRC_OMEGA` | vector | Region-coordinate angular behavior |
| `PSYS_SRC_MAX_AGE` | float | Zero means an emitter with infinite duration |
| `PSYS_SRC_BURST_RATE` | float | Zero means emit as fast as the viewer can |

A missing metadata range is not permission to invent one. For example, the Wiki's statement that burst radius has a maximum of 50 is attributed to an old forum test; do not enforce it as a hard semantic error without stronger evidence.

## 5. Cross-parameter rules

These are separate from structural validation. They must be reported only when both the controlling flag/pattern and the affected value are known.

| Known configuration | Documented behavior | Candidate diagnostic |
|---|---|---|
| END_COLOR or END_ALPHA without `PSYS_PART_INTERP_COLOR_MASK` | End values are used only when color interpolation is enabled | Warn that values are ineffective |
| END_SCALE without `PSYS_PART_INTERP_SCALE_MASK` | End scale is used only when scale interpolation is enabled | Warn that value is ineffective |
| `PSYS_SRC_PATTERN_DROP` plus burst radius/speed settings | DROP overrides radius and min/max speeds to zero | Explain overridden settings |
| `PSYS_PART_FOLLOW_SRC_MASK` plus burst radius | FOLLOW_SRC disables the burst-radius rule | Explain ignored setting |
| `PSYS_PART_TARGET_LINEAR_MASK` plus ignored pattern/motion settings | Linear targeting ignores non-DROP patterns, radius, burst speeds, angles, omega, acceleration and wind | Explain ignored settings |
| `PSYS_PART_TARGET_POS_MASK` or `PSYS_PART_TARGET_LINEAR_MASK` without `PSYS_SRC_TARGET_KEY` | Particles target the emitting prim if no valid target is supplied | Advisory, not an error |
| `PSYS_SRC_TARGET_KEY` without either target flag | Target key has no targeting role | Advisory |
| `PSYS_PART_FOLLOW_VELOCITY_MASK` with provably zero velocity | Zero-velocity particles are not rendered; source-following does not count as velocity | Warning only if DROP/zero-speed and lack of acceleration, wind and target movement are all proven |
| `PSYS_SRC_PATTERN_ANGLE_CONE_EMPTY` | Wiki describes an incomplete implementation that behaves like DROP | Compatibility advisory |

Do not warn merely because an optional parameter is absent. Defaults may be meaningful. Distinguish invalid configuration from valid configuration containing ineffective values.

### Explicitly not a first-pass rule

- Blend-function combinations can expose transparent texture regions, but the outcome depends on texture pixels and rendering. Do not guess without texture-content analysis.
- Ribbon rendering depends on motion direction, prim orientation, scale and viewer behavior. A generic static warning would be noisy.
- A target avatar is approached at its bounding-box center. This is a design caveat, not normally a statically incorrect parameter list.
- Viewer culling and particle starvation depend on viewer settings and scene load, not only on the source.

## 6. Emitter lifecycle and viewer caveats

These belong in documentation and manual tests before any static rule is proposed:

1. Each prim has one particle emitter. Calls from different scripts in the same prim modify the same emitter state.
2. Calling either particle function replaces the emitter's current configuration; an empty list turns it off.
3. `llLinkParticleSystem` can set the emitter on another prim in the linkset. Texture names must exist in the target/emitter prim inventory; a UUID can be used instead.
4. The Wiki records a viewer bug where prim-property updates may reset an emitter with non-zero `PSYS_SRC_MAX_AGE`.
5. `PSYS_SRC_OMEGA` is relative to region axes; its orientation is viewer-maintained and may differ between observers.
6. Small emitters and individual particles can be culled by the viewer according to size/distance.
7. The Wiki describes a normal client particle preference/limit around 4096 across visible systems, but that is viewer/global context, not a per-script static limit.
8. Ribbon particles are not camera-facing, need rendered segment length and use scale Y for visibility-distance calculations.
9. `PSYS_PART_FOLLOW_VELOCITY_MASK` has no effect on ribbons.
10. A `LINK_ROOT` caveat exists for single-prim objects; link-number meaning also changes with seated avatars.

NeoLint currently analyzes one script as an independent compilation unit and does not have a model of every script sharing an in-world prim. Therefore it must not claim to detect arbitrary cross-script emitter overwrites.

## 7. Target policy

The rule metadata is sourced from canonical Second Life definitions. That does not prove every behavioral detail for Mono, LSO, LSL-on-Luau, OpenSim XEngine or YEngine.

- First build the analyzer against the canonical Second Life contract.
- Gate behavioral/interactions diagnostics by target until manual compiler/runtime evidence supports them.
- Use the existing [target compatibility matrix](../target-compatibility.md) and [manual P0 checklist](../manual-p0-checklist.md).
- Record target/compiler output separately from viewer appearance. A compile pass is not proof that a particle effect renders as expected.

## 8. Test design

The automated test corpus should contain:

- Minimal valid `llParticleSystem` and `llLinkParticleSystem` configurations.
- Empty list (valid stop command).
- Odd/even list lengths.
- Every known selector and its correct/incorrect type.
- Every enum and flag, valid combinations and unknown bits.
- Numeric boundary values and just-outside values.
- Constant expressions versus mutable/dynamic expressions.
- Shadowed constants and user-defined functions with built-in-like names.
- END parameters with and without their interpolation flags.
- DROP, FOLLOW_SRC, TARGET_LINEAR, TARGET_POS and FOLLOW_VELOCITY interactions.
- RIBBON and `ANGLE_CONE_EMPTY` cases.
- Parser/preprocessor damage and evaluation-budget exhaustion.

Every interaction needs both a positive diagnostic test and a negative control that must remain clean. Unknown or dynamic inputs should be explicit fail-closed controls.

## 9. Definition of done

The first production slice is complete when:

- The canonical YAML import preserves the full ruleset metadata deterministically.
- Metadata generation tests detect dropped/changed selector IDs, types, enum domains and ranges.
- The analyzer checks literal parameter lists for structural shape, selector, type, enum/flags and supported ranges.
- `llParticleSystem` and `llLinkParticleSystem` are both covered, with separate link-argument tests.
- Dynamic lists and unsupported expressions fail closed.
- The documentation and diagnostic catalogue state exact target scope and limitations.
- No viewer-dependent rule is enabled solely from a static guess.

Cross-parameter rules are a following increment, not a reason to delay the structural validator.
