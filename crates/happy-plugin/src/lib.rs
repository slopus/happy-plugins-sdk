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
//! async fn hello(input: Hello) -> Result<String> {
//!     Ok(format!("Hello, {}!", input.name))
//! }
//!
//! happy_plugin::tools! { "hello" => hello }
//! # fn main() {}
//! ```
//!
//! Every call runs in a fresh instance, so a `static` never outlives a call. Keep what must last
//! in [`storage`].
//!
//! # Concurrency
//!
//! A tool is an `async fn`, and waits without holding up any other call. Within a call, start
//! several things at once with [`join_all`], [`try_join_all`] or anything else from the `futures`
//! crate. There are no threads.

pub mod http;
pub mod protocol;
#[doc(hidden)]
pub mod rt;

pub use futures_util::future::{join_all, try_join_all};
pub use serde;
pub use serde_json::{self, Value, json};

use protocol::Operation;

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
pub async fn secret(name: &str) -> Result<String> {
    rt::host(Operation::Secret { name: name.into() }).await
}

/// The time in milliseconds since the Unix epoch, as of the last thing the plugin waited for.
/// `std::time` does not work in the sandbox.
pub fn now_ms() -> u64 {
    rt::now()
}

/// Writes a line to the plugin's log, when the plugin next waits or ends. A crash before that
/// loses it.
pub fn log(message: impl Into<String>) {
    rt::log(message.into());
}

/// The plugin's own storage, which outlives a call. Calls that run at once share it, so change a
/// value that depends on itself with [`update`](storage::update).
pub mod storage {
    use serde::{Serialize, de::DeserializeOwned};

    use crate::protocol::{Operation, Swap};
    use crate::{Result, rt};

    /// The value kept under `key`, if any.
    pub async fn get<T: DeserializeOwned>(key: &str) -> Result<Option<T>> {
        parse(text(key).await?.as_deref())
    }

    /// Keeps `value` under `key`, over whatever is there.
    pub async fn set<T: Serialize + ?Sized>(key: &str, value: &T) -> Result<()> {
        rt::host(Operation::StorageSet {
            key: key.into(),
            value: serde_json::to_string(value)?,
        })
        .await
    }

    /// Changes the value under `key` to what `change` makes of it, and answers the new one. No
    /// change made at the same time is lost: `change` runs again when another came first.
    pub async fn update<T: Serialize + DeserializeOwned>(
        key: &str,
        mut change: impl FnMut(Option<T>) -> T,
    ) -> Result<T> {
        let mut old = text(key).await?;
        loop {
            let value = change(parse(old.as_deref())?);
            let swap: Swap = rt::host(Operation::StorageSwap {
                key: key.into(),
                old,
                new: serde_json::to_string(&value)?,
            })
            .await?;
            if swap.swapped {
                return Ok(value);
            }
            old = swap.current;
        }
    }

    pub async fn delete(key: &str) -> Result<()> {
        rt::host(Operation::StorageDelete { key: key.into() }).await
    }

    async fn text(key: &str) -> Result<Option<String>> {
        rt::host(Operation::StorageGet { key: key.into() }).await
    }

    fn parse<T: DeserializeOwned>(value: Option<&str>) -> Result<Option<T>> {
        Ok(value.map(serde_json::from_str).transpose()?)
    }
}

/// Exports the plugin's tools: each name in `plugin.json` with the `async fn` that runs it, which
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
        unsafe extern "C" fn plugin_step_v1(ptr: *mut u8, len: u32) -> u64 {
            let event = unsafe { $crate::rt::take(ptr, len) };
            $crate::rt::step(&event, |name, input| match name {
                $($name => $crate::rt::run($run, input),)+
                _ => $crate::rt::unknown(name),
            })
        }
    };
}
