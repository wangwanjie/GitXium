//! Reading our own files when another version wrote them. One value this version does not know, such as a column that
//! came later, must not cost the user everything else in the file.

use std::path::Path;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// Reads a file that was written by `serde_json`. What cannot be read is left out, and the file is kept aside as
/// `aside` before anything overwrites it. `None` when nothing in it can be read.
pub fn read<T: DeserializeOwned>(bytes: &[u8], path: &Path, aside: &str) -> Option<T> {
    if let Ok(whole) = serde_json::from_slice(bytes) {
        return Some(whole);
    }
    let aside = path.with_file_name(aside);
    let rest = salvage(bytes);
    // Without a copy the next change would overwrite the only one. The user can still work if that fails.
    let _ = if rest.is_some() {
        std::fs::copy(path, aside).map(drop)
    } else {
        std::fs::rename(path, aside)
    };
    rest
}

/// What can be read of a file with values unknown to this version.
pub fn salvage<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    if !value.is_object() {
        return None;
    }
    let value = readable(value, &|value| T::deserialize(value).is_ok())?;
    T::deserialize(value).ok()
}

/// Leaves out the smallest parts that do not fit. `None` when the value cannot do without them.
fn readable(value: Value, fits: &dyn Fn(&Value) -> bool) -> Option<Value> {
    if fits(&value) {
        return Some(value);
    }
    match value {
        Value::Object(fields) if fits(&Value::Object(Map::new())) => {
            let kept = fields.into_iter().filter_map(|(name, value)| {
                // Each field on its own, as the others may not fit either
                let alone = |value: &Value| {
                    let field = Map::from_iter([(name.clone(), value.clone())]);
                    fits(&Value::Object(field))
                };
                let value = readable(value, &alone)?;
                Some((name, value))
            });
            Some(Value::Object(kept.collect()))
        }
        Value::Array(items) if fits(&Value::Array(Vec::new())) => {
            let alone = |item: &Value| fits(&Value::Array(vec![item.clone()]));
            let kept = items.into_iter().filter_map(|item| readable(item, &alone));
            Some(Value::Array(kept.collect()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Kind {
        Known,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct Strict {
        kind: Kind,
        width: f32,
    }

    #[derive(Debug, Default, PartialEq, Deserialize)]
    #[serde(default)]
    struct File {
        name: String,
        width: f32,
        kind: Option<Kind>,
        strict: Vec<Strict>,
        inner: Option<Box<File>>,
    }

    #[test]
    fn only_unknown_parts_are_left_out() {
        let text = r#"{
            "name": "kept", "width": null, "kind": "later", "unheard_of": 1,
            "strict": [{"kind": "later", "width": 1}, {"kind": "known", "width": 2}],
            "inner": {"name": "kept too", "kind": {"later": 1}}
        }"#;
        let read: File = salvage(text.as_bytes()).expect("salvage");
        let inner = File {
            name: "kept too".into(),
            ..File::default()
        };
        let expected = File {
            name: "kept".into(),
            strict: vec![Strict {
                kind: Kind::Known,
                width: 2.,
            }],
            inner: Some(Box::new(inner)),
            ..File::default()
        };
        assert_eq!(read, expected);
    }

    #[test]
    fn what_is_no_object_cannot_be_salvaged() {
        for text in ["", "{ nope", "[]", "null", "3"] {
            assert_eq!(salvage::<File>(text.as_bytes()), None, "{text}");
        }
    }
}
