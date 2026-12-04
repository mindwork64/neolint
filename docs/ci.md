# Continuous integration

## Execution model

NeoLint uses Jenkins for all routine Linux validation and GitHub Checks:

| Workload | Executor | GitHub result |
| --- | --- | --- |
| Pull requests and pushes to `main` | Linux Jenkins on `eqstream` | GitHub Check: `NeoLint / Linux CI` |
| Linux release build and package validation | Linux Jenkins on `eqstream` | GitHub Check on the tag commit + Jenkins artifacts |
| Windows MSVC release build and smoke tests | Windows self-hosted GitHub Actions runner, version tags only | GitHub Actions check and artifact |
| GitHub Pages deployment | GitHub Actions | Pages deployment status |

GitHub-hosted Linux runners are not used for lint, test, LSP, extension, documentation or release builds. The Windows runner is never used for ordinary PR or push CI. It is reserved for Windows release checks; if it is offline, the Windows release job remains queued and has no hosted-runner fallback.

GitHub Pages is a deployment operation, not a Linux quality check, and remains on GitHub Actions.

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
- requires Node.js 24.x (default `/opt/node24`, override with `NEOLINT_NODE_HOME`);
- uses npm 10 / npx CLI launchers with Node 24 first on PATH. This avoids the current host-wide npm 11 configuration conflict;
- does not require system-wide package installation or root access.

Override `NEOLINT_NPM_BIN` and `NEOLINT_NPX_BIN` if npm 10-compatible launchers are installed somewhere other than `/usr/local/bin/npm` and `/usr/local/bin/npx`. The bootstrap fails early if required tools are missing; it does not silently fall back to older Node versions.

Cargo's registry and git caches live under Jenkins `CARGO_HOME`. Build output remains in the per-build workspace to avoid collisions between separate Multibranch jobs.

## Jenkins plugins

The required GitHub Checks plugin is listed in `ci/jenkins/plugins.txt`. Its dependencies must be upgraded together through Jenkins Plugin Manager:

- GitHub Checks;
- Checks API;
- GitHub Branch Source;
- compatible Pipeline: Groovy and Pipeline: Job dependencies.

The controller is Jenkins 2.580.3. It satisfies the current GitHub Checks plugin minimum core version. The currently installed Checks API and GitHub Branch Source versions are older than the GitHub Checks plugin's dependency requirements, so use Plugin Manager to install the pinned plugin and resolve/upgrade dependencies. Restart Jenkins after the plugin update.

## GitHub App and credential

The confirmed GitHub App is `mindwork64-jenkins-ci`:

- App ID: `5996675`;
- installation target: all current and future repositories owned by `mindwork64`;
- repository permissions: Checks read/write, Commit statuses read/write, Contents read, Metadata read, Pull requests read, Administration read and Repository hooks read/write;
- webhook: `https://jenkins.aeroflot2.ru/github-webhook/`, active, secret configured, SSL verification enabled;
- event subscriptions: All events.

The permissions and webhook/event configuration have been confirmed. The App ID alone is not a Jenkins credential: Jenkins also requires the App's PKCS#8 private key.

Create a **global Jenkins credential**:

1. Open **Manage Jenkins → Credentials → System → Global credentials → Add Credentials**.
2. Select **Kind: GitHub App**.
3. Set ID to `neolint-github-app`.
4. Set App ID to `5996675`.
5. Paste the converted PKCS#8 PEM private key into **Key**.
6. For the all-repositories installation, use the repository access strategy that allows the inferred `mindwork64` owner repositories.

Do not reuse the existing generic `github-token` username/password PAT credential. Do not put the private key, webhook secret or installation token in this repository.

## GitHub Organization Folder

Use one **GitHub Organization Folder** named `mindwork64`, with the GitHub owner set to `mindwork64` and the `neolint-github-app` credential:

1. Create **New Item → GitHub Organization Folder** and name it `mindwork64`.
2. Select the GitHub App credential `neolint-github-app` as the scan credential.
3. Configure repository discovery for all repositories accessible to the App; do not hard-code a static repository allowlist.
4. Set the repository scan to webhook-driven. A periodic scan may remain as a low-frequency reconciliation fallback.
5. Ensure child Multibranch projects discover the default branch and origin pull requests. Disable fork PR discovery unless it is explicitly needed and a separate untrusted-code policy is configured.
6. For origin pull requests, build the merge with the current target branch revision.
7. Enable tag discovery so version tags execute tag-specific release stages in each repository's Jenkinsfile.
8. Under GitHub Branch Source traits for the child project, enable **Status Checks Properties** and set the check name to **NeoLint / Linux CI** for NeoLint.
9. Enable **Skip GitHub Branch Source notifications** so the Checks API is the single PR result rather than duplicating the legacy Commit Status API.
10. Verify the webhook delivery and first successful NeoLint PR check before requiring it in branch protection.

The Organization Folder automatically discovers current and future repositories. A child build is created for repositories that contain a root `Jenkinsfile`; other repositories are not built until they adopt one.

The GitHub Checks plugin creates pending/in-progress/completed check runs. With GitHub Branch Source, the check is attached to the PR **head SHA**, even when Jenkins checks out the synthetic merge revision. Do not replace GitHub Branch Source with a plain Git SCM PR checkout: that can publish against the temporary merge SHA and leave the PR's required check missing.

After the first successful result, configure branch protection on NeoLint's `main` to require **NeoLint / Linux CI** and remove the old `Format, lint and test` GitHub Actions check from the required list.

## Migration and safe cutover

The repository pipeline is prepared, but the live Jenkins integration still needs the GitHub Checks plugin upgrade, the native App credential and the Organization Folder. Until Jenkins has published a successful `NeoLint / Linux CI` check on an actual PR head SHA, do not disable the existing protection requirement or merge the workflow cutover.

This branch removes the old GitHub-hosted Linux CI workflow. On its migration PR, the base branch's existing workflow remains eligible to run; after merge, Jenkins becomes the only automatic Linux quality gate.

The Windows self-hosted workflow is tag-only (with manual reruns allowed). It does not participate in ordinary CI and never falls back to GitHub-hosted Windows. GitHub Pages deployment remains a separate GitHub Actions workflow.
