//! HTTPS requests to where the manifest's `network` allows. Bodies are UTF-8 text, and redirects are
//! returned, not followed.

use serde::{Serialize, de::DeserializeOwned};

use crate::protocol::{FetchRequest, FetchResponse, Operation};
use crate::{Error, Result, rt};

#[must_use = "a request does nothing until `send`"]
pub struct Request(FetchRequest);

pub fn get(url: impl Into<String>) -> Request {
    request("GET", url)
}

pub fn post(url: impl Into<String>) -> Request {
    request("POST", url)
}

pub fn request(method: impl Into<String>, url: impl Into<String>) -> Request {
    Request(FetchRequest {
        method: method.into(),
        url: url.into(),
        headers: Vec::new(),
        body: None,
    })
}

impl Request {
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.0.headers.push((name.into(), value.into()));
        self
    }

    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.0.body = Some(body.into());
        self
    }

    pub fn json(self, body: &impl Serialize) -> Result<Self> {
        let body = serde_json::to_string(body)?;
        Ok(self.header("content-type", "application/json").body(body))
    }

    /// Any status is a response, `404` and `500` included.
    pub async fn send(self) -> Result<Response> {
        rt::host(Operation::Fetch(self.0)).await.map(Response)
    }
}

#[derive(Debug)]
pub struct Response(FetchResponse);

impl Response {
    pub fn status(&self) -> u16 {
        self.0.status
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let found = |(n, _): &&(String, String)| n.eq_ignore_ascii_case(name);
        self.0.headers.iter().find(found).map(|(_, v)| v.as_str())
    }

    pub fn text(&self) -> &str {
        &self.0.body
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_str(&self.0.body)?)
    }

    /// An error unless the status is 2xx.
    pub fn ok(self) -> Result<Self> {
        match self.0.status {
            200..=299 => Ok(self),
            status => Err(Error::new(format!("The server answered {status}."))),
        }
    }
}
