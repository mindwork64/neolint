# Target compiler/runtime compatibility

NeoLint's target profiles select API catalogues and a limited set of
target-specific semantic rules. They do **not** make NeoLint a compiler and
they do not prove that a simulator accepts or executes a script.

This page defines the reproducible compatibility corpus and distinguishes
three separate evidence levels:

1. **Static catalogue coverage** — NeoLint's own tests and pinned API data.
2. **NeoLint baseline** — diagnostics produced by a specific NeoLint build for
   the checked-in fixtures and selected target/version.
3. **Live compiler/runtime validation** — the exact target compiler and
   simulator are used to compile (and, where safe and relevant, execute) the
   same fixtures. Only this level confirms compatibility with that runtime.

A static or baseline pass must never be reported as a live compiler pass.

## Current matrix

The machine-readable source of truth is
[compatibility/target-profiles/matrix.json](../compatibility/target-profiles/matrix.json).
Every row pins the upstream catalogue source commit. The OpenSim version labels
in the table identify upstream source tags/API snapshots, not a live simulator
build. Full source revisions and the mapping to the generated catalogues are
also listed in [data/README.md](../data/README.md). The current live-validation
state is:

| Target selector | Runtime/compiler | Catalogue snapshot | Live status |
| --- | --- | --- | --- |
| `second-life-mono` | Second Life / Mono | Canonical Linden Lab LSL definitions | Not run |
| `second-life-lso` | Second Life / LSO | Canonical Linden Lab LSL definitions | Not run |
| `second-life-luau` | Second Life / LSL-on-Luau | Canonical Linden Lab LSL definitions | Not run |
| `opensim-xengine` | OpenSim 0.9.2.2Dev source / XEngine | XEngine API20 | Not run; historical engine |
| `opensim-yengine` | OpenSim 0.9.2.2Dev source / YEngine | YEngine API20 | Not run |
| `opensim-yengine` | OpenSim 0.9.3.0Dev source / YEngine | YEngine API22 | Not run |
| `opensim-yengine` | OpenSim 0.9.3.1Dev source / YEngine | YEngine API23 | Not run |
| `opensim-yengine` | Pinned development snapshot / YEngine | YEngine API24 (`master-2026-11-25`) | Not run |

“Not run” means that no target-wide live result with the required exact runtime
and compiler build identifiers is recorded. It is not a pass. XEngine was
removed from OpenSimulator's current release line in 0.9.3.0; the historical
0.9.2.2 target remains in the static matrix, but no matching live environment
has been provisioned.

The previously recorded Firestorm 6.6.17.70368 Lazy List compile/runtime
smoke test is deliberately not counted as a target-profile validation. It
covered a specific Firestorm parser/preprocessor feature, not the target API,
events, constants, overloads or semantic behavior across the Mono profile.

## Fixture corpus

The corpus lives in
[compatibility/target-profiles/cases](../compatibility/target-profiles/cases)
and is versioned together with the manifest.

| Case | Coverage |
| --- | --- |
| `standard-lsl-surface` | Standard LSL built-ins, typed arguments and standard events |
| `opensim-ossl-overloads` | OSSL function overloads and return-type inference |
| `opensim-events-constants` | OpenSim event and constant availability across API versions |
| `opensim-api-version-delta` | Three- and four-argument `llLinkPlaySound` signatures |
| `second-life-target-semantics` | `print()` and state changes from user-defined functions |

The OSSL fixture tests the compiler/API surface only. Whether an OSSL function
is enabled on a particular region depends on simulator security configuration
and permissions. A catalogue hit must not be interpreted as permission to
execute the function. Runtime results for OSSL calls must record the applicable
region permissions separately.

The second-life semantic fixture intentionally probes behavior for which
NeoLint gates diagnostics by target. An absent NeoLint warning on LSO or Luau
is not evidence that the official compiler accepts the construct.

## Generate the NeoLint static baseline

Build the CLI, then run the corpus against every selector/version row in the
manifest:

```sh
cargo build --locked --bin neolint
python3 scripts/run_target_compatibility.py \
  --binary target/debug/neolint \
  --output target/target-compatibility/neolint-baseline.json
```

The runner records the NeoLint version and commit, manifest and fixture
SHA-256 hashes, exact target selector/API version, exit code and JSON
diagnostics. It supports repeatable `--profile` and `--case` filters to run a
smaller subset.

The output is written beneath `target/`, which is ignored by Git. It is a
**NeoLint static baseline only**. The report contains
`runtime_validation_performed: false`; it cannot satisfy the live-validation
acceptance criteria by itself.

## Record a live run

For every actual viewer/simulator test, copy
[run-record.template.json](../compatibility/target-profiles/run-record.template.json)
to a new file under `compatibility/target-profiles/results/` and fill it with
observed values. Keep one record per exact runtime/compiler build and target
configuration.

A complete record must include:

- UTC test date; target selector and OpenSim API version, where applicable.
- Exact simulator/runtime build and exact script compiler version/build.
- Viewer name and version, operating system, grid/simulator identity and
  script-engine configuration.
- OSSL region permissions when an OSSL fixture is compiled or executed.
- NeoLint version, 40-character commit, exact arguments/configuration.
- SHA-256 of the matrix manifest and each fixture, so the tested corpus is
  unambiguous.
- Per-case compiler outcome and, where meaningful and safe, runtime outcome.
  Use an explicit not-applicable explanation instead of inventing a runtime
  result for compile-only checks.

Do not use a generic label such as “Mono tested” or “OpenSim tested” without
the exact version/configuration. Do not mark skipped, inaccessible or retired
targets as passing. Use a partial/blocked outcome and explain the limitation
when a target or case cannot be exercised.

## Automated checks

The manifest and fixture corpus are checked by
`scripts/test_target_compatibility.py`. Jenkins discovers this test through
the existing Python `unittest discover` stage. The CI job validates corpus
integrity and coverage metadata; it does not attempt to provision or connect to
Second Life or OpenSimulator runtimes.
