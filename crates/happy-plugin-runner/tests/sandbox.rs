//! Runs the example plugin and hostile modules in the sandbox.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use happy_plugin_runner::{Bundle, CallError, FetchRequest, FetchResponse, Host, Limits, Plugin};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct TestHost {
    storage: Arc<Mutex<BTreeMap<String, String>>>,
    fetched: Arc<Mutex<Vec<FetchRequest>>>,
    token: Option<String>,
}

impl Host for TestHost {
    fn fetch(&mut self, request: FetchRequest, _: Duration) -> Result<FetchResponse, String> {
        self.fetched.lock().unwrap().push(request);
        Ok(FetchResponse {
            status: 200,
            headers: vec![],
            body: json!({"full_name": "a/b", "description": null, "stargazers_count": 7, "x": 1})
                .to_string(),
        })
    }
    fn secret(&mut self, _: &str) -> Result<Option<String>, String> {
        Ok(self.token.clone())
    }
    fn storage_get(&mut self, key: &str) -> Result<Option<String>, String> {
        Ok(self.storage.lock().unwrap().get(key).cloned())
    }
    fn storage_set(&mut self, key: &str, value: String) -> Result<(), String> {
        self.storage.lock().unwrap().insert(key.into(), value);
        Ok(())
    }
    fn storage_delete(&mut self, key: &str) -> Result<(), String> {
        self.storage.lock().unwrap().remove(key);
        Ok(())
    }
    fn log(&mut self, _: &str) {}
}

/// The example, built by the command people use.
fn example() -> &'static Bundle {
    static BUNDLE: OnceLock<Bundle> = OnceLock::new();
    BUNDLE.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hello");
        let built = Command::new(env!("CARGO_BIN_EXE_happy-plugin"))
            .arg("build")
            .arg(&dir)
            .status()
            .unwrap();
        assert!(built.success());
        Bundle::open(&dir.join("dist")).unwrap()
    })
}

fn small() -> Limits {
    Limits {
        memory_bytes: 2 * 1024 * 1024,
        fuel: 10_000_000,
        ..Limits::default()
    }
}

/// A module whose `plugin_call` is `body`, with `data` at address 0, under the example's manifest.
fn module(alloc: &str, body: &str, data: &str) -> Result<Plugin, anyhow::Error> {
    let data = data.replace('"', "\\\"");
    let wat = format!(
        r#"(module
             (import "plugin_v1" "call" (func $host (param i32 i32) (result i64)))
             (memory (export "memory") 1)
             (data (i32.const 0) "{data}")
             (func (export "plugin_alloc") (param i32) (result i32) {alloc})
             (func $call (export "plugin_call") (param i32 i32) (result i64) {body}))"#
    );
    let bundle = Bundle {
        wasm: wat::parse_str(wat).unwrap(),
        ..example().clone()
    };
    Plugin::new(&bundle, small())
}

const ALLOC: &str = "i32.const 4096";

fn stopped(alloc: &str, body: &str, data: &str) -> String {
    let plugin = module(alloc, body, data).unwrap();
    match plugin.call("hello", json!({}), TestHost::default()) {
        Err(CallError::Stopped(why)) => why,
        other => panic!("not stopped: {other:?}"),
    }
}

/// The host's answer to `request`, which the module hands back as its own.
fn ask(request: Value) -> Result<Value, CallError> {
    let request = request.to_string();
    let body = format!("(call $host (i32.const 0) (i32.const {}))", request.len());
    let plugin = module(ALLOC, &body, &request).unwrap();
    plugin.call("hello", json!({}), TestHost::default())
}

fn refused(request: Value) -> String {
    match ask(request) {
        Err(CallError::Failed(why)) => why,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn runs_tools_and_keeps_only_storage() {
    let plugin = Plugin::new(example(), Limits::default()).unwrap();
    let host = TestHost::default();
    for times in 1..=3 {
        let result = plugin.call("hello", json!({"name": "Ada"}), host.clone());
        let expected = json!({"greeting": "Hello, Ada!", "times_greeted": times});
        assert_eq!(result, Ok(expected));
    }
    let other = plugin.call("hello", json!({"name": "Ada"}), TestHost::default());
    assert_eq!(other.unwrap()["times_greeted"], 1);
}

#[test]
fn fetches_with_a_secret_when_it_is_set() {
    let plugin = Plugin::new(example(), Limits::default()).unwrap();
    for token in [None, Some("t0ken".to_owned())] {
        let host = TestHost {
            token: token.clone(),
            ..TestHost::default()
        };
        let result = plugin.call("github_repo", json!({"repository": "a/b"}), host.clone());
        let expected = json!({"full_name": "a/b", "description": null, "stargazers_count": 7});
        assert_eq!(result, Ok(expected));
        let sent = host.fetched.lock().unwrap()[0].clone();
        assert_eq!(sent.url, "https://api.github.com/repos/a/b");
        let sent = sent.headers.into_iter().find(|(n, _)| n == "authorization");
        assert_eq!(sent.map(|(_, v)| v), token.map(|t| format!("Bearer {t}")));
    }
}

#[test]
fn a_bad_call_is_an_error_not_a_crash() {
    let plugin = Plugin::new(example(), Limits::default()).unwrap();
    let call = |tool, input| plugin.call(tool, input, TestHost::default());
    assert!(matches!(
        call("hello", json!({})),
        Err(CallError::Failed(_))
    ));
    assert_eq!(call("nope", json!({})), Err(CallError::UnknownTool));
}

#[test]
fn reaches_only_what_the_manifest_allows() {
    let fetch = |url: &str| json!({"op": "fetch", "method": "GET", "url": url});
    assert!(ask(fetch("https://api.github.com/x")).is_ok());
    for url in [
        "http://api.github.com/",
        "https://api.github.com:8443/",
        "https://api.github.com@evil.example/",
        "https://api.github.com.evil.example/",
        "https://evil.example/?https://api.github.com/",
        "https://127.0.0.1/",
        "file:///etc/passwd",
    ] {
        refused(fetch(url));
    }
    let mut spoofed = fetch("https://api.github.com/");
    spoofed["headers"] = json!([["HOST", "evil.example"]]);
    refused(spoofed);
    assert!(refused(json!({"op": "secret", "name": "OTHER"})).contains("declares no secret"));
    assert!(refused(json!({"op": "secret", "name": "GITHUB_TOKEN"})).contains("not set"));
    refused(json!({"op": "storage_get", "key": ""}));
}

#[test]
fn stops_what_goes_over_a_limit() {
    let cpu = "it used too much CPU";
    assert_eq!(stopped(ALLOC, "(loop $l (br $l)) (i64.const 0)", ""), cpu);
    assert_eq!(
        stopped("(loop $l (br $l)) (i32.const 0)", "(i64.const 0)", ""),
        cpu
    );
    let deep = "(call $call (local.get 0) (local.get 1))";
    assert_eq!(stopped(ALLOC, deep, ""), "it recursed too deep");
    // Growing past the limit fails: the module traps only if it did not.
    let grow = "(if (i32.ne (memory.grow (i32.const 64)) (i32.const -1)) (then unreachable)) (i64.const 0)";
    assert_eq!(stopped(ALLOC, grow, ""), "its result is not a valid reply");
    let now = r#"{"op":"now"}"#;
    let often = "(loop $l (drop (call $host (i32.const 0) (i32.const 12))) (br $l)) (i64.const 0)";
    assert!(stopped(ALLOC, often, now).contains("too many times"));
}

#[test]
fn stops_what_breaks_the_protocol() {
    let far = "(call $host (i32.const -16) (i32.const 64))";
    assert!(stopped(ALLOC, far, "").contains("not valid"));
    let huge = "(call $host (i32.const 0) (i32.const -1))";
    assert!(stopped(ALLOC, huge, "").contains("too large"));
    assert!(stopped(ALLOC, "(i64.const -1)", "").contains("too large"));
    assert!(stopped(ALLOC, "(i64.const -4294967295)", "").contains("not a valid reply"));
    stopped("(i32.const -1)", "(i64.const 0)", "");
    // An allocator that calls the host while the host is calling it.
    let nested = "(drop (call $host (i32.const 0) (i32.const 12))) (i32.const 4096)";
    let why = stopped(nested, "(i64.const 0)", r#"{"op":"now"}"#);
    assert!(why.contains("while the host was calling it"), "{why}");
}

#[test]
fn loads_only_plugins() {
    let load = |wat: &str| {
        let wasm = wat::parse_str(wat).unwrap();
        Plugin::new(
            &Bundle {
                wasm,
                ..example().clone()
            },
            small(),
        )
    };
    assert!(load("(module)").is_err());
    let rest = r#"(func (export "plugin_alloc") (param i32) (result i32) i32.const 0)
                  (func (export "plugin_call") (param i32 i32) (result i64) i64.const 0)"#;
    let memory = r#"(memory (export "memory") 1)"#;
    assert!(load(&format!("(module {memory} {rest})")).is_ok());
    let big = r#"(memory (export "memory") 1000)"#;
    assert!(load(&format!("(module {big} {rest})")).is_err());
    let other = r#"(import "wasi_snapshot_preview1" "fd_write" (func (param i32) (result i32)))"#;
    assert!(load(&format!("(module {other} {memory} {rest})")).is_err());
    let start = "(func $s) (start $s)";
    assert!(load(&format!("(module {memory} {rest} {start})")).is_err());
}

#[test]
fn checks_the_manifest_and_images() {
    let good = serde_json::to_value(&example().manifest).unwrap();
    let read = |manifest: &Value| {
        Bundle::read(|path, _| match path {
            "plugin.json" => Ok(manifest.to_string().into_bytes()),
            "plugin.wasm" => Ok(example().wasm.clone()),
            "images/icon.png" => Ok(example().images[path].clone()),
            "bad.png" => Ok(b"not a png".to_vec()),
            _ => panic!("read `{path}`"),
        })
    };
    assert!(read(&good).is_ok());
    for (at, bad) in [
        ("/manifest_version", json!(2)),
        ("/id", json!("Hello")),
        ("/name", json!(" ")),
        ("/icon", json!("../icon.png")),
        ("/icon", json!("/etc/icon.png")),
        ("/icon", json!("bad.png")),
        ("/hosts/0", json!("*.github.com")),
        ("/hosts/0", json!("API.github.com")),
        ("/hosts/0", json!("localhost")),
        ("/hosts/0", json!("127.0.0.1")),
        ("/hosts/0", json!("a.com/path")),
        ("/secrets/0/name", json!("token")),
        ("/tools", json!([])),
        ("/tools/1/name", json!("hello")),
        ("/tools/0/effect", json!("none")),
        ("/tools/0/parameters", json!({"type": "string"})),
    ] {
        let mut manifest = good.clone();
        *manifest.pointer_mut(at).unwrap() = bad.clone();
        assert!(read(&manifest).is_err(), "{at} = {bad} was accepted");
    }
    let mut unknown = good;
    unknown["extra"] = json!(1);
    assert!(read(&unknown).is_err());
}
