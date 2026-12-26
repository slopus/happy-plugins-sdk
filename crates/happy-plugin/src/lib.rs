//! Write plugins in Rust. A plugin is a WebAssembly module, a `plugin.json` manifest and images.
//! It runs in a sandbox: this crate's functions are all it can reach.
//!
//! ```
//! use happy_plugin::{Result, serde::Deserialize};
//!
//! #[derive(Deserialize)]
//! #[serde(crate = "happy_plugin::serde")]
//! struct Hello {
//!     name: String,
//! }
//!
//! fn hello(input: Hello) -> Result<String> {
//!     Ok(format!("Hello, {}!", input.name))
//! }
//!
//! happy_plugin::tools! { "hello" => hello }
//! # fn main() {}
//! ```
//!
//! Every call runs in a fresh instance, so a `static` never outlives a call. Keep what must last
//! in [`storage`].

pub mod http;
pub mod protocol;
#[doc(hidden)]
pub mod rt;

pub use serde;
pub use serde_json::{self, Value, json};

use protocol::HostCall;

/// Why a tool failed: a message for whoever called it. `?` makes one from any error.
#[derive(Debug)]
pub struct Error(String);

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

// `Error` is not a `std::error::Error` itself, which is what allows this.
impl<E: std::error::Error> From<E> for Error {
    fn from(error: E) -> Self {
        Self(error.to_string())
    }
}

/// The value of a secret the manifest declares. Fails when it is not set.
pub fn secret(name: &str) -> Result<String> {
    rt::host(&HostCall::Secret { name: name.into() })
}

/// The time now, in milliseconds since the Unix epoch. `std::time` does not work in the sandbox.
pub fn now_ms() -> Result<u64> {
    rt::host(&HostCall::Now)
}

/// Writes a line to the plugin's log.
pub fn log(message: impl Into<String>) {
    let message = message.into();
    let _: Result<()> = rt::host(&HostCall::Log { message });
}

/// The plugin's own storage, which outlives a call.
pub mod storage {
    use serde::{Serialize, de::DeserializeOwned};

    use crate::{Result, protocol::HostCall, rt};

    /// The value kept under `key`, if any.
    pub fn get<T: DeserializeOwned>(key: &str) -> Result<Option<T>> {
        let value: Option<String> = rt::host(&HostCall::StorageGet { key: key.into() })?;
        Ok(value.map(|v| serde_json::from_str(&v)).transpose()?)
    }

    pub fn set<T: Serialize + ?Sized>(key: &str, value: &T) -> Result<()> {
        rt::host(&HostCall::StorageSet {
            key: key.into(),
            value: serde_json::to_string(value)?,
        })
    }

    pub fn delete(key: &str) -> Result<()> {
        rt::host(&HostCall::StorageDelete { key: key.into() })
    }
}

/// Exports the plugin's tools: each name in `plugin.json` with the function that runs it, which
/// takes one deserializable input and returns [`Result`] of something serializable.
#[macro_export]
macro_rules! tools {
    ($($name:literal => $run:path),+ $(,)?) => {
        #[unsafe(no_mangle)]
        extern "C" fn plugin_alloc(len: u32) -> *mut u8 {
            $crate::rt::alloc(len)
        }

        /// # Safety
        /// The host passes a buffer it got from `plugin_alloc`, filled, once.
        #[unsafe(no_mangle)]
        unsafe extern "C" fn plugin_call(ptr: *mut u8, len: u32) -> u64 {
            let call = unsafe { $crate::rt::take(ptr, len) };
            $crate::rt::answer(&call, |name, input| match name {
                $($name => $crate::rt::run($run, input),)+
                _ => Err($crate::Error::new(format!("This plugin has no tool `{name}`."))),
            })
        }
    };
}
