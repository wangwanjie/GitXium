//! Text encodings: which ones can be chosen, and reading and writing text in them.
//!
//! Git does not record an encoding, so anything but Unicode is a guess until the user names one.

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};

use crate::{
    content,
    error::{GitError, Result},
};

/// Names of the encodings offered to choose from. "gb18030" covers GBK and GB2312.
pub const ENCODINGS: [&str; 9] = [
    "UTF-8",
    "UTF-16LE",
    "UTF-16BE",
    "gb18030",
    "Big5",
    "Shift_JIS",
    "EUC-JP",
    "EUC-KR",
    "windows-1252",
];

/// Finds an encoding by its name or by a common alias such as "gbk" or "sjis".
pub fn find(name: &str) -> Result<&'static Encoding> {
    let known = Encoding::for_label(name.trim().as_bytes());
    // "gbk" writes fewer characters than "gb18030" but reads the same
    let known = known.map(|encoding| {
        if encoding == encoding_rs::GBK {
            encoding_rs::GB18030
        } else {
            encoding
        }
    });
    known
        .filter(|encoding| ENCODINGS.contains(&encoding.name()))
        .ok_or_else(|| {
            GitError::invalid(format!("unknown text encoding: {name:?}"))
                .with_hint(format!("Use one of: {}.", ENCODINGS.join(", ")))
        })
}

/// Encodings of two bytes per character: Git takes such files for binary data.
pub(crate) fn is_wide(encoding: &'static Encoding) -> bool {
    encoding == UTF_16LE || encoding == UTF_16BE
}

pub(crate) struct Decoded {
    pub text: String,
    pub encoding: &'static Encoding,
    /// The text began with a byte order mark, which is not part of `text`.
    pub bom: bool,
}

/// Reads complete data, in the given encoding or in the most plausible one. `None` for binary data.
pub(crate) fn decode(data: &[u8], encoding: Option<&'static Encoding>) -> Option<Decoded> {
    let marked = Encoding::for_bom(data);
    let Some(encoding) = encoding else {
        let (text, name) = content::decode(data, false)?;
        return Some(Decoded {
            // A mark in front of UTF-8 is cut off there as well
            text,
            encoding: Encoding::for_label(name.as_bytes()).unwrap_or(UTF_8),
            bom: marked.is_some(),
        });
    };
    let mark = marked.filter(|(found, _)| *found == encoding);
    let body = &data[mark.map_or(0, |(_, length)| length)..];
    if !is_wide(encoding) && crate::diff::is_binary(body) {
        return None;
    }
    Some(Decoded {
        text: encoding.decode_without_bom_handling(body).0.into_owned(),
        encoding,
        bom: mark.is_some(),
    })
}

/// Writes text in an encoding; fails when it has characters the encoding lacks.
pub(crate) fn encode(text: &str, encoding: &'static Encoding, bom: bool) -> Result<Vec<u8>> {
    if is_wide(encoding) {
        let units = bom.then_some(0xfeff).into_iter().chain(text.encode_utf16());
        return Ok(if encoding == UTF_16LE {
            units.flat_map(u16::to_le_bytes).collect()
        } else {
            units.flat_map(u16::to_be_bytes).collect()
        });
    }
    let (body, _, replaced) = encoding.encode(text);
    if replaced {
        return Err(
            GitError::invalid(format!("the text has characters that {} lacks", encoding.name()))
                .with_hint("Remove these characters, or convert the file to UTF-8 first."),
        );
    }
    let mut data = if bom && encoding == UTF_8 {
        b"\xef\xbb\xbf".to_vec()
    } else {
        vec![]
    };
    data.extend_from_slice(&body);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_offered_encoding_writes_what_it_reads() {
        for (name, text) in [
            ("UTF-8", "中文 é 🙂\r\n"),
            ("utf-16le", "中文 é 🙂\n"),
            ("UTF-16BE", "中文 é 🙂\n"),
            ("gbk", "简体中文\n"),
            ("gb18030", "简体 é 🙂\n"),
            ("Big5", "繁體中文\n"),
            ("sjis", "日本語テスト\n"),
            ("EUC-JP", "日本語テスト\n"),
            ("EUC-KR", "한국어\n"),
            ("latin1", "déjà vu\n"),
        ] {
            let encoding = find(name).unwrap();
            for bom in [false, encoding == UTF_8 || is_wide(encoding)] {
                let data = encode(text, encoding, bom).unwrap();
                let read = decode(&data, Some(encoding)).unwrap();
                assert_eq!((read.text.as_str(), read.bom), (text, bom), "{name}");
            }
        }
        assert!(find("klingon").is_err());
        assert!(find("iso-2022-jp").is_err());
    }

    #[test]
    fn characters_an_encoding_lacks_are_refused() {
        assert!(encode("한국어", find("sjis").unwrap(), false).is_err());
        assert!(decode(b"a\0b", find("gbk").ok()).is_none());
        assert!(decode(b"a\0b", None).is_none());
    }
}
