use happy_plugin::{Result, http, secret, storage, try_join_all};
use serde::{Deserialize, Serialize};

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
    Ok(Greeting {
        greeting: format!("Hello, {}!", input.name),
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
    // Works without it, at GitHub's lower rate limit.
    let token = secret("GITHUB_TOKEN").await.ok();
    let repo = async |name: &String| {
        let url = format!("https://api.github.com/repos/{name}");
        let mut request = http::get(url).header("user-agent", "hello-plugin");
        if let Some(token) = &token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.send().await?.ok()?.json()
    };
    try_join_all(input.repositories.iter().map(repo)).await
}

happy_plugin::tools! {
    "hello" => hello,
    "github_repos" => github_repos,
}
