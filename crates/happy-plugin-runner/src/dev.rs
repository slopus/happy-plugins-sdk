use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use happy_plugin::protocol::{FetchRequest, FetchResponse};

use crate::Host;

const MAX_BODY: u64 = 1024 * 1024;

/// A host for trying a plugin on your own computer: the real network, secrets from
/// `PLUGIN_SECRET_<NAME>` environment variables, and storage in a JSON file.
pub struct DevHost {
    storage: PathBuf,
}

impl DevHost {
    pub fn new(storage: PathBuf) -> Self {
        Self { storage }
    }

    fn load(&self) -> Result<BTreeMap<String, String>, String> {
        match std::fs::read(&self.storage) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn save(&self, all: &BTreeMap<String, String>) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?;
        std::fs::write(&self.storage, bytes).map_err(|e| e.to_string())
    }
}

impl Host for DevHost {
    fn fetch(&mut self, request: FetchRequest, timeout: Duration) -> Result<FetchResponse, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout.min(Duration::from_secs(30))))
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .allow_non_standard_methods(true)
            .build()
            .into();
        let mut builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let sent = match request.body {
            Some(body) => builder.body(body).map(|r| agent.run(r)),
            None => builder.body(()).map(|r| agent.run(r)),
        };
        let mut response = sent
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let headers = response
            .headers()
            .iter()
            .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        Ok(FetchResponse {
            status: response.status().as_u16(),
            headers,
            body: String::from_utf8(body).map_err(|_| "The response is not UTF-8 text.")?,
        })
    }

    fn secret(&mut self, name: &str) -> Result<Option<String>, String> {
        // The prefix keeps a manifest from naming any other variable, such as a cloud key.
        Ok(std::env::var(format!("PLUGIN_SECRET_{name}")).ok())
    }

    fn storage_get(&mut self, key: &str) -> Result<Option<String>, String> {
        Ok(self.load()?.remove(key))
    }

    fn storage_set(&mut self, key: &str, value: String) -> Result<(), String> {
        let mut all = self.load()?;
        all.insert(key.to_owned(), value);
        self.save(&all)
    }

    fn storage_delete(&mut self, key: &str) -> Result<(), String> {
        let mut all = self.load()?;
        all.remove(key);
        self.save(&all)
    }

    fn log(&mut self, message: &str) {
        // Debug escapes what a terminal would act on.
        eprintln!("[plugin] {message:?}");
    }
}
