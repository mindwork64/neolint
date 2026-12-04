# Publishing a NeoLint release

Release validation and publication are deliberately separated. Pushing a
version tag starts Linux release validation on Jenkins and Windows release
validation on the Windows self-hosted runner. The Windows job can also be
re-dispatched manually against the same version tag after a failed or
interrupted run. Neither build automatically publishes a GitHub Release.

## Current published baseline

NeoLint **v1.3.0** was published on 2026-11-29:
[GitHub Release](https://github.com/mindwork64/neolint/releases/tag/v1.3.0).
Its tag points to commit `39aba1088475a2bddb669cf32474e1e9c0759c61`.
The six public assets are the Linux and Windows CLI/LSP archives, the VS Code
VSIX, and one SHA-256 sidecar per package. Do not move or overwrite v1.3.0.

## Prepare a version

1. Start from an up-to-date `main` branch and prepare the release through a
   dedicated pull request.
2. Update the Rust package version in `Cargo.toml`; let Cargo update
   `Cargo.lock`.
3. Update the VS Code extension version independently in
   `editors/vscode/package.json` and the root package entry in
   `editors/vscode/package-lock.json`.
4. Move the completed `Unreleased` entries into a dated version section in
   `CHANGELOG.md`.
5. Check the README, installation guide, and extension instructions for version
   and asset-name consistency.
6. Merge the release-preparation PR only after the Linux Jenkins check passes.

## Build and validate release assets

Create and push the matching version tag only after the preparation PR is
merged and the release owner has explicitly authorized the release:

```sh
git switch main
git fetch origin
git reset --hard origin/main
git tag vX.Y.Z
git push origin vX.Y.Z
```

The Jenkins Multibranch Pipeline must have **tag discovery** enabled. The tag
build validates the tag against Cargo's package version, builds the Linux CLI
and LSP release binaries, runs both protocol/CLI smoke tests, creates the
Linux archive and SHA-256 sidecar, copies the versioned VSIX and its checksum,
and verifies the package contents. The assets are archived in the Jenkins
build. Download the four Linux/VSIX files from that successful tag build.

Pushing the tag also starts **Build Windows release artifact (self-hosted)**.
It runs only on the `[self-hosted, Windows, X64]` runner. If that runner is
offline, the job remains queued; there is no GitHub-hosted Windows fallback.
After success, download the Windows ZIP and its SHA-256 sidecar from the run's
artifact. A failed or interrupted run can be manually re-dispatched against
the same tag.

Before publication, verify all six files and checksums locally:

- `neolint-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` and `.sha256`;
- `neolint-vX.Y.Z-x86_64-pc-windows-msvc.zip` and `.sha256`;
- `neolint-vscode-A.B.C.vsix` and `.sha256`.

Do not publish if the tag versions disagree, an artifact is missing, a checksum
fails, or either platform's package validation failed.

## Publish the GitHub Release

Publication is manual so the build credentials remain read-only:

1. Open **Releases → Draft a new release**.
2. Select the same `vX.Y.Z` tag and use the matching `CHANGELOG.md` section for
   the release notes.
3. Attach the two platform archives, the VSIX and all three SHA-256 sidecars.
4. Verify the six asset names and publish the release.

Do not replace an existing release. If a published release needs correction,
prepare a new version instead of replacing its assets in place. The Jenkins
GitHub App intentionally has Contents read-only permission and does not create
or modify GitHub Releases.

## Scope

Marketplace publication is not configured. The VS Code extension is
distributed as a VSIX attached to the GitHub Release. macOS and ARM binaries
are not part of the current release matrix.
