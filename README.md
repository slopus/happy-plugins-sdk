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
2. **Anyone makes an instance**, and sets it up on its page: text, images, buttons and inputs that the
   plugin shows. Each instance has its own page, storage and secrets, and the plugin keeps all of its
   state.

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
happy-plugin ui        # open its page in the browser, and press Save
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
| `ui::*` | What an instance's page shows. |
| `oauth::Provider` | Signs a person in to another service. |
| `now_ms()`, `random()`, `log("…")` | The time, 256 random bits, and the plugin's log. |

Every call starts from nothing, so nothing in memory lasts from one call to the next. There are
no threads, files or sockets, so crates that need them, such as `tokio` and `reqwest`, do not work.
Those that only compute or combine futures, such as `futures`, do.

### Verify

When the operator adds the plugin, `verify` checks that it works with the secrets it was given. An error
means that it can have no instances. It has the network, but no `storage` and no `managed` secrets: there
is no instance yet.

```rust
async fn verify() -> Result<()> {
    github("rate_limit").await?;
    Ok(())
}
```

### The page

Each instance has a page. Your `ui` function gets what happened on it, and answers with all of what it
shows next. The app keeps nothing for you: change what you keep in `storage`, then show what is there.

```rust
use happy_plugin::ui::{Page, UiEvent, button, column, input, text};

async fn ui(event: UiEvent) -> Result<Page> {
    if let UiEvent::Press(press) = event {
        storage::set("city", press.input("city")).await?;
    }
    let city: Option<String> = storage::get("city").await?;
    let ready = city.is_some();
    let page = column()
        .child(text("Which city?"))
        .child(input("city", "City").value(city.unwrap_or_default()))
        .child(button("Save", "save"));
    Ok(Page::new(page).ready(ready))
}

happy_plugin::plugin! {
    verify: verify,
    ui: ui,
    tools: { "hello" => hello },
}
```

| | |
| --- | --- |
| `column()`, `row()` | A flexbox, with `.child(…)`, `.gap(…)`, `.align(…)`, `.justify(…)` and `.wrap()`. |
| `text("…")` | Text, as it is. |
| `image("images/qr.png", "What it shows")` | An image, as it is: one the manifest lists, or a PNG you made, as a `data:` URL. |
| `button("Label", "action")` | Gives you a `Press` with its action and what is in every input. |
| `input("name", "Label")` | A line of text, with `.value(…)`, `.placeholder(…)` and `.secret()`. |

- `UiEvent::Open` comes whenever someone opens the page, so change nothing then.
- `.ready(true)` says that the instance's tools can be used now. You may take it back, such as when
  someone signs out.
- For a password or a key, use `input(…).secret()`. Keep it as a `managed` secret, never in `storage`,
  and never show it again.
- Without a `ui`, an instance has no page and is ready at once.

### Sign in with OAuth

`Page::redirect(url)` sends the person to another page, on a domain the manifest's `network` allows. What
that sends back comes as `UiEvent::Returned(parameters)`. For OAuth 2, `oauth::Provider` does the rest:

```rust
async fn ui(event: UiEvent) -> Result<Page> {
    let provider = provider().await?; // its URLs, scope, client ID and secret
    match event {
        UiEvent::Press(press) if press.action == "sign_in" => {
            let page = Page::new(text("Sign in on the page that opens."));
            return Ok(page.redirect(provider.sign_in().await?));
        }
        UiEvent::Returned(parameters) => provider.finish(&parameters).await?,
        _ => {}
    }
    Ok(if provider.signed_in().await? {
        Page::new(text("You are signed in.")).ready(true)
    } else {
        Page::new(button("Sign in", "sign_in"))
    })
}
```

After that, `provider.access_token()` gives your tools a token, refreshed when it has to be. The client ID
and secret are the operator's, who registers the app with the service. The tokens are the instance's
managed secrets.

[`examples/oauth`](examples/oauth) signs in to a public demo server, as `bob` with the password `bob`:

```sh
cd examples/oauth
export PLUGIN_SECRET_CLIENT_ID=interactive.confidential PLUGIN_SECRET_CLIENT_SECRET=secret
happy-plugin build
happy-plugin ui               # open its page, and sign in
happy-plugin run . who_am_i
```

### Secrets

There are two kinds:

- **The operator's:** what the plugin needs to work at all, such as an API key. The manifest lists them
  under `secrets`. They are given once, when the plugin is added, and are the same for every instance.
  The plugin only reads them.
- **Managed:** the plugin's own, such as OAuth tokens it got itself or a key someone put in its page. It reads and writes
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

A plugin sees the value of its secrets, and can send them anywhere its `network` allows. Where it can,
let the host add an operator's secret to requests itself, with `send`. Then the plugin never sees it:

```json
"secrets": [
  {
    "name": "API_KEY",
    "description": "Your API key.",
    "send": { "url": "https://api.example.com/v1/", "header": "authorization", "prefix": "Bearer " }
  },
  {
    "name": "PASSWORD",
    "description": "Your password.",
    "send": { "method": "POST", "url": "https://api.example.com/sign-in", "json": "password" }
  }
]
```

- **`url`** is one URL, whatever its query, or everything below it when it ends with `/`. With a
  **`method`**, only such requests.
- The secret goes into that **`header`**, or into that field of the **`json`** object in the body, after
  the **`prefix`** if there is one, over whatever the plugin put there.
- `secret("API_KEY")` is an error, and so is an answer that has the secret in it. An answer may still
  hide it in another form, so send it only to a service you trust with it, and only where it is needed.

## The manifest

See [`examples/hello/plugin.json`](examples/hello/plugin.json). All of it is required except
`screenshots`, `images`, `network` and `secrets`.

- **`icon`** is a square PNG, 128 to 1024 pixels wide. `screenshots` are up to 8 PNGs.
- **`images`** are up to 32 more PNGs, for the page.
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
use happy_plugin_runner::{Bundle, Limits, Plugin, ui::UiEvent};

// When it is added, with the operator's secrets.
let bundle = Bundle::open("path/to/dist".as_ref())?;
let plugin = Plugin::new(&bundle, Limits::default())?;
plugin.verify(&host).await?;

// An instance's page. Show `page.ui`, and when a button is pressed, do this again with
// `UiEvent::Press`.
let page = plugin.ui(UiEvent::Open, &instance).await?;

// Once `page.ready`.
let result = plugin.call("hello", json!({ "name": "Ada" }), &instance).await?;
```

To leave out the command and its HTTP client, depend on `happy-plugin-runner` with
`default-features = false`.

You write two [traits](crates/happy-plugin-runner/src/sandbox.rs): `Host`, which fetches and has the
operator's secrets, and `Instance`, which has one instance's storage and managed secrets. It runs on
[Tokio](https://tokio.rs).

Run as many calls at once as you have memory for. A call that waits holds no thread, only its
sandbox's memory: about 250 KiB for the example. One that computes lets others run about every
millisecond. To keep plugins off your app's threads altogether, give them a Tokio runtime of their own
with `Plugin::on`.

The sandbox is the [wasmi](https://github.com/wasmi-labs/wasmi) interpreter. It limits each call's
memory, CPU, time, message sizes and requests. Some things are left to your app:

- Make no instance of a plugin that was not verified, and call no tool of an instance that is not
  ready. Verify again when the secrets or the plugin's version change.
- To offer sign-ins, give `Host::redirect_uri` an address of your app. When a page has a `redirect`, open
  its `url` and keep its `state` with the
  instance and the person it is for. When a browser comes back, go on only if the same person is signed
  in to your app, only with that `state`, and only once. `returned` checks the `state` itself. Say which
  plugin sends them where before they leave.
- Draw the page. The runner checked it: it has only the five parts above, within limits. Still say which
  plugin it is from, since a plugin may write anything in it. Never keep or log what is in a secret
  input.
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
