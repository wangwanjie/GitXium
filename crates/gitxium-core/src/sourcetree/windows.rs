//! The files on Windows: bookmarks written by the XML serializer of .NET, and accounts as JSON.

use quick_xml::{Reader, escape::resolve_predefined_entity, events::Event};
use serde::Deserialize;

use super::{MAX_DEPTH, MAX_NODES, MAX_TEXT, Node, RawAccount};

const ROOT: &str = "ArrayOfTreeViewNode";
/// Elements within elements: each level of the list is two of them.
const MAX_ELEMENTS: usize = 2 * MAX_DEPTH + 8;

/// An element that has begun and not ended.
enum Open {
    Node(Node),
    Name(String),
    Path(String),
    Other,
}

pub(super) fn bookmarks(bytes: &[u8]) -> Option<Vec<Node>> {
    let mut reader = Reader::from_str(text(bytes)?);
    // `<Path />` is the same as an empty one
    reader.config_mut().expand_empty_elements = true;
    let mut open: Vec<Open> = Vec::new();
    let mut nodes = Vec::new();
    let mut count = 0;
    let mut is_list = false;
    loop {
        match reader.read_event().ok()? {
            Event::Start(element) => {
                let name = element.local_name();
                if open.is_empty() {
                    is_list = !is_list && name.as_ref() == ROOT;
                    if !is_list {
                        return None;
                    }
                }
                if open.len() >= MAX_ELEMENTS {
                    return None;
                }
                let in_node = matches!(open.last(), Some(Open::Node(_)));
                open.push(match name.as_ref() {
                    "TreeViewNode" => {
                        count += 1;
                        if count > MAX_NODES {
                            return None;
                        }
                        Open::Node(Node::default())
                    }
                    "Name" if in_node => Open::Name(String::new()),
                    "Path" if in_node => Open::Path(String::new()),
                    _ => Open::Other,
                });
            }
            Event::End(_) => match open.pop()? {
                Open::Node(node) => {
                    let parent = open.iter_mut().rev().find_map(|open| match open {
                        Open::Node(node) => Some(node),
                        _ => None,
                    });
                    match parent {
                        Some(parent) => parent.children.push(node),
                        None => nodes.push(node),
                    }
                }
                Open::Name(text) => {
                    if let Some(Open::Node(node)) = open.last_mut() {
                        node.name = text;
                    }
                }
                Open::Path(text) => {
                    if let Some(Open::Node(node)) = open.last_mut() {
                        node.path = Some(text);
                    }
                }
                Open::Other => {}
            },
            Event::Text(text) => add(&mut open, &text)?,
            Event::CData(text) => add(&mut open, &text)?,
            Event::GeneralRef(reference) => match reference.resolve_char_ref().ok()? {
                Some(character) => add(&mut open, character.encode_utf8(&mut [0; 4]))?,
                None => add(&mut open, resolve_predefined_entity(&reference)?)?,
            },
            // Only used to define entities, which these files do not need
            Event::DocType(_) => return None,
            Event::Eof => return (is_list && open.is_empty()).then_some(nodes),
            _ => {}
        }
    }
}

/// Programs on Windows often begin a file with a mark that is not part of its content.
fn text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(text))
}

fn add(open: &mut [Open], more: &str) -> Option<()> {
    if let Some(Open::Name(text) | Open::Path(text)) = open.last_mut() {
        text.push_str(more);
        if text.len() > MAX_TEXT {
            return None;
        }
    }
    Some(())
}

/// Whatever else is stored with an account is skipped without being kept.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Entry {
    host_instance: Option<HostInstance>,
    credentials: Option<Credentials>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HostInstance {
    host: Option<Host>,
    base_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Host {
    id: Option<String>,
    #[serde(rename = "$type")]
    class: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Credentials {
    username: Option<String>,
}

pub(super) fn accounts(bytes: &[u8]) -> Option<Vec<RawAccount>> {
    let entries: Vec<Entry> = serde_json::from_str(text(bytes)?).ok()?;
    let accounts = entries.into_iter().filter_map(|entry| {
        let instance = entry.host_instance?;
        let host = instance.host;
        let kind = host.map_or_else(String::new, |host| {
            format!(
                "{} {}",
                host.id.unwrap_or_default(),
                host.class.unwrap_or_default()
            )
        });
        Some(RawAccount {
            kind,
            address: instance.base_url,
            login: entry.credentials?.username?,
        })
    });
    Some(accounts.take(MAX_NODES).collect())
}
