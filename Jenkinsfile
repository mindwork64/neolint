pipeline {
    agent { label 'built-in' }

    options {
        // Keep webhook-triggered builds serialized instead of aborting an active
        // Pipeline. abortPrevious can interrupt CPS/ExecutorStep cleanup and
        // leave subsequent builds waiting for the previous run indefinitely.
        disableConcurrentBuilds()
        timeout(time: 90, unit: 'MINUTES')
        buildDiscarder(logRotator(numToKeepStr: '30', artifactNumToKeepStr: '30'))
    }

    environment {
        CARGO_HOME = "${env.JENKINS_HOME}/.cargo"
        RUSTUP_HOME = "${env.JENKINS_HOME}/.rustup"
        NPM_CONFIG_CACHE = "${env.JENKINS_HOME}/.npm"
        CI = 'true'
    }

    stages {
        stage('Bootstrap Linux toolchains') {
            steps {
                script {
                    def toolPath = sh(
                        script: 'ci/jenkins/bootstrap-linux-tools.sh',
                        returnStdout: true
                    ).trim()
                    if (!toolPath) {
                        error('Toolchain bootstrap did not return a PATH')
                    }
                    env.PATH = "${toolPath}:${env.PATH}"
                }
                sh '''#!/usr/bin/env bash
                    set -euo pipefail
                    test "$(uname -s)" = "Linux"
                    rustc --version
                    cargo --version
                    rustfmt --version
                    cargo clippy --version
                    rustdoc --version
                    node --version
                    npm --version
                    node -e 'const [major, minor] = process.versions.node.split(".").map(Number); if (major !== 24 || minor < 15) process.exit(1)'
                    test "$(npm --version | cut -d. -f1)" = "12"
                    python3 --version
                '''
            }
        }

        stage('Rust formatting and lint') {
            steps {
                sh 'cargo fmt --all -- --check'
                sh 'cargo clippy --locked --all-targets --all-features -- -D warnings'
            }
        }

        stage('Rust debug tests') {
            steps {
                sh 'cargo test --all-targets --all-features'
            }
        }

        stage('LSP build and protocol smoke test') {
            steps {
                sh '''#!/usr/bin/env bash
                    set -euo pipefail
                    cargo build --locked --features lsp --bin neolint-lsp
                    version="$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])')"
                    python3 scripts/release-smoke-lsp.py --binary target/debug/neolint-lsp --version "$version"
                '''
            }
        }

        stage('Rust release tests and documentation') {
            steps {
                sh 'cargo test --locked --release --all-targets --all-features'
                sh '''#!/usr/bin/env bash
                    set -euo pipefail
                    RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features
                '''
            }
        }

        stage('Rust 1.75 MSRV') {
            steps {
                sh 'cargo +1.75.0 test --locked --all-targets --all-features'
            }
        }

        stage('Astro / Starlight website') {
            steps {
                dir('site') {
                    sh 'npm ci'
                    sh 'npm run build'
                }
            }
        }

        stage('Python metadata and documentation tests') {
            steps {
                sh "python3 -m unittest discover --start-directory scripts --pattern 'test_*.py'"
                sh 'python3 scripts/test_documentation.py'
                sh 'cargo build --locked --bin neolint'
                sh 'python3 scripts/run_target_compatibility.py --binary target/debug/neolint --output target/target-compatibility/neolint-baseline.json'
                archiveArtifacts artifacts: 'target/target-compatibility/neolint-baseline.json', fingerprint: true
            }
        }

        stage('Third-party notices') {
            steps {
                sh '''#!/usr/bin/env bash
                    set -euo pipefail
                    cargo fetch --locked
                    python3 scripts/generate-third-party-notices.py --output /tmp/neolint-third-party-notices.md
                '''
            }
        }

        stage('VS Code extension') {
            steps {
                dir('editors/vscode') {
                    sh 'npm ci'
                    sh 'npm audit'
                    sh 'npm run check'
                    sh 'npm run compile'
                    sh 'npm run package'
                }
                sh 'python3 scripts/verify_vsix.py editors/vscode/neolint-vscode-0.2.0.vsix'
            }
        }

        stage('Linux release package') {
            when {
                buildingTag()
            }
            steps {
                sh 'ci/jenkins/build-linux-release.sh'
                archiveArtifacts artifacts: 'dist/*', fingerprint: true, onlyIfSuccessful: true
            }
        }

        stage('Pull request whitespace') {
            when {
                expression { return env.CHANGE_TARGET != null && !env.CHANGE_TARGET.trim().isEmpty() }
            }
            steps {
                sh '''#!/usr/bin/env bash
                    set -euo pipefail
                    git fetch --no-tags origin "refs/heads/$CHANGE_TARGET:refs/remotes/origin/$CHANGE_TARGET"
                    git diff --check "refs/remotes/origin/$CHANGE_TARGET...HEAD"
                '''
            }
        }
    }
}
