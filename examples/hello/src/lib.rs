use happy_plugin::{Result, http, secret, storage};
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
fn hello(input: Hello) -> Result<Greeting> {
    let key = format!("greeted:{}", input.name);
    let times_greeted = storage::get::<u32>(&key)?.unwrap_or(0) + 1;
    storage::set(&key, &times_greeted)?;
    Ok(Greeting {
        greeting: format!("Hello, {}!", input.name),
        times_greeted,
    })
}

#[derive(Deserialize)]
struct Repo {
    repository: String,
}

#[derive(Serialize, Deserialize)]
struct RepoInfo {
    full_name: String,
    description: Option<String>,
    stargazers_count: u64,
}

fn github_repo(input: Repo) -> Result<RepoInfo> {
    let url = format!("https://api.github.com/repos/{}", input.repository);
    let mut request = http::get(url).header("user-agent", "hello-plugin");
    // Works without it, at GitHub's lower rate limit.
    if let Ok(token) = secret("GITHUB_TOKEN") {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.send()?.ok()?.json()
}

happy_plugin::tools! {
    "hello" => hello,
    "github_repo" => github_repo,
}
