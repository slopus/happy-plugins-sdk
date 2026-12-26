//! Shows an instance's page in a browser on this computer, as plain HTML.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use happy_plugin_runner::ui::{Align, Direction, Flex, Justify, Node, Press, UiEvent};
use happy_plugin_runner::{Bundle, DevHost, Page, Plugin, returned};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub const CALLBACK: &str = "/callback";

const MAX_REQUEST: u64 = 1024 * 1024;

const STYLE: &str = "\
body { max-width: 32rem; margin: 3rem auto; padding: 0 1rem; font: 16px/1.4 system-ui }
form div { display: flex } form span { white-space: pre-wrap; overflow-wrap: anywhere }
img { max-width: 100%; align-self: start; object-fit: contain }
label { display: grid; gap: 4px } input, button { font: inherit; padding: 6px 10px }
footer { margin-top: 2rem; color: #777 } .error { color: #b00 }";

pub async fn serve(
    bundle: &Bundle,
    plugin: &Plugin,
    host: &DevHost,
    listener: TcpListener,
) -> Result<()> {
    let own = listener.local_addr()?.to_string();
    // Of the redirect that is under way.
    let mut state: Option<String> = None;
    loop {
        let (mut connection, _) = listener.accept().await?;
        // A browser may open a connection it does not use yet.
        let read = tokio::time::timeout(Duration::from_secs(2), read(&mut connection));
        let Ok(Ok(request)) = read.await else {
            continue;
        };
        let (status, body) = match event(&request, &own, &mut state) {
            Ok(event) => {
                let page = plugin.ui(event, host).await;
                if let Ok(page) = &page {
                    state = page.redirect.as_ref().map(|r| r.state.clone()).or(state);
                }
                let body = match page {
                    Ok(page) => show(bundle, &page),
                    Err(error) => failed(&error.to_string()),
                };
                ("200 OK", body)
            }
            Err(why) => ("400 Bad Request", failed(why)),
        };
        let name = escape(&bundle.manifest.name);
        let body = format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\">\
             <title>{name}</title><style>{STYLE}</style>{body}"
        );
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\n\
             content-security-policy: default-src 'none'; img-src data:; style-src 'unsafe-inline'; \
             form-action 'self'; frame-ancestors 'none'; base-uri 'none'\r\n\
             referrer-policy: same-origin\r\ncache-control: no-store\r\nconnection: close\r\n\r\n",
            body.len()
        );
        // Whether the browser reads it does not matter.
        let _ = connection.write_all((head + &body).as_bytes()).await;
    }
}

struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

async fn read(connection: &mut TcpStream) -> Result<Request> {
    let mut reader = BufReader::new(connection.take(MAX_REQUEST));
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let mut words = line.split(' ');
    let mut word = || words.next().map(str::to_owned).context("no request");
    let (method, target) = (word()?, word()?);
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        ensure!(reader.read_line(&mut line).await? > 0, "no end");
        match line.trim_end() {
            "" => break,
            line => {
                let (name, value) = line.split_once(':').context("no header")?;
                headers.insert(name.to_lowercase(), value.trim().to_owned());
            }
        }
    }
    let length = headers.get("content-length").map_or(Ok(0), |l| l.parse())?;
    let mut body = Vec::new();
    reader.take(length).read_to_end(&mut body).await?;
    ensure!(body.len() as u64 == length, "cut short");
    Ok(Request {
        method,
        target,
        headers,
        body,
    })
}

/// What a request means. `own` is this server's address.
fn event(
    request: &Request,
    own: &str,
    state: &mut Option<String>,
) -> Result<UiEvent, &'static str> {
    let header = |name: &str| request.headers.get(name).map(String::as_str);
    // Other sites may send a browser here, by a name of their own too.
    if header("host") != Some(own) {
        return Err("This is not the address of this page.");
    }
    let (path, query) = (request.target.split_once('?')).unwrap_or((&request.target, ""));
    match (request.method.as_str(), path) {
        ("GET", "/") => Ok(UiEvent::Open),
        ("GET", CALLBACK) => {
            let event = returned(query, state.as_deref().unwrap_or_default());
            let event = event.map_err(|_| "This is not the sign-in that is under way.")?;
            *state = None;
            Ok(event)
        }
        ("POST", "/") => {
            let origin = header("origin").and_then(|o| o.strip_prefix("http://"));
            if origin != Some(own) {
                return Err("This did not come from this page.");
            }
            let mut press = Press::default();
            for (name, value) in url::form_urlencoded::parse(&request.body) {
                if name == "action" {
                    press.action = value.into();
                } else if let Some(name) = name.strip_prefix("input.") {
                    press.inputs.insert(name.to_owned(), value.into());
                }
            }
            Ok(UiEvent::Press(press))
        }
        _ => Err("There is nothing here."),
    }
}

fn show(bundle: &Bundle, page: &Page) -> String {
    let mut html = String::new();
    if let Some(redirect) = &page.redirect {
        let url = escape(&redirect.url);
        html += &format!("<p><a href=\"{url}\">Continue to {}</a></p>", domain(&url));
    }
    html += "<form method=post action=\"/\" autocomplete=off>";
    node(&mut html, bundle, &page.ui);
    let ready = if page.ready { "ready" } else { "not ready" };
    html + "</form><footer>This instance is " + ready + ".</footer>"
}

fn domain(url: &str) -> &str {
    url.split('/').nth(2).unwrap_or_default()
}

fn failed(why: &str) -> String {
    let why = escape(why);
    format!("<p class=error>{why}</p><p><a href=\"/\">Back</a></p>")
}

fn node(html: &mut String, bundle: &Bundle, ui: &Node) {
    match ui {
        Node::Flex(flex) => {
            *html += &format!("<div style=\"{}\">", style(flex));
            for child in &flex.children {
                node(html, bundle, child);
            }
            *html += "</div>";
        }
        Node::Text(text) => *html += &format!("<span>{}</span>", escape(&text.text)),
        Node::Image(image) => {
            let src = match bundle.images.get(&image.src) {
                Some(png) => format!("data:image/png;base64,{}", BASE64_STANDARD.encode(png)),
                None => image.src.clone(),
            };
            let (src, alt) = (escape(&src), escape(&image.alt));
            *html += &format!("<img src=\"{src}\" alt=\"{alt}\">");
        }
        Node::Button(button) => {
            let (label, action) = (escape(&button.label), escape(&button.action));
            *html += &format!("<button name=action value=\"{action}\">{label}</button>");
        }
        Node::Input(input) => {
            let kind = if input.secret { "password" } else { "text" };
            *html += &format!(
                "<label>{}<input type={kind} name=\"input.{}\" value=\"{}\" placeholder=\"{}\"></label>",
                escape(&input.label),
                escape(&input.name),
                escape(&input.value),
                escape(&input.placeholder)
            );
        }
    }
}

fn style(flex: &Flex) -> String {
    let direction = match flex.direction {
        Direction::Column => "column",
        Direction::Row => "row",
    };
    let align = match flex.align {
        Align::Stretch => "stretch",
        Align::Start => "flex-start",
        Align::Center => "center",
        Align::End => "flex-end",
    };
    let justify = match flex.justify {
        Justify::Start => "flex-start",
        Justify::Center => "center",
        Justify::End => "flex-end",
        Justify::SpaceBetween => "space-between",
    };
    let wrap = if flex.wrap { "wrap" } else { "nowrap" };
    let gap = flex.gap;
    format!(
        "flex-flow: {direction} {wrap}; align-items: {align}; justify-content: {justify}; gap: {gap}px"
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
