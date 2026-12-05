# Continuous integration

Last verified: 2026-12-04, after PR [#160](https://github.com/mindwork64/neolint/pull/160).

## Execution model

NeoLint's routine validation is run by the local Jenkins controller on `eqstream`. GitHub Actions is retained only for operations that still need it: Pages deployment and Windows release packaging.

| Workload | Executor | GitHub result |
| --- | --- | --- |
| Pull request head validation | Jenkins on `eqstream` | Commit status `continuous-integration/jenkins/pr-head` |
| Branch pushes, including `main` | Jenkins on `eqstream` | Commit status `continuous-integration/jenkins/branch` |
| Linux CLI/LSP release build and package validation | Jenkins on `eqstream`, version tags | Jenkins tag build and archived artifacts |
| Windows MSVC release build and smoke tests | GitHub Actions on `[self-hosted, Windows, X64]`, version tags only | GitHub Actions run and artifact |
| GitHub Pages deployment | GitHub-hosted Ubuntu runner | Pages deployment status |

GitHub-hosted runners are not used for routine lint, test, LSP, extension or documentation quality gates. Jenkins builds the Astro/Starlight site as a test; the separate Pages workflow builds it again to produce the deployable Pages artifact. The Windows runner is never used for ordinary PR or push CI. If it is offline, the Windows release job remains queued and has no GitHub-hosted fallback.

## Current GitHub Actions workflows

Only these workflow definitions remain on `main`:

- [`.github/workflows/pages-deploy.yml`](../.github/workflows/pages-deploy.yml): runs on pushes to `main` and manual dispatch. The GitHub-hosted Ubuntu build job creates the Astro site artifact; the deploy job publishes it to GitHub Pages.
- [`.github/workflows/windows-release-build.yml`](../.github/workflows/windows-release-build.yml): runs on `v*` tag pushes and manual dispatch. The job validates that the selected ref is an exact `vX.Y.Z` tag, then runs exclusively on `[self-hosted, Windows, X64]`. It builds and smoke-tests the Windows CLI and LSP, packages the ZIP and SHA-256 sidecar, validates the archive, and uploads the artifact. There is no hosted Windows fallback.

Do not reintroduce the retired Rust CI, experimental CI or combined release-artifact workflows. The Linux quality gate and Linux release packaging are owned by the root `Jenkinsfile`; GitHub Actions is not a fallback when Jenkins is unavailable.

On 2026-12-04, obsolete Actions history was cleaned after the migration: 102 `Rust CI` runs, 12 `Release artifacts` runs and 181 `Experimental Preprocessor AST CI` runs were deleted (295 retired runs total). Run history for the two surviving workflows was preserved. This cleanup removed workflow-run records and their run artifacts only; it did not remove the published GitHub Release or its six v1.3.0 assets.

## Jenkins pipeline

The root `Jenkinsfile` is the Linux quality gate. It runs on the Jenkins built-in Linux executor and checks:

- Rust formatting and Clippy;
- debug and release Rust test suites;
- LSP build and JSON-RPC lifecycle smoke test;
- Rust 1.75 MSRV tests;
- Rustdoc;
- Python metadata and documentation tests;
- third-party notice generation;
- VS Code extension audit, type-check, compile, package and VSIX validation;
- Astro/Starlight production build;
- PR whitespace validation.

For version tags discovered by the Multibranch job, it also builds the Linux CLI/LSP release binaries, executes release smoke tests, creates the tar.gz archive and SHA-256 sidecar, copies the versioned VSIX and checksum, validates both packages, and archives the resulting assets in Jenkins.

## Linux toolchain

`ci/jenkins/bootstrap-linux-tools.sh`:

- uses system `rustup` with `CARGO_HOME` and `RUSTUP_HOME` under the Jenkins-owned home directory;
- ensures stable Rust, rustfmt, Clippy, rustdoc and Rust 1.75.0 are installed;
- requires Node.js 24.15 or newer within the 24.x line (default `/opt/node24`, override with `NEOLINT_NODE_HOME`);
- requires npm 12.x and npx 12.x (defaults `/usr/local/bin/npm` and `/usr/local/bin/npx`, overridable with `NEOLINT_NPM_BIN` and `NEOLINT_NPX_BIN`);
- prepends the pinned Node 24 runtime before invoking the system npm/npx launchers, so the npm CLI uses the intended Node even when the machine-wide npm symlink is installed under another Node directory;
- fails early when the configured Node/npm/npx major versions do not match; it does not silently fall back to another toolchain;
- does not require system-wide package installation or root access.

The verified `eqstream` versions are Node.js `24.22.1`, npm `12.2.3` and npx `12.2.3`. Cargo's registry and git caches live under Jenkins `CARGO_HOME`. Build output remains in the per-build workspace to avoid collisions between separate Multibranch jobs.

## Jenkins controller and plugins

The active Jenkins controller is `https://jenkins.aeroflot2.ru/`, with Jenkins home `/mnt/data_d/jenkins`.

Verified plugin versions on 2026-12-04:

- GitHub Checks `717.v107022b_fe5fb_`;
- Checks API `441.v54e82638ca_71`;
- GitHub Branch Source `1986.v801e40614d00`;
- Pipeline: Groovy `4403.v471713a_cea_19`;
- Pipeline: Job `1624.ve973eb_34e031`.

`ci/jenkins/plugins.txt` pins the GitHub Checks plugin for reproducible setup on another controller. Compatible dependencies are already installed on the live controller; do not reinstall or downgrade them as part of routine project work.

## GitHub App, credentials and Organization Folder

The GitHub App `mindwork64-jenkins-ci` has App ID `5996675`. Its installation, webhook `https://jenkins.aeroflot2.ru/github-webhook/`, webhook secret, SSL verification and event subscription were verified. The native Jenkins GitHub App credential `github-app-mindwork64` is configured globally with the App's PKCS#8 private key. Never copy the private key, webhook secret, PAT or installation token into this repository or a chat.

The live Organization Folder is `/job/mindwork64` and its NeoLint Multibranch child is `/job/mindwork64/job/neolint`. The navigator is deliberately restricted to this repository with the regex `^neolint$`; do not broaden discovery to all `mindwork64` repositories without explicit authorization. A periodic reconciliation scan is configured with `H H/4 * * *`, and GitHub webhook events trigger prompt indexing.

Important credential detail: the installed GitHub Branch Source version accepts username/password credentials for navigator scanning and checkout. The live navigator therefore uses the existing Jenkins credential ID `github-token` (username/password), not the separate native GitHub App credential. The native `github-app-mindwork64` credential exists, but it is not the navigator's `credentialsId`. Do not replace the scanner credential with a GitHub App credential unless the plugin's supported credential types are changed and verified.

The GitHub Checks SCM-source trait is enabled on the navigator. The observed GitHub result is published as commit statuses, not as GitHub Check Runs. For a PR head SHA, Jenkins publishes `continuous-integration/jenkins/pr-head`; for branch builds it publishes `continuous-integration/jenkins/branch`. The PR status is associated with the PR head SHA even though Jenkins uses the Multibranch PR job for validation.

## `main` protection ruleset

The active repository ruleset is **Protect main — require CI**. Its required status check is:

- `continuous-integration/jenkins/pr-head`;
- strict/up-to-date status policy enabled.

The obsolete `Format, lint and test` Actions check has been removed from the required list. The ruleset also retains deletion protection, non-fast-forward protection and the pull-request requirement. Its bypass actor list is empty; no temporary admin bypass remains. Do not rename the required context or add bypass actors without updating this document and verifying the new status on a PR head SHA.

## Migration record and current validation

PR [#160](https://github.com/mindwork64/neolint/pull/160), `ci: migrate Linux checks to Jenkins and split release runners`, was merged on 2026-12-04. Merge commit: `44acca087fd6a99b4527d7b5e0ba64c675fb3e3d`.

On PR head `ebea3c1e36301c61ea41e193e22d5023ce763a34`, both Jenkins commit-status contexts completed successfully. The PR pipeline passed Rust formatting/Clippy, debug and release tests, LSP smoke, Rust 1.75 MSRV, Rustdoc, Astro/Starlight (18 pages), Python metadata tests (41), documentation tests (12), npm audit (0 vulnerabilities), VS Code type-check/compile/package and VSIX validation. The Jenkins build for the merge commit on `main` also completed successfully (Multibranch `main` build #1).

The target-profile compatibility matrix now has a dedicated Jenkins baseline step: it builds the CLI, runs all 39 applicable target-row × fixture combinations, and archives `target/target-compatibility/neolint-baseline.json` with fingerprinting enabled. This is static NeoLint evidence only; it does not compile scripts in Second Life or OpenSimulator. Live statuses remain `not_run` until exact runtime/compiler runs are recorded.

The active protection ruleset now requires only the Jenkins PR-head context. The temporary administrative ruleset bypass used to remove the obsolete required check was removed immediately after merge; the final bypass list is empty.

NeoLint v1.3.0 is already published at the [GitHub Release](https://github.com/mindwork64/neolint/releases/tag/v1.3.0). The v1.3.0 release and its Linux/Windows archives, VSIX and SHA-256 sidecars are separate from CI run history and remain available.
