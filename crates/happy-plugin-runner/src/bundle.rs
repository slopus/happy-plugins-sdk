use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MANIFEST: &str = "plugin.json";
const WASM: &str = "plugin.wasm";

const MAX_MANIFEST: u64 = 256 * 1024;
const MAX_WASM: u64 = 8 * 1024 * 1024;
const MAX_IMAGE: u64 = 2 * 1024 * 1024;
const MAX_SCREENSHOTS: usize = 8;
const MAX_IMAGES: usize = 32;

/// `plugin.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    /// Lowercase letters, digits and hyphens, starting with a letter.
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// A square PNG, 128 to 1024 pixels wide.
    pub icon: String,
    /// PNGs.
    #[serde(default)]
    pub screenshots: Vec<String>,
    /// PNGs its page shows, besides those above.
    #[serde(default)]
    pub images: Vec<String>,
    /// Where it may send HTTPS requests. Nowhere unless given.
    #[serde(default)]
    pub network: Network,
    /// What the operator gives the plugin when adding it, such as an API key. It only reads them.
    #[serde(default)]
    pub secrets: Vec<Secret>,
    pub tools: Vec<Tool>,
}

/// `{"domains": ["api.example.com"]}` or `"unrestricted"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    /// These domains, each exactly.
    Domains(Vec<String>),
    /// Any domain on the internet.
    Unrestricted,
}

impl Default for Network {
    fn default() -> Self {
        Self::Domains(Vec::new())
    }
}

impl Network {
    /// Whether it allows a host, as the `url` crate reads it.
    pub(crate) fn allows(&self, host: &str) -> bool {
        match self {
            Self::Domains(domains) => domains.iter().any(|d| d == host),
            Self::Unrestricted => is_domain(host),
        }
    }
}

/// A plain lowercase domain name, not an IP address or a name such as `localhost`.
fn is_domain(host: &str) -> bool {
    // Exactly as `url` reads it, so the sandbox compares like with like.
    let read = url::Url::parse(&format!("https://{host}/")).ok();
    read.is_some_and(|u| matches!(u.host(), Some(url::Host::Domain(d)) if d == host))
        && host.contains('.')
        && !host.ends_with('.')
        && (host.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    /// Uppercase letters, digits and underscores, starting with a letter.
    pub name: String,
    pub description: String,
    /// Whether the plugin is of use without it.
    #[serde(default)]
    pub optional: bool,
    /// Where the host adds it itself. The plugin then cannot read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<Sent>,
}

/// The requests the host adds a secret to, and where in them: a header, or a field of a JSON body.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sent {
    /// Only requests with this method. Any, unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Requests to this URL, whatever their query, or to all below it when it ends with `/`.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// A field of the object that the body is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<String>,
    /// What comes before the secret, such as `Bearer `.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
}

impl Sent {
    fn check(&self, network: &Network) -> Result<()> {
        let url = url::Url::parse(&self.url)?;
        ensure!(
            url.as_str() == self.url
                && url.scheme() == "https"
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "`url` must be a plain https:// URL, without a query"
        );
        ensure!(
            network.allows(url.host_str().unwrap_or_default()),
            "`url` must be where `network` allows"
        );
        ensure!(
            (self.method.iter()).all(|m| m.bytes().all(|b| b.is_ascii_uppercase())),
            "`method` must be uppercase"
        );
        match (&self.header, &self.json) {
            (Some(header), None) => ensure!(
                !header.is_empty()
                    && (header.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && !header.eq_ignore_ascii_case("host"),
                "`header` must be a header's name"
            ),
            (None, Some(field)) => text("json", field, 64)?,
            _ => anyhow::bail!("give either `header` or `json`"),
        }
        Ok(())
    }

    /// Whether the host adds the secret to a request of `method` to `url`.
    pub(crate) fn matches(&self, method: &str, url: &url::Url) -> bool {
        let mut url = url.clone();
        url.set_query(None);
        url.set_fragment(None);
        // The host ends with a `/`, so a URL below this one is on the same host.
        let there = match self.url.ends_with('/') {
            true => url.as_str().starts_with(&self.url),
            false => url.as_str() == self.url,
        };
        there && self.method.as_deref().is_none_or(|m| m == method)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    /// Letters, digits and underscores, starting with a letter.
    pub name: String,
    pub description: String,
    pub effect: Effect,
    /// JSON Schema of the input, an object.
    pub parameters: Value,
}

/// What a tool says it does, for an app to decide such things as whether to ask first. It is the
/// author's word: the sandbox does not enforce it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Changes nothing.
    Read,
    /// Changes something that can be undone.
    Write,
    /// Changes something that cannot.
    Destructive,
}

impl Manifest {
    fn check(&self) -> Result<()> {
        ensure!(self.manifest_version == 1, "`manifest_version` must be 1");
        ensure!(
            (1..=64).contains(&self.id.len())
                && self.id.starts_with(|c: char| c.is_ascii_lowercase())
                && (self.id.bytes())
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "`id` must be lowercase letters, digits and hyphens, starting with a letter"
        );
        text("name", &self.name, 64)?;
        text("version", &self.version, 32)?;
        text("description", &self.description, 1024)?;
        ensure!(
            self.screenshots.len() <= MAX_SCREENSHOTS,
            "at most {MAX_SCREENSHOTS} screenshots"
        );
        ensure!(
            self.images.len() <= MAX_IMAGES,
            "at most {MAX_IMAGES} images"
        );
        if let Network::Domains(domains) = &self.network {
            for domain in domains {
                ensure!(
                    is_domain(domain),
                    "`{domain}` in `network` must be a plain lowercase domain name"
                );
            }
        }
        for secret in &self.secrets {
            let name = &secret.name;
            ensure!(
                (1..=64).contains(&name.len())
                    && name.starts_with(|c: char| c.is_ascii_uppercase())
                    && (name.bytes())
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "secret `{name}` must be uppercase letters, digits and underscores"
            );
            text("a secret's description", &secret.description, 1024)?;
            if let Some(send) = &secret.send {
                (send.check(&self.network))
                    .with_context(|| format!("`send` of secret `{name}`"))?;
            }
        }
        unique("secret", self.secrets.iter().map(|s| &s.name))?;
        ensure!(!self.tools.is_empty(), "`tools` is empty");
        for tool in &self.tools {
            let name = &tool.name;
            ensure!(
                (1..=64).contains(&name.len())
                    && name.starts_with(|c: char| c.is_ascii_alphabetic())
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "tool `{name}` must be letters, digits and underscores, starting with a letter"
            );
            text("a tool's description", &tool.description, 4096)?;
            ensure!(
                tool.parameters["type"] == "object",
                "the `parameters` of tool `{name}` must be a JSON Schema of type `object`"
            );
        }
        unique("tool", self.tools.iter().map(|t| &t.name))
    }

    /// The image files it names.
    pub fn images(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.icon)
            .chain(&self.screenshots)
            .chain(&self.images)
    }
}

fn text(what: &str, value: &str, max: usize) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= max,
        "{what} must be 1 to {max} bytes"
    );
    Ok(())
}

fn unique<'a>(what: &str, names: impl Iterator<Item = &'a String>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        ensure!(seen.insert(name), "{what} `{name}` is there twice");
    }
    Ok(())
}

/// A plugin's files, checked: the manifest, the module and the images the manifest names.
#[derive(Clone, Debug)]
pub struct Bundle {
    pub manifest: Manifest,
    pub wasm: Vec<u8>,
    /// By the path the manifest gives.
    pub images: BTreeMap<String, Vec<u8>>,
}

impl Bundle {
    /// `read(path, max)` answers a file's bytes, or fails when there is none or it is over `max`.
    pub fn read(mut read: impl FnMut(&str, u64) -> Result<Vec<u8>>) -> Result<Self> {
        let manifest: Manifest =
            serde_json::from_slice(&read(MANIFEST, MAX_MANIFEST)?).context(MANIFEST)?;
        manifest.check().context(MANIFEST)?;
        let mut images = BTreeMap::new();
        for path in manifest.images() {
            let plain = Path::new(path)
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
            ensure!(
                plain && !path.contains('\\') && path.ends_with(".png"),
                "image `{path}` must be the path of a .png inside the plugin"
            );
            let bytes = read(path, MAX_IMAGE)?;
            let (width, height) =
                png_size(&bytes).with_context(|| format!("`{path}` is not a PNG"))?;
            if *path == manifest.icon {
                ensure!(
                    width == height && (128..=1024).contains(&width),
                    "the icon must be square and 128 to 1024 pixels wide, not {width}×{height}"
                );
            }
            images.insert(path.clone(), bytes);
        }
        let wasm = read(WASM, MAX_WASM)?;
        Ok(Self {
            manifest,
            wasm,
            images,
        })
    }

    /// The bundle in the folder `dir`. Follows no symbolic link.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::read(|path, max| {
            let mut file = dir.to_path_buf();
            for part in Path::new(path) {
                file.push(part);
                let link = (file.symlink_metadata())
                    .with_context(|| format!("reading {}", file.display()))?
                    .is_symlink();
                ensure!(!link, "{} is a symbolic link", file.display());
            }
            read_file(&file, max)
        })
    }
}

pub(crate) fn read_file(file: &Path, max: u64) -> Result<Vec<u8>> {
    let meta = (file.metadata()).with_context(|| format!("reading {}", file.display()))?;
    ensure!(meta.is_file(), "{} is not a file", file.display());
    ensure!(meta.len() <= max, "{} is over {max} bytes", file.display());
    Ok(std::fs::read(file)?)
}

/// Width and height from the header alone; whoever shows an image decodes it with care.
pub(crate) fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let number = |at: usize| Some(u32::from_be_bytes(rest.get(at..at + 4)?.try_into().ok()?));
    Some((number(0)?, number(4)?))
}
