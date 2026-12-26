use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use happy_plugin::protocol::{
    FetchRequest, FetchResponse, HostCall, IMPORT_MODULE, PluginCall, Reply,
};
use serde_json::{Value, json};
use wasmi::errors::HostError;
use wasmi::{
    Caller, Config, Engine, Error, Extern, Instance, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, TrapCode, TypedFunc,
};

use crate::{Bundle, Manifest};

/// What a plugin reaches outside its sandbox. The sandbox asks only for what the manifest allows;
/// an error's text is shown to the plugin.
pub trait Host {
    /// Sends `request`, whose URL is HTTPS on a host the manifest lists. Follow no redirect, or a
    /// listed host could lead to any other. To run plugins you do not trust, also refuse hosts
    /// that resolve to private addresses.
    fn fetch(&mut self, request: FetchRequest, timeout: Duration) -> Result<FetchResponse, String>;
    /// A secret the manifest declares; `None` when it is not set.
    fn secret(&mut self, name: &str) -> Result<Option<String>, String>;
    fn storage_get(&mut self, key: &str) -> Result<Option<String>, String>;
    fn storage_set(&mut self, key: &str, value: String) -> Result<(), String>;
    fn storage_delete(&mut self, key: &str) -> Result<(), String>;
    fn log(&mut self, message: &str);
}

/// What one call may use.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub memory_bytes: usize,
    /// CPU, in the engine's units: about one for each instruction.
    pub fuel: u64,
    pub host_calls: u32,
    /// The largest JSON message either way.
    pub message_bytes: usize,
    /// Checked at each host call; `fuel` bounds the time between them.
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            fuel: 1_000_000_000,
            host_calls: 100,
            message_bytes: 1024 * 1024,
            time: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CallError {
    /// The manifest lists no such tool.
    UnknownTool,
    /// The tool failed, and says why.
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

/// Why the sandbox stops a call from inside a host function.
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
            .allow_start_fn(false)
            .wasm_multi_memory(false)
            .wasm_memory64(false)
            .wasm_custom_page_sizes(false)
            .wasm_wide_arithmetic(false)
            .wasm_tail_call(false);
        let module = Module::new(&Engine::new(&config), &bundle.wasm)
            .context("plugin.wasm is not a module the sandbox runs")?;
        let plugin = Self {
            manifest: Arc::new(bundle.manifest.clone()),
            module,
            limits,
        };
        plugin
            .start(NoHost)
            .context("plugin.wasm does not fit the plugin interface")?;
        Ok(plugin)
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Runs `tool` with `input` in a new instance, which is gone when this returns.
    pub fn call<H: Host + 'static>(
        &self,
        tool: &str,
        input: Value,
        host: H,
    ) -> Result<Value, CallError> {
        if !self.manifest.tools.iter().any(|t| t.name == tool) {
            return Err(CallError::UnknownTool);
        }
        let name = tool.to_owned();
        match self.exchange(&PluginCall::Tool { name, input }, host) {
            Ok(Reply::Ok(value)) => Ok(value),
            Ok(Reply::Error(why)) => Err(CallError::Failed(why)),
            Err(error) => Err(CallError::Stopped(explain(&error))),
        }
    }

    fn exchange<H: Host + 'static>(&self, call: &PluginCall, host: H) -> Result<Reply, Error> {
        let call = serde_json::to_vec(call).expect("a call is JSON");
        if call.len() > self.limits.message_bytes {
            return stop("its input is too large");
        }
        let (mut store, guest) = self.start(host)?;
        let ptr = guest.alloc.call(&mut store, call.len() as u32)?;
        guest.memory.write(&mut store, ptr as usize, &call)?;
        let packed = guest.call.call(&mut store, (ptr, call.len() as u32))?;
        let len = packed as u32 as usize;
        if len > self.limits.message_bytes {
            return stop("its result is too large");
        }
        match read(guest.memory.data(&store), (packed >> 32) as usize, len) {
            Some(reply) => Ok(reply),
            None => stop("its result is not a valid reply"),
        }
    }

    fn start<H: Host + 'static>(&self, host: H) -> Result<(Store<State<H>>, Guest), Error> {
        let engine = self.module.engine();
        let state = State {
            host,
            manifest: self.manifest.clone(),
            limits: self.limits,
            memory: StoreLimitsBuilder::new()
                .instances(1)
                .memories(1)
                .memory_size(self.limits.memory_bytes)
                .tables(1)
                .table_elements(100_000)
                .build(),
            guest: None,
            started: Instant::now(),
            host_calls: 0,
            in_host_call: false,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.memory);
        store.set_fuel(self.limits.fuel)?;
        let mut linker = Linker::new(engine);
        linker.func_wrap(IMPORT_MODULE, "call", host_call::<H>)?;
        let instance = linker.instantiate_and_start(&mut store, &self.module)?;
        let guest = Guest::of(&instance, &store)?;
        store.data_mut().guest = Some(guest.clone());
        Ok((store, guest))
    }
}

/// What a plugin's module exports.
#[derive(Clone)]
struct Guest {
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    call: TypedFunc<(u32, u32), u64>,
}

impl Guest {
    fn of<H: 'static>(instance: &Instance, store: &Store<State<H>>) -> Result<Self, Error> {
        let memory = instance.get_export(store, "memory");
        let Some(memory) = memory.and_then(Extern::into_memory) else {
            return stop("it exports no memory");
        };
        Ok(Self {
            memory,
            alloc: instance.get_typed_func(store, "plugin_alloc")?,
            call: instance.get_typed_func(store, "plugin_call")?,
        })
    }
}

struct State<H> {
    host: H,
    manifest: Arc<Manifest>,
    limits: Limits,
    memory: StoreLimits,
    guest: Option<Guest>,
    started: Instant,
    host_calls: u32,
    in_host_call: bool,
}

/// The one function a plugin imports. A request the host refuses is an error the plugin reads;
/// one that breaks the protocol or a limit stops the call.
fn host_call<H: Host + 'static>(
    mut caller: Caller<'_, State<H>>,
    ptr: u32,
    len: u32,
) -> Result<u64, Error> {
    let state = caller.data_mut();
    let limits = state.limits;
    // `plugin_alloc` runs below and is the plugin's own code. Were it to call back in here, each
    // round would go deeper into this thread's stack.
    if std::mem::replace(&mut state.in_host_call, true) {
        return stop("it called the host while the host was calling it");
    }
    state.host_calls += 1;
    if state.host_calls > limits.host_calls {
        return stop("it called the host too many times");
    }
    if len as usize > limits.message_bytes {
        return stop("it sent the host too large a request");
    }
    let Some(guest) = state.guest.clone() else {
        return stop("it called the host before it started");
    };
    let Some(request) = read(guest.memory.data(&caller), ptr as usize, len as usize) else {
        return stop("it sent the host a request that is not valid");
    };
    let Some(left) = limits.time.checked_sub(caller.data().started.elapsed()) else {
        return stop("it ran out of time");
    };
    let reply = match caller.data_mut().answer(request, left) {
        Ok(value) => Reply::Ok(value),
        Err(why) => Reply::Error(why),
    };
    let mut reply = serde_json::to_vec(&reply).expect("a reply is JSON");
    if reply.len() > limits.message_bytes {
        let why = Reply::Error("The answer is too large.".into());
        reply = serde_json::to_vec(&why).expect("a reply is JSON");
    }
    let ptr = guest.alloc.call(&mut caller, reply.len() as u32)?;
    guest.memory.write(&mut caller, ptr as usize, &reply)?;
    caller.data_mut().in_host_call = false;
    Ok(u64::from(ptr) << 32 | reply.len() as u64)
}

impl<H: Host> State<H> {
    fn answer(&mut self, call: HostCall, left: Duration) -> Result<Value, String> {
        match call {
            HostCall::Fetch(mut request) => {
                request.url = self.allowed_url(&request.url)?;
                let host = |(name, _): &(String, String)| name.eq_ignore_ascii_case("host");
                if request.headers.iter().any(host) {
                    return Err("A plugin may not set the `Host` header.".into());
                }
                Ok(json!(self.host.fetch(request, left)?))
            }
            HostCall::Secret { name } => {
                if !self.manifest.secrets.iter().any(|s| s.name == name) {
                    return Err(format!("The manifest declares no secret `{name}`."));
                }
                (self.host.secret(&name)?)
                    .map(Value::String)
                    .ok_or_else(|| format!("The secret `{name}` is not set."))
            }
            HostCall::StorageGet { key } => Ok(json!(self.host.storage_get(checked_key(&key)?)?)),
            HostCall::StorageSet { key, value } => {
                self.host.storage_set(checked_key(&key)?, value)?;
                Ok(Value::Null)
            }
            HostCall::StorageDelete { key } => {
                self.host.storage_delete(checked_key(&key)?)?;
                Ok(Value::Null)
            }
            HostCall::Now => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                Ok(json!(now.unwrap_or_default().as_millis() as u64))
            }
            HostCall::Log { message } => {
                self.host.log(&message);
                Ok(Value::Null)
            }
        }
    }

    /// The URL as parsed here, so the host sends to exactly what was checked.
    fn allowed_url(&self, url: &str) -> Result<String, String> {
        let url = url::Url::parse(url).map_err(|e| format!("The URL is not valid: {e}."))?;
        let plain = url.scheme() == "https"
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none();
        if !plain {
            return Err("Only plain https:// URLs, without a port or a password.".into());
        }
        let host = url.host_str().unwrap_or_default();
        if !self.manifest.hosts.iter().any(|h| h == host) {
            return Err(format!("The manifest does not list the host `{host}`."));
        }
        Ok(url.into())
    }
}

fn checked_key(key: &str) -> Result<&str, String> {
    if (1..=256).contains(&key.len()) {
        Ok(key)
    } else {
        Err("A storage key is 1 to 256 bytes.".into())
    }
}

/// The JSON message at `start` in the plugin's memory; `None` when it is outside or not valid.
fn read<T: serde::de::DeserializeOwned>(memory: &[u8], start: usize, len: usize) -> Option<T> {
    serde_json::from_slice(memory.get(start..start.checked_add(len)?)?).ok()
}

fn explain(error: &Error) -> String {
    match error.as_trap_code() {
        Some(TrapCode::OutOfFuel) => "it used too much CPU".into(),
        Some(TrapCode::StackOverflow) => "it recursed too deep".into(),
        Some(TrapCode::UnreachableCodeReached) => "it panicked or ran out of memory".into(),
        _ => error.to_string(),
    }
}

/// The host of the instance [`Plugin::new`] makes to check a module, which runs nothing.
struct NoHost;

impl Host for NoHost {
    fn fetch(&mut self, _: FetchRequest, _: Duration) -> Result<FetchResponse, String> {
        Err(String::new())
    }
    fn secret(&mut self, _: &str) -> Result<Option<String>, String> {
        Err(String::new())
    }
    fn storage_get(&mut self, _: &str) -> Result<Option<String>, String> {
        Err(String::new())
    }
    fn storage_set(&mut self, _: &str, _: String) -> Result<(), String> {
        Err(String::new())
    }
    fn storage_delete(&mut self, _: &str) -> Result<(), String> {
        Err(String::new())
    }
    fn log(&mut self, _: &str) {}
}
