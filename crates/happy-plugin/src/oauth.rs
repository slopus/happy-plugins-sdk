//! Signs a person in to another service with OAuth 2, from an instance's page.
//!
//! ```
//! use happy_plugin::{Result, oauth::Provider, secret, ui::*};
//!
//! async fn provider() -> Result<Provider> {
//!     Ok(Provider {
//!         authorize_url: "https://example.com/authorize",
//!         token_url: "https://example.com/token",
//!         scope: "profile",
//!         client_id: secret("CLIENT_ID").await?,
//!         client_secret: Some(secret("CLIENT_SECRET").await?),
//!     })
//! }
//!
//! async fn verify() -> Result<()> {
//!     provider().await?.check().await
//! }
//!
//! async fn ui(event: UiEvent) -> Result<Page> {
//!     let provider = provider().await?;
//!     match event {
//!         UiEvent::Press(press) if press.action == "sign_in" => {
//!             let page = Page::new(text("Sign in on the page that opens."));
//!             return Ok(page.redirect(provider.sign_in().await?));
//!         }
//!         UiEvent::Returned(parameters) => provider.finish(&parameters).await?,
//!         _ => {}
//!     }
//!     Ok(if provider.signed_in().await? {
//!         Page::new(text("You are signed in.")).ready(true)
//!     } else {
//!         Page::new(button("Sign in", "sign_in"))
//!     })
//! }
//! # fn main() {}
//! ```
//!
//! After that, [`Provider::access_token`] is good for requests, renewed when it has to be. The
//! manifest's `network` must allow the domains of both URLs.

use std::collections::BTreeMap;

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, Result, http, managed, now_ms, random, rt};

/// Managed secrets.
const VERIFIER: &str = "oauth.verifier";
const TOKENS: &str = "oauth.tokens";

/// A service to sign in to, and the app registered with it.
#[derive(Clone)]
pub struct Provider {
    /// The page to sign in on, with any parameters the service wants besides the standard ones.
    pub authorize_url: &'static str,
    pub token_url: &'static str,
    /// What to ask for, separated by spaces.
    pub scope: &'static str,
    pub client_id: String,
    pub client_secret: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    /// In milliseconds since the Unix epoch.
    expires_at: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Answer {
    access_token: Option<String>,
    refresh_token: Option<String>,
    /// Seconds.
    expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

impl Provider {
    /// Fails if the service does not know the app: the client ID and secret are wrong. For `verify`.
    pub async fn check(&self) -> Result<()> {
        // A known app gets as far as having its made-up code refused.
        let made_up = random().await?;
        let answer = self
            .ask(&[
                ("grant_type", "authorization_code"),
                ("code", &made_up),
                ("redirect_uri", &redirect_uri()?),
                ("code_verifier", &made_up),
            ])
            .await?;
        match answer.error.as_deref() {
            // The second is GitHub's own.
            Some("invalid_grant" | "bad_verification_code") => Ok(()),
            _ => Err(refused(answer)),
        }
    }

    /// The service's sign-in page, for [`Page::redirect`](crate::ui::Page::redirect).
    pub async fn sign_in(&self) -> Result<String> {
        let verifier = random().await?;
        managed::set(VERIFIER, &verifier).await?;
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let parameters = form(&[
            ("response_type", "code"),
            ("client_id", &self.client_id),
            ("scope", self.scope),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        let url = self.authorize_url;
        let and = if url.contains('?') { '&' } else { '?' };
        Ok(format!("{url}{and}{parameters}"))
    }

    /// Takes what the page sent back, and keeps the tokens it stands for. Then the instance is
    /// signed in.
    pub async fn finish(&self, parameters: &BTreeMap<String, String>) -> Result<()> {
        let get = |name: &str| parameters.get(name).map(String::as_str);
        if let Some(error) = get("error") {
            let why = get("error_description").unwrap_or(error);
            return Err(Error::new(format!("The sign-in did not succeed: {why}.")));
        }
        let code = get("code").ok_or_else(|| Error::new("The sign-in sent back no code."))?;
        let verifier: Option<String> = managed::get(VERIFIER).await?;
        let verifier = verifier.ok_or_else(|| Error::new("No sign-in was started."))?;
        managed::delete(VERIFIER).await?;
        let answer = self
            .ask(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &redirect_uri()?),
                ("code_verifier", &verifier),
            ])
            .await?;
        managed::set(TOKENS, &tokens(answer, None)?).await
    }

    /// Whether somebody signed in, and nobody signed out since.
    pub async fn signed_in(&self) -> Result<bool> {
        Ok(managed::get::<Tokens>(TOKENS).await?.is_some())
    }

    /// Forgets the tokens. The service may still take them until they expire.
    pub async fn sign_out(&self) -> Result<()> {
        managed::delete(TOKENS).await
    }

    /// A token for requests, as `authorization: Bearer <token>`. When it is about to expire, one
    /// call renews it and the others wait.
    pub async fn access_token(&self) -> Result<String> {
        self.token_if(|_| true).await
    }

    /// A token other than `refused`, which the service no longer takes.
    pub async fn access_token_after(&self, refused: &str) -> Result<String> {
        self.token_if(|token| token != refused).await
    }

    async fn token_if(&self, good: impl Fn(&str) -> bool) -> Result<String> {
        let good = |t: &Tokens| {
            t.expires_at.is_none_or(|at| at > now_ms() + 60_000) && good(&t.access_token)
        };
        let tokens = managed::get_or_renew(TOKENS, good, async |old| {
            let refresh = old.and_then(|t| t.refresh_token);
            let refresh = refresh.ok_or_else(|| {
                Error::new("Nobody is signed in, or not any more. Sign in again.")
            })?;
            let answer = self
                .ask(&[("grant_type", "refresh_token"), ("refresh_token", &refresh)])
                .await?;
            tokens(answer, Some(refresh))
        })
        .await?;
        Ok(tokens.access_token)
    }

    async fn ask(&self, parameters: &[(&str, &str)]) -> Result<Answer> {
        let mut all = parameters.to_vec();
        all.push(("client_id", &self.client_id));
        if let Some(secret) = &self.client_secret {
            all.push(("client_secret", secret));
        }
        let response = http::post(self.token_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json")
            .header("user-agent", "happy-plugin")
            .body(form(&all))
            .send()
            .await?;
        // An error is JSON too, whatever its status.
        response.json().or_else(|e| response.ok().and(Err(e)))
    }
}

fn redirect_uri() -> Result<String> {
    rt::redirect_uri().ok_or_else(|| Error::new("This app has no address to come back to."))
}

/// `refresh` stays good when the service gives no new one.
fn tokens(answer: Answer, refresh: Option<String>) -> Result<Tokens> {
    if answer.error.is_some() {
        return Err(refused(answer));
    }
    let Some(access_token) = answer.access_token else {
        return Err(refused(answer));
    };
    Ok(Tokens {
        access_token,
        refresh_token: answer.refresh_token.or(refresh),
        expires_at: (answer.expires_in).map(|s| now_ms().saturating_add(s.saturating_mul(1000))),
    })
}

fn refused(answer: Answer) -> Error {
    let why = answer.error_description.or(answer.error);
    let why = why.unwrap_or("it gave no token".into());
    Error::new(format!("The service refused: {why}."))
}

fn form(parameters: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(parameters)
        .finish()
}
