# happy-plugins-sdk

Write plugins in Rust, compile them to WebAssembly, and run them in a sandbox inside any app.

A plugin is a folder:

```
plugin.json        what it is, its tools, and what it may reach
plugin.wasm        its code
images/icon.png    its images
```

A plugin offers **tools**: named functions that take JSON and return JSON. It reaches nothing but
what the SDK offers and its manifest declares: HTTPS to listed hosts, named secrets, its own
storage, the time and a log.

> Early days: the manifest and the interface may still change before 1.0.

## Try it

You need [Rust](https://rustup.rs).

```sh
rustup target add wasm32-unknown-unknown
cargo install --git https://github.com/slopus/happy-plugins-sdk happy-plugin-runner

git clone https://github.com/slopus/happy-plugins-sdk
cd happy-plugins-sdk/examples/hello
happy-plugin build
happy-plugin run . hello '{"name": "Ada"}'
happy-plugin run . github_repos '{"repositories": ["rust-lang/rust", "wasmi-labs/wasmi"]}'
```

## Write one

Start from a copy of [`examples/hello`](examples/hello). Outside this repository, depend on the SDK
with `happy-plugin = { git = "https://github.com/slopus/happy-plugins-sdk" }`.

```rust
use happy_plugin::{Result, storage};
use serde::Deserialize;

#[derive(Deserialize)]
struct Hello {
    name: String,
}

async fn hello(input: Hello) -> Result<String> {
    let times = storage::update("times", |t: Option<u32>| t.unwrap_or(0) + 1).await?;
    Ok(format!("Hello, {}! I have said this {times} times.", input.name))
}

happy_plugin::tools! { "hello" => hello }
```

| | |
| --- | --- |
| `http::get(url).send().await?` | HTTPS to a host in the manifest's `hosts`. Redirects are not followed. |
| `secret("NAME").await?` | A secret a person gave the plugin. |
| `managed::get`, `set`, `delete`, `get_or_renew` | The plugin's own secrets, which it gets and keeps itself. |
| `storage::get`, `set`, `delete` | JSON values that outlive a call. |
| `storage::update` | Changes a value without losing changes made at the same time. |
| `join_all`, `try_join_all` | Do several things at once. |
| `now_ms()`, `log("…")` | The time, and the plugin's log. |

Every call starts a fresh instance, so nothing in memory lasts from one call to the next. There are
no threads, files or sockets, so crates that need them, such as `tokio` and `reqwest`, do not work.
Those that only compute or combine futures, such as `futures`, do.

### Secrets

There are two kinds:

- **Given:** what the plugin needs from a person, such as an API key or a password. The manifest lists
  them under `secrets`, and the plugin only reads them.
- **Managed:** the plugin's own, such as a session or OAuth tokens it got itself. It reads and writes
  them under any name, without listing them. The app keeps them as secrets, apart from `storage` and
  from what a person gave.

`managed::get_or_renew` renews a token that has expired. When many calls find that at once, one renews
it and the others wait for the new one:

```rust
let session = managed::get_or_renew("session", |s: &Session| s.expires_at > now_ms(), sign_in).await?;
```

[`examples/session`](examples/session) signs in with a username and password, and keeps and refreshes
its session.

`happy-plugin run` reads secret `NAME` from the environment variable `PLUGIN_SECRET_NAME`. It keeps
managed secrets unencrypted in `.plugin-secrets.json`, so add `.plugin-*.json` to your `.gitignore`.

A plugin sees the value of its secrets, and can send them to any host in its manifest. Give one only to
a plugin you trust with it.

## The manifest

See [`examples/hello/plugin.json`](examples/hello/plugin.json). All of it is required except
`screenshots`, `hosts` and `secrets`.

- **`icon`** is a square PNG, 128 to 1024 pixels wide. `screenshots` are up to 8 PNGs.
- **`hosts`** are exact domain names, without wildcards.
- **`secrets`** may be `"optional": true`, when the plugin is of use without them.
- **`tools`** each have a JSON Schema for their input and an `effect`: `read`, `write` (can be undone)
  or `destructive`. The effect is the author's word, for an app to decide such things as whether to
  ask first. The sandbox does not enforce it.

## Run plugins in your app

```rust
use happy_plugin_runner::{Bundle, Limits, Plugin};

let bundle = Bundle::open("path/to/dist".as_ref())?;
let plugin = Plugin::new(&bundle, Limits::default())?;
let result = plugin.call("hello", serde_json::json!({ "name": "Ada" }), &host).await?;
```

`host` is your implementation of the [`Host`](crates/happy-plugin-runner/src/sandbox.rs) trait: how
to fetch, and where secrets and storage live. It runs on [Tokio](https://tokio.rs).

Run as many calls at once as you have memory for. A call that waits holds no thread, only its
instance's memory: about 250 KiB for the example. One that computes lets others run about every
millisecond.

The sandbox is the [wasmi](https://github.com/wasmi-labs/wasmi) interpreter. It limits each call's
memory, CPU, time, message sizes and requests. Some things are left to your app:

- Check a tool's input against its schema, if you need more than the plugin's own checks.
- Refuse requests to hosts that resolve to private addresses. The included `DevHost` does not, and is
  only for trying plugins on your own computer.
- Encrypt managed secrets, and make their locks hold across all your machines.
- Limit how much a plugin stores, managed secrets included, and how many calls run at once: by default one call may use up to
  64 MiB, and have 32 requests open.

A plugin in another language needs only to follow [the interface](docs/abi.md).

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

MIT licensed.
