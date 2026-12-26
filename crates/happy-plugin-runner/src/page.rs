use std::collections::BTreeSet;

use base64::{Engine, prelude::BASE64_STANDARD};
use happy_plugin::ui::Node;

use crate::Manifest;
use crate::bundle::png_size;

const MAX_DEPTH: usize = 8;
const MAX_NODES: usize = 200;
const MAX_TEXT: usize = 10_000;
const MAX_LABEL: usize = 200;
const MAX_ACTION: usize = 1000;
const MAX_GAP: u32 = 64;

const PNG: &str = "data:image/png;base64,";

/// Checks that an app can show `ui` without surprises.
pub(crate) fn check(manifest: &Manifest, ui: &Node) -> Result<(), String> {
    let mut seen = Seen {
        manifest,
        nodes: 0,
        inputs: BTreeSet::new(),
    };
    seen.check(ui, 1)
}

struct Seen<'a> {
    manifest: &'a Manifest,
    nodes: usize,
    inputs: BTreeSet<&'a str>,
}

impl<'a> Seen<'a> {
    fn check(&mut self, node: &'a Node, depth: usize) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > MAX_NODES || depth > MAX_DEPTH {
            return Err(format!(
                "it has more than {MAX_NODES} parts, or more than {MAX_DEPTH} inside each other"
            ));
        }
        match node {
            Node::Flex(flex) => {
                if flex.gap > MAX_GAP {
                    return Err(format!("a gap is over {MAX_GAP}"));
                }
                for child in &flex.children {
                    self.check(child, depth + 1)?;
                }
            }
            Node::Text(text) => at_most("a text", &text.text, MAX_TEXT)?,
            Node::Image(image) => {
                at_most("an image's alt", &image.alt, MAX_LABEL)?;
                let known = match image.src.strip_prefix(PNG) {
                    Some(data) => BASE64_STANDARD
                        .decode(data)
                        .is_ok_and(|png| png_size(&png).is_some()),
                    None => self.manifest.images().any(|path| *path == image.src),
                };
                if !known {
                    return Err("an image is neither in the manifest nor a PNG".into());
                }
            }
            Node::Button(button) => {
                label(&button.label)?;
                at_most("an action", &button.action, MAX_ACTION)?;
            }
            Node::Input(input) => {
                let name = &input.name;
                let plain = (1..=64).contains(&name.len())
                    && name.starts_with(|c: char| c.is_ascii_lowercase())
                    && (name.bytes())
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
                if !plain {
                    return Err(format!("`{name}` is no name for an input"));
                }
                if !self.inputs.insert(name) {
                    return Err(format!("input `{name}` is there twice"));
                }
                label(&input.label)?;
                at_most("a value", &input.value, MAX_TEXT)?;
                at_most("a placeholder", &input.placeholder, MAX_LABEL)?;
                if input.secret && !input.value.is_empty() {
                    return Err(format!("input `{name}` is secret and has a value"));
                }
            }
        }
        Ok(())
    }
}

fn label(label: &str) -> Result<(), String> {
    if label.trim().is_empty() {
        return Err("a label is empty".into());
    }
    at_most("a label", label, MAX_LABEL)
}

fn at_most(what: &str, value: &str, max: usize) -> Result<(), String> {
    if value.len() > max {
        return Err(format!("{what} is over {max} bytes"));
    }
    Ok(())
}
