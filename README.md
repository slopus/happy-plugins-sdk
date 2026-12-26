# happy-plugins-sdk

Write plugins in Rust, compile them to WebAssembly, and run them in a sandbox inside any app.

A plugin is a folder:

```
plugin.json        what it is, its tools, and what it may reach
plugin.wasm        its code
images/icon.png    its images
```

A plugin offers **tools**: named functions that take JSON and return JSON. It reaches nothing but
what the SDK offers and its manifest declares: HTTPS to the domains it lists, named secrets, its own
storage, the time and a log.

It comes into use in two steps:

1. **The operator adds it**, once: gives it the secrets its manifest lists. The plugin's own code then
   verifies that it works with them. Nobody is asked anything else, and nobody can make an instance
   until it succeeds.
2. **Anyone makes an instance**: the plugin returns a form to show or a page to sign in on, gets what
   came of it, and says when it is ready. Each instance has its own settings, storage and sessions.

> Early days: the manifest and the interface may still change before 1.0.

## Try it

You need [Rust](https://rustup.rs).

```sh
rustup target add wasm32-unknown-unknown
cargo install --git https://github.com/slopus/happy-plugins-sdk happy-plugin-runner

git clone https://github.com/slopus/happy-plugins-sdk
cd happy-plugins-sdk/examples/hello
happy-plugin build
happy-plugin verify
happy-plugin setup .                              # shows its form
happy-plugin setup . '{"greeting": "Good day"}'   # answers it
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

happy_plugin::plugin! {
    tools: { "hello" => hello },
}
```

| | |
| --- | --- |
| `http::get(url).send().await?` | HTTPS to where the manifest's `network` allows. Redirects are not followed. |
| `secret("NAME").await?` | A secret the operator gave the plugin. |
| `managed::get`, `set`, `delete`, `get_or_renew` | The instance's own secrets, which the plugin gets and keeps itself. |
| `storage::get`, `set`, `delete` | The instance's JSON values, which outlive a call. |
| `storage::update` | Changes a value without losing changes made at the same time. |
| `join_all`, `try_join_all` | Do several things at once. |
| `oauth::Provider` | Signs a person in to another service. |
| `now_ms()`, `random()`, `log("…")` | The time, 256 random bits, and the plugin's log. |

Every call starts from nothing, so nothing in memory lasts from one call to the next. There are
no threads, files or sockets, so crates that need them, such as `tokio` and `reqwest`, do not work.
Those that only compute or combine futures, such as `futures`, do.

### Verify and set up

Both are optional. Without them, a plugin works with any secrets and an instance is ready at once.

```rust
/// Runs when the plugin is added. An error means it cannot be used.
async fn verify() -> Result<()> {
    github("rate_limit").await?;
    Ok(())
}

/// Runs when an instance is made, first with `Step::Start`.
async fn setup(step: Step<Answers>) -> Result<Setup> {
    if let Step::Answers(answers) = step {
        storage::set("greeting", &answers.greeting).await?;
        return Ok(Setup::Done);
    }
    Ok(Setup::Ask(json!({
        "type": "card",
        "title": "How should it greet people?",
        "children": [{ "type": "textfield", "name": "greeting", "label": "Greeting", "required": true }],
        "actions": [{ "type": "button", "label": "Save", "action": { "type": "submit" } }],
    })))
}

happy_plugin::plugin! {
    verify: verify,
    setup: setup,
    tools: { "hello" => hello },
}
```

- `verify` has the operator's secrets and the network, but no `storage` and no `managed` secrets: there
  is no instance yet.
- `setup` may ask as often as it likes: for a second step, or again with what was wrong. It runs from
  the start when someone changes an instance's settings.
- The form is [Gen UI](docs/abi.md#forms), as JSON.
- Never ask for a password or a key in a form: it shows what is typed. Have the person sign in instead.

### Sign in with OAuth

`setup` can also send the person to a page, with `Setup::Redirect(url)`, and go on with what the page
sends back, `Step::Returned(parameters)`. For OAuth 2, `oauth::Provider` does the rest:

```rust
async fn setup(step: Step) -> Result<Setup> {
    let provider = provider().await?; // its URLs, scope, client ID and secret
    match step {
        Step::Returned(parameters) => provider.finish(&parameters).await,
        _ => provider.sign_in().await,
    }
}

async fn who_am_i(_: Nothing) -> Result<Person> {
    let token = provider().await?.access_token().await?; // refreshed when it has to be
    …
}
```

The client ID and secret are the operator's, who registers the app with the service. The tokens are the
instance's managed secrets. The page must be on a domain the manifest's `network` allows.

[`examples/oauth`](examples/oauth) signs in to a public demo server, as `bob` with the password `bob`:

```sh
cd examples/oauth
export PLUGIN_SECRET_CLIENT_ID=interactive.confidential PLUGIN_SECRET_CLIENT_SECRET=secret
happy-plugin build
happy-plugin setup .          # gives a page to open, and waits for you
happy-plugin run . who_am_i
```

### Secrets

There are two kinds:

- **The operator's:** what the plugin needs to work at all, such as an API key. The manifest lists them
  under `secrets`. They are given once, when the plugin is added, and are the same for every instance.
  The plugin only reads them.
- **Managed:** the plugin's own, such as a session or OAuth tokens it got itself. It reads and writes
  them under any name, without listing them. Each instance has its own, which the app keeps as secrets,
  apart from `storage`.

`managed::get_or_renew` renews a token that has expired. When many calls find that at once, one renews
it and the others wait for the new one:

```rust
let session = managed::get_or_renew("session", |s: &Session| s.expires_at > now_ms(), sign_in).await?;
```

[`examples/session`](examples/session) signs in with a username and password, and keeps and refreshes
its session.

`happy-plugin` reads secret `NAME` from the environment variable `PLUGIN_SECRET_NAME`. It keeps each
instance in `.plugin/`, managed secrets unencrypted, so add `.plugin/` to your `.gitignore`. Set
`PLUGIN_INSTANCE` to use another instance than `default`.

A plugin sees the value of its secrets, and can send them anywhere its `network` allows. Give one only
to a plugin you trust with it.

## The manifest

See [`examples/hello/plugin.json`](examples/hello/plugin.json). All of it is required except
`screenshots`, `network` and `secrets`.

- **`icon`** is a square PNG, 128 to 1024 pixels wide. `screenshots` are up to 8 PNGs.
- **`network`** says where it may send requests. Without it, nowhere.
  - `{"domains": ["api.example.com"]}`: these domains, each exactly, without wildcards.
  - `"unrestricted"`: any domain on the internet. An operator should see this before adding the plugin.

  Either way, only HTTPS on its usual port, and only to a domain name, never to an IP address.
- **`secrets`** may be `"optional": true`, when the plugin is of use without them.
- **`tools`** each have a JSON Schema for their input and an `effect`: `read`, `write` (can be undone)
  or `destructive`. The effect is the author's word, for an app to decide such things as whether to
  ask first. The sandbox does not enforce it.

## Run plugins in your app

```rust
use happy_plugin_runner::{Bundle, Limits, Plugin, Setup, Step, returned};

// When it is added, with the operator's secrets.
let bundle = Bundle::open("path/to/dist".as_ref())?;
let plugin = Plugin::new(&bundle, Limits::default())?;
plugin.verify(&host).await?;

// For each instance, until it is done.
let mut step = Step::Start;
loop {
    step = match plugin.setup(step, &instance).await? {
        Setup::Ask(form) => Step::Answers(show(form).await),
        Setup::Redirect { url, state } => returned(&open(url).await, &state)?,
        Setup::Done => break,
    };
}

let result = plugin.call("hello", json!({ "name": "Ada" }), &instance).await?;
```

You write two [traits](crates/happy-plugin-runner/src/sandbox.rs): `Host`, which fetches and has the
operator's secrets, and `Instance`, which has one instance's storage and managed secrets. It runs on
[Tokio](https://tokio.rs).

Run as many calls at once as you have memory for. A call that waits holds no thread, only its
sandbox's memory: about 250 KiB for the example. One that computes lets others run about every
millisecond.

The sandbox is the [wasmi](https://github.com/wasmi-labs/wasmi) interpreter. It limits each call's
memory, CPU, time, message sizes and requests. Some things are left to your app:

- Make no instance of a plugin that was not verified, and call no tool of an instance that is not set
  up. Verify again when the secrets or the plugin's version change.
- To offer sign-ins, give `Host::redirect_uri` an address of your app. Keep a redirect's `state` with the
  instance and the person it is for. When a browser comes back, go on only if the same person is signed
  in to your app, only with that `state`, and only once. `returned` checks the `state` itself. Say which
  plugin sends them where before they leave.
- Check a form before showing it, and say which plugin asks: a plugin may write anything in it.
- Check a tool's input against its schema, if you need more than the plugin's own checks.
- Refuse to connect to private addresses, which a domain may resolve to: any plugin with an
  unrestricted network could otherwise reach yours. `is_public` tells them apart, and the included
  `DevHost`, for trying plugins on your own computer, shows how to use it.
- Encrypt managed secrets, and make their locks hold across all your machines.
- Limit how much an instance stores, managed secrets included, and how many calls run at once: by
  default one call may use up to 64 MiB, and have 32 requests open.

A plugin in another language needs only to follow [the interface](docs/abi.md).

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

MIT licensed.
