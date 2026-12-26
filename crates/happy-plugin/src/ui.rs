//! What an instance shows people: text, images, buttons and inputs, laid out as a flexbox.
//!
//! The plugin's `ui` function gets a [`UiEvent`] and answers with the whole [`Page`] to show next.
//! What is on it follows from what the plugin keeps, in [`storage`](crate::storage) and
//! [`managed`](crate::managed) secrets: the app keeps nothing for it.
//!
//! ```
//! use happy_plugin::{Result, storage, ui::*};
//!
//! async fn ui(event: UiEvent) -> Result<Page> {
//!     if let UiEvent::Press(press) = event {
//!         storage::set("city", press.input("city")).await?;
//!     }
//!     let city: Option<String> = storage::get("city").await?;
//!     let ready = city.is_some();
//!     let page = column()
//!         .child(text("Which city?"))
//!         .child(input("city", "City").value(city.unwrap_or_default()))
//!         .child(button("Save", "save"));
//!     Ok(Page::new(page).ready(ready))
//! }
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What happened on the page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiEvent {
    /// Somebody opened it. This may happen at any time and any number of times, so change nothing.
    Open,
    Press(Press),
    /// Somebody is back from where [`Page::redirect`] sent them, with these query parameters.
    Returned(BTreeMap<String, String>),
}

/// Somebody pressed a button.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Press {
    /// The button's.
    pub action: String,
    /// What is in each of the page's inputs, by name.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
}

impl Press {
    /// What is in an input, without the spaces around it. Empty if there is no such input.
    pub fn input(&self, name: &str) -> &str {
        self.inputs.get(name).map_or("", |v| v.trim())
    }
}

/// What to show now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub ui: Node,
    /// See [`Page::ready`].
    #[serde(default)]
    pub ready: bool,
    /// See [`Page::redirect`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
}

impl Page {
    pub fn new(ui: impl Into<Node>) -> Self {
        Self {
            ui: ui.into(),
            ready: false,
            redirect: None,
        }
    }

    /// Whether the instance's tools can be used now. Not until this says so.
    pub fn ready(mut self, ready: bool) -> Self {
        self.ready = ready;
        self
    }

    /// Sends the person's browser to `url`, such as a sign-in page, on a domain the manifest's
    /// `network` allows. When it comes back, `ui` gets [`UiEvent::Returned`]. The host adds the
    /// parameters `redirect_uri` and `state`, and checks `state`.
    pub fn redirect(mut self, url: impl Into<String>) -> Self {
        self.redirect = Some(url.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Node {
    Flex(Flex),
    Text(Text),
    Image(Image),
    Button(Button),
    Input(Input),
}

/// Lays its children out in a row or a column, as a CSS flexbox does.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flex {
    #[serde(default)]
    pub direction: Direction,
    /// Between children, in points. At most 64.
    #[serde(default)]
    pub gap: u32,
    #[serde(default)]
    pub align: Align,
    #[serde(default)]
    pub justify: Justify,
    #[serde(default)]
    pub wrap: bool,
    pub children: Vec<Node>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[default]
    Column,
    Row,
}

/// Across the direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Stretch,
    Start,
    Center,
    End,
}

/// Along the direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
}

/// Shown as it is: no markup, and its line breaks stay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    pub text: String,
}

/// Shown as it is, in its own size, or smaller where it does not fit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// The path of one of the manifest's images, or a PNG as `data:image/png;base64,…`.
    pub src: String,
    /// What it shows, for those who cannot see it.
    pub alt: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Button {
    pub label: String,
    /// What the plugin gets when it is pressed.
    pub action: String,
}

/// One line of text to fill in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// A lowercase letter, then lowercase letters, digits and underscores. One of its kind.
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub secret: bool,
}

pub fn column() -> Flex {
    Flex {
        gap: 12,
        ..Flex::default()
    }
}

pub fn row() -> Flex {
    Flex {
        direction: Direction::Row,
        align: Align::Center,
        ..column()
    }
}

pub fn text(text: impl Into<String>) -> Text {
    Text { text: text.into() }
}

pub fn image(src: impl Into<String>, alt: impl Into<String>) -> Image {
    Image {
        src: src.into(),
        alt: alt.into(),
    }
}

/// A button that gives the plugin `action`, with all the page's inputs.
pub fn button(label: impl Into<String>, action: impl Into<String>) -> Button {
    Button {
        label: label.into(),
        action: action.into(),
    }
}

pub fn input(name: impl Into<String>, label: impl Into<String>) -> Input {
    Input {
        name: name.into(),
        label: label.into(),
        value: String::new(),
        placeholder: String::new(),
        secret: false,
    }
}

impl Flex {
    pub fn child(mut self, child: impl Into<Node>) -> Self {
        self.children.push(child.into());
        self
    }

    pub fn children(mut self, children: impl IntoIterator<Item = impl Into<Node>>) -> Self {
        self.children.extend(children.into_iter().map(Into::into));
        self
    }

    pub fn gap(mut self, points: u32) -> Self {
        self.gap = points;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    pub fn justify(mut self, justify: Justify) -> Self {
        self.justify = justify;
        self
    }

    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
}

impl Input {
    /// What is in it at first.
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// For a password or a key: hides what is typed, and has no `value`. Keep what you get as a
    /// [`managed`](crate::managed) secret, and show only that there is one.
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }
}

macro_rules! nodes {
    ($($node:ident)+) => {
        $(impl From<$node> for Node {
            fn from(node: $node) -> Self {
                Self::$node(node)
            }
        })+
    };
}

nodes! { Flex Text Image Button Input }
