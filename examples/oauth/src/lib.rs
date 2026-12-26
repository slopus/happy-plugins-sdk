//! The operator gives the app's client ID and secret. Whoever makes an instance signs in.

use happy_plugin::oauth::Provider;
use happy_plugin::{Result, Setup, Step, http, secret};
use serde::{Deserialize, Serialize};

const SERVER: &str = "https://demo.duendesoftware.com/connect";

async fn provider() -> Result<Provider> {
    Ok(Provider {
        authorize_url: "https://demo.duendesoftware.com/connect/authorize",
        token_url: "https://demo.duendesoftware.com/connect/token",
        scope: "openid profile offline_access",
        client_id: secret("CLIENT_ID").await?,
        client_secret: Some(secret("CLIENT_SECRET").await?),
    })
}

/// Runs when the plugin is added: does the service know the app?
async fn verify() -> Result<()> {
    provider().await?.check().await
}

/// Runs when an instance is made: sends the person to sign in, then keeps their tokens.
async fn setup(step: Step) -> Result<Setup> {
    let provider = provider().await?;
    match step {
        Step::Returned(parameters) => provider.finish(&parameters).await,
        _ => provider.sign_in().await,
    }
}

#[derive(Deserialize)]
struct Nothing {}

#[derive(Serialize, Deserialize)]
struct Person {
    name: String,
}

async fn who_am_i(_: Nothing) -> Result<Person> {
    let token = provider().await?.access_token().await?;
    let request = http::get(format!("{SERVER}/userinfo"));
    let request = request.header("authorization", format!("Bearer {token}"));
    request.send().await?.ok()?.json()
}

happy_plugin::plugin! {
    verify: verify,
    setup: setup,
    tools: { "who_am_i" => who_am_i },
}
