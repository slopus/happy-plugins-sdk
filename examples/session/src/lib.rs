//! Signs in with the username and password its operator gave. Each instance keeps its own session.

use happy_plugin::{Result, http, json, managed, now_ms, secret};
use serde::{Deserialize, Serialize};

const API: &str = "https://dummyjson.com/auth";
const MINUTES: u64 = 30;

/// Kept as the instance's own secret `session`.
#[derive(Serialize, Deserialize)]
struct Session {
    tokens: Tokens,
    expires_at: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    access_token: String,
    refresh_token: String,
}

/// A session good for another minute. However many calls run at once, one signs in.
async fn session() -> Result<Session> {
    let good = |s: &Session| s.expires_at > now_ms() + 60_000;
    managed::get_or_renew("session", good, async |old| {
        let expires_at = now_ms() + MINUTES * 60_000;
        let refreshed = match old {
            Some(old) => refresh(old).await.ok(),
            None => None,
        };
        let tokens = match refreshed {
            Some(tokens) => tokens,
            None => sign_in().await?,
        };
        Ok(Session { tokens, expires_at })
    })
    .await
}

/// Runs when the plugin is added: do the username and password work?
async fn verify() -> Result<()> {
    sign_in().await.map(drop)
}

async fn sign_in() -> Result<Tokens> {
    let body = json!({
        "username": secret("USERNAME").await?,
        "password": secret("PASSWORD").await?,
        "expiresInMins": MINUTES,
    });
    let url = format!("{API}/login");
    http::post(url).json(&body)?.send().await?.ok()?.json()
}

async fn refresh(old: Session) -> Result<Tokens> {
    let body = json!({ "refreshToken": old.tokens.refresh_token, "expiresInMins": MINUTES });
    let url = format!("{API}/refresh");
    http::post(url).json(&body)?.send().await?.ok()?.json()
}

#[derive(Deserialize)]
struct Nothing {}

#[derive(Serialize, Deserialize)]
#[serde(rename_all(deserialize = "camelCase"))]
struct Account {
    first_name: String,
    last_name: String,
    email: String,
}

async fn who_am_i(_: Nothing) -> Result<Account> {
    let token = session().await?.tokens.access_token;
    let request = http::get(format!("{API}/me")).header("authorization", format!("Bearer {token}"));
    request.send().await?.ok()?.json()
}

happy_plugin::plugin! {
    verify: verify,
    tools: { "who_am_i" => who_am_i },
}
