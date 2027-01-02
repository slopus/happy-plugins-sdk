//! Checks plugins and runs them in their sandbox.
//!
//! A [`Bundle`] is a plugin's files, checked. A [`Plugin`] is one ready to run:
//!
//! 1. When the plugin is added, its operator gives it the manifest's secrets, and
//!    [`Plugin::verify`] checks that it works with them.
//! 2. Whoever wants to use it makes an instance. [`Plugin::ui`] runs its page, where they set it up,
//!    until it says that it is ready.
//! 3. [`Plugin::call`] runs the instance's tools, any number at once. Each call gets a sandbox of
//!    its own, and holds no thread while it waits.
//!
//! The embedding app writes what a plugin reaches: a [`Host`], which is the same for all its
//! instances, and an [`Instance`]. They are asked only for what the manifest allows.

#![forbid(unsafe_code)]

mod address;
mod bundle;
#[cfg(feature = "dev")]
mod dev;
mod page;
mod sandbox;

pub use address::is_public;
pub use bundle::{Bundle, Effect, Manifest, Network, Secret, Sent, Tool};
#[cfg(feature = "dev")]
pub use dev::DevHost;
pub use happy_plugin::protocol::{FetchRequest, FetchResponse, Swap};
pub use happy_plugin::ui;
pub use sandbox::{CallError, Host, Instance, Limits, Page, Plugin, Redirect, returned};
