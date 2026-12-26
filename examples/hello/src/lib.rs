use happy_plugin::{Result, Setup, Step, http, json, secret, storage, try_join_all};
use serde::{Deserialize, Serialize};

/// Runs when the plugin is added: does the token work, if there is one?
async fn verify() -> Result<()> {
    if secret("GITHUB_TOKEN").await.is_ok() {
        github("rate_limit").await?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Answers {
    greeting: Option<String>,
}

/// Runs when an instance is made: asks for its greeting until it gets one.
async fn setup(step: Step<Answers>) -> Result<Setup> {
    if let Step::Answers(Answers {
        greeting: Some(greeting),
    }) = step
    {
        storage::set("greeting", greeting.trim()).await?;
        return Ok(Setup::Done);
    }
    Ok(Setup::Ask(json!({
        "type": "card",
        "title": "How should it greet people?",
        "children": [{
            "type": "textfield",
            "name": "greeting",
            "label": "Greeting",
            "default": storage::get::<String>("greeting").await?.unwrap_or("Hello".into()),
            "required": true,
        }],
        "actions": [{ "type": "button", "label": "Save", "action": { "type": "submit" } }],
    })))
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

/// Looks them all up at once.
async fn github_repos(input: Repos) -> Result<Vec<Repo>> {
    let repo = async |name: &String| github(&format!("repos/{name}")).await?.json();
    try_join_all(input.repositories.iter().map(repo)).await
}

/// Works without a token, at GitHub's lower rate limit.
async fn github(path: &str) -> Result<http::Response> {
    let mut request =
        http::get(format!("https://api.github.com/{path}")).header("user-agent", "hello-plugin");
    if let Ok(token) = secret("GITHUB_TOKEN").await {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.send().await?.ok()
}

happy_plugin::plugin! {
    verify: verify,
    setup: setup,
    tools: {
        "hello" => hello,
        "github_repos" => github_repos,
    },
}
