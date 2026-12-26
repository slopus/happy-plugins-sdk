use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use happy_plugin_runner::{Bundle, DevHost, Limits, Network, Plugin, Setup, Step, returned};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Each call has its own stack, so Rust's default of 1 MiB would be most of a plugin's memory.
const STACK: &str = "target.wasm32-unknown-unknown.rustflags=['-Clink-arg=-zstack-size=131072']";

const USAGE: &str = "\
Build and run plugins.

  happy-plugin build [DIR]                  Build the plugin in DIR into DIR/dist
  happy-plugin check [DIR]                  Check the built plugin in DIR/dist
  happy-plugin verify [DIR]                 Run its own check of the secrets it is given
  happy-plugin setup DIR [ANSWERS_JSON]     Set up an instance: shows its form, or sends the answers
  happy-plugin run DIR TOOL [INPUT_JSON]    Run one of the instance's tools

DIR is the current folder unless given. Secret NAME comes from the environment variable
PLUGIN_SECRET_NAME. PLUGIN_INSTANCE names the instance, `default` unless given. It is kept in
DIR/.plugin/INSTANCE, its managed secrets unencrypted: keep DIR/.plugin out of version control.

To sign in somewhere, `setup` gives a page to open and waits until it sends you back to
http://127.0.0.1:8976/callback, the address to register with the service. PLUGIN_REDIRECT_PORT is
another port than 8976.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        ["build"] => build(Path::new(".")),
        ["build", dir] => build(Path::new(dir)),
        ["check"] => check(Path::new(".")),
        ["check", dir] => check(Path::new(dir)),
        ["verify"] => verify(Path::new(".")),
        ["verify", dir] => verify(Path::new(dir)),
        ["setup", dir] => setup(Path::new(dir), ""),
        ["setup", dir, answers] => setup(Path::new(dir), answers),
        ["run", dir, tool] => run(Path::new(dir), tool, "{}"),
        ["run", dir, tool, input] => run(Path::new(dir), tool, input),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn build(dir: &Path) -> Result<()> {
    let wasm = compile(dir)?;
    let bundle = Bundle::read(|path, max| {
        let file = match path {
            "plugin.wasm" => wasm.clone(),
            _ => dir.join(path),
        };
        let size = (file.metadata()).with_context(|| format!("reading {}", file.display()))?;
        ensure!(size.len() <= max, "{} is over {max} bytes", file.display());
        Ok(std::fs::read(file)?)
    })?;
    Plugin::new(&bundle, Limits::default())?;

    let dist = dir.join("dist");
    if dist.exists() {
        std::fs::remove_dir_all(&dist)?;
    }
    std::fs::create_dir(&dist)?;
    let manifest = serde_json::to_vec_pretty(&bundle.manifest)?;
    std::fs::write(dist.join("plugin.json"), manifest)?;
    std::fs::write(dist.join("plugin.wasm"), &bundle.wasm)?;
    for (path, bytes) in &bundle.images {
        let to = dist.join(path);
        std::fs::create_dir_all(to.parent().unwrap_or(&dist))?;
        std::fs::write(to, bytes)?;
    }
    describe(&bundle);
    println!("Built {}", dist.display());
    Ok(())
}

/// Builds the crate and answers where its module is, from Cargo's own report.
fn compile(dir: &Path) -> Result<PathBuf> {
    let output = Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
        .args(["--config", STACK])
        .args(["--message-format", "json-render-diagnostics"])
        .current_dir(dir)
        .stderr(Stdio::inherit())
        .output()
        .context("running cargo")?;
    ensure!(
        output.status.success(),
        "cargo failed; if the target is missing, run `rustup target add wasm32-unknown-unknown`"
    );
    let modules: Vec<PathBuf> = String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|m| m["reason"] == "compiler-artifact")
        .filter_map(|m| m["filenames"].as_array().cloned())
        .flatten()
        .filter_map(|f| f.as_str().map(PathBuf::from))
        .filter(|f| f.extension().is_some_and(|e| e == "wasm"))
        .collect();
    match &modules[..] {
        [module] => Ok(module.clone()),
        [] => bail!("the crate builds no module; set `crate-type = [\"cdylib\"]` under [lib]"),
        _ => bail!("the crate builds {} modules, not one", modules.len()),
    }
}

fn check(dir: &Path) -> Result<()> {
    open(dir).map(|(bundle, _)| describe(&bundle))
}

fn verify(dir: &Path) -> Result<()> {
    let (_, plugin) = open(dir)?;
    let (_, host) = instance(dir)?;
    block_on(plugin.verify(&host))??;
    println!("Verified: it can have instances.");
    Ok(())
}

fn setup(dir: &Path, answers: &str) -> Result<()> {
    let step = match answers {
        "" => Step::Start,
        _ => Step::Answers(serde_json::from_str(answers).context("the answers are not JSON")?),
    };
    let (_, plugin) = open(dir)?;
    let (kept, host) = instance(dir)?;
    // An app verifies once, when the plugin is added. Here, the secrets may differ every time.
    block_on(plugin.verify(&host))?.context("it does not work with its secrets")?;
    let done = block_on(async {
        let mut step = step;
        loop {
            match plugin.setup(step, &host).await? {
                Setup::Redirect { url, state } => step = sign_in(&url, &state).await?,
                Setup::Ask(form) => {
                    println!("{}", serde_json::to_string_pretty(&form)?);
                    eprintln!("Answer with: happy-plugin setup DIR '{{\"name\": answer, ...}}'");
                    return anyhow::Ok(false);
                }
                Setup::Done => return Ok(true),
            }
        }
    })??;
    if done {
        ready(&kept)?;
        println!("The instance is ready.");
    }
    Ok(())
}

const CALLBACK: &str = "/callback";

fn redirect_port() -> Result<u16> {
    match std::env::var("PLUGIN_REDIRECT_PORT") {
        Ok(port) => port.parse().context("PLUGIN_REDIRECT_PORT is not a port"),
        Err(_) => Ok(8976),
    }
}

/// Waits for the browser to come back from `url`.
async fn sign_in(url: &str, state: &str) -> Result<Step> {
    let port = redirect_port()?;
    let listener = TcpListener::bind(("127.0.0.1", port)).await;
    let listener = listener.with_context(|| format!("listening on port {port}"))?;
    // It comes from the plugin; a parsed URL has nothing a terminal would act on.
    println!("Open this page to sign in:\n\n  {url}\n");
    loop {
        let (mut connection, _) = listener.accept().await?;
        let mut line = String::new();
        let mut reader = BufReader::new((&mut connection).take(16 * 1024));
        // A browser may open a connection it does not use yet.
        let read = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line));
        if !matches!(read.await, Ok(Ok(_))) {
            continue;
        }
        let query = (line.strip_prefix("GET "))
            .and_then(|l| l.split(' ').next())
            .and_then(|target| target.strip_prefix(CALLBACK)?.strip_prefix('?'));
        let step = query.map(|q| returned(q, state));
        let (status, text) = match &step {
            Some(Ok(_)) => (
                "200 OK",
                "You can close this page and go back to the terminal.",
            ),
            _ => (
                "400 Bad Request",
                "This is not the sign-in that is under way.",
            ),
        };
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
            text.len()
        );
        // Whether the browser reads it does not matter.
        let _ = connection.write_all(answer.as_bytes()).await;
        if let Some(Ok(step)) = step {
            return Ok(step);
        }
    }
}

fn run(dir: &Path, tool: &str, input: &str) -> Result<()> {
    let input = serde_json::from_str(input).context("the input is not JSON")?;
    let (_, plugin) = open(dir)?;
    let (kept, host) = instance(dir)?;
    if !kept.join(READY).exists() {
        // Many plugins ask nothing.
        block_on(plugin.verify(&host))?.context("it does not work with its secrets")?;
        let setup = block_on(plugin.setup(Step::Start, &host))??;
        ensure!(
            setup == Setup::Done,
            "the instance is not set up; run `happy-plugin setup`"
        );
        ready(&kept)?;
    }
    let result = block_on(plugin.call(tool, input, &host))??;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// In an instance's folder once its setup is done.
const READY: &str = "ready";

fn ready(kept: &Path) -> Result<()> {
    std::fs::create_dir_all(kept)?;
    Ok(std::fs::write(kept.join(READY), "")?)
}

/// The instance to use and the folder it is kept in.
fn instance(dir: &Path) -> Result<(PathBuf, DevHost)> {
    let name = std::env::var("PLUGIN_INSTANCE").unwrap_or_else(|_| "default".into());
    ensure!(
        !name.is_empty()
            && (name.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "PLUGIN_INSTANCE must be letters, digits, hyphens and underscores"
    );
    let kept = dir.join(".plugin").join(name);
    let back = format!("http://127.0.0.1:{}{CALLBACK}", redirect_port()?);
    let host = DevHost::new(&kept)?.with_redirect_uri(back);
    Ok((kept, host))
}

fn block_on<T>(future: impl Future<Output = T>) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(runtime.block_on(future))
}

fn open(dir: &Path) -> Result<(Bundle, Plugin)> {
    let dist = dir.join("dist");
    ensure!(
        dist.is_dir(),
        "{} is not built; run `happy-plugin build`",
        dir.display()
    );
    let bundle = Bundle::open(&dist)?;
    let plugin = Plugin::new(&bundle, Limits::default())?;
    Ok((bundle, plugin))
}

fn describe(bundle: &Bundle) {
    let m = &bundle.manifest;
    let tools: Vec<&str> = m.tools.iter().map(|t| t.name.as_str()).collect();
    println!("{} {} ({})", m.name, m.version, m.id);
    println!("  tools   {}", tools.join(", "));
    match &m.network {
        Network::Domains(domains) if domains.is_empty() => println!("  network none"),
        Network::Domains(domains) => println!("  network {}", domains.join(", ")),
        Network::Unrestricted => println!("  network unrestricted: any domain on the internet"),
    }
    for secret in &m.secrets {
        let optional = if secret.optional { " (optional)" } else { "" };
        println!(
            "  secret  {}{optional}: {}",
            secret.name, secret.description
        );
    }
    println!("  module  {} KiB", bundle.wasm.len().div_ceil(1024));
    println!("  images  {}", bundle.images.len());
}
