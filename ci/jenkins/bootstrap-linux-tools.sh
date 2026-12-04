#!/usr/bin/env bash
set -euo pipefail

jenkins_home="${JENKINS_HOME:-${HOME:?JENKINS_HOME or HOME must be set}}"
export CARGO_HOME="${CARGO_HOME:-$jenkins_home/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$jenkins_home/.rustup}"
cache_root="$jenkins_home/.cache/neolint-ci"
node_home="${NEOLINT_NODE_HOME:-/opt/node24}"
npm_compat_bin="${NEOLINT_NPM_BIN:-/usr/local/bin/npm}"
npx_compat_bin="${NEOLINT_NPX_BIN:-/usr/local/bin/npx}"

mkdir -p "$CARGO_HOME" "$RUSTUP_HOME" "$cache_root/bin"

# Serialize first-time Rust toolchain installation across Multibranch jobs.
exec 9>"$cache_root/bootstrap.lock"
flock 9

rustup_bin="$(command -v rustup || true)"
if [[ -z "$rustup_bin" ]]; then
    installer="$cache_root/rustup-init"
    if [[ ! -x "$installer" ]]; then
        curl --connect-timeout 10 --max-time 180 --retry 2 --retry-all-errors \
            --proto '=https' --tlsv1.2 -fsSL \
            https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init \
            -o "$installer"
        chmod 0755 "$installer"
    fi
    "$installer" -y --no-modify-path --profile minimal --default-toolchain stable >/dev/null
    rustup_bin="$CARGO_HOME/bin/rustup"
fi

"$rustup_bin" toolchain install stable --profile minimal --component rustfmt --component clippy --component rust-docs >&2
"$rustup_bin" default stable >/dev/null
"$rustup_bin" toolchain install 1.75.0 --profile minimal >&2

if [[ ! -x "$node_home/bin/node" ]]; then
    echo "Node.js 24 is required. Install it under $node_home or set NEOLINT_NODE_HOME." >&2
    exit 1
fi

node_version="$("$node_home/bin/node" -p 'process.versions.node')"
node_major="${node_version%%.*}"
if [[ "$node_major" != "24" ]]; then
    echo "Expected Node.js 24.x at $node_home, found $node_version" >&2
    exit 1
fi

if [[ ! -x "$npm_compat_bin" || ! -x "$npx_compat_bin" ]]; then
    echo "npm 10-compatible launchers are required (NEOLINT_NPM_BIN / NEOLINT_NPX_BIN)." >&2
    exit 1
fi

# On eqstream, npm 11 conflicts with machine-wide npm settings. Use the
# already-installed npm 10 CLI with Node 24 supplied first on PATH.
cat >"$cache_root/bin/npm" <<EOF
#!/usr/bin/env bash
set -euo pipefail
export PATH="$node_home/bin:/usr/bin:/usr/local/bin:\$PATH"
exec "$npm_compat_bin" "\$@"
EOF
cat >"$cache_root/bin/npx" <<EOF
#!/usr/bin/env bash
set -euo pipefail
export PATH="$node_home/bin:/usr/bin:/usr/local/bin:\$PATH"
exec "$npx_compat_bin" "\$@"
EOF
chmod 0755 "$cache_root/bin/npm" "$cache_root/bin/npx"

# /usr/bin contains rustup proxy links (cargo/rustc/rustfmt/clippy-driver).
# They dispatch to the Jenkins-owned RUSTUP_HOME and support cargo +1.75.0.
printf '%s:%s:%s:%s\n' "$cache_root/bin" "$node_home/bin" "$CARGO_HOME/bin" "/usr/bin"
