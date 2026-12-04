//! LSP reanalysis benchmark and real-server reuse verification for Issue #151.
//!
//! The timing benchmark is `#[ignore]` so the routine CI gate only compiles it.
//! Run it explicitly on a quiet host:
//!
//! ```text
//! cargo test --locked --features lsp --release \
//!   --test lsp_incremental_bench -- --ignored --nocapture
//! ```
//!
//! The non-ignored test drives the real server through `didOpen`/`didChange`
//! and verifies that incremental mode reports fragment reuse while publishing
//! byte-identical diagnostics to the full-analysis fallback.

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn frame(value: Value) -> String {
    let body = serde_json::to_string(&value).unwrap();
    format!("Content-Length: {}\r\n\r\n{}", body.len(), body)
}

fn read_frame(reader: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut content_length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(std::io::Error::other)?,
            );
        }
    }
    let length = content_length.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing Content-Length")
    })?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(std::io::Error::other)
}

fn lsp_binary() -> PathBuf {
    std::env::var_os("NEOLINT_LSP_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_neolint-lsp")))
}

fn unique_dir(prefix: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("neolint-bench-{prefix}-{unique}"));
    fs::create_dir_all(&path).unwrap();
    path
}

struct BenchClient {
    input: Option<ChildStdin>,
    messages: Receiver<Value>,
    child: Child,
    reader: Option<JoinHandle<()>>,
    stderr_log: PathBuf,
}

impl BenchClient {
    fn new(workspace: &Path, incremental: bool, prefix: &str) -> Self {
        let workspace_uri = url::Url::from_directory_path(workspace)
            .unwrap()
            .to_string();
        let stderr_log = workspace.join(format!("{prefix}-stderr.log"));
        let stderr = fs::File::create(&stderr_log).unwrap();
        let mut child = Command::new(lsp_binary())
            .env(
                "NEOLINT_LSP_INCREMENTAL_AST_REUSE",
                if incremental { "1" } else { "0" },
            )
            .env("NEOLINT_LSP_INCREMENTAL_AST_REUSE_STATS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .expect("start neolint-lsp binary");
        let input = child.stdin.take().expect("piped LSP stdin");
        let stdout = child.stdout.take().expect("piped LSP stdout");
        let (sender, messages) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_frame(&mut reader) {
                    Ok(Some(message)) => {
                        if sender.send(message).is_err() {
                            return;
                        }
                    }
                    Ok(None) | Err(_) => return,
                }
            }
        });
        let mut client = Self {
            input: Some(input),
            messages,
            child,
            reader: Some(reader),
            stderr_log,
        };
        client.send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "processId": null,
                "rootUri": workspace_uri,
                "workspaceFolders": [{ "uri": workspace_uri, "name": "bench" }],
                "capabilities": {
                    "textDocument": {
                        "completion": { "completionItem": { "snippetSupport": true } }
                    },
                    "workspace": {
                        "workspaceEdit": { "documentChanges": true },
                        "workspaceFolders": true
                    }
                }
            }
        }));
        client.receive_until(|message| message.get("id") == Some(&json!(1)));
        client.send(json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }));
        client
    }

    fn send(&mut self, message: Value) {
        self.input
            .as_mut()
            .expect("client is connected")
            .write_all(frame(message).as_bytes())
            .expect("write LSP frame");
    }

    fn receive_until(&self, mut predicate: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let mut received = Vec::new();
        loop {
            let message = self
                .messages
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|error| panic!("timed out waiting for LSP message: {error}"));
            let matched = predicate(&message);
            received.push(message);
            if matched {
                return received;
            }
        }
    }

    fn rss_kib(&self) -> Option<u64> {
        let status = fs::read_to_string(format!("/proc/{}/status", self.child.id())).ok()?;
        status.lines().find_map(|line| {
            let rest = line.strip_prefix("VmRSS:")?;
            rest.split_whitespace().next()?.parse().ok()
        })
    }

    fn open(&mut self, uri: &str, version: i32, text: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": "lsl",
                    "version": version,
                    "text": text
                }
            }
        }));
    }

    fn change(&mut self, uri: &str, version: i32, text: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": text }]
            }
        }));
    }

    fn await_publish(&self, uri: &str, version: i32) -> Value {
        let received = self.receive_until(|message| {
            message.get("method") == Some(&json!("textDocument/publishDiagnostics"))
                && message["params"]["uri"] == json!(uri)
                && message["params"]["version"] == json!(version)
        });
        received.last().cloned().expect("publish response")
    }

    fn shutdown(mut self) {
        self.send(json!({ "jsonrpc": "2.0", "id": 99, "method": "shutdown" }));
        self.receive_until(|message| message.get("id") == Some(&json!(99)));
        self.send(json!({ "jsonrpc": "2.0", "method": "exit" }));
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Drop for BenchClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn plain_script(functions: usize, edited: usize, extra: bool) -> String {
    let mut script = String::from("integer counter;\ninteger value = 0;\n\n");
    for index in 0..functions {
        let body = if index == edited && extra {
            format!("return input + {index} + counter;")
        } else {
            format!("return input + {index};")
        };
        script.push_str(&format!(
            "integer helper_{index}(integer input) {{ {body} }}\n\n"
        ));
    }
    script.push_str(
        "default {\n    state_entry() {\n        counter = helper_0(counter);\n        if (value = 1) { llOwnerSay(\"value\"); }\n    }\n}\n",
    );
    script
}

fn include_workspace(workspace: &Path, edited: bool) -> String {
    let includes = workspace.join("includes");
    fs::create_dir_all(&includes).unwrap();
    fs::write(
        workspace.join(".neolint.conf"),
        "preprocess = true\ninclude_dir = ./includes\n",
    )
    .unwrap();
    let mut shared = String::from("#define SHARED_OFFSET 7\n");
    for index in 0..80 {
        shared.push_str(&format!(
            "integer shared_{index}(integer input) {{ return input + SHARED_OFFSET + {index}; }}\n"
        ));
    }
    fs::write(includes.join("shared.inc"), shared).unwrap();
    let mut script = String::from("#include \"shared.inc\"\n\ninteger local_counter;\n\n");
    for index in 0..80 {
        let body = if index == 40 && edited {
            format!("return input + {index} + local_counter;")
        } else {
            format!("return input + {index};")
        };
        script.push_str(&format!(
            "integer local_{index}(integer input) {{ {body} }}\n\n"
        ));
    }
    script.push_str(
        "default {\n    state_entry() {\n        local_counter = local_0(local_counter);\n    }\n}\n",
    );
    script
}

#[derive(Debug, Clone)]
struct Sample {
    millis: f64,
    digest: String,
}

fn run_workload(
    workspace: &Path,
    incremental: bool,
    prefix: &str,
    script_for_edit: &dyn Fn(usize) -> String,
    warmups: usize,
    samples: usize,
) -> (Vec<Sample>, Option<u64>, String) {
    let root = workspace.join("main.lsl");
    let root_uri = url::Url::from_file_path(&root).unwrap().to_string();
    let mut client = BenchClient::new(workspace, incremental, prefix);
    let first = script_for_edit(0);
    client.open(&root_uri, 1, &first);
    client.await_publish(&root_uri, 1);
    for warmup in 0..warmups {
        let revision = (warmup + 2) as i32;
        let text = script_for_edit(warmup);
        client.change(&root_uri, revision, &text);
        client.await_publish(&root_uri, revision);
    }
    let mut results = Vec::new();
    for sample in 0..samples {
        let revision = (warmups + sample + 2) as i32;
        let text = script_for_edit(sample);
        let start = Instant::now();
        client.change(&root_uri, revision, &text);
        let published = client.await_publish(&root_uri, revision);
        let millis = start.elapsed().as_secs_f64() * 1000.0;
        results.push(Sample {
            millis,
            digest: serde_json::to_string(&published["params"]["diagnostics"]).unwrap(),
        });
    }
    let rss = client.rss_kib();
    let stderr = fs::read_to_string(&client.stderr_log).unwrap_or_default();
    client.shutdown();
    (results, rss, stderr)
}

fn median_and_p95(samples: &[Sample]) -> (f64, f64) {
    let mut times: Vec<f64> = samples.iter().map(|sample| sample.millis).collect();
    times.sort_by(|left, right| left.partial_cmp(right).unwrap());
    let median = times[times.len() / 2];
    let p95_index = ((times.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(times.len() - 1);
    (median, times[p95_index])
}

fn assert_same_digest(incremental: &[Sample], full: &[Sample]) {
    assert_eq!(incremental.len(), full.len());
    for (index, (incremental, full)) in incremental.iter().zip(full).enumerate() {
        assert_eq!(
            incremental.digest, full.digest,
            "diagnostics differed at sample {index}"
        );
    }
}

fn reported_reuse(stderr: &str) -> usize {
    stderr
        .lines()
        .filter_map(|line| line.split("reused=").nth(1))
        .filter_map(|rest| rest.split_whitespace().next())
        .filter_map(|value| value.parse::<usize>().ok())
        .sum()
}

#[derive(Debug, Default)]
struct CacheSummary {
    retained_entries: usize,
    retained_fragments: usize,
    retained_bytes: usize,
    lookup_hits: usize,
    lookup_misses: usize,
    full_fallbacks: usize,
}

fn last_stat(line: &str, key: &str) -> Option<usize> {
    line.split(&format!("{key}="))
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn cache_summary(stderr: &str) -> CacheSummary {
    let Some(line) = stderr
        .lines()
        .rev()
        .find(|line| line.starts_with("neolint-lsp incremental-ast"))
    else {
        return CacheSummary::default();
    };
    CacheSummary {
        retained_entries: last_stat(line, "retained_entries").unwrap_or(0),
        retained_fragments: last_stat(line, "retained_fragments").unwrap_or(0),
        retained_bytes: last_stat(line, "retained_bytes").unwrap_or(0),
        lookup_hits: last_stat(line, "lookup_hits").unwrap_or(0),
        lookup_misses: last_stat(line, "lookup_misses").unwrap_or(0),
        full_fallbacks: last_stat(line, "full_fallbacks").unwrap_or(0),
    }
}

#[test]
fn lsp_incremental_reanalysis_reuses_fragments_with_identical_output() {
    let workspace = unique_dir("reuse");
    let plain = |edit: usize| plain_script(40, edit % 5, edit % 2 == 0);
    let include = |edit: usize| include_workspace(&workspace, edit % 2 == 0);
    let workloads: [(&str, &dyn Fn(usize) -> String); 2] =
        [("plain", &plain), ("include", &include)];
    let mut reuse_seen = 0usize;
    for (prefix, script_for_edit) in workloads {
        let incremental = run_workload(
            &workspace,
            true,
            &format!("{prefix}-inc"),
            script_for_edit,
            1,
            3,
        );
        let full = run_workload(
            &workspace,
            false,
            &format!("{prefix}-full"),
            script_for_edit,
            1,
            3,
        );
        assert_same_digest(&incremental.0, &full.0);
        let reuse = reported_reuse(&incremental.2);
        assert!(
            reuse > 0,
            "incremental server reported no fragment reuse for {prefix}:\n{}",
            incremental.2
        );
        reuse_seen += reuse;
    }
    assert!(reuse_seen > 0);
    fs::remove_dir_all(workspace).unwrap();
}

#[test]
#[ignore = "timing benchmark; run manually with --ignored --nocapture"]
fn benchmark_lsp_incremental_ast_reuse() {
    const WARMUPS: usize = 20;
    const SAMPLES: usize = 100;
    let workspace = unique_dir("benchmark");
    let plain = |edit: usize| plain_script(300, 150, edit % 2 == 0);
    let include = |edit: usize| include_workspace(&workspace, edit % 2 == 0);
    let workloads: [(&str, &dyn Fn(usize) -> String); 2] = [
        ("plain-300-functions", &plain),
        ("preprocessed-include", &include),
    ];
    for (workload, script_for_edit) in workloads {
        let incremental = run_workload(
            &workspace,
            true,
            &format!("{workload}-inc"),
            script_for_edit,
            WARMUPS,
            SAMPLES,
        );
        let full = run_workload(
            &workspace,
            false,
            &format!("{workload}-full"),
            script_for_edit,
            WARMUPS,
            SAMPLES,
        );
        assert_same_digest(&incremental.0, &full.0);
        let (incremental_median, incremental_p95) = median_and_p95(&incremental.0);
        let (full_median, full_p95) = median_and_p95(&full.0);
        let reuse = reported_reuse(&incremental.2);
        let cache = cache_summary(&incremental.2);
        println!(
            "BENCH workload={workload} incremental_median_ms={incremental_median:.3} incremental_p95_ms={incremental_p95:.3} full_median_ms={full_median:.3} full_p95_ms={full_p95:.3} samples={SAMPLES} reuse_events={reuse} retained_entries={} retained_fragments={} retained_bytes={} lookup_hits={} lookup_misses={} full_fallbacks={} incremental_rss_kib={:?} full_rss_kib={:?}",
            cache.retained_entries,
            cache.retained_fragments,
            cache.retained_bytes,
            cache.lookup_hits,
            cache.lookup_misses,
            cache.full_fallbacks,
            incremental.1, full.1
        );
        if std::env::var_os("NEOLINT_BENCH_BASELINE").is_none() {
            assert!(reuse > 0, "no reuse reported for {workload}");
        }
    }
    fs::remove_dir_all(workspace).unwrap();
}
