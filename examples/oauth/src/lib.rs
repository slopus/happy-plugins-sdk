//! The operator gives the app's client ID and secret. Whoever makes an instance signs in on its page.

use happy_plugin::oauth::Provider;
use happy_plugin::ui::{Page, UiEvent, button, column, text};
use happy_plugin::{Result, http, secret};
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

/// An instance's page: signs its person in and out.
async fn ui(event: UiEvent) -> Result<Page> {
    let provider = provider().await?;
    match event {
        UiEvent::Press(press) if press.action == "sign_in" => {
            let page = Page::new(text("Sign in on the page that opens, then come back."));
            return Ok(page.redirect(provider.sign_in().await?));
        }
        UiEvent::Press(press) if press.action == "sign_out" => provider.sign_out().await?,
        UiEvent::Returned(parameters) => provider.finish(&parameters).await?,
        _ => {}
    }
    if !provider.signed_in().await? {
        let page = column()
            .child(text("Sign in to use this plugin."))
            .child(button("Sign in", "sign_in"));
        return Ok(Page::new(page));
    }
    let person = who_am_i(Nothing {}).await?;
    let page = column()
        .child(text(format!("Signed in as {}.", person.name)))
        .child(button("Sign out", "sign_out"));
    Ok(Page::new(page).ready(true))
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
    ui: ui,
    tools: { "who_am_i" => who_am_i },
}
