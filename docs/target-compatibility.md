# Target compiler/runtime compatibility

NeoLint's target profiles select API catalogues and a limited set of
target-specific semantic rules. They do **not** make NeoLint a compiler and
they do not prove that a simulator accepts or executes a script.

This task distinguishes three evidence levels:

1. **Static catalogue coverage** — NeoLint's own tests and pinned API data.
2. **NeoLint baseline** — diagnostics produced by a specific NeoLint build for
   the checked-in fixtures and selected target/version.
3. **Live compiler/runtime validation** — the exact target compiler and
   simulator compile (and, where safe and relevant, execute) the same fixtures.

A static or baseline pass must never be reported as a live compiler pass.

## Current matrix

The machine-readable source of truth is
[compatibility/target-profiles/matrix.json](../compatibility/target-profiles/matrix.json).
Every target row has a stable ID, an upstream catalogue commit and a
`live_status`. OpenSim version labels identify upstream source tags/API
snapshots, not a live simulator build. Full source revisions and catalogue
mapping are also listed in [data/README.md](../data/README.md).

| Target row ID | Target selector | Compiler/runtime | Catalogue | Live status |
| --- | --- | --- | --- | --- |
| `sl-mono` | `second-life-mono` | Second Life / Mono | Linden Lab LSL definitions | Not recorded (owner-reported pass; metadata pending) |
| `sl-lso` | `second-life-lso` | Second Life / LSO | Linden Lab LSL definitions | Not recorded (owner-reported pass; metadata pending) |
| `sl-luau` | `second-life-luau` | Second Life / LSL-on-Luau | Linden Lab LSL definitions | Not recorded (owner-reported pass; metadata pending) |
| `opensim-xengine-api20` | `opensim-xengine` | OpenSim 0.9.2.2Dev / XEngine | XEngine API20 | Not recorded (owner-reported pass; historical build metadata pending) |
| `opensim-yengine-api20` | `opensim-yengine` | OpenSim 0.9.2.2Dev / YEngine | YEngine API20 | Not recorded (owner-reported pass; metadata pending) |
| `opensim-yengine-api22` | `opensim-yengine` | OpenSim 0.9.3.0Dev / YEngine | YEngine API22 | Not recorded (owner-reported pass; metadata pending) |
| `opensim-yengine-api23` | `opensim-yengine` | OpenSim 0.9.3.1Dev / YEngine | YEngine API23 | Not recorded (owner-reported pass; metadata pending) |
| `opensim-yengine-api24` | `opensim-yengine` | Pinned development snapshot / YEngine | YEngine API24 | Not recorded (owner-reported pass; metadata pending) |

A matrix value of `not_run` means that no target-wide live result with the
required exact runtime/compiler build identifiers has been committed as a
run-record JSON file. It is not a pass and does not override a separately
reported test outcome. On 2026-12-05, the project owner reported that all
in-world checks in this runbook passed. That owner-reported outcome is recorded
in PR #166 and Issue #157, but the per-target run records and exact environment
metadata are still pending; the matrix therefore remains `not_run` until the
evidence is committed. XEngine was removed from the OpenSimulator 0.9.3.0
release line; the historical 0.9.2.2 target remains in the static matrix, but a
matching live environment may no longer be available. The
[OpenSimulator scripting documentation](https://opensimulator.dev/wiki/Scripting_Documentation)
describes the XEngine/YEngine transition.

## State-change evidence for issue #158

Owner-reported in-world probes on 2026-12-19 confirmed both relevant
constructs on **Second Life Mono and LSO**:

| Construct inside a global user-defined function | Mono | LSO |
| --- | --- | --- |
| Direct `state target;` | Compile rejected: `Global functions can't change state` | Compile rejected: `Global functions can't change state` |
| Direct `if (condition) state target;` without `else` | Accepted; transition observed | Accepted; transition observed |

The conditional probe emitted `NEOLINT-IF-STATE-FAILED` and then
`NEOLINT-IF-STATE-OK`. The first line is an intentional marker immediately
after the function call; the second line confirms that the target state's
`state_entry` handler ran. It is not a failed transition.

Reported environment: Firestorm Viewer 7.2.5, Windows 10, Second Life Agni,
Second Life Server `2026-11-24.45447161591`. The owner reported both compiler
targets, Mono and LSO. The evidence is specific to these two Second Life
targets; it is not extrapolated to Luau or OpenSim.

LSL-on-Luau state-change validation is excluded from issue #158 because the
target is not broadly available for public testing. It is tracked separately
as [issue #191](https://github.com/mindwork64/neolint/issues/191). OpenSim
state-change behavior remains unverified and is not enabled by these results.

The previously recorded Firestorm 6.6.17.70368 Lazy List compile/runtime
smoke test is deliberately not counted as target-profile validation. It
covered a specific Firestorm parser/preprocessor feature, not the target API,
events, constants, overloads or semantic behavior across the Mono profile.

## In-world runbook

This is the actual manual work needed to turn a matrix row from `not_run` into
a recorded live result. Run only on a disposable test object and a test parcel
or private region. Do not use production objects or a public region whose
owner has not authorized the test.

### 1. Prepare one isolated test session

- Create a small disposable prim named `NeoLint compatibility probe` on a
  parcel where you are allowed to create objects and run scripts.
- Make sure you can edit the object's contents and scripts. Keep one fixture
  per script so a compile error in one probe cannot hide the result of another.
- Download/copy the checked-in LSL fixtures from
  [compatibility/target-profiles/cases](../compatibility/target-profiles/cases).
  Do not retype or modify them. The runner records their SHA-256 hashes.
- Start with the script's **Running** state disabled. Save/compile first; only
  enable Running or reset the script for cases marked for runtime testing.
- Keep the object and region disposable. The linkset-data probe writes one
  key named `neolint.compat.test` and the listener probe opens a channel-0
  listen handle. Delete the object after the session.

The viewer's script editor sends the source to the region on save; the region
returns compiler status and errors. Runtime errors are separate from compiler
messages and must be captured separately. See the [script editor reference](https://lsl.dev/fundamentals/script-editor/)
and the [Second Life script editor help](https://wiki.secondlife.com/wiki/Viewerhelp:Script_Editor).

### 2. Run the three Second Life compiler targets

Use a current viewer with the LSL Script Editor open on a script inside the
test object. In Viewer 26.5, choose the compiler from the dropdown at the
bottom of the editor:

| NeoLint target | Viewer compiler entry | Important distinction |
| --- | --- | --- |
| `second-life-mono` | **LSL on Mono** | LSL bytecode for Mono |
| `second-life-lso` | **LSL Legacy** | Original LSO/LSL2 target |
| `second-life-luau` | **LSL on Lua** | LSL compiled for Luau |

Do **not** select the separate **Lua** entry. That is SLua source, not LSL
compiled for Luau. The two Lua entries are available only when the region
advertises the `LuaScriptsEnabled` simulator feature. If **LSL on Lua** is
absent/disabled, mark `sl-luau` unavailable for that region; do not substitute
the Lua/SLua target. Viewer releases and third-party viewers can differ, so
record the exact viewer version and the visible compiler label. See
[Viewer 26.5 compiler targets](https://lsl.dev/fundamentals/script-editor/#compiler-targets).

For each of the three targets:

1. Open a fresh copy of the fixture in the test object's Contents.
2. Select the target shown above. Confirm the editor still identifies the
   source as LSL.
3. Leave **Running** disabled, click **Save**, and wait for the region's
   compiler response.
4. Record the full success message or every compiler error, including line
   and column. Do not translate a viewer upload/network failure into a
   compiler rejection.
5. For a runtime case, enable **Running** (or use **Reset**) and follow the
   expected observation in the fixture table below.
6. Capture runtime warnings/errors from the Script Warning/Error window and
   debug output. A clean compile alone is not a runtime pass.

Use the following tiny metadata probe on Second Life and save its output with
the run record. It records the simulator channel/version associated with the
region being tested:

```lsl
default
{
    state_entry()
    {
        llOwnerSay("Region: " + llGetRegionName()
            + " | Channel: " + llGetEnv("sim_channel")
            + " | Simulator: " + llGetEnv("sim_version"));
    }
}
```

Also capture the viewer's exact version from **Help → About**. The selected
compiler label is the compiler target identifier; the simulator version is
the in-world runtime build identifier.

### 3. Run OpenSimulator engine/API rows

OpenSimulator selects the script engine on the **simulator**, not through the
Second Life compiler dropdown. These rows require an administrator to provide
an isolated OpenSimulator build/region for the exact source revision.

| Target row | Required OpenSim source/build | Server engine setting |
| --- | --- | --- |
| `opensim-xengine-api20` | 0.9.2.2Dev, commit `22e9f41502bfe1e437263215a3abaa2d1cb4eea1` | `DefaultScriptEngine = "XEngine"` |
| `opensim-yengine-api20` | 0.9.2.2Dev, commit `22e9f41502bfe1e437263215a3abaa2d1cb4eea1` | `DefaultScriptEngine = "YEngine"` |
| `opensim-yengine-api22` | 0.9.3.0Dev, commit `8569d47c76193f4b6784f7e1f45e5575ab603b0f` | `DefaultScriptEngine = "YEngine"` |
| `opensim-yengine-api23` | 0.9.3.1Dev, commit `24cbfb284a07d0257d6d8ef3879ca59363c64a5e` | `DefaultScriptEngine = "YEngine"` |
| `opensim-yengine-api24` | Pinned master commit `a0afffdb088b8dcadc598d152daccbf23dfa650c` | `DefaultScriptEngine = "YEngine"` |

In `OpenSim.ini`, set `DefaultScriptEngine` in the `[Startup]` section to
the engine for the row, then restart the test instance/region. Do not change
this setting on a production grid. Capture the startup banner/build commit,
the effective configuration (the region console's `config show` is useful),
and the engine named in the configuration. Use a separate instance or fully
recompiled scripts when changing engines; do not assume previously compiled
script state proves which engine compiled the current source. See
[Configuring Scripting](https://opensimulator.dev/wiki/Configuring_Scripting)
and [Script Engines](https://opensimulator.dev/wiki/ScriptEngines).

Run the fixtures in the same disposable object workflow: keep Running disabled
for compile-only probes; enable/reset only where the fixture asks for runtime
observation. Use the same viewer for the whole OpenSim test session and record
its exact version. OpenSim engine identity comes from the server build and
effective `DefaultScriptEngine`, not from a viewer's Mono/LSO/Luau selector.

#### OSSL safety

The OSSL fixture calls only `osApproxEquals` and `osSlerp`. The OpenSimulator
references state that `osApproxEquals` has no threat-level check and is
allowed by default, while `osSlerp` is ThreatLevel=None and allowed by
default. These calls are pure comparisons/interpolation; they do not need a
global threat-level increase. If a local policy explicitly disables them,
record that configuration and ask the region administrator before changing
anything. Do not set a broad `OSFunctionThreatLevel` merely to make this test
pass, and do not enable unrelated OSSL functions. See
[osApproxEquals](https://opensimulator.dev/wiki/OsApproxEquals),
[osSlerp](https://opensimulator.dev/wiki/OsSlerp), and
[OpenSimulator threat levels](https://opensimulator.dev/wiki/Threat_level).

### 4. Fixture-by-fixture actions

The manifest defines the exact target rows for each fixture. The static runner
uses those IDs and skips irrelevant platform/case pairs; it no longer runs
OSSL probes on Second Life or Second Life-only probes on OpenSim.

| Fixture | Target rows | In-world action | What to record |
| --- | --- | --- | --- |
| `standard-lsl-surface` | All 8 rows | Compile, enable Running/reset. Confirm the `NEOLINT-OK` owner message. Type a short message in local chat on channel 0; confirm the object replies `NEOLINT-LISTEN`. | Compile result plus both chat observations. |
| `second-life-print` | Mono, LSO, LSL-on-Luau | Compile, then run only if compilation succeeds. | Mono is expected to reject `print()` at compile time. LSO/Luau may fail at runtime: capture the warning/error and whether `NEOLINT-PRINT-RETURNED` appeared. |
| `second-life-function-state-change` | Mono, LSO | Compile and run. | Direct state change in a global function is rejected on both verified targets. Capture the full compiler message. |
| `second-life-function-state-change-if-without-else` | Mono, LSO | Compile and run; the direct then-branch state change must be inside a global user-defined function. | Both verified targets accept and execute the transition. The probe prints `NEOLINT-IF-STATE-FAILED` after the function returns, then `NEOLINT-IF-STATE-OK` from the target state's handler. |
| `opensim-ossl-overloads` | XEngine API20 and YEngine API20/API22/API23/API24 | Compile, enable Running/reset. | Capture the `NEOLINT-OSSL` line and any OSSL permission/runtime warning. Expected comparisons are true; the output also shows the inferred rotation/vector overload results. |
| `opensim-path-update-event` | All 5 OpenSim rows | Compile. Enable Running only if a pathfinding-enabled test scene is available. | Record compiler acceptance. Runtime is `not_applicable` unless pathfinding/navmesh and an event-producing test are configured; do not treat lack of an event trigger as a compiler failure. |
| `opensim-linkset-data-event` | All 5 OpenSim rows | Compile and run on the disposable object. | XEngine/API20/API22 are expected not to expose the event/function pair; YEngine API23/API24 are the expected supported rows. On supported rows capture `NEOLINT-LINKSET-WRITE` and `NEOLINT-LINKSET-EVENT`. |
| `opensim-api-version-constant` | All 5 OpenSim rows | Compile and run. | Capture `NEOLINT-OS-APIVERSION`: expected 20 for API20, 22 for API22, 23 for API23 and 24 for API24. |
| `opensim-api-version-delta` | All 5 OpenSim rows | Compile only. The two user-defined probe functions are deliberately never called; no sound asset is needed. | Compare acceptance of 3- and 4-argument `llLinkPlaySound`: the API22 catalogue has the 3-argument overload; API23/API24 have both. Record the actual compiler result even when it differs from the static catalogue. |

The expected availability statements above describe the **pinned catalogue**,
not a promise about a live build. A live compiler mismatch is valid test
evidence and must be recorded as such; do not edit the fixture just to make it
pass.

### 5. Capture and submit the live results

For every target row actually tested:

1. Copy
   [run-record.template.json](../compatibility/target-profiles/run-record.template.json)
   to `compatibility/target-profiles/results/<target-row-id>.json`.
2. Fill the exact simulator/runtime build, compiler/engine, viewer version,
   operating system, grid/region identity and relevant server configuration.
   For Second Life, record `sim_channel` and `sim_version`; for OpenSim,
   record the exact Git commit/build and `DefaultScriptEngine`.
3. Record the exact NeoLint commit/version and command/configuration used for
   the static comparison. Keep the matrix manifest and fixture SHA-256 hashes.
4. For **every** fixture selected for that target row, record compile as
   `pass`, `fail`, or `blocked`; record runtime as `pass`, `fail`,
   `not_applicable`, or `not_run`, with the observed output/error. Do not
   infer a runtime result from a compile result.
5. Set the overall run status to `pass` only if all applicable cases passed;
   otherwise use `partial` or `blocked` and explain why.

Keep compiler output and runtime warnings verbatim in the notes or attach a
sanitized log. Do not include passwords, private grid URLs, resident UUIDs,
or other secrets. Use the result directory's README as the naming convention.
A target that cannot be provisioned (especially historical XEngine or a
Lua-enabled Second Life region) must be marked untestable/blocked with the
reason, not silently counted as passed.

### 6. Close-out criteria for issue #157

Issue #157 can be closed once:

- Every runnable target row has a completed live record with exact versions,
  environment/configuration, corpus hashes and per-case compile/runtime
  outcomes.
- Retired or unavailable targets have an explicit blocked/untestable record
  explaining why they could not be exercised.
- Every mismatch between NeoLint and a live compiler/runtime has a reproducible
  fixture/result and a separate corrective issue. Do not fold a semantic fix
  into this validation-only task without its own scope.
- The matrix and issue/PR summary link to all result records. At that point,
  the matrix status must distinguish `live_tested`, `partial` and
  `untestable` rows instead of leaving everything at `not_run`.

This PR adds the corpus, filtering, automated static baseline and this
step-by-step runbook. The project owner reported on 2026-12-05 that all
in-world checks passed. This confirmation is not yet a substitute for the
per-target records required above: exact simulator/compiler/viewer/OS builds,
configuration, corpus hashes and per-fixture compile/runtime observations
must still be committed under
`compatibility/target-profiles/results/<target-row-id>.json`. Until then, the
matrix intentionally retains `not_run`, and Issue #157 remains open.

## Fixture corpus and static baseline

The corpus lives in
[compatibility/target-profiles/cases](../compatibility/target-profiles/cases)
and is versioned together with the manifest. Each case lists the exact
`target_ids` it applies to. The static baseline runner executes only those
declared combinations.

Build the CLI, then run the matrix:

```sh
cargo build --locked --bin neolint
python3 scripts/run_target_compatibility.py \
  --binary target/debug/neolint \
  --output target/target-compatibility/neolint-baseline.json
```

The runner records the NeoLint version and commit, analysis engine, target row
ID, target selector/API version, upstream catalogue revision, exact command,
fixture SHA-256, exit code and JSON diagnostics. It supports repeatable
`--profile` and `--case` filters. The current matrix contains 40 relevant
target-row × fixture combinations (not the full Cartesian product).

The output is written beneath `target/`, which is ignored by Git. It is a
**NeoLint static baseline only**. The report contains
`runtime_validation_performed: false`; it cannot satisfy the live-validation
acceptance criteria by itself.

## Automated checks

The manifest and fixture corpus are checked by
`scripts/test_target_compatibility.py`. Jenkins discovers this test through
the existing Python `unittest discover` stage. It then builds the CLI, runs
the filtered static baseline and archives
`target/target-compatibility/neolint-baseline.json` as a fingerprinted
artifact. CI validates corpus integrity and NeoLint's static behavior; it
does not provision or connect to Second Life or OpenSimulator runtimes.
