use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result, bail, ensure};
use happy_plugin_runner::{Bundle, DevHost, Limits, Plugin};
use serde_json::Value;

/// Each call has its own stack, so Rust's default of 1 MiB would be most of a plugin's memory.
const STACK: &str = "target.wasm32-unknown-unknown.rustflags=['-Clink-arg=-zstack-size=131072']";

const USAGE: &str = "\
Build and run plugins.

  happy-plugin build [DIR]                 Build the plugin in DIR into DIR/dist
  happy-plugin check [DIR]                 Check the built plugin in DIR/dist
  happy-plugin run DIR TOOL [INPUT_JSON]   Run one tool of the built plugin

DIR is the current folder unless given. `run` reads secret NAME from the environment variable
PLUGIN_SECRET_NAME. It keeps storage in DIR/.plugin-storage.json and managed secrets, unencrypted, in
DIR/.plugin-secrets.json: keep both out of version control.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        ["build"] => build(Path::new(".")),
        ["build", dir] => build(Path::new(dir)),
        ["check"] => check(Path::new(".")),
        ["check", dir] => check(Path::new(dir)),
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

fn run(dir: &Path, tool: &str, input: &str) -> Result<()> {
    let input = serde_json::from_str(input).context("the input is not JSON")?;
    let (_, plugin) = open(dir)?;
    let host = DevHost::new(dir)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(plugin.call(tool, input, &host))?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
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
    println!("  hosts   {}", m.hosts.join(", "));
    println!("  module  {} KiB", bundle.wasm.len().div_ceil(1024));
    println!("  images  {}", bundle.images.len());
}
