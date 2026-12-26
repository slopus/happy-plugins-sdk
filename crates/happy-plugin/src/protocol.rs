//! What crosses the sandbox's border, as JSON. Described in `docs/abi.md`.
//!
//! Built plugins keep speaking the version they were built with. Within `plugin_step_v1` only
//! add: new events, operations and optional fields. Anything else is a new export.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the host gives the plugin, one at a time.
#[derive(Debug, Serialize, Deserialize)]
pub struct Event {
    /// Milliseconds since the Unix epoch.
    pub now: u64,
    /// Where sign-in pages send people back to, in a first event, if the host has such an address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    /// A first event: check that the plugin works with the secrets it was given.
    Verify,
    /// A first event: set up an instance.
    Setup { step: Step },
    /// A first event: run this tool.
    Tool { name: String, input: Value },
    /// The answer to one of the plugin's requests.
    Reply { id: u32, reply: Reply },
}

/// What the plugin returns for each event.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Output {
    /// For the host to run, all at once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<Request>,
    /// Requests whose answer is no longer wanted, and locks to let go of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancel: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
    /// The call's result, which ends the call. Without one the plugin waits for a reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Reply>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    /// The plugin's own number for it, higher than any before.
    pub id: u32,
    #[serde(flatten)]
    pub operation: Operation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Operation {
    Fetch(FetchRequest),
    /// 32 random bytes, as 64 hexadecimal digits.
    Random,
    Secret {
        name: String,
    },
    ManagedGet {
        name: String,
    },
    ManagedSet {
        name: String,
        value: String,
    },
    ManagedDelete {
        name: String,
    },
    /// Answered once no other call holds the lock. Held until the request is canceled or the call
    /// ends.
    ManagedLock {
        name: String,
    },
    StorageGet {
        key: String,
    },
    StorageSet {
        key: String,
        value: String,
    },
    /// Sets `key` to `new` only while it holds `old`.
    StorageSwap {
        key: String,
        old: Option<String>,
        new: String,
    },
    StorageDelete {
        key: String,
    },
}

/// Where the setup of an instance goes on from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step<Answers = Value> {
    Start,
    /// The answers to the form of [`Setup::Ask`].
    Answers(Answers),
    /// The person is back from the page of [`Setup::Redirect`], with these query parameters.
    Returned(BTreeMap<String, String>),
}

/// How far the setup of an instance is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Setup {
    /// Show this Gen UI form, then run setup again with its answers.
    Ask(Value),
    /// Send the person to this page, such as an OAuth sign-in, then run setup again with what it
    /// sends back. The host adds the parameters `redirect_uri` and `state`, and checks `state`.
    Redirect(String),
    /// The instance is ready for use.
    Done,
}

/// `{"ok": …}` or `{"error": "…"}`.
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

/// How a [`Operation::StorageSwap`] went.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Swap {
    pub swapped: bool,
    /// What the key holds, when it was not `old`.
    pub current: Option<String>,
}
