# VS Code language server

NeoLint provides a small LSP server through the `neolint-lsp` executable. The
server is an adapter over the existing Rust analysis API; it does not contain a
second lexer, parser, semantic engine, or set of lint rules.

## Current capabilities

- JSON-RPC over standard input/output using LSP framing.
- Initialize/shutdown/exit and open/change/save/close document lifecycle.
- Full-text document synchronization with monotonically increasing document
  versions. Older `didChange` versions are ignored.
- Version-tagged `publishDiagnostics` notifications.
- Correct UTF-8 byte-offset to UTF-16 LSP position conversion, including CR,
  LF, CRLF and supplementary Unicode characters.
- Configured engine, target, disabled rules, severity overrides, and preprocessor
  settings through `LintConfig`.
- Per-document configuration from `neolint.project` (`config` and
  `script_config` layers) or `.neolint.conf`, with an optional final
  `neolint.configPath` overlay.
- Multi-root workspace selection using the most-specific containing folder,
  including `workspace/didChangeWorkspaceFolders` updates.
- `textDocument/hover`, `textDocument/definition`, and
  `textDocument/completion` for the current root analysis and target API.
- `workspace/symbol` for global variables, user functions, states and event
  handlers across open roots and scripts declared in `neolint.project`.

Analysis runs on a single background worker so parsing a large script does
not block the JSON-RPC event loop from receiving edits, close notifications or
shutdown. Pending work is coalesced per root document: a newer snapshot replaces
an older queued snapshot for that root.

Each accepted root analysis records the root, loaded local include files, and
the searched local paths that can affect include resolution. This includes
missing candidates and higher-priority candidates preceding an already selected
include. Local file documents are tracked even when their extension is .inc or
.h; only .lsl files are analyzed as independent roots. Opening, editing, saving
or closing a document schedules the .lsl root itself (when applicable) and the
currently open roots whose last successful dependency set contains it.
Workspace file operations also invalidate roots for matching file or folder
paths. Since a first analysis may not have recorded its dependency set yet, a
file-operation batch also refreshes roots already pending or running in the
worker. Pending work remains coalesced per root and keeps FIFO order. Closing
a root removes its queued task, cancels it only when it is the active root, and
re-analyzes remaining dependents so diagnostics for a no-longer-open include are
withdrawn. The server advertises LSP workspace file operations for local files:
workspace/didCreateFiles, workspace/didRenameFiles, and
workspace/didDeleteFiles. These notifications invalidate roots whose include
search paths can be affected, including roots with a previously missing include.
A newly created include can therefore be picked up before the file is opened as
a text document. textDocument/didOpen remains a fallback for clients that do
not send workspace file-operation notifications. Shutdown signals cancellation
and does not wait for the worker thread.

A completed result is accepted only while the root version, the revisions
of the dependencies discovered by that task, and the workspace file-operation
generation still match the live state. Each create/rename/delete batch advances
a global generation before root selection. Results started before that batch
are discarded and their roots are requeued, including the narrow interval after
the worker finishes but before the LSP thread accepts its result. This generation
is intentionally conservative: an unrelated file operation can also cause an
in-flight result to be recomputed. An unrelated open-document edit or close does
not invalidate a result. A dependency that opens or closes while analysis is running is also detected: the
task records an empty open-URI revision set for a dependency not open at start,
which no longer matches when a buffer for that path is opened. If analysis fails
before dependency discovery completes,
the last successful dependency set is retained.

The default prepared AST path checks cancellation while scanning source and
expanding directives/macros, during AST parsing, between semantic passes, and
while rendering diagnostics. Cancellation discards the whole in-progress
result: partial diagnostics are never published. The Legacy semantic pass and
a single filesystem operation (for example, reading one include file) and the
Firestorm preprocessing-off identity-map path remain non-preemptible; they finish
the current operation before observing cancellation.
The Compare engine likewise cannot interrupt its Legacy leg while that pass is
running. These limits do not weaken dependency-scoped stale-result validation: a
result is accepted only while the root version and every dependency-path open-URI
revision signature match the task snapshot. Unrelated open documents are ignored.
Every published diagnostic set carries the current version of its own document.

Every open root `.lsl` document and every closed root declared in
`neolint.project` receives its own effective `LintConfig`.
The server selects the most-specific workspace folder containing that root.
If the folder contains `neolint.project`, its project `config` layer applies
to every root in that folder; a matching `script_config` overlay applies only
to that exact listed script. This lets external-editor temporary copies inherit
project defaults without inheriting a different script's override. When no
manifest exists, `.neolint.conf` is used directly.
The optional initialization `configPath` is applied last and relative paths
are resolved against the selected folder. These layers use the existing
`LintConfig::apply_overrides_from` semantics.

Workspace-folder changes reselect configurations and reschedule every open
root. In a single-folder workspace, documents outside the folder retain the
legacy fallback to that folder for Firestorm's temporary external-editor copy.
In a multi-root workspace, an outside document is ambiguous and receives
NeoLint defaults instead of inheriting an arbitrary project's configuration.
An absolute `configPath` can still provide a shared overlay; a relative path is
not applied when no containing folder can provide its base. When preprocessing
is enabled, configured include directories are searched
first and the selected workspace root is appended as the final fallback.
Project manifests and config files are retained in each root's dependency set.
Open manifest/config buffers are parsed from their current unsaved contents, and
edits or file operations invalidate roots that use those settings. The VS Code
client synchronizes `.lsl`, `.inc`, `.h`, `.conf` and `neolint.project` files.
Each root still has its own independent parser, symbol index and analysis state.

For every analysis task, open local file buffers are captured in an immutable
snapshot. When a resolved include path matches an open local document, the
preprocessor uses that buffer's text instead of reading file contents from
disk. Diagnostics and macro expansion therefore reflect unsaved include edits.
An include must exist as a regular local file before its contents can be
loaded. Include dependency tracking retains every searched candidate up to and
including the selected file. For a missing include, all candidate paths are
retained; for an include resolved in a later directory, missing higher-priority
candidates are retained too, so creating one can correctly shadow the old
selection. Workspace file-operation notifications trigger reanalysis for these
paths even when the file is not open in the editor.

The dependency index is bounded to 4096 distinct paths per analysis. If that
limit is exceeded, the affected root switches to conservative invalidation on
every local file operation, and stale-result validation covers the full open
local-document snapshot rather than an incomplete path set. Symlinked include candidates retain their canonical target, a missing-leaf
identity, and their full lexical path. Parent components remain intact until
existing path prefixes are canonicalized, so a spelling such as
alias/../shared.inc follows filesystem symlink traversal before applying the
parent-directory component. Deleting either a file symlink or a directory
symlink therefore still invalidates dependent roots even though the target
and its contents remain present. Open root documents also retain both their
canonical and lexical path identities; deleting or renaming a symlinked
parent directory therefore invalidates the root itself. Folder notifications
are compared against both canonical and lexical paths so nested includes
beneath a removed symlinked directory are also found.
When multiple open URI aliases point to one canonical
path, the lexicographically first URI supplies the contents and source mapping,
while all aliases remain part of stale-result validation. Resolved include
paths are recorded before their buffer contents are loaded, so an include that
temporarily exceeds the source-size limit remains watched and a later edit can
recover the dependent root. Included-file diagnostics are published only to
the selected open URI whose buffer supplied the snapshot.

## Hover and definition

The server advertises `textDocument/hover` and `textDocument/definition`.
Queries use a symbol index built on the background analysis worker and published
atomically with the corresponding diagnostics snapshot. The index is discarded
when a newer document analysis is scheduled, on document close, and whenever
its version or server-local revision no longer matches the open buffer.

The symbol index is built from the same effective prepared source as analysis,
so declarations in inactive preprocessor branches are excluded and macro-
expanded declarations participate in lookup. Source-map spans are projected
back to the open root buffer before they are exposed to the editor. Hover
resolves user-defined functions, globals, parameters and locals using the AST
lexical scope tree. It also provides signatures for functions/events and
type/value information for built-in constants from the selected target runtime
catalogue (including target-specific OpenSim APIs). Definition navigates to the
declaration span for symbols defined in the current script; runtime built-ins
have hover documentation but no source definition. Identifiers inside comments
or string literals are not treated as symbols. Cursor coordinates use LSP
UTF-16 positions and are converted to source UTF-8 offsets without splitting
Unicode scalar values or CRLF pairs.

## Workspace symbols

The server advertises `workspace/symbol` and indexes global variables,
user-defined functions, states and event handlers from each eligible open
`.lsl` root and each closed `.lsl` root declared in an active workspace
folder's `neolint.project`. Each
root is still prepared, parsed, and analyzed independently with its own
`LintConfig`; the workspace index is a navigation-only projection of those
per-root results. It never merges ASTs or lexical scopes and never makes a
symbol from one script visible to another during semantic analysis.

Each entry retains its owning root, declaration URI and source range. A
symbol originating in an included file points to that include's URI, while
its `containerName` identifies the root whose effective preprocessing/config
context produced the entry; events additionally include their owning state in
that context. Consequently, the same declaration included by
two independent roots can appear twice with the same source location but
different owning-root context. Duplicate names are not collapsed.

Queries are case-insensitive and rank exact, prefix, substring, then ordered
subsequence matches. Results use deterministic name, root URI, declaration URI
and source-range ordering. The response is capped at 2,000 entries and the
server examines at most 100,000 cached declarations per request. Per-root
indexing is capped at 4,096 top-level symbols. Closed project roots are bounded
to 128 scripts, 2 MiB per file and 32 MiB aggregate disk-backed source text;
project manifests are capped at 256 KiB. Oversized or unreadable roots are
omitted. These limits prevent a large workspace from creating an unbounded
navigation index or response.

The compact workspace-navigation cache is published only for the exact root
version and server-local revision accepted by the analysis worker. Scheduling
a newer root snapshot immediately invalidates its old workspace entries; a
result from an obsolete document/dependency/workspace generation is discarded.
Unsaved editor buffers override disk snapshots. Closing a non-project root
removes it; closing a declared project root drops its full editor/semantic cache
but retains a compact navigation entry rebuilt from the on-disk contents.
Workspace-folder and project-manifest changes, plus file create/rename/delete
notifications, add, refresh or remove the corresponding roots. When the client
supports dynamic watched-file registration, the server also registers a
workspace watcher and filters its events to declared roots, open roots,
project manifests and the dependency/configuration paths already discovered by
analysis. This refreshes closed project snapshots and included/config files
changed on disk. Index building runs on the cancellable analysis worker, and
cancellation discards partial results.

Hover, definition and completion remain scoped to the current root's own
analysis. Workspace symbols add navigation across roots only; they do not
change completion candidates or semantic name resolution.


## Completion

The server advertises `textDocument/completion` using the same background-built
symbol snapshot as hover and definition. Completion is available only while the
snapshot still matches the open document version and revision; scheduling a
new analysis or closing the document invalidates it. The index is built from
the effective prepared source, so declarations in inactive preprocessor
branches are excluded and macro-expanded declarations participate with their
source locations mapped back to the editor buffer.

Suggestions include user-defined functions, globals, parameters and locals
visible in the selected lexical scope, plus built-in functions, event names,
constants and language keywords. Built-in entries come from the selected
Second Life or OpenSim runtime catalogue. Each function overload is represented
separately and carries its signature. Selecting a function inserts a call
snippet with parameter placeholders when the client advertises snippet support;
otherwise it inserts a plain-text call populated with parameter names. When an
opening parenthesis already follows the current identifier, completion inserts
only the name to avoid duplicating the call delimiter. Variables, events,
constants and keywords use plain-text edits over the whole identifier under
the cursor.

OpenSim OSSL functions are included from the selected pinned catalogue but are
marked as OSSL and note that availability depends on region policy. This is
catalogue metadata, not a claim that the active region permits a particular
function.
Completion does not offer identifier suggestions inside comments, string
literals or after vector/rotation component selectors such as `position.x`.
Completion remains scoped to the current root analysis; workspace-symbol
search is a separate navigation facility and does not broaden completion.


## Quick fixes

Quick fixes are rule-provided, not reconstructed by the LSP. Analysis keeps
every `Safe` fix attached to the diagnostic that produced it; the adapter never
maps a diagnostic code to an edit and never re-walks the AST to guess one.

The first rule with a safe fix is AST `SEM041` (a plain assignment used as the
root expression of an `if` condition). The **Mark assignment as intentional**
action inserts one pair of parentheses around the whole assignment expression.
It preserves the assignment operator, formatting and runtime behavior and never
replaces `=` with `==`.

The server offers a fix only when every edit maps directly and unambiguously
to the same open source document, and only when the anchored fix was computed
for that document's current version and server-local revision. This applies to
both a root `.lsl` document and an open `.inc`/`.h` document that supplied included
text. The action is attached to the document that owns the diagnostic, even
when the diagnostic was produced by another root's analysis. Macro expansions,
generated text, ambiguous insertion boundaries and ranges crossing removed
preprocessor gaps are rejected. A single fix may not span multiple documents;
every edit in its group must target the URI queried by the code-action request.

Each action is returned as a versioned `WorkspaceEdit.documentChanges`
`TextDocumentEdit` containing the exact document URI and expected document
version. The server never falls back to unversioned `WorkspaceEdit.changes`:
if the client does not advertise versioned `documentChanges` support, no action
is returned. Clients can therefore reject a stale edit when the document version
changed. An unrelated, forged or stale diagnostic cannot activate a fix, and a
fix is never offered from a cancelled or superseded analysis.

## Build and run

```sh
cargo test --all-targets --all-features
cargo install --path . --bin neolint-lsp --features lsp
cd editors/vscode
npm install
npm run compile
```

See [VS Code extension README](https://github.com/mindwork64/neolint/blob/main/editors/vscode/README.md) for setup and the
Firestorm external-editor workflow.
