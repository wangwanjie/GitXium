//! A ZIP file of a few short texts. They are stored as they are: it is small either way, and nothing else is needed.

/// Names and contents. Every system can open the result.
pub fn zip<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut directory = Vec::new();
    let mut count: u16 = 0;
    for (name, content) in files {
        let offset = out.len() as u32;
        let mut shared = Vec::new();
        // Needs version 2.0; names are UTF-8; stored
        for value in [20u16, 0x0800, 0] {
            shared.extend(value.to_le_bytes());
        }
        // No time, which is midnight, and the first day there is, as zero is not a date
        shared.extend(0u16.to_le_bytes());
        shared.extend(0x0021u16.to_le_bytes());
        shared.extend(crc32fast::hash(content).to_le_bytes());
        shared.extend((content.len() as u32).to_le_bytes());
        shared.extend((content.len() as u32).to_le_bytes());
        shared.extend((name.len() as u16).to_le_bytes());
        // No further fields
        shared.extend(0u16.to_le_bytes());

        out.extend(b"PK\x03\x04");
        out.extend(&shared);
        out.extend(name.as_bytes());
        out.extend(content);

        directory.extend(b"PK\x01\x02");
        directory.extend(20u16.to_le_bytes());
        directory.extend(&shared);
        // No comment, first disk, no attributes
        directory.extend([0; 10]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
        count += 1;
    }
    let start = out.len() as u32;
    out.extend(&directory);
    out.extend(b"PK\x05\x06");
    out.extend([0; 4]);
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0; 2]);
    out
}

// Windows has no `unzip` to read it with
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Read back by somebody else's program.
    #[test]
    fn other_programs_can_read_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.zip");
        let files: [(&str, &[u8]); 3] = [
            ("one.txt", b"first\n"),
            ("empty.txt", b""),
            ("b/zwei.txt", "中文".as_bytes()),
        ];
        std::fs::write(&path, zip(files)).unwrap();
        let run = |arguments: &[&str]| {
            std::process::Command::new("unzip")
                .args(arguments)
                .arg(&path)
                .output()
        };
        let Ok(tested) = run(&["-t"]) else {
            // Not installed everywhere
            return;
        };
        assert!(
            tested.status.success(),
            "{}",
            String::from_utf8_lossy(&tested.stdout)
        );
        let all = run(&["-p"]).unwrap();
        assert_eq!(String::from_utf8_lossy(&all.stdout), "first\n中文");
    }
}
