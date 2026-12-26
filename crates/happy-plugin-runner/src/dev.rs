use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use happy_plugin::protocol::{FetchRequest, FetchResponse, Swap};

use crate::Host;

const MAX_BODY: usize = 1024 * 1024;

/// A host for trying a plugin on your own computer: the real network, secrets from
/// `PLUGIN_SECRET_<NAME>` environment variables, and storage in a JSON file.
pub struct DevHost {
    client: reqwest::Client,
    /// Locked while the file is read and written, so changes at once do not lose each other.
    storage: Mutex<PathBuf>,
}

type Stored = BTreeMap<String, String>;

impl DevHost {
    pub fn new(storage: PathBuf) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            storage: Mutex::new(storage),
        })
    }

    /// Runs `with` on what is stored, and saves it when `with` answers that it changed.
    fn stored<T>(&self, with: impl FnOnce(&mut Stored) -> (T, bool)) -> Result<T, String> {
        let file = self.storage.lock().unwrap_or_else(PoisonError::into_inner);
        let mut stored: Stored = match std::fs::read(&*file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::new(),
            Err(e) => return Err(text(e)),
        };
        let (answer, changed) = with(&mut stored);
        if changed {
            let bytes = serde_json::to_vec_pretty(&stored).map_err(text)?;
            std::fs::write(&*file, bytes).map_err(text)?;
        }
        Ok(answer)
    }
}

/// The error with its causes, which `reqwest` leaves out of its own text.
fn text(error: impl Into<anyhow::Error>) -> String {
    format!("{:#}", error.into())
}

impl Host for DevHost {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, String> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(text)?;
        let mut builder = self.client.request(method, &request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let mut response = builder.send().await.map_err(text)?;
        let headers = response
            .headers()
            .iter()
            .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(text)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(format!("The response is over {MAX_BODY} bytes."));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(FetchResponse {
            status: response.status().as_u16(),
            headers,
            body: String::from_utf8(body).map_err(|_| "The response is not UTF-8 text.")?,
        })
    }

    async fn secret(&self, name: &str) -> Result<Option<String>, String> {
        // The prefix keeps a manifest from naming any other variable, such as a cloud key.
        Ok(std::env::var(format!("PLUGIN_SECRET_{name}")).ok())
    }

    async fn storage_get(&self, key: &str) -> Result<Option<String>, String> {
        self.stored(|all| (all.get(key).cloned(), false))
    }

    async fn storage_set(&self, key: &str, value: String) -> Result<(), String> {
        self.stored(|all| {
            all.insert(key.to_owned(), value);
            ((), true)
        })
    }

    async fn storage_swap(
        &self,
        key: &str,
        old: Option<String>,
        new: String,
    ) -> Result<Swap, String> {
        self.stored(|all| {
            let current = all.get(key).cloned();
            let swapped = current == old;
            if swapped {
                all.insert(key.to_owned(), new);
            }
            (Swap { swapped, current }, swapped)
        })
    }

    async fn storage_delete(&self, key: &str) -> Result<(), String> {
        self.stored(|all| ((), all.remove(key).is_some()))
    }

    fn log(&self, message: &str) {
        // Debug escapes what a terminal would act on.
        eprintln!("[plugin] {message:?}");
    }
}
