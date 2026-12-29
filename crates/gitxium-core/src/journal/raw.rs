//! Byte strings for paths and file contents, which are not always valid UTF-8.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Serialized as text when possible, otherwise as a byte array, so nothing is ever lost.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Raw(pub Vec<u8>);

impl Raw {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }

    /// The path below `root`.
    pub fn under(&self, root: &Path) -> PathBuf {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            root.join(std::ffi::OsStr::from_bytes(&self.0))
        }
        #[cfg(not(unix))]
        {
            root.join(self.text())
        }
    }
}

impl From<&[u8]> for Raw {
    fn from(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }
}

impl From<&str> for Raw {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl Serialize for Raw {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match std::str::from_utf8(&self.0) {
            Ok(text) => serializer.serialize_str(text),
            Err(_) => self.0.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Raw {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Form {
            Text(String),
            Bytes(Vec<u8>),
        }
        Ok(Self(match Form::deserialize(deserializer)? {
            Form::Text(text) => text.into_bytes(),
            Form::Bytes(bytes) => bytes,
        }))
    }
}

/// Maps keyed by `Raw` are stored as pairs, because JSON object keys must be text.
pub(crate) mod pairs {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Raw;

    pub fn serialize<S: Serializer, V: Serialize>(
        map: &BTreeMap<Raw, V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(map.iter())
    }

    pub fn deserialize<'de, D: Deserializer<'de>, V: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<Raw, V>, D::Error> {
        Ok(Vec::<(Raw, V)>::deserialize(deserializer)?.into_iter().collect())
    }
}

/// Finds what stands where the folder of a file belongs: a link or another file. For Git such a file is gone, while the
/// disk happily follows a link and shows whatever is behind it. Reading there finds the wrong file, writing or deleting
/// there hits one that belongs to somebody else, and most Git commands refuse the path as "beyond a symbolic link".
pub(crate) struct Blockers<'a> {
    root: &'a Path,
    /// What is known about each folder, since many files share one.
    folders: HashMap<Vec<u8>, Option<Raw>>,
}

impl<'a> Blockers<'a> {
    pub fn new(root: &'a Path) -> Self {
        Self {
            root,
            folders: HashMap::new(),
        }
    }

    /// The topmost link or file among the parent folders.
    pub fn of(&mut self, path: &Raw) -> Option<Raw> {
        // A slash at the end marks a repository
        let name = path.0.strip_suffix(b"/").unwrap_or(&path.0);
        let folder = &name[..name.iter().rposition(|byte| *byte == b'/')?];
        if let Some(known) = self.folders.get(folder) {
            return known.clone();
        }
        let folder = Raw::from(folder);
        let found = self.of(&folder).or_else(|| {
            let entry = fs::symlink_metadata(folder.under(self.root)).ok()?;
            (!entry.is_dir()).then(|| folder.clone())
        });
        self.folders.insert(folder.0, found.clone());
        found
    }
}

/// `Blockers::of` for a single path.
pub(crate) fn blocker(root: &Path, path: &Raw) -> Option<Raw> {
    Blockers::new(root).of(path)
}

/// Joins paths for `-z --stdin` style input.
pub(crate) fn nul_joined<'a>(paths: impl IntoIterator<Item = &'a Raw>) -> Vec<u8> {
    let mut data = vec![];
    for path in paths {
        data.extend_from_slice(&path.0);
        data.push(0);
    }
    data
}

/// Splits NUL-terminated output.
pub(crate) fn nul_split(data: &[u8]) -> impl Iterator<Item = Raw> + '_ {
    data.split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(Raw::from)
}
