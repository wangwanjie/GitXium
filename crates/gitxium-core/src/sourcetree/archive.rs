//! The files on macOS: object graphs written by `NSKeyedArchiver`. An archive is one flat list of objects, which refer
//! to each other by their position in it.

use std::{
    collections::HashSet,
    fmt,
    io::{Cursor, Read, Seek, SeekFrom},
};

use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, SeqAccess, Visitor},
};

use super::{MAX_DEPTH, MAX_NODES, MAX_TEXT, Node, RawAccount};

const MAGIC: &[u8] = b"bplist00";
/// Real archives share their keys and little else. A file may refer to one large object thousands of times, though,
/// and is read anew each time.
const MAX_READ: u64 = 64 << 20;
const MAX_OBJECTS: usize = 100_000;
/// Stands for nothing.
const NULL: &str = "$null";
/// The only fields that are kept. Those with tokens and secrets are not among them.
const FIELDS: [&str; 13] = [
    "$class",
    "$classname",
    "NS.objects",
    "NS.string",
    "NS.relative",
    "name",
    "path",
    "children",
    "isLeaf",
    "credential",
    "host",
    "baseURL",
    "username",
];

pub(super) fn bookmarks(bytes: &[u8]) -> Option<Vec<Node>> {
    let archive = Archive::parse(bytes)?;
    let mut seen = HashSet::new();
    archive.nodes(archive.root, &mut seen, 0)
}

pub(super) fn accounts(bytes: &[u8]) -> Option<Vec<RawAccount>> {
    let archive = Archive::parse(bytes)?;
    let accounts = archive.list(archive.root)?.iter().filter_map(|account| {
        let host = archive.follow(*account, "host");
        let credential = archive.follow(*account, "credential")?;
        let class = |object| archive.class(object).unwrap_or_default();
        Some(RawAccount {
            kind: format!("{} {}", class(*account), host.map(class).unwrap_or_default()),
            address: host.and_then(|host| archive.field(host, "baseURL")),
            login: archive.field(credential, "username")?,
        })
    });
    Some(accounts.take(MAX_NODES).collect())
}

/// Position of an object.
type Id = u64;

/// Not printable, because texts in it may be secrets.
pub(super) struct Archive {
    objects: Vec<Object>,
    root: Id,
}

enum Object {
    Text(String),
    Flag(bool),
    Fields(Vec<(&'static str, Value)>),
    Other,
}

enum Value {
    Reference(Id),
    Text(String),
    List(Vec<Id>),
    Other,
}

impl Archive {
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        // Other forms of property lists are never used for these files
        if !bytes.starts_with(MAGIC) {
            return None;
        }
        // What is wrong is not passed on, because messages quote the content
        plist::from_reader(Metered {
            inner: Cursor::new(bytes),
            left: MAX_READ,
        })
        .ok()
    }

    fn object(&self, id: Id) -> Option<&Object> {
        self.objects.get(usize::try_from(id).ok()?)
    }

    fn value(&self, id: Id, field: &str) -> Option<&Value> {
        let Object::Fields(fields) = self.object(id)? else {
            return None;
        };
        fields
            .iter()
            .find(|(name, _)| *name == field)
            .map(|(_, value)| value)
    }

    fn follow(&self, id: Id, field: &str) -> Option<Id> {
        match self.value(id, field)? {
            Value::Reference(id) => Some(*id),
            _ => None,
        }
    }

    fn list(&self, id: Id) -> Option<&[Id]> {
        match self.value(id, "NS.objects")? {
            Value::List(ids) => Some(ids),
            _ => None,
        }
    }

    fn class(&self, id: Id) -> Option<&str> {
        match self.value(self.follow(id, "$class")?, "$classname")? {
            Value::Text(name) => Some(name),
            _ => None,
        }
    }

    /// A text or an address, however it is wrapped.
    fn field(&self, id: Id, field: &str) -> Option<String> {
        let mut id = self.follow(id, field)?;
        for wrapping in ["NS.relative", "NS.string"] {
            id = self.follow(id, wrapping).unwrap_or(id);
        }
        if let Some(Value::Text(text)) = self.value(id, "NS.string") {
            return Some(text.clone());
        }
        match self.object(id)? {
            Object::Text(text) if text != NULL => Some(text.clone()),
            _ => None,
        }
    }

    /// The nodes of a list. Each counts where it is first met, which also ends cycles.
    fn nodes(&self, list: Id, seen: &mut HashSet<Id>, depth: usize) -> Option<Vec<Node>> {
        let mut nodes = Vec::new();
        for id in self.list(list)? {
            if seen.len() >= MAX_NODES {
                break;
            }
            if !matches!(self.object(*id), Some(Object::Fields(_))) || !seen.insert(*id) {
                continue;
            }
            let path = self.field(*id, "path");
            let leaf = self.follow(*id, "isLeaf").and_then(|flag| self.object(flag));
            let children = self.follow(*id, "children").filter(|_| depth + 1 < MAX_DEPTH);
            nodes.push(Node {
                name: self.field(*id, "name").unwrap_or_default(),
                // Without a path a repository cannot be found, and it is not a folder of the list either
                path: match leaf {
                    Some(Object::Flag(true)) => Some(path.unwrap_or_default()),
                    _ => path,
                },
                children: children
                    .and_then(|children| self.nodes(children, seen, depth + 1))
                    .unwrap_or_default(),
            });
        }
        Some(nodes)
    }
}

/// Ends reading after a number of bytes, however often the same ones are asked for.
struct Metered<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Metered<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        let left = self.left.checked_sub(count as u64);
        self.left = left.ok_or_else(|| std::io::Error::other("too much to read"))?;
        Ok(count)
    }
}

impl<R: Seek> Seek for Metered<R> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

// The types below fix how deep the content may be nested: a collection where none belongs is an error, so that reading
// cannot recurse any further.

impl<'de> Deserialize<'de> for Archive {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Parts;

        impl<'de> Visitor<'de> for Parts {
            type Value = Archive;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an archive")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Archive, A::Error> {
                let (mut objects, mut root) = (None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "$objects" => objects = Some(map.next_value::<Objects>()?.0),
                        "$top" => root = map.next_value::<Top>()?.0,
                        _ => {
                            map.next_value::<Value>()?;
                        }
                    }
                }
                match (objects, root) {
                    (Some(objects), Some(root)) => Ok(Archive { objects, root }),
                    _ => Err(A::Error::custom("not an archive")),
                }
            }
        }

        deserializer.deserialize_map(Parts)
    }
}

struct Top(Option<Id>);

impl<'de> Deserialize<'de> for Top {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Root;

        impl<'de> Visitor<'de> for Root {
            type Value = Top;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("the root of an archive")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Top, A::Error> {
                let mut root = None;
                while let Some(key) = map.next_key::<String>()? {
                    let value = map.next_value::<Value>()?;
                    if let ("root", Value::Reference(id)) = (key.as_str(), value) {
                        root = Some(id);
                    }
                }
                Ok(Top(root))
            }
        }

        deserializer.deserialize_map(Root)
    }
}

struct Objects(Vec<Object>);

impl<'de> Deserialize<'de> for Objects {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct List;

        impl<'de> Visitor<'de> for List {
            type Value = Objects;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("the objects of an archive")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Objects, A::Error> {
                let mut objects = Vec::new();
                while let Some(object) = seq.next_element()? {
                    if objects.len() >= MAX_OBJECTS {
                        return Err(A::Error::custom("too many objects"));
                    }
                    objects.push(object);
                }
                Ok(Objects(objects))
            }
        }

        deserializer.deserialize_seq(List)
    }
}

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Any;

        impl<'de> Visitor<'de> for Any {
            type Value = Object;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Object, A::Error> {
                let mut fields: Vec<(&'static str, Value)> = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    let value = map.next_value::<Value>()?;
                    let known = FIELDS.into_iter().find(|field| *field == key);
                    if let Some(field) = known.filter(|field| fields.iter().all(|(name, _)| name != field)) {
                        fields.push((field, value));
                    }
                }
                Ok(Object::Fields(fields))
            }

            fn visit_str<E>(self, text: &str) -> Result<Object, E> {
                Ok(if text.len() <= MAX_TEXT {
                    Object::Text(text.to_owned())
                } else {
                    Object::Other
                })
            }

            fn visit_bool<E>(self, flag: bool) -> Result<Object, E> {
                Ok(Object::Flag(flag))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Object, E> {
                Ok(Object::Other)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Object, E> {
                Ok(Object::Other)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Object, E> {
                Ok(Object::Other)
            }

            fn visit_bytes<E>(self, _: &[u8]) -> Result<Object, E> {
                Ok(Object::Other)
            }
        }

        deserializer.deserialize_any(Any)
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Any;

        impl<'de> Visitor<'de> for Any {
            type Value = Value;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a value")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                let mut ids = Vec::new();
                while let Some(element) = seq.next_element::<Element>()? {
                    ids.extend(element.0);
                }
                Ok(Value::List(ids))
            }

            fn visit_u64<E>(self, id: u64) -> Result<Value, E> {
                Ok(Value::Reference(id))
            }

            fn visit_str<E>(self, text: &str) -> Result<Value, E> {
                Ok(if text.len() <= MAX_TEXT {
                    Value::Text(text.to_owned())
                } else {
                    Value::Other
                })
            }

            fn visit_bool<E>(self, _: bool) -> Result<Value, E> {
                Ok(Value::Other)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Value, E> {
                Ok(Value::Other)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Value, E> {
                Ok(Value::Other)
            }

            fn visit_bytes<E>(self, _: &[u8]) -> Result<Value, E> {
                Ok(Value::Other)
            }
        }

        deserializer.deserialize_any(Any)
    }
}

/// Something in a list, of which only references count.
struct Element(Option<Id>);

impl<'de> Deserialize<'de> for Element {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Any;

        impl Visitor<'_> for Any {
            type Value = Element;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a reference")
            }

            fn visit_u64<E>(self, id: u64) -> Result<Element, E> {
                Ok(Element(Some(id)))
            }

            fn visit_str<E>(self, _: &str) -> Result<Element, E> {
                Ok(Element(None))
            }
        }

        deserializer.deserialize_any(Any)
    }
}
