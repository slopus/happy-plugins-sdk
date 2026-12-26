//! Checks plugins and runs them in their sandbox.
//!
//! A [`Bundle`] is a plugin's files, checked. A [`Plugin`] is one ready to run, for any number of
//! calls at once: each call gets a fresh instance, and holds no thread while it waits. What an instance reaches is a [`Host`], which
//! the embedding app writes and which is asked only for what the manifest allows.

#![forbid(unsafe_code)]

mod bundle;
mod dev;
mod sandbox;

pub use bundle::{Bundle, Effect, ManagedSecret, Manifest, Secret, Tool};
pub use dev::DevHost;
pub use happy_plugin::protocol::{FetchRequest, FetchResponse, Swap};
pub use sandbox::{CallError, Host, Limits, Plugin};
