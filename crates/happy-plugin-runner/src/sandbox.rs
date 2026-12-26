use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use futures_util::future::{AbortHandle, abortable};
use futures_util::stream::FuturesUnordered;
use happy_plugin::protocol::{
    Event, EventKind, FetchRequest, FetchResponse, Operation, Output, Reply, Request, Setup, Swap,
};
use serde_json::{Value, json};
use wasmi::errors::HostError;
use wasmi::{
    CompilationMode, Config, Engine, Error, Extern, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, TrapCode, TypedFunc, TypedResumableCall, WasmParams, WasmResults,
};

use crate::{Bundle, Manifest};

/// How much CPU a call uses before it lets others on its thread run: about a millisecond.
const FUEL_SLICE: u64 = 1_000_000;

const MAX_MANAGED: usize = 64 * 1024;

/// What a plugin reaches outside its sandbox: the same for all its instances. The sandbox asks only
/// for what the manifest allows; an error's text is shown to the plugin.
///
/// One call may ask for several things at once. A future is dropped when its answer is no longer
/// wanted. Write each method as an `async fn` that does not block its thread.
pub trait Host: Sync {
    /// Sends `request`, whose URL is HTTPS on a domain the manifest allows. Follow no redirect, or
    /// an allowed domain could lead to any other. To run plugins you do not trust, also refuse
    /// domains that resolve to private addresses, by [`is_public`](crate::is_public) of the address
    /// you connect to. Read no more of a body than you mean to hold in memory.
    fn fetch(
        &self,
        request: FetchRequest,
    ) -> impl Future<Output = Result<FetchResponse, String>> + Send;
    /// One of the manifest's `secrets`, as the operator gave it; `None` when it is not set.
    fn secret(&self, name: &str) -> impl Future<Output = Result<Option<String>, String>> + Send;
    fn log(&self, message: &str);
}

/// One instance of a plugin: what the plugin keeps for it, which no other instance may reach.
pub trait Instance: Host {
    /// Holds a managed secret's lock until dropped.
    type Lock: Send;

    /// One of the plugin's own secrets, which it set under a name of its choice. The names are apart
    /// from those of `secret`. Keep these as you keep any secret: encrypted, and never shown or
    /// logged.
    fn managed_get(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send;
    fn managed_set(
        &self,
        name: &str,
        value: String,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn managed_delete(&self, name: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// Waits until nobody holds the lock of a managed secret, then holds it. It must exclude every
    /// call of the instance, on other machines too, and end by itself if this process dies.
    fn managed_lock(&self, name: &str) -> impl Future<Output = Result<Self::Lock, String>> + Send;
    fn storage_get(&self, key: &str)
    -> impl Future<Output = Result<Option<String>, String>> + Send;
    fn storage_set(
        &self,
        key: &str,
        value: String,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Sets `key` to `new` only if it holds `old` (`None`: nothing), as one atomic step.
    fn storage_swap(
        &self,
        key: &str,
        old: Option<String>,
        new: String,
    ) -> impl Future<Output = Result<Swap, String>> + Send;
    fn storage_delete(&self, key: &str) -> impl Future<Output = Result<(), String>> + Send;
}

/// Stands in for the instance while a plugin is verified, when it has none.
struct NoInstance<'a, H>(&'a H);

fn no_instance<T>() -> Result<T, String> {
    Err("There is no storage and are no managed secrets before there is an instance.".into())
}

impl<H: Host> Host for NoInstance<'_, H> {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, String> {
        self.0.fetch(request).await
    }
    async fn secret(&self, name: &str) -> Result<Option<String>, String> {
        self.0.secret(name).await
    }
    fn log(&self, message: &str) {
        self.0.log(message);
    }
}

impl<H: Host> Instance for NoInstance<'_, H> {
    type Lock = ();

    async fn managed_get(&self, _: &str) -> Result<Option<String>, String> {
        no_instance()
    }
    async fn managed_set(&self, _: &str, _: String) -> Result<(), String> {
        no_instance()
    }
    async fn managed_delete(&self, _: &str) -> Result<(), String> {
        no_instance()
    }
    async fn managed_lock(&self, _: &str) -> Result<(), String> {
        no_instance()
    }
    async fn storage_get(&self, _: &str) -> Result<Option<String>, String> {
        no_instance()
    }
    async fn storage_set(&self, _: &str, _: String) -> Result<(), String> {
        no_instance()
    }
    async fn storage_swap(&self, _: &str, _: Option<String>, _: String) -> Result<Swap, String> {
        no_instance()
    }
    async fn storage_delete(&self, _: &str) -> Result<(), String> {
        no_instance()
    }
}

/// What one call may use.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub memory_bytes: usize,
    /// CPU, in the engine's units: about one for each instruction.
    pub fuel: u64,
    /// Requests to the host and log lines, in all.
    pub requests: usize,
    /// Requests running at once, besides those that wait for a lock. More wait their turn.
    pub concurrent_requests: usize,
    /// The largest JSON message either way.
    pub message_bytes: usize,
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            fuel: 1_000_000_000,
            requests: 1000,
            concurrent_requests: 32,
            message_bytes: 1024 * 1024,
            time: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CallError {
    /// The manifest lists no such tool.
    UnknownTool,
    /// The plugin failed, and says why.
    Failed(String),
    /// The sandbox stopped the call: the plugin crashed or went over a limit.
    Stopped(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTool => f.write_str("the plugin has no such tool"),
            Self::Failed(why) => f.write_str(why),
            Self::Stopped(why) => write!(f, "the plugin was stopped: {why}"),
        }
    }
}

impl std::error::Error for CallError {}

/// Why the sandbox stops a call.
#[derive(Debug)]
struct Stop(&'static str);

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl HostError for Stop {}

fn stop<T>(why: &'static str) -> Result<T, Error> {
    Err(Error::host(Stop(why)))
}

/// A plugin ready to run. Cheap to clone; its calls share only its read-only code.
#[derive(Clone)]
pub struct Plugin {
    manifest: Arc<Manifest>,
    module: Module,
    limits: Limits,
}

impl Plugin {
    /// Loads a bundle's module and checks that it is a plugin. Runs none of its code.
    pub fn new(bundle: &Bundle, limits: Limits) -> Result<Self> {
        let mut config = Config::default();
        config
            .consume_fuel(true)
            .compilation_mode(CompilationMode::Eager)
            .allow_start_fn(false)
            .wasm_multi_memory(false)
            .wasm_memory64(false)
            .wasm_custom_page_sizes(false)
            .wasm_wide_arithmetic(false)
            .wasm_tail_call(false);
        let module = Module::new(&Engine::new(&config), &bundle.wasm)
            .context("plugin.wasm is not a module the sandbox runs")?;
        Running::new(&module, &limits).context("plugin.wasm does not fit the plugin interface")?;
        Ok(Self {
            manifest: Arc::new(bundle.manifest.clone()),
            module,
            limits,
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Checks that the plugin works with the operator's secrets, by its own code. Do this when the
    /// plugin is added, and again when its secrets or its version change, and let nobody make an
    /// instance until it succeeds.
    pub async fn verify<H: Host>(&self, host: &H) -> Result<(), CallError> {
        for secret in self.manifest.secrets.iter().filter(|s| !s.optional) {
            let name = &secret.name;
            let value = host.secret(name).await.map_err(CallError::Failed)?;
            if value.is_none() {
                let why = format!("The secret `{name}` is not set.");
                return Err(CallError::Failed(why));
            }
        }
        self.start(EventKind::Verify, &NoInstance(host)).await?;
        Ok(())
    }

    /// Sets up an instance. Start with no `answers`. For [`Setup::Ask`], show the form and run this
    /// again with what the person answered, until it is [`Setup::Done`]: only then call tools. The
    /// form comes from the plugin, so check it as you do anything you did not write.
    pub async fn setup<I: Instance>(
        &self,
        answers: Option<Value>,
        instance: &I,
    ) -> Result<Setup, CallError> {
        let setup = self.start(EventKind::Setup { answers }, instance).await?;
        match serde_json::from_value(setup) {
            Ok(Setup::Ask(form)) if !form.is_object() => {
                Err(CallError::Stopped("its form is not an object".into()))
            }
            Ok(setup) => Ok(setup),
            Err(_) => Err(CallError::Stopped("its setup is not valid".into())),
        }
    }

    /// Runs `tool` with `input`. Any number of calls may run at once, on Tokio with its timer
    /// enabled, each in a sandbox of its own that is gone when this ends. While a call waits for
    /// the host it holds memory but no thread, and one that computes lets others run between.
    /// Dropping the future ends the call. The same holds for `verify` and `setup`.
    pub async fn call<I: Instance>(
        &self,
        tool: &str,
        input: Value,
        instance: &I,
    ) -> Result<Value, CallError> {
        if !self.manifest.tools.iter().any(|t| t.name == tool) {
            return Err(CallError::UnknownTool);
        }
        let name = tool.to_owned();
        self.start(EventKind::Tool { name, input }, instance).await
    }

    async fn start<I: Instance>(&self, event: EventKind, host: &I) -> Result<Value, CallError> {
        match tokio::time::timeout(self.limits.time, self.drive(event, host)).await {
            Ok(Ok(Reply::Ok(value))) => Ok(value),
            Ok(Ok(Reply::Error(why))) => Err(CallError::Failed(why)),
            Ok(Err(error)) => Err(CallError::Stopped(explain(&error))),
            Err(_) => Err(CallError::Stopped("it ran out of time".into())),
        }
    }

    async fn drive<I: Instance>(&self, mut event: EventKind, host: &I) -> Result<Reply, Error> {
        let limits = &self.limits;
        let mut plugin = Running::new(&self.module, limits)?;
        let mut asked = 0;
        let mut last_id = 0;
        let mut queued: VecDeque<Request> = VecDeque::new();
        let mut running = FuturesUnordered::new();
        let mut aborts: HashMap<u32, AbortHandle> = HashMap::new();
        let mut locks: HashMap<u32, I::Lock> = HashMap::new();
        // Of `running`, those that count towards the limit. One that waits for a lock does not, or
        // enough of them would keep the lock's holder from ever finishing.
        let mut busy = 0;
        loop {
            let output = plugin.step(event, limits).await?;
            asked += output.requests.len() + output.logs.len();
            if asked > limits.requests {
                return stop("it asked the host for too much");
            }
            for message in &output.logs {
                host.log(message);
            }
            if let Some(result) = output.result {
                return Ok(result);
            }
            for request in output.requests {
                if request.id <= last_id {
                    return stop("it used a request's number twice");
                }
                last_id = request.id;
                queued.push_back(request);
            }
            for id in output.cancel {
                queued.retain(|r| r.id != id);
                locks.remove(&id);
                if let Some(abort) = aborts.remove(&id) {
                    abort.abort();
                }
            }
            event = loop {
                while busy < limits.concurrent_requests
                    && let Some(Request { id, operation }) = queued.pop_front()
                {
                    let counts = !matches!(operation, Operation::ManagedLock { .. });
                    busy += usize::from(counts);
                    let (answer, abort) = abortable(answer(&self.manifest, operation, host));
                    aborts.insert(id, abort);
                    running.push(async move { (id, counts, answer.await) });
                }
                match running.next().await {
                    Some((id, counts, done)) => {
                        busy -= usize::from(counts);
                        if let Ok((reply, lock)) = done {
                            aborts.remove(&id);
                            locks.extend(lock.map(|lock| (id, lock)));
                            break EventKind::Reply { id, reply };
                        }
                        // Canceled: its place is free for another.
                    }
                    None => return stop("it waits for nothing"),
                }
            };
        }
    }
}

/// One call's own copy of the plugin.
struct Running {
    store: Store<StoreLimits>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    step: TypedFunc<(u32, u32), u64>,
    /// What the call has left.
    fuel: u64,
}

impl Running {
    fn new(module: &Module, limits: &Limits) -> Result<Self, Error> {
        let engine = module.engine();
        let bounds = StoreLimitsBuilder::new()
            .instances(1)
            .memories(1)
            .memory_size(limits.memory_bytes)
            .tables(1)
            .table_elements(100_000)
            .build();
        let mut store = Store::new(engine, bounds);
        store.limiter(|bounds| bounds);
        store.set_fuel(limits.fuel)?;
        // An empty linker: a plugin imports nothing.
        let instance = Linker::new(engine).instantiate_and_start(&mut store, module)?;
        let memory = instance.get_export(&store, "memory");
        let Some(memory) = memory.and_then(Extern::into_memory) else {
            return stop("it exports no memory");
        };
        Ok(Self {
            memory,
            alloc: instance.get_typed_func(&store, "plugin_alloc")?,
            step: instance.get_typed_func(&store, "plugin_step_v1")?,
            fuel: store.get_fuel()?,
            store,
        })
    }

    async fn step(&mut self, kind: EventKind, limits: &Limits) -> Result<Output, Error> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_millis() as u64;
        let id = match kind {
            EventKind::Reply { id, .. } => Some(id),
            _ => None,
        };
        let mut event = to_json(&Event { now, kind });
        if event.len() > limits.message_bytes {
            let Some(id) = id else {
                return stop("its input is too large");
            };
            let reply = Reply::Error("The answer is too large.".into());
            let kind = EventKind::Reply { id, reply };
            event = to_json(&Event { now, kind });
        }
        let len = event.len() as u32;
        let ptr = self.run(self.alloc, len).await?;
        self.memory.write(&mut self.store, ptr as usize, &event)?;
        drop(event);
        let packed = self.run(self.step, (ptr, len)).await?;
        let (start, len) = ((packed >> 32) as usize, packed as u32 as usize);
        if len > limits.message_bytes {
            return stop("its output is too large");
        }
        let output = self.memory.data(&self.store).get(start..start + len);
        match output.map(serde_json::from_slice) {
            Some(Ok(output)) => Ok(output),
            _ => stop("its output is not valid"),
        }
    }

    /// Calls `func`, letting other tasks run after each [`FUEL_SLICE`].
    async fn run<P, R>(&mut self, func: TypedFunc<P, R>, params: P) -> Result<R, Error>
    where
        P: WasmParams,
        R: WasmResults,
    {
        let mut granted = self.grant(0)?;
        let mut call = func.call_resumable(&mut self.store, params);
        loop {
            self.fuel -= granted - self.store.get_fuel()?;
            match call? {
                TypedResumableCall::Finished(result) => return Ok(result),
                TypedResumableCall::OutOfFuel(paused) => {
                    tokio::task::yield_now().await;
                    granted = self.grant(paused.required_fuel())?;
                    call = paused.resume(&mut self.store);
                }
                TypedResumableCall::HostTrap(_) => return stop("it called the host"),
            }
        }
    }

    fn grant(&mut self, required: u64) -> Result<u64, Error> {
        let granted = FUEL_SLICE.max(required).min(self.fuel);
        if granted == 0 || granted < required {
            return Err(TrapCode::OutOfFuel.into());
        }
        self.store.set_fuel(granted)?;
        Ok(granted)
    }
}

/// Does what the plugin asks, if the manifest allows it, and answers with the lock it took, if any.
/// A refusal is an error the plugin reads.
async fn answer<I: Instance>(
    manifest: &Manifest,
    operation: Operation,
    host: &I,
) -> (Reply, Option<I::Lock>) {
    let mut lock = None;
    let answer = async {
        match operation {
            Operation::Fetch(mut request) => {
                request.url = allowed_url(manifest, &request.url)?;
                let host_header = |(name, _): &(String, String)| name.eq_ignore_ascii_case("host");
                if request.headers.iter().any(host_header) {
                    return Err("A plugin may not set the `Host` header.".into());
                }
                Ok(json!(host.fetch(request).await?))
            }
            Operation::Secret { name } => {
                if !manifest.secrets.iter().any(|s| s.name == name) {
                    return Err(format!("The manifest declares no secret `{name}`."));
                }
                (host.secret(&name).await?)
                    .map(Value::String)
                    .ok_or_else(|| format!("The secret `{name}` is not set."))
            }
            Operation::ManagedGet { name } => {
                Ok(json!(host.managed_get(checked_key(&name)?).await?))
            }
            Operation::ManagedSet { name, value } => {
                if value.len() > MAX_MANAGED {
                    return Err(format!("A managed secret is at most {MAX_MANAGED} bytes."));
                }
                Ok(json!(host.managed_set(checked_key(&name)?, value).await?))
            }
            Operation::ManagedDelete { name } => {
                Ok(json!(host.managed_delete(checked_key(&name)?).await?))
            }
            Operation::ManagedLock { name } => {
                lock = Some(host.managed_lock(checked_key(&name)?).await?);
                Ok(Value::Null)
            }
            Operation::StorageGet { key } => Ok(json!(host.storage_get(checked_key(&key)?).await?)),
            Operation::StorageSet { key, value } => {
                Ok(json!(host.storage_set(checked_key(&key)?, value).await?))
            }
            Operation::StorageSwap { key, old, new } => Ok(json!(
                host.storage_swap(checked_key(&key)?, old, new).await?
            )),
            Operation::StorageDelete { key } => {
                Ok(json!(host.storage_delete(checked_key(&key)?).await?))
            }
        }
    };
    let reply = answer.await.map_or_else(Reply::Error, Reply::Ok);
    (reply, lock)
}

/// The URL as parsed here, so the host sends to exactly what was checked.
fn allowed_url(manifest: &Manifest, url: &str) -> Result<String, String> {
    let url = url::Url::parse(url).map_err(|e| format!("The URL is not valid: {e}."))?;
    let plain = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    if !plain {
        return Err("Only plain https:// URLs, without a port or a password.".into());
    }
    let host = url.host_str().unwrap_or_default();
    if !manifest.network.allows(host) {
        return Err(format!("The manifest does not allow the host `{host}`."));
    }
    Ok(url.into())
}

fn checked_key(key: &str) -> Result<&str, String> {
    if (1..=256).contains(&key.len()) {
        Ok(key)
    } else {
        Err("A key or name is 1 to 256 bytes.".into())
    }
}

fn to_json(event: &Event) -> Vec<u8> {
    serde_json::to_vec(event).expect("an event is JSON")
}

fn explain(error: &Error) -> String {
    match error.as_trap_code() {
        Some(TrapCode::OutOfFuel) => "it used too much CPU".into(),
        Some(TrapCode::StackOverflow) => "it recursed too deep".into(),
        Some(TrapCode::UnreachableCodeReached) => "it panicked or ran out of memory".into(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Network;

    struct Yes;

    impl Instance for Yes {
        type Lock = ();

        async fn managed_get(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        async fn managed_set(&self, _: &str, _: String) -> Result<(), String> {
            Ok(())
        }
        async fn managed_delete(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        async fn managed_lock(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        async fn storage_get(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        async fn storage_set(&self, _: &str, _: String) -> Result<(), String> {
            Ok(())
        }
        async fn storage_swap(
            &self,
            _: &str,
            _: Option<String>,
            _: String,
        ) -> Result<Swap, String> {
            Err("no".into())
        }
        async fn storage_delete(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    impl Host for Yes {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, String> {
            Ok(FetchResponse {
                status: 200,
                headers: vec![],
                body: request.url,
            })
        }
        async fn secret(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn log(&self, _: &str) {}
    }

    fn manifest() -> Manifest {
        let manifest = include_str!("../../../examples/hello/plugin.json");
        serde_json::from_str(manifest).unwrap()
    }

    async fn ask(operation: Value) -> Result<Value, String> {
        ask_with(&manifest(), operation).await
    }

    async fn ask_with(manifest: &Manifest, operation: Value) -> Result<Value, String> {
        let operation = serde_json::from_value(operation).unwrap();
        match answer(manifest, operation, &Yes).await.0 {
            Reply::Ok(value) => Ok(value),
            Reply::Error(why) => Err(why),
        }
    }

    #[tokio::test]
    async fn reaches_only_what_the_manifest_allows() {
        let fetch = |url: &str| json!({"op": "fetch", "method": "GET", "url": url});
        assert!(ask(fetch("https://api.github.com/x")).await.is_ok());
        for url in [
            "http://api.github.com/",
            "https://api.github.com:8443/",
            "https://api.github.com@evil.example/",
            "https://api.github.com.evil.example/",
            "https://evil.example/?https://api.github.com/",
            "https://127.0.0.1/",
            "file:///etc/passwd",
        ] {
            assert!(ask(fetch(url)).await.is_err(), "{url} was allowed");
        }
        let mut spoofed = fetch("https://api.github.com/");
        spoofed["headers"] = json!([["HOST", "evil.example"]]);
        assert!(ask(spoofed).await.is_err());
        let secret = |name: &str| ask(json!({"op": "secret", "name": name}));
        assert!(secret("OTHER").await.unwrap_err().contains("declares no"));
        assert!(
            secret("GITHUB_TOKEN")
                .await
                .unwrap_err()
                .contains("not set")
        );
        assert!(ask(json!({"op": "storage_get", "key": ""})).await.is_err());

        for op in [
            "managed_get",
            "managed_set",
            "managed_delete",
            "managed_lock",
        ] {
            let with = |name: &str| ask(json!({"op": op, "name": name, "value": "x"}));
            assert!(with("session").await.is_ok(), "{op}");
            assert!(with("").await.is_err(), "{op}");
        }
        let large = "x".repeat(MAX_MANAGED + 1);
        let large = json!({"op": "managed_set", "name": "session", "value": large});
        assert!(ask(large).await.is_err());
    }

    #[tokio::test]
    async fn unrestricted_network_is_any_domain_over_https() {
        let unrestricted = Manifest {
            network: Network::Unrestricted,
            ..manifest()
        };
        let closed = Manifest {
            network: Network::default(),
            ..manifest()
        };
        let fetch = |url: &str| json!({"op": "fetch", "method": "GET", "url": url});
        for url in ["https://example.com/", "https://a.b.example.org/x?y"] {
            assert!(ask_with(&unrestricted, fetch(url)).await.is_ok(), "{url}");
            assert!(ask_with(&closed, fetch(url)).await.is_err(), "{url}");
        }
        for url in [
            "http://example.com/",
            "https://example.com:8443/",
            "https://a:b@example.com/",
            "https://localhost/",
            "https://localhost./",
            "https://intranet/",
            "https://169.254.169.254/",
            "https://2130706433/",
            "https://0x7f.1/",
            "https://[::1]/",
        ] {
            assert!(ask_with(&unrestricted, fetch(url)).await.is_err(), "{url}");
        }
    }
}
