use happy_plugin::ui::{Align, Page, UiEvent, button, column, image, input, row, text};
use happy_plugin::{Result, http, managed, secret, storage, try_join_all};
use serde::{Deserialize, Serialize};

/// Runs when the plugin is added: does the operator's token work, if there is one?
async fn verify() -> Result<()> {
    if let Ok(token) = secret("GITHUB_TOKEN").await {
        github("rate_limit", Some(&token)).await?;
    }
    Ok(())
}

/// An instance's page: what happened on it changes what is kept, and what is kept is what it shows.
async fn ui(event: UiEvent) -> Result<Page> {
    let mut note = "How should it greet people?";
    if let UiEvent::Press(press) = event {
        match press.action.as_str() {
            "save" if press.input("greeting").is_empty() => note = "Write a greeting first.",
            "save" => {
                storage::set("greeting", press.input("greeting")).await?;
                note = "Saved.";
            }
            "use_token" => {
                let token = press.input("token");
                github("rate_limit", Some(token)).await?;
                managed::set("github_token", token).await?;
                note = "GitHub takes your token.";
            }
            "forget_token" => managed::delete("github_token").await?,
            _ => {}
        }
    }
    let greeting: Option<String> = storage::get("greeting").await?;
    let ready = greeting.is_some();
    let token = if own_token().await?.is_some() {
        row()
            .child(text("It uses your own GitHub token."))
            .child(button("Forget it", "forget_token"))
    } else {
        row()
            .align(Align::End)
            .child(input("token", "Your own GitHub token, if you like").secret())
            .child(button("Use it", "use_token"))
    };
    let page = column()
        .child(image("images/icon.png", "A smiling face"))
        .child(text(note))
        .child(input("greeting", "Greeting").value(greeting.unwrap_or("Hello".into())))
        .child(row().child(button("Save", "save")))
        .child(token);
    Ok(Page::new(page).ready(ready))
}

async fn own_token() -> Result<Option<String>> {
    managed::get("github_token").await
}

#[derive(Deserialize)]
struct Hello {
    name: String,
}

#[derive(Serialize)]
struct Greeting {
    greeting: String,
    times_greeted: u32,
}

/// Counts in storage, since nothing in memory outlives a call.
async fn hello(input: Hello) -> Result<Greeting> {
    let key = format!("greeted:{}", input.name);
    let times_greeted = storage::update(&key, |times: Option<u32>| times.unwrap_or(0) + 1).await?;
    let greeting: Option<String> = storage::get("greeting").await?;
    let greeting = greeting.unwrap_or("Hello".into());
    Ok(Greeting {
        greeting: format!("{greeting}, {}!", input.name),
        times_greeted,
    })
}

#[derive(Deserialize)]
struct Repos {
    repositories: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Repo {
    full_name: String,
    description: Option<String>,
    stargazers_count: u64,
}

/// Looks them all up at once. Works without a token, at GitHub's lower rate limit.
async fn github_repos(input: Repos) -> Result<Vec<Repo>> {
    let token = match own_token().await? {
        Some(token) => Some(token),
        None => secret("GITHUB_TOKEN").await.ok(),
    };
    let repo = async |name: &String| {
        let path = format!("repos/{name}");
        github(&path, token.as_deref()).await?.json()
    };
    try_join_all(input.repositories.iter().map(repo)).await
}

async fn github(path: &str, token: Option<&str>) -> Result<http::Response> {
    let mut request =
        http::get(format!("https://api.github.com/{path}")).header("user-agent", "hello-plugin");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.send().await?.ok()
}

happy_plugin::plugin! {
    verify: verify,
    ui: ui,
    tools: {
        "hello" => hello,
        "github_repos" => github_repos,
    },
}
