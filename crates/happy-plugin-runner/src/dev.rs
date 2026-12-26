use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use happy_plugin::protocol::{FetchRequest, FetchResponse, Swap};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::{Host, Instance, is_public};

const MAX_BODY: usize = 1024 * 1024;

/// An instance for trying a plugin on your own computer: the real network, secrets from
/// `PLUGIN_SECRET_<NAME>` environment variables, and storage and managed secrets in JSON files. The
/// files are **not encrypted**, and locks hold only within this process.
pub struct DevHost {
    client: reqwest::Client,
    storage: File,
    managed: File,
    redirect_uri: Option<String>,
    locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

type Stored = BTreeMap<String, String>;

/// Locked while it is read and written, so changes at once do not lose each other.
struct File(Mutex<PathBuf>);

impl File {
    /// Runs `with` on what is stored, and saves it when `with` answers that it changed.
    fn with<T>(&self, with: impl FnOnce(&mut Stored) -> (T, bool)) -> Result<T, String> {
        let path = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut stored: Stored = match std::fs::read(&*path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::new(),
            Err(e) => return Err(text(e)),
        };
        let (answer, changed) = with(&mut stored);
        if changed {
            let bytes = serde_json::to_vec_pretty(&stored).map_err(text)?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(text)?;
            }
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&*path).map_err(text)?;
            file.write_all(&bytes).map_err(text)?;
        }
        Ok(answer)
    }

    fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.with(|all| (all.get(key).cloned(), false))
    }

    fn set(&self, key: &str, value: String) -> Result<(), String> {
        self.with(|all| {
            all.insert(key.to_owned(), value);
            ((), true)
        })
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        self.with(|all| ((), all.remove(key).is_some()))
    }
}

impl DevHost {
    /// Keeps `storage.json` and `secrets.json` in the folder `dir`, which it makes when it needs to.
    pub fn new(dir: &Path) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .dns_resolver(PublicOnly)
            .build()?;
        let file = |name| File(Mutex::new(dir.join(name)));
        Ok(Self {
            client,
            storage: file("storage.json"),
            managed: file("secrets.json"),
            redirect_uri: None,
            locks: Mutex::default(),
        })
    }

    /// Where sign-in pages send people back to.
    pub fn with_redirect_uri(mut self, uri: impl Into<String>) -> Self {
        self.redirect_uri = Some(uri.into());
        self
    }
}

/// Finds only public addresses, so a domain cannot lead into the network this runs in. The
/// connection goes to an address found here, so it cannot change in between.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public: Vec<SocketAddr> = found.filter(|a| is_public(a.ip())).collect();
            if public.is_empty() {
                return Err(format!("`{}` has no public address", name.as_str()).into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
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

    fn redirect_uri(&self) -> Option<String> {
        self.redirect_uri.clone()
    }

    fn log(&self, message: &str) {
        // Debug escapes what a terminal would act on.
        eprintln!("[plugin] {message:?}");
    }
}

impl Instance for DevHost {
    type Lock = tokio::sync::OwnedMutexGuard<()>;

    async fn managed_get(&self, name: &str) -> Result<Option<String>, String> {
        self.managed.get(name)
    }

    async fn managed_set(&self, name: &str, value: String) -> Result<(), String> {
        self.managed.set(name, value)
    }

    async fn managed_delete(&self, name: &str) -> Result<(), String> {
        self.managed.delete(name)
    }

    async fn managed_lock(&self, name: &str) -> Result<Self::Lock, String> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            locks.entry(name.to_owned()).or_default().clone()
        };
        Ok(lock.lock_owned().await)
    }

    async fn storage_get(&self, key: &str) -> Result<Option<String>, String> {
        self.storage.get(key)
    }

    async fn storage_set(&self, key: &str, value: String) -> Result<(), String> {
        self.storage.set(key, value)
    }

    async fn storage_swap(
        &self,
        key: &str,
        old: Option<String>,
        new: String,
    ) -> Result<Swap, String> {
        self.storage.with(|all| {
            let current = all.get(key).cloned();
            let swapped = current == old;
            if swapped {
                all.insert(key.to_owned(), new);
            }
            (Swap { swapped, current }, swapped)
        })
    }

    async fn storage_delete(&self, key: &str) -> Result<(), String> {
        self.storage.delete(key)
    }
}
