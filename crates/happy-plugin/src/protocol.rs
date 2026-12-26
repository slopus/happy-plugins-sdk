//! What crosses the sandbox's border, as JSON. Described in `docs/abi.md`.
//!
//! Built plugins keep speaking the version they were built with. Within `plugin_v1` only add:
//! new calls and new optional fields. Anything else is a new import module, `plugin_v2`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The module a plugin imports its one host function, `call`, from.
pub const IMPORT_MODULE: &str = "plugin_v1";

/// What the host asks of the plugin.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginCall {
    Tool { name: String, input: Value },
}

/// What the plugin asks of the host.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HostCall {
    Fetch(FetchRequest),
    Secret {
        name: String,
    },
    StorageGet {
        key: String,
    },
    /// `value` is JSON, as text.
    StorageSet {
        key: String,
        value: String,
    },
    StorageDelete {
        key: String,
    },
    Now,
    Log {
        message: String,
    },
}

/// The answer to either: `{"ok": …}` or `{"error": "…"}`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Ok(Value),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FetchRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FetchResponse {
    pub status: u16,
    /// Names are lowercase.
    pub headers: Vec<(String, String)>,
    pub body: String,
}
