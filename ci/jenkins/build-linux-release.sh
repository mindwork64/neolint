#!/usr/bin/env bash
set -euo pipefail

target="x86_64-unknown-linux-gnu"
version="$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])')"
expected_tag="v${version}"
actual_tag="${TAG_NAME:-${BRANCH_NAME:-}}"
if [[ "$actual_tag" != "$expected_tag" ]]; then
    echo "release: tag $actual_tag does not match Cargo package version $expected_tag" >&2
    exit 1
fi

cargo build --locked --release --target "$target" --bin neolint
cargo build --locked --release --target "$target" --features lsp --bin neolint-lsp
bash scripts/release-smoke.sh "target/$target/release/neolint" "$version"
python3 scripts/release-smoke-lsp.py --binary "target/$target/release/neolint-lsp" --version "$version"

package_dir=".release-package"
archive="neolint-v${version}-${target}.tar.gz"
mkdir -p dist
rm -rf "$package_dir"
mkdir -p "$package_dir/LICENSES"
cargo fetch --locked
python3 scripts/generate-third-party-notices.py --output "$package_dir/THIRD-PARTY-NOTICES.md"
install -m 755 "target/$target/release/neolint" "$package_dir/neolint"
install -m 755 "target/$target/release/neolint-lsp" "$package_dir/neolint-lsp"
install -m 644 LICENSE-MIT LICENSE-APACHE README.md CHANGELOG.md "$package_dir/"
install -m 644 data/README.md "$package_dir/DATA-NOTICES.md"
install -m 644 LICENSES/LINDEN-RESEARCH-MIT.txt LICENSES/OPENSIM-NOTICE.txt "$package_dir/LICENSES/"
tar -czf "dist/$archive" -C "$package_dir" .
rm -rf "$package_dir"
(cd dist && sha256sum "$archive" > "$archive.sha256")

python3 - "$archive" <<'PY'
import sys
from pathlib import Path

sys.path.insert(0, "scripts")
from verify_release_archives import verify_linux

verify_linux(Path("dist") / sys.argv[1])
print("Linux release archive contents: verified")
PY
(cd dist && sha256sum --check "$archive.sha256")

vsix="neolint-vscode-0.2.0.vsix"
cp "editors/vscode/$vsix" "dist/$vsix"
(cd dist && sha256sum "$vsix" > "$vsix.sha256")
python3 scripts/verify_vsix.py "dist/$vsix"
(cd dist && sha256sum --check "$vsix.sha256")
