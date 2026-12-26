//! Runs the example plugin and hostile modules in the sandbox.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::future::{join_all, select};
use happy_plugin_runner::{
    Bundle, CallError, FetchRequest, FetchResponse, Host, Limits, Plugin, Swap,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

struct TestHost {
    storage: Mutex<BTreeMap<String, String>>,
    fetched: Mutex<Vec<FetchRequest>>,
    token: Option<String>,
    /// Fetches running now, and the most there ever were.
    open: AtomicUsize,
    most: AtomicUsize,
    /// A fetch answers once it gets one of these.
    answers: Semaphore,
}

impl Default for TestHost {
    fn default() -> Self {
        Self {
            storage: Mutex::default(),
            fetched: Mutex::default(),
            token: None,
            open: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
            answers: Semaphore::new(Semaphore::MAX_PERMITS),
        }
    }
}

/// Counts a fetch as over even when it is dropped halfway.
struct Open<'a>(&'a AtomicUsize);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

impl Host for TestHost {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, String> {
        let name = request.url.rsplit_once("/repos/").unwrap().1.to_owned();
        self.fetched.lock().unwrap().push(request);
        let open = self.open.fetch_add(1, SeqCst) + 1;
        let _open = Open(&self.open);
        self.most.fetch_max(open, SeqCst);
        self.answers.acquire().await.unwrap().forget();
        Ok(FetchResponse {
            status: if name == "no/such" { 404 } else { 200 },
            headers: vec![],
            body: json!({"full_name": name, "description": null, "stargazers_count": 7, "x": 1})
                .to_string(),
        })
    }
    async fn secret(&self, _: &str) -> Result<Option<String>, String> {
        Ok(self.token.clone())
    }
    async fn storage_get(&self, key: &str) -> Result<Option<String>, String> {
        // So that calls at once all read before any writes.
        tokio::task::yield_now().await;
        Ok(self.storage.lock().unwrap().get(key).cloned())
    }
    async fn storage_set(&self, key: &str, value: String) -> Result<(), String> {
        self.storage.lock().unwrap().insert(key.into(), value);
        Ok(())
    }
    async fn storage_swap(
        &self,
        key: &str,
        old: Option<String>,
        new: String,
    ) -> Result<Swap, String> {
        let mut storage = self.storage.lock().unwrap();
        let current = storage.get(key).cloned();
        let swapped = current == old;
        if swapped {
            storage.insert(key.into(), new);
        }
        Ok(Swap { swapped, current })
    }
    async fn storage_delete(&self, key: &str) -> Result<(), String> {
        self.storage.lock().unwrap().remove(key);
        Ok(())
    }
    fn log(&self, _: &str) {}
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

fn hello() -> Plugin {
    Plugin::new(example(), Limits::default()).unwrap()
}

fn small() -> Limits {
    Limits {
        memory_bytes: 2 * 1024 * 1024,
        fuel: 10_000_000,
        ..Limits::default()
    }
}

/// A module whose `plugin_step_v1` is `step`, with `data` at address 0, under the example's
/// manifest.
fn module(alloc: &str, step: &str, data: &str) -> Plugin {
    let data = data.replace('"', "\\\"");
    let wat = format!(
        r#"(module
             (memory (export "memory") 1)
             (data (i32.const 0) "{data}")
             (func (export "plugin_alloc") (param i32) (result i32) {alloc})
             (func $step (export "plugin_step_v1") (param i32 i32) (result i64) {step}))"#
    );
    let bundle = Bundle {
        wasm: wat::parse_str(wat).unwrap(),
        ..example().clone()
    };
    Plugin::new(&bundle, small()).unwrap()
}

const ALLOC: &str = "i32.const 4096";
const SPIN: &str = "(loop $l (br $l)) (i64.const 0)";

async fn stopped(alloc: &str, step: &str, data: &str) -> String {
    let plugin = module(alloc, step, data);
    match plugin.call("hello", json!({}), &TestHost::default()).await {
        Err(CallError::Stopped(why)) => why,
        other => panic!("not stopped: {other:?}"),
    }
}

/// Why a module that answers every event with `output` is stopped.
async fn stopped_saying(output: Value) -> String {
    let output = output.to_string();
    stopped(ALLOC, &format!("(i64.const {})", output.len()), &output).await
}

#[tokio::test]
async fn runs_tools_and_keeps_only_storage() {
    let (plugin, host) = (hello(), TestHost::default());
    for times in 1..=3 {
        let result = plugin.call("hello", json!({"name": "Ada"}), &host).await;
        let expected = json!({"greeting": "Hello, Ada!", "times_greeted": times});
        assert_eq!(result, Ok(expected));
    }
    let other = TestHost::default();
    let other = plugin.call("hello", json!({"name": "Ada"}), &other).await;
    assert_eq!(other.unwrap()["times_greeted"], 1);
}

#[tokio::test]
async fn fetches_with_a_secret_when_it_is_set() {
    for token in [None, Some("t0ken".to_owned())] {
        let host = TestHost {
            token: token.clone(),
            ..TestHost::default()
        };
        let input = json!({"repositories": ["a/b"]});
        let result = hello().call("github_repos", input, &host).await;
        let expected = json!([{"full_name": "a/b", "description": null, "stargazers_count": 7}]);
        assert_eq!(result, Ok(expected));
        let sent = host.fetched.lock().unwrap()[0].clone();
        assert_eq!(sent.url, "https://api.github.com/repos/a/b");
        let sent = sent.headers.into_iter().find(|(n, _)| n == "authorization");
        assert_eq!(sent.map(|(_, v)| v), token.map(|t| format!("Bearer {t}")));
    }
}

#[tokio::test]
async fn a_bad_call_is_an_error_not_a_crash() {
    let (plugin, host) = (hello(), TestHost::default());
    let bad = plugin.call("hello", json!({}), &host).await;
    assert!(matches!(bad, Err(CallError::Failed(_))));
    let unknown = plugin.call("nope", json!({}), &host).await;
    assert_eq!(unknown, Err(CallError::UnknownTool));
    // As deep as JSON may go, which the plugin's small stack must hold.
    let deep = (0..120).fold(json!(1), |inner, _| json!([inner]));
    let deep = plugin.call("hello", json!({"name": deep}), &host).await;
    assert!(matches!(deep, Err(CallError::Failed(_))), "{deep:?}");
}

/// Waits until `count` fetches are open at once.
async fn opened(host: &TestHost, count: usize) {
    let wait = async {
        while host.open.load(SeqCst) < count {
            tokio::task::yield_now().await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(30), wait).await;
    waited.unwrap_or_else(|_| panic!("only {} were open", host.open.load(SeqCst)));
}

#[tokio::test]
async fn a_call_can_be_a_task_of_its_own() {
    let host = std::sync::Arc::new(TestHost::default());
    let call = async move { hello().call("hello", json!({"name": "Ada"}), &*host).await };
    assert!(tokio::spawn(call).await.unwrap().is_ok());
}

/// `#[tokio::test]` has one thread, so none of these waits on a thread of its own.
#[tokio::test]
async fn many_calls_wait_on_one_thread() {
    const CALLS: usize = 1000;
    let plugin = hello();
    let host = TestHost {
        answers: Semaphore::new(0),
        ..TestHost::default()
    };
    let calls = join_all((0..CALLS).map(|i| {
        let input = json!({"repositories": [format!("a/{i}")]});
        plugin.call("github_repos", input, &host)
    }));
    let release = async {
        opened(&host, CALLS).await;
        host.answers.add_permits(CALLS);
    };
    let (results, ()) = tokio::join!(calls, release);
    for (i, result) in results.into_iter().enumerate() {
        assert_eq!(result.unwrap()[0]["full_name"], format!("a/{i}"));
    }
}

#[tokio::test]
async fn one_call_fetches_many_at_once_up_to_its_limit() {
    let host = TestHost {
        answers: Semaphore::new(0),
        ..TestHost::default()
    };
    let names: Vec<String> = (0..100).map(|i| format!("a/{i}")).collect();
    let plugin = hello();
    let call = plugin.call("github_repos", json!({"repositories": names}), &host);
    let release = async {
        opened(&host, 32).await;
        host.answers.add_permits(100);
    };
    let (result, ()) = tokio::join!(call, release);
    let result = result.unwrap();
    let got: Vec<_> = result
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["full_name"])
        .collect();
    assert_eq!(got, names.iter().collect::<Vec<_>>());
    assert_eq!(host.most.load(SeqCst), 32);
}

#[tokio::test]
async fn nothing_goes_on_after_a_call_ends() {
    let host = TestHost {
        answers: Semaphore::new(0),
        ..TestHost::default()
    };
    let plugin = hello();
    let input = json!({"repositories": ["no/such", "a/b", "a/c"]});
    let call = plugin.call("github_repos", input, &host);
    // Answers only the first, a 404, which fails the call while the others still wait.
    let release = async {
        opened(&host, 3).await;
        host.answers.add_permits(1);
    };
    let (result, ()) = tokio::join!(call, release);
    assert!(matches!(result, Err(CallError::Failed(why)) if why.contains("404")));
    assert_eq!(host.open.load(SeqCst), 0);
}

#[tokio::test]
async fn updates_at_once_are_all_kept() {
    let (plugin, host) = (hello(), TestHost::default());
    let calls = (0..100).map(|_| plugin.call("hello", json!({"name": "Ada"}), &host));
    let results = join_all(calls).await;
    let mut times: Vec<u64> = results
        .into_iter()
        .map(|r| r.unwrap()["times_greeted"].as_u64().unwrap())
        .collect();
    times.sort_unstable();
    assert_eq!(times, (1..=100).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_busy_call_lets_others_run() {
    let (host, plugin) = (TestHost::default(), hello());
    let limits = Limits {
        fuel: u64::MAX,
        ..Limits::default()
    };
    let wat = format!(
        r#"(module (memory (export "memory") 1)
             (func (export "plugin_alloc") (param i32) (result i32) {ALLOC})
             (func (export "plugin_step_v1") (param i32 i32) (result i64) {SPIN}))"#
    );
    let bundle = Bundle {
        wasm: wat::parse_str(wat).unwrap(),
        ..example().clone()
    };
    let endless = Plugin::new(&bundle, limits).unwrap();
    let endless = Box::pin(endless.call("hello", json!({}), &host));
    let quick = Box::pin(plugin.call("hello", json!({"name": "Ada"}), &host));
    // The endless call is polled first, on the same thread.
    match select(endless, quick).await {
        futures_util::future::Either::Right((result, _)) => assert!(result.is_ok()),
        futures_util::future::Either::Left((result, _)) => panic!("ended: {result:?}"),
    }
}

#[tokio::test]
async fn stops_what_goes_over_a_limit() {
    let cpu = "it used too much CPU";
    assert_eq!(stopped(ALLOC, SPIN, "").await, cpu);
    let alloc = "(loop $l (br $l)) (i32.const 0)";
    assert_eq!(stopped(alloc, "(i64.const 0)", "").await, cpu);
    let deep = "(call $step (local.get 0) (local.get 1))";
    assert_eq!(stopped(ALLOC, deep, "").await, "it recursed too deep");
    // Growing past the limit fails: the module traps only if it did not.
    let grow = "(if (i32.ne (memory.grow (i32.const 64)) (i32.const -1)) (then unreachable)) (i64.const 0)";
    assert_eq!(stopped(ALLOC, grow, "").await, "its output is not valid");
    let logs = stopped_saying(json!({"logs": vec![""; 1001]})).await;
    assert_eq!(logs, "it asked the host for too much");

    let host = TestHost {
        answers: Semaphore::new(0),
        ..TestHost::default()
    };
    let limits = Limits {
        time: Duration::from_millis(50),
        ..Limits::default()
    };
    let plugin = Plugin::new(example(), limits).unwrap();
    let input = json!({"repositories": ["a/b"]});
    let late = plugin.call("github_repos", input, &host).await;
    assert_eq!(late, Err(CallError::Stopped("it ran out of time".into())));
    assert_eq!(host.open.load(SeqCst), 0);
}

#[tokio::test]
async fn an_answer_too_large_is_an_error_the_plugin_reads() {
    let host = TestHost::default();
    let huge = json!("x".repeat(2 * 1024 * 1024)).to_string();
    host.storage
        .lock()
        .unwrap()
        .insert("greeted:Ada".into(), huge);
    let result = hello().call("hello", json!({"name": "Ada"}), &host).await;
    assert_eq!(
        result,
        Err(CallError::Failed("The answer is too large.".into()))
    );
}

#[tokio::test]
async fn stops_what_breaks_the_protocol() {
    let get = json!({"id": 1, "op": "storage_get", "key": "k"});
    let same = stopped_saying(json!({"requests": [get]})).await;
    assert_eq!(same, "it used a request's number twice");
    assert_eq!(stopped_saying(json!({})).await, "it waits for nothing");
    let canceled = json!({"requests": [get], "cancel": [1, 7]});
    assert_eq!(stopped_saying(canceled).await, "it waits for nothing");
    let unknown = json!({"requests": [{"id": 1, "op": "exec"}]});
    assert_eq!(stopped_saying(unknown).await, "its output is not valid");
    assert!(
        stopped(ALLOC, "(i64.const -1)", "")
            .await
            .contains("too large")
    );
    let outside = "(i64.const -4294967295)";
    assert_eq!(stopped(ALLOC, outside, "").await, "its output is not valid");
    stopped("(i32.const -1)", "(i64.const 0)", "").await;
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
                  (func (export "plugin_step_v1") (param i32 i32) (result i64) i64.const 0)"#;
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
