use plist::{Dictionary, Uid, Value};

use super::*;
use crate::testing::TestRepo;

/// Builds archives as `NSKeyedArchiver` does. All names in here are made up.
struct Builder(Vec<Value>);

impl Builder {
    fn new() -> Self {
        Self(vec![Value::String("$null".into())])
    }

    fn add(&mut self, value: impl Into<Value>) -> Value {
        self.0.push(value.into());
        Value::Uid(Uid::new(self.0.len() as u64 - 1))
    }

    fn object(&mut self, class: &str, fields: Vec<(&str, Value)>) -> Value {
        let mut names = Dictionary::new();
        names.insert("$classname".into(), class.into());
        names.insert(
            "$classes".into(),
            Value::Array(vec![class.into(), "NSObject".into()]),
        );
        let class = self.add(names);
        let mut object = Dictionary::new();
        object.insert("$class".into(), class);
        for (name, value) in fields {
            object.insert(name.into(), value);
        }
        self.add(object)
    }

    fn list(&mut self, items: Vec<Value>) -> Value {
        self.object("NSMutableArray", vec![("NS.objects", Value::Array(items))])
    }

    fn node(&mut self, name: &str, path: Option<&Path>, children: Vec<Value>) -> Value {
        let name = self.add(name);
        let leaf = self.add(path.is_some());
        let path = match path {
            Some(path) => self.add(path.to_str().unwrap()),
            None => null(),
        };
        let children = self.list(children);
        self.object(
            "STBrowserNode",
            vec![
                ("name", name),
                ("path", path),
                ("isLeaf", leaf),
                ("children", children),
                ("parent", null()),
            ],
        )
    }

    fn account(&mut self, class: &str, host: &str, address: &str, login: &str) -> Value {
        let relative = self.add(address);
        let url = self.object("NSURL", vec![("NS.base", null()), ("NS.relative", relative)]);
        let host = self.object(host, vec![("baseURL", url)]);
        let (login, token) = (self.add(login), self.add("SECRET-TOKEN"));
        let credential = self.object("STCredential", vec![("username", login), ("authToken", token)]);
        let (secret, picture) = (self.add("SECRET-CLIENT"), self.add(Value::Data(vec![7; 64])));
        self.object(
            class,
            vec![
                ("host", host),
                ("credential", credential),
                ("clientSecret", secret),
                ("avatarImage", picture),
                ("hostType", Value::Integer(3.into())),
            ],
        )
    }

    fn write(self, root: Value) -> Vec<u8> {
        write(self.0, root)
    }
}

fn null() -> Value {
    Value::Uid(Uid::new(0))
}

fn write(objects: Vec<Value>, root: Value) -> Vec<u8> {
    let mut top = Dictionary::new();
    top.insert("root".into(), root);
    let mut archive = Dictionary::new();
    archive.insert("$version".into(), Value::Integer(100_000.into()));
    archive.insert("$archiver".into(), "NSKeyedArchiver".into());
    archive.insert("$top".into(), Value::Dictionary(top));
    archive.insert("$objects".into(), Value::Array(objects));
    let mut bytes = Vec::new();
    plist::to_writer_binary(&mut bytes, &Value::Dictionary(archive)).unwrap();
    bytes
}

fn folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    folder
}

fn read_files(files: &[(&str, &[u8])]) -> Result<Found> {
    read(folder(files).path(), &Cancel::new())
}

fn listed(nodes: Vec<Node>) -> Vec<(String, String, Option<String>)> {
    flatten(nodes)
        .into_iter()
        .map(|one| (one.name, one.path.display().to_string(), one.group))
        .collect()
}

#[test]
fn bookmarks_keep_their_order_names_and_folders() {
    let (app, tool) = (TestRepo::new(), TestRepo::new());
    let plain = tempfile::tempdir().unwrap();
    let real = |path: &Path| dunce::canonicalize(path).unwrap();
    let folder_name = tool.path().file_name().unwrap().to_str().unwrap();
    let gone = plain.path().join("gone");
    let mut archive = Builder::new();
    let inner = [
        archive.node("My app", Some(app.path()), vec![]),
        archive.node("gone", Some(&gone), vec![]),
    ];
    let inner = archive.node(" Deep\nfolder ", None, inner.to_vec());
    let outer = archive.node("Outer", None, vec![inner]);
    let nodes = vec![
        outer,
        archive.node(folder_name, Some(tool.path()), vec![]),
        archive.node("Again", Some(app.path()), vec![]),
        archive.node("Plain", Some(plain.path()), vec![]),
        archive.node("Relative", Some(Path::new("relative")), vec![]),
        archive.node("Empty", None, vec![]),
    ];
    let root = archive.list(nodes);
    let found = read_files(&[("browser.plist", &archive.write(root))]).unwrap();
    let group = Some("Outer / Deep folder".to_owned());
    let bookmark = |path: PathBuf, alias: Option<&str>, group: &Option<String>, state| Bookmark {
        path,
        alias: alias.map(str::to_owned),
        group: group.clone(),
        state,
    };
    assert_eq!(
        found.bookmarks,
        [
            bookmark(real(app.path()), Some("My app"), &group, BookmarkState::Ready),
            bookmark(gone, None, &group, BookmarkState::Missing),
            bookmark(real(tool.path()), None, &None, BookmarkState::Ready),
            bookmark(real(plain.path()), Some("Plain"), &None, BookmarkState::NotGit),
            bookmark("relative".into(), Some("Relative"), &None, BookmarkState::Missing),
        ]
    );
    assert_eq!(found.repeated, 1);
    assert!(found.accounts.is_empty() && found.unreadable.is_empty());
}

#[test]
fn accounts_are_read_without_their_secrets() {
    let mut archive = Builder::new();
    let list = vec![
        archive.account("STGitHubAccount", "STGitHubHost", "https://api.github.com", "ann"),
        archive.account(
            "STGitLabCEAccount",
            "STGitLabCEHost",
            "https://git.example.com/",
            "ben",
        ),
        archive.account(
            "STGitLabCEAccount",
            "STGitLabCEHost",
            "http://plain.example.com",
            "ben",
        ),
        archive.account("STBitbucketCloudAccount", "STBitbucketCloudHost", "", "cleo"),
        archive.account(
            "STAtlassianAccount",
            "STHost",
            "https://me:pw@id.example.com",
            "dan",
        ),
        archive.account("STGitHubEnterpriseAccount", "STGitHubEnterpriseHost", "", "eve"),
        archive.account("STGitHubAccount", "STGitHubHost", "https://github.com/", "ann"),
    ];
    let root = archive.list(list);
    let found = read_files(&[("hostingservices_new.plist", &archive.write(root))]).unwrap();
    let account = |login: &str, address: &str, support| FoundAccount {
        login: login.into(),
        address: address.into(),
        support,
    };
    let ready = |platform, base: &str| Support::Ready {
        platform,
        base: base.into(),
    };
    assert_eq!(
        found.accounts,
        [
            account(
                "ann",
                "https://github.com",
                ready(Platform::GitHub, "https://github.com")
            ),
            account(
                "ben",
                "https://git.example.com/",
                ready(Platform::GitLab, "https://git.example.com")
            ),
            account(
                "ben",
                "http://plain.example.com",
                Support::BadAddress(Platform::GitLab)
            ),
            account(
                "cleo",
                "https://bitbucket.org",
                Support::WebOnly(Platform::Bitbucket)
            ),
            account("dan", "https://***@id.example.com", Support::UnknownPlatform),
            account("eve", "", Support::BadAddress(Platform::GitHub)),
        ]
    );
    assert!(!format!("{found:?}").contains("SECRET"));
}

#[test]
fn files_of_windows_are_read_as_well() {
    let bookmarks = br#"<?xml version="1.0" encoding="utf-8"?>
<ArrayOfTreeViewNode xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <TreeViewNode xsi:type="BookmarkFolderNode">
    <Level>0</Level><IsLeaf>false</IsLeaf>
    <Name>R&amp;D &#x2013; tools</Name>
    <Children>
      <TreeViewNode xsi:type="BookmarkNode">
        <Name>One</Name><Children />
        <Path>C:\work\one</Path><RepoType>Git</RepoType>
      </TreeViewNode>
      <TreeViewNode xsi:type="BookmarkFolderNode">
        <Name>Inner</Name>
        <Children>
          <TreeViewNode xsi:type="BookmarkNode"><Path>C:\work\two</Path><Name>Two</Name></TreeViewNode>
        </Children>
      </TreeViewNode>
    </Children>
  </TreeViewNode>
  <TreeViewNode xsi:type="BookmarkNode"><Name>Three</Name><Path><![CDATA[C:\three]]></Path></TreeViewNode>
  <TreeViewNode xsi:type="BookmarkNode"><Name>Nowhere</Name><Path /></TreeViewNode>
</ArrayOfTreeViewNode>"#;
    let one = |name: &str, path: &str, group: Option<&str>| {
        (name.to_owned(), path.to_owned(), group.map(str::to_owned))
    };
    assert_eq!(
        listed(windows::bookmarks(bookmarks).unwrap()),
        [
            one("One", r"C:\work\one", Some("R&D – tools")),
            one("Two", r"C:\work\two", Some("R&D – tools / Inner")),
            one("Three", r"C:\three", None),
        ]
    );
    let accounts = "\u{feff}".to_owned()
        + r#"[{"$id":"1","HostInstance":{"Host":{"$type":"SourceTree.Host.GitHub.GitHubHost","Id":"github"},
        "BaseUrl":"https://github.com/"},"Credentials":{"Username":"ann","Token":"SECRET"}},
        {"HostInstance":{"Host":{"Id":"atlassian account"},"BaseUrl":"https://id.example.com/"},
        "Credentials":{"Username":"ann@example.com"}},
        {"HostInstance":null,"Credentials":null}]"#;
    let found = read_files(&[
        ("bookmarks.xml", bookmarks),
        ("accounts.json", accounts.as_bytes()),
    ])
    .unwrap();
    assert_eq!(found.accounts.len(), 2);
    assert_eq!(
        found.accounts[0].support,
        Support::Ready {
            platform: Platform::GitHub,
            base: "https://github.com".into()
        }
    );
    assert_eq!(found.accounts[1].support, Support::UnknownPlatform);
    assert!(!format!("{found:?}").contains("SECRET"));
}

#[test]
fn missing_and_damaged_files_are_told_apart() {
    assert_eq!(read_files(&[]).unwrap_err().code, ErrorCode::NotFound);
    let mut archive = Builder::new();
    let node = archive.node("Gone", Some(Path::new("/nowhere/at/all")), vec![]);
    let root = archive.list(vec![node]);
    let good = archive.write(root);
    // One damaged file does not take the other along
    let found = read_files(&[("browser.plist", &good), ("hostingservices_new.plist", b"SECRET")]).unwrap();
    assert_eq!(found.bookmarks.len(), 1);
    assert_eq!(found.unreadable, ["hostingservices_new.plist"]);
    for damaged in [
        &b""[..],
        b"bplist00",
        b"<?xml version=\"1.0\"?><plist><dict/></plist>",
        &good[..good.len() / 2],
    ] {
        let found = read_files(&[("browser.plist", damaged)]).unwrap();
        assert_eq!(found.unreadable, ["browser.plist"]);
    }
    for damaged in [
        "<ArrayOfTreeViewNode><TreeViewNode></ArrayOfTreeViewNode>",
        "<ArrayOfTreeViewNode><TreeViewNode>",
        "<Other/>",
        "<!DOCTYPE a [<!ENTITY b \"c\">]><ArrayOfTreeViewNode/>",
        "<ArrayOfTreeViewNode><TreeViewNode><Name>&b;</Name></TreeViewNode></ArrayOfTreeViewNode>",
        "",
    ] {
        assert!(windows::bookmarks(damaged.as_bytes()).is_none(), "{damaged}");
    }
    assert!(windows::accounts(b"{\"a\":1}").is_none());
    let cancel = Cancel::new();
    cancel.cancel();
    let error = read(folder(&[("browser.plist", &good)]).path(), &cancel).unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);
}

/// Every cut and every flipped byte gives some answer instead of a crash.
#[test]
fn damaged_archives_never_panic() {
    let mut archive = Builder::new();
    let leaf = archive.node("Leaf", Some(Path::new("/nowhere")), vec![]);
    let folder = archive.node("Folder", None, vec![leaf]);
    let account = archive.account("STGitHubAccount", "STGitHubHost", "https://github.com", "ann");
    let root = archive.list(vec![folder, account]);
    let good = archive.write(root);
    for end in 0..good.len() {
        let _ = archive::bookmarks(&good[..end]);
    }
    let mut bytes = good.clone();
    for ix in 0..bytes.len() {
        for flip in [0x01, 0x0f, 0x80, 0xff] {
            bytes[ix] ^= flip;
            let _ = archive::bookmarks(&bytes);
            let _ = archive::accounts(&bytes);
            bytes[ix] ^= flip;
        }
    }
}

#[test]
fn cycles_and_deep_lists_end() {
    // A folder that contains itself and its parent
    let mut archive = Builder::new();
    let leaf = archive.node("Leaf", Some(Path::new("/nowhere")), vec![]);
    let root = archive.list(vec![leaf.clone()]);
    let folder = archive.object("STBrowserNode", vec![("children", root.clone())]);
    let Value::Uid(id) = &root else { unreachable!() };
    let Value::Dictionary(list) = &mut archive.0[id.get() as usize] else {
        unreachable!()
    };
    list.insert(
        "NS.objects".into(),
        Value::Array(vec![folder.clone(), leaf, folder]),
    );
    let nodes = archive::bookmarks(&archive.write(root)).unwrap();
    assert_eq!(flatten(nodes).len(), 1);

    let mut archive = Builder::new();
    let mut node = archive.node("Leaf", Some(Path::new("/nowhere")), vec![]);
    for _ in 0..1000 {
        node = archive.node("Folder", None, vec![node]);
    }
    let root = archive.list(vec![node]);
    let nodes = archive::bookmarks(&archive.write(root)).unwrap();
    assert!(flatten(nodes).is_empty());

    let deep = |count: usize| {
        let begin = "<TreeViewNode><Name>a</Name><Children>".repeat(count);
        let end = "</Children></TreeViewNode>".repeat(count);
        format!("<ArrayOfTreeViewNode>{begin}{end}</ArrayOfTreeViewNode>")
    };
    assert!(windows::bookmarks(deep(MAX_DEPTH).as_bytes()).is_some());
    assert!(windows::bookmarks(deep(100_000).as_bytes()).is_none());
}

#[test]
fn too_much_is_refused() {
    // Collections within collections do not belong into an archive, and would otherwise use up the stack
    let mut nested = Value::Array(vec![]);
    for _ in 0..200 {
        nested = Value::Array(vec![nested]);
    }
    assert!(archive::bookmarks(&write(vec![nested], null())).is_none());
    let many = vec![Value::Boolean(true); 100_001];
    assert!(archive::bookmarks(&write(many, null())).is_none());

    // A small file in which each of thousands of objects is the same long text
    let mut bytes = b"bplist00".to_vec();
    let mut offsets = Vec::new();
    let mut place = |bytes: &mut Vec<u8>, object: &[u8]| {
        offsets.push(bytes.len() as u32);
        bytes.extend_from_slice(object);
    };
    let (repeats, length) = (50_000u32, 100_000u32);
    let mut text = vec![0x5f, 0x12];
    text.extend(length.to_be_bytes());
    text.extend(std::iter::repeat_n(b'a', length as usize));
    let mut objects = vec![0xaf, 0x12];
    objects.extend(repeats.to_be_bytes());
    objects.extend(std::iter::repeat_n(0, repeats as usize));
    place(&mut bytes, &text);
    place(&mut bytes, &objects);
    place(&mut bytes, b"\x58$objects");
    place(&mut bytes, b"\x54$top");
    place(&mut bytes, b"\x54root");
    place(&mut bytes, b"\x80\x00");
    place(&mut bytes, b"\xd1\x04\x05");
    place(&mut bytes, b"\xd2\x03\x02\x06\x01");
    let table = bytes.len() as u64;
    bytes.extend(offsets.iter().flat_map(|offset| offset.to_be_bytes()));
    bytes.extend([0, 0, 0, 0, 0, 0, 4, 1]);
    bytes.extend((offsets.len() as u64).to_be_bytes());
    bytes.extend(7u64.to_be_bytes());
    bytes.extend(table.to_be_bytes());
    // The same without the repetition is an archive like any other
    let count = objects_at(&bytes, &objects);
    let mut few = bytes.clone();
    few[count..count + 4].copy_from_slice(&3u32.to_be_bytes());
    assert!(archive::Archive::parse(&few).is_some());
    assert!(archive::Archive::parse(&bytes).is_none());

    let large = vec![b' '; MAX_BYTES as usize + 1];
    assert_eq!(
        read_files(&[("accounts.json", &large)]).unwrap().unreadable,
        ["accounts.json"]
    );
}

/// Where the number of elements of a list is written.
fn objects_at(bytes: &[u8], list: &[u8]) -> usize {
    bytes.windows(8).position(|part| part == &list[..8]).unwrap() + 2
}
