//! Helpers the integration tests share: an isolated environment, fixtures, running a command,
//! costlier prices, and expected paths.
#![allow(dead_code, unused_imports, reason = "each test binary uses part of it")]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};

#[path = "../../src/test_support/paths.rs"]
mod paths;
pub use paths::native_path;

#[cfg(unix)]
#[path = "../../src/test_support/tools.rs"]
mod tools;
#[cfg(unix)]
pub use tools::{find_tool, link_tools};

/// Resolve symlinks and spell the path as `discovery::realpath` does.
pub fn realpath(path: &Path) -> PathBuf {
    let canonical = path.canonicalize().unwrap();
    #[cfg(windows)]
    {
        let path = canonical.to_str().unwrap();
        if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{share}"));
        }
        if let Some(path) = path.strip_prefix(r"\\?\") {
            return PathBuf::from(path);
        }
    }
    canonical
}

/// `command` without this process's environment, except what Windows needs to run one
/// (without `SystemRoot`, Winsock cannot open a socket) and where a coverage run keeps its
/// profiles, which a child would otherwise write to its working directory, often a test's
/// temporary one.
pub fn isolated(command: &mut Command) -> &mut Command {
    command.env_clear();
    for name in ["SystemRoot", "LLVM_PROFILE_FILE"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

/// The checked-in fixture `name`.
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test/fixtures")
        .join(name)
}

/// Run `command` to its end: its exit code, stdout and stderr.
pub fn run(command: &mut Command) -> (i32, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = command.output().unwrap();
    let stderr = String::from_utf8(stderr).unwrap();
    (
        exit_code(status, command, &stderr),
        String::from_utf8(stdout).unwrap(),
        stderr,
    )
}

/// The child's exit code, failing with its arguments, status and stderr if it has none.
///
/// A signal ends a Unix child without a code; Display names the signal and any core dump.
pub fn exit_code(status: ExitStatus, command: &Command, stderr: &str) -> i32 {
    status.code().unwrap_or_else(|| {
        let args: Vec<_> = command.get_args().collect();
        panic!("token-max {args:?} ended by {status}, not an exit code; stderr:\n{stderr}")
    })
}

/// The price catalog `catalog` with every price ten thousand times its own, written in `dir`,
/// so a fixture's saving reaches what a walk asks about: it leaves out a change saving under
/// $1/mo.
pub fn costly_prices(catalog: &Path, dir: &Path) -> PathBuf {
    use serde_json::{Value, json};
    fn scale(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (key, value) in map.iter_mut() {
                    match value {
                        Value::Number(n) if key != "size" => {
                            *value = json!(n.as_f64().unwrap() * 1e4);
                        }
                        _ => scale(value),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(scale),
            _ => {}
        }
    }
    let mut prices: Value =
        serde_json::from_str(&std::fs::read_to_string(catalog).unwrap()).unwrap();
    for provider in prices.as_object_mut().unwrap().values_mut() {
        for model in provider["models"].as_object_mut().unwrap().values_mut() {
            scale(&mut model["cost"]);
        }
    }
    let costly = dir.join("costly-prices.json");
    std::fs::write(&costly, prices.to_string()).unwrap();
    costly
}

/// A standard Claude request with measured cache writes and reads.
pub fn cache_request(minute: u8, ttl: &str, write: u64, read: u64) -> serde_json::Value {
    serde_json::json!({
        "type":"assistant", "sessionId":"controlled", "version":"2.1.314",
        "timestamp":format!("2026-11-01T00:{minute:02}:00Z"),
        "entrypoint":"sdk-ts", "querySource":"sdk", "promptCacheRequested":ttl,
        "message":{"id":format!("message-{minute}"), "model":"claude-opus-5-5",
            "usage":{"input_tokens":0, "output_tokens":20, "service_tier":"standard",
                "server_tool_use":{"web_search_requests":0,"web_fetch_requests":0},
                "speed":"standard", "inference_geo":"global", "cache_read_input_tokens":read,
                "cache_creation_input_tokens":write, "cache_creation":{
                    "ephemeral_5m_input_tokens":if ttl == "5m" {write} else {0},
                    "ephemeral_1h_input_tokens":if ttl == "1h" {write} else {0}
                }}}
    })
}
