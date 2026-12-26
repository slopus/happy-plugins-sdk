//! Runs the example plugin and hostile modules in the sandbox.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use futures_util::future::{join_all, select};
use happy_plugin_runner::{
    Bundle, CallError, DevHost, FetchRequest, FetchResponse, Host, Instance, Limits, Network,
    Plugin, Setup, Step, Swap, returned,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedMutexGuard, Semaphore};

struct TestHost {
    storage: Mutex<BTreeMap<String, String>>,
    managed: Mutex<BTreeMap<String, String>>,
    /// Of the one managed secret there is.
    lock: Arc<tokio::sync::Mutex<()>>,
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
            managed: Mutex::default(),
            lock: Arc::default(),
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

/// What the session example's API answers.
fn session_api(path: &str) -> Value {
    match path {
        "login" => json!({"accessToken": "a1", "refreshToken": "r1"}),
        "refresh" => json!({"accessToken": "a2", "refreshToken": "r2"}),
        "me" => json!({"firstName": "Ada", "lastName": "L", "email": "ada@example.com"}),
        _ => panic!("fetched {path}"),
    }
}

/// What the OAuth example's service answers. It knows the client secret `given`, the code `c1` and
/// the refresh token `r1`.
fn oauth_api(path: &str, request: &FetchRequest) -> (u16, Value) {
    if path == "userinfo" {
        let (_, token) = &request.headers[0];
        return (200, json!({"name": token, "sub": "1"}));
    }
    let form = form(request.body.as_deref().unwrap());
    let get = |name: &str| form.get(name).map_or("", String::as_str);
    if (get("client_id"), get("client_secret")) != ("given", "given") {
        return (400, json!({"error": "invalid_client"}));
    }
    let token = |access: &str| json!({"access_token": access, "expires_in": 3600});
    match (get("grant_type"), get("code"), get("refresh_token")) {
        ("authorization_code", "c1", "") => {
            assert_eq!(get("redirect_uri"), BACK);
            let mut tokens = token("a1");
            tokens["refresh_token"] = json!("r1");
            (200, tokens)
        }
        ("refresh_token", "", "r1") => (200, token("a2")),
        _ => (400, json!({"error": "invalid_grant"})),
    }
}

fn form(text: &str) -> BTreeMap<String, String> {
    let pairs = url::form_urlencoded::parse(text.as_bytes());
    pairs.map(|(n, v)| (n.into(), v.into())).collect()
}

const BACK: &str = "https://app.example/back";

impl Host for TestHost {
    fn redirect_uri(&self) -> Option<String> {
        Some(BACK.into())
    }
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, String> {
        if let Some(path) = request.url.strip_prefix("https://dummyjson.com/auth/") {
            let body = session_api(path).to_string();
            self.fetched.lock().unwrap().push(request);
            // Slow, so that calls at once overlap.
            tokio::time::sleep(Duration::from_millis(5)).await;
            return Ok(FetchResponse {
                status: 200,
                headers: vec![],
                body,
            });
        }
        if let Some(path) = request
            .url
            .strip_prefix("https://demo.duendesoftware.com/connect/")
        {
            let (status, body) = oauth_api(path, &request);
            self.fetched.lock().unwrap().push(request);
            return Ok(FetchResponse {
                status,
                headers: vec![],
                body: body.to_string(),
            });
        }
        if request.url == "https://api.github.com/rate_limit" {
            let good = |(_, v): &(String, String)| v == "Bearer t0ken";
            return Ok(FetchResponse {
                status: if request.headers.iter().any(good) {
                    200
                } else {
                    401
                },
                headers: vec![],
                body: "{}".into(),
            });
        }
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
    fn log(&self, _: &str) {}
}

impl Instance for TestHost {
    type Lock = OwnedMutexGuard<()>;

    async fn managed_get(&self, name: &str) -> Result<Option<String>, String> {
        tokio::task::yield_now().await;
        Ok(self.managed.lock().unwrap().get(name).cloned())
    }
    async fn managed_set(&self, name: &str, value: String) -> Result<(), String> {
        self.managed.lock().unwrap().insert(name.into(), value);
        Ok(())
    }
    async fn managed_delete(&self, name: &str) -> Result<(), String> {
        self.managed.lock().unwrap().remove(name);
        Ok(())
    }
    async fn managed_lock(&self, _: &str) -> Result<Self::Lock, String> {
        Ok(self.lock.clone().lock_owned().await)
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
}

/// An example, built by the command people use.
fn build(name: &str) -> Bundle {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let dir = examples.join(name);
    let built = Command::new(env!("CARGO_BIN_EXE_happy-plugin"))
        .arg("build")
        .arg(&dir)
        .status()
        .unwrap();
    assert!(built.success());
    Bundle::open(&dir.join("dist")).unwrap()
}

fn example() -> &'static Bundle {
    static BUNDLE: OnceLock<Bundle> = OnceLock::new();
    BUNDLE.get_or_init(|| build("hello"))
}

fn session() -> Plugin {
    static BUNDLE: OnceLock<Bundle> = OnceLock::new();
    Plugin::new(BUNDLE.get_or_init(|| build("session")), Limits::default()).unwrap()
}

fn oauth() -> Plugin {
    static BUNDLE: OnceLock<Bundle> = OnceLock::new();
    Plugin::new(BUNDLE.get_or_init(|| build("oauth")), Limits::default()).unwrap()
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
    Plugin::new(&bundle(alloc, step, data), small()).unwrap()
}

fn bundle(alloc: &str, step: &str, data: &str) -> Bundle {
    let data = data.replace('"', "\\\"");
    let wat = format!(
        r#"(module
             (memory (export "memory") 1)
             (data (i32.const 0) "{data}")
             (func (export "plugin_alloc") (param i32) (result i32) {alloc})
             (func $step (export "plugin_step_v1") (param i32 i32) (result i64) {step}))"#
    );
    Bundle {
        wasm: wat::parse_str(wat).unwrap(),
        ..example().clone()
    }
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
async fn verifies_with_the_given_secrets_before_any_instance() {
    let given = |token: &str| TestHost {
        token: Some(token.into()),
        ..TestHost::default()
    };
    // The secret is optional, and is checked only when it is there.
    assert_eq!(hello().verify(&TestHost::default()).await, Ok(()));
    assert_eq!(hello().verify(&given("t0ken")).await, Ok(()));
    let bad = hello().verify(&given("bad")).await;
    assert!(matches!(bad, Err(CallError::Failed(why)) if why.contains("401")));

    // A required one that is missing fails before the plugin runs.
    let host = TestHost::default();
    let missing = session().verify(&host).await;
    let why = "The secret `USERNAME` is not set.".to_owned();
    assert_eq!(missing, Err(CallError::Failed(why)));
    assert_eq!(host.count("login"), 0);

    let host = TestHost::signed_up();
    assert_eq!(session().verify(&host).await, Ok(()));
    assert_eq!(host.count("login"), 1);
    assert!(host.managed.lock().unwrap().is_empty());
}

/// Verifying reaches no instance, even when the host has one.
#[tokio::test]
async fn verifying_has_no_storage_and_no_managed_secrets() {
    let requests: Vec<Value> = ["storage_get", "storage_set", "storage_delete", "storage_swap"]
        .iter()
        .chain(&["managed_get", "managed_set", "managed_delete", "managed_lock"])
        .zip(1..)
        .map(|(op, id)| json!({"id": id, "op": op, "key": "k", "name": "n", "value": "v", "new": "v", "old": null}))
        .collect();
    // Fails the call if any answer has `"ok"`: the plugin ends only on its ninth event.
    let asks = json!({ "requests": requests }).to_string();
    let done = json!({"result": {"ok": null}}).to_string();
    let step = format!(
        r#"(local $at i32)
           (local.set $at (local.get 0))
           (block $end (loop $next
             (br_if $end (i32.ge_u (local.get $at) (i32.add (local.get 0) (local.get 1))))
             (if (i32.eq (i32.load (local.get $at)) (i32.const 0x3a226b6f)) (then unreachable))
             (local.set $at (i32.add (local.get $at) (i32.const 1)))
             (br $next)))
           (i32.store (i32.const 8000) (i32.add (i32.load (i32.const 8000)) (i32.const 1)))
           (if (result i64) (i32.eq (i32.load (i32.const 8000)) (i32.const 1))
             (then (i64.const {}))
             (else (if (result i64) (i32.eq (i32.load (i32.const 8000)) (i32.const 9))
               (then (i64.const {})) (else (i64.const {})))))"#,
        asks.len(),
        (asks.len() as u64) << 32 | done.len() as u64,
        // `{}`, the end of `{"result":{"ok":null}}` is no JSON, so a place of its own.
        ((asks.len() + done.len()) as u64) << 32 | 2,
    );
    let plugin = module(ALLOC, &step, &format!("{asks}{done}{{}}"));
    let host = TestHost::default();
    assert_eq!(plugin.verify(&host).await, Ok(()));
    assert!(host.storage.lock().unwrap().is_empty());
    assert!(host.managed.lock().unwrap().is_empty());
    // The same requests of an instance do succeed.
    let set_up = plugin.setup(Step::Start, &host).await;
    assert!(matches!(set_up, Err(CallError::Stopped(why)) if why.contains("panicked")));
}

#[tokio::test]
async fn sets_up_each_instance_by_its_answers() {
    let (plugin, ada, bob) = (hello(), TestHost::default(), TestHost::default());
    for (host, greeting) in [(&ada, "Hi"), (&bob, "Yo")] {
        let Ok(Setup::Ask(form)) = plugin.setup(Step::Start, host).await else {
            panic!("no form");
        };
        assert_eq!(form["children"][0]["name"], "greeting");
        assert_eq!(form["children"][0]["default"], "Hello");
        // Left empty: it asks again.
        let empty = plugin
            .setup(Step::Answers(json!({"greeting": null})), host)
            .await;
        assert_eq!(empty, Ok(Setup::Ask(form)));
        let answers = json!({"greeting": greeting});
        assert_eq!(
            plugin.setup(Step::Answers(answers), host).await,
            Ok(Setup::Done)
        );
        // Once more shows what it is.
        let again = plugin.setup(Step::Start, host).await;
        assert!(matches!(again, Ok(Setup::Ask(f)) if f["children"][0]["default"] == greeting));
    }
    for (host, expected) in [(&ada, "Hi, Eve!"), (&bob, "Yo, Eve!")] {
        let result = plugin.call("hello", json!({"name": "Eve"}), host).await;
        assert_eq!(result.unwrap()["greeting"], expected);
    }

    let wrong = plugin
        .setup(Step::Answers(json!({"greeting": 1})), &ada)
        .await;
    assert!(matches!(wrong, Err(CallError::Failed(_))));
    // One that asks nothing is ready at once.
    let nothing = session().setup(Step::Start, &TestHost::default()).await;
    assert_eq!(nothing, Ok(Setup::Done));
}

#[tokio::test]
async fn signs_an_instance_in_with_oauth() {
    let (plugin, host) = (oauth(), TestHost::signed_up());
    assert_eq!(plugin.verify(&host).await, Ok(()));
    let bad = TestHost {
        token: Some("wrong".into()),
        ..TestHost::default()
    };
    let bad = plugin.verify(&bad).await;
    assert!(matches!(bad, Err(CallError::Failed(why)) if why.contains("invalid_client")));

    let Ok(Setup::Redirect { url, state }) = plugin.setup(Step::Start, &host).await else {
        panic!("no redirect");
    };
    let sent = form(url.split_once('?').unwrap().1);
    assert_eq!((&*sent["redirect_uri"], &*sent["state"]), (BACK, &*state));
    let step = returned(&format!("code=c1&state={state}"), &state).unwrap();
    assert_eq!(plugin.setup(step.clone(), &host).await, Ok(Setup::Done));

    // The code went with what the page's challenge was made from.
    let body = host.fetched.lock().unwrap().last().unwrap().body.clone();
    let verifier = form(&body.unwrap())["code_verifier"].clone();
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
    assert_eq!(sent["code_challenge"], challenge);
    // Which works once.
    let again = plugin.setup(step, &host).await;
    assert!(matches!(again, Err(CallError::Failed(why)) if why.contains("No sign-in")));

    let who = || plugin.call("who_am_i", json!({}), &host);
    assert_eq!(who().await, Ok(json!({"name": "Bearer a1"})));
    // Expired: refreshed once, and the refresh token stays.
    let old = json!({"access_token": "a1", "refresh_token": "r1", "expires_at": 1}).to_string();
    (host.managed.lock().unwrap()).insert("oauth.tokens".into(), old);
    let before = host.count("token");
    for result in join_all((0..20).map(|_| who())).await {
        assert_eq!(result, Ok(json!({"name": "Bearer a2"})));
    }
    assert_eq!(host.count("token"), before + 1);
    assert!(host.managed.lock().unwrap()["oauth.tokens"].contains("r1"));
    assert!(host.storage.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_declined_sign_in_sets_nothing_up() {
    let (plugin, host) = (oauth(), TestHost::signed_up());
    let step = returned("error=access_denied&state=s", "s").unwrap();
    let declined = plugin.setup(step, &host).await;
    assert!(matches!(declined, Err(CallError::Failed(why)) if why.contains("access_denied")));
    let call = plugin.call("who_am_i", json!({}), &host).await;
    assert!(matches!(call, Err(CallError::Failed(why)) if why.contains("Sign in again")));
}

#[tokio::test]
async fn refuses_a_setup_that_is_not_one() {
    for (answer, why) in [
        (json!("later"), "its setup is not valid"),
        (json!({"ask": "a password"}), "its form is not an object"),
    ] {
        let output = json!({"result": {"ok": answer}}).to_string();
        let plugin = module(ALLOC, &format!("(i64.const {})", output.len()), &output);
        let set_up = plugin.setup(Step::Start, &TestHost::default()).await;
        assert_eq!(set_up, Err(CallError::Stopped(why.into())));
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
    let host = Arc::new(TestHost::default());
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

impl TestHost {
    fn signed_up() -> Self {
        Self {
            token: Some("given".into()),
            ..Self::default()
        }
    }

    /// How often `path` of the session example's API was fetched.
    fn count(&self, path: &str) -> usize {
        let fetched = self.fetched.lock().unwrap();
        fetched.iter().filter(|r| r.url.ends_with(path)).count()
    }
}

#[tokio::test]
async fn calls_at_once_renew_a_managed_secret_once() {
    let (plugin, host) = (session(), TestHost::signed_up());
    let all = || join_all((0..100).map(|_| plugin.call("who_am_i", json!({}), &host)));
    assert!(all().await.iter().all(Result::is_ok));
    assert_eq!((host.count("login"), host.count("refresh")), (1, 0));
    assert!(host.managed.lock().unwrap()["session"].contains("a1"));
    assert!(host.storage.lock().unwrap().is_empty());

    // Once it has expired, one of them refreshes it.
    let old = json!({"tokens": {"accessToken": "a1", "refreshToken": "r1"}, "expires_at": 1});
    let old = old.to_string();
    host.managed.lock().unwrap().insert("session".into(), old);
    assert!(all().await.iter().all(Result::is_ok));
    assert_eq!((host.count("login"), host.count("refresh")), (1, 1));
    assert!(host.managed.lock().unwrap()["session"].contains("a2"));
}

/// A plugin cannot change what a person gave it, even by using the same name.
#[tokio::test]
async fn managed_secrets_are_apart_from_given_ones() {
    let dir = tempfile::tempdir().unwrap();
    let host = DevHost::new(dir.path()).unwrap();
    let set = host.managed_set("GITHUB_TOKEN", "mine".into()).await;
    assert_eq!(set, Ok(()));
    assert_eq!(host.secret("GITHUB_TOKEN").await, Ok(None));
    assert_eq!(host.storage_get("GITHUB_TOKEN").await, Ok(None));
    let managed = host.managed_get("GITHUB_TOKEN").await;
    assert_eq!(managed, Ok(Some("mine".into())));
}

#[tokio::test]
async fn the_dev_host_does_not_connect_to_private_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let request = FetchRequest {
        method: "GET".into(),
        url: "https://localhost/".into(),
        headers: vec![],
        body: None,
    };
    let answer = DevHost::new(dir.path()).unwrap().fetch(request).await;
    assert!(answer.unwrap_err().contains("no public address"));
}

#[tokio::test]
async fn a_call_that_ends_lets_go_of_its_lock() {
    // Nothing is given, so signing in fails while the lock is held.
    let (plugin, host) = (session(), TestHost::default());
    let failed = plugin.call("who_am_i", json!({}), &host).await;
    assert!(matches!(failed, Err(CallError::Failed(why)) if why.contains("not set")));
    assert!(host.lock.try_lock().is_ok());

    // So does one that is dropped halfway.
    let host = TestHost::signed_up();
    let mut call = Box::pin(plugin.call("who_am_i", json!({}), &host));
    while host.count("login") == 0 {
        let _ = tokio::time::timeout(Duration::from_millis(1), &mut call).await;
    }
    assert!(host.lock.try_lock().is_err());
    drop(call);
    assert!(host.lock.try_lock().is_ok());
}

/// More wait for the lock than may run at once, and the holder still gets its turn.
#[tokio::test]
async fn waiting_for_a_lock_takes_no_place() {
    let lock = |id: u32| json!({"id": id, "op": "managed_lock", "name": "session"});
    let mut requests: Vec<Value> = (1..=10).map(lock).collect();
    requests.push(json!({"id": 11, "op": "secret", "name": "USERNAME"}));
    // Answers its first event with the requests, its second (the lock) with nothing new, and its
    // third (the secret) with a result.
    let outputs = [
        json!({"requests": requests}),
        json!({}),
        json!({"result": {"ok": "done"}}),
    ]
    .map(|o| o.to_string());
    let ends: Vec<usize> = outputs
        .iter()
        .scan(0, |end, o| {
            *end += o.len();
            Some(*end)
        })
        .collect();
    let at = |i: usize| {
        let start = ends[i] - outputs[i].len();
        format!(
            "(i64.const {})",
            (start as u64) << 32 | outputs[i].len() as u64
        )
    };
    let step = format!(
        "(i32.store (i32.const 8000) (i32.add (i32.load (i32.const 8000)) (i32.const 1)))
         (if (result i64) (i32.eq (i32.load (i32.const 8000)) (i32.const 1)) (then {})
           (else (if (result i64) (i32.eq (i32.load (i32.const 8000)) (i32.const 2)) (then {})
             (else {}))))",
        at(0),
        at(1),
        at(2)
    );
    let limits = Limits {
        concurrent_requests: 1,
        time: Duration::from_secs(5),
        ..small()
    };
    let bundle = Bundle {
        manifest: session().manifest().clone(),
        ..bundle(ALLOC, &step, &outputs.concat())
    };
    let plugin = Plugin::new(&bundle, limits).unwrap();
    let done = plugin
        .call("who_am_i", json!({}), &TestHost::signed_up())
        .await;
    assert_eq!(done, Ok(json!("done")));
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
        ("/network", json!("everything")),
        ("/network", json!(["api.github.com"])),
        ("/network", json!({"unrestricted": true})),
        ("/network/domains/0", json!("*.github.com")),
        ("/network/domains/0", json!("API.github.com")),
        ("/network/domains/0", json!("localhost")),
        ("/network/domains/0", json!("api.github.com.")),
        ("/network/domains/0", json!("127.0.0.1")),
        ("/network/domains/0", json!("a.com/path")),
        ("/secrets/0/name", json!("token")),
        ("/secrets/0/optional", json!("yes")),
        ("/tools", json!([])),
        ("/tools/1/name", json!("hello")),
        ("/tools/0/effect", json!("none")),
        ("/tools/0/parameters", json!({"type": "string"})),
    ] {
        let mut manifest = good.clone();
        *manifest.pointer_mut(at).unwrap() = bad.clone();
        assert!(read(&manifest).is_err(), "{at} = {bad} was accepted");
    }
    let mut open = good.clone();
    open["network"] = json!("unrestricted");
    assert_eq!(read(&open).unwrap().manifest.network, Network::Unrestricted);
    open.as_object_mut().unwrap().remove("network");
    let closed = read(&open).unwrap().manifest.network;
    assert_eq!(closed, Network::Domains(vec![]));
    let mut unknown = good;
    unknown["extra"] = json!(1);
    assert!(read(&unknown).is_err());
}
