//! Replacing a file on disk completely or not at all.

use std::{
    fs,
    io::{self, Write as _},
    path::Path,
};

/// Gives a file new content. Another file takes its place in one step, so that nobody ever sees half of it. Permissions
/// come along, and where the system can clone files the other attributes as well. A file with several names or of another
/// owner is written in place, because a new one would leave those behind; if that fails the old content is put back.
/// Links have to be followed before.
pub(crate) fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    let known = match fs::symlink_metadata(path) {
        Ok(known) => known,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(folder)?;
            let mut draft = tempfile::Builder::new();
            #[cfg(unix)]
            {
                // What the user's mask leaves of it, as for any new file
                draft.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
            }
            let mut draft = draft.prefix(PREFIX).tempfile_in(folder)?;
            fill(draft.as_file_mut(), data)?;
            // Somebody may have created it meanwhile
            draft.persist_noclobber(path).map_err(|error| error.error)?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if !known.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    // Moving another file over it would ignore the protection
    if known.permissions().readonly() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let copy =
        |draft: &Path| fs::copy(path, draft).and_then(|_| fs::OpenOptions::new().write(true).open(draft));
    match tempfile::Builder::new().prefix(PREFIX).make_in(folder, copy) {
        Ok(mut draft) if !is_shared(&known, &draft.as_file().metadata()?) => {
            fill(draft.as_file_mut(), data)?;
            draft.persist(path).map_err(|error| error.error)?;
            return Ok(());
        }
        // The folder may not allow new files although this one can be written
        Err(error) if error.kind() != io::ErrorKind::PermissionDenied => return Err(error),
        _ => {}
    }
    let before = fs::read(path)?;
    fs::write(path, data).inspect_err(|_| {
        // For example a full disk: a half-written file would be worse than none of the changes
        let _ = fs::write(path, &before);
    })
}

/// Puts a copy of a file, or of a link as a link, in the place of whatever file is there.
pub(crate) fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let folder = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let known = fs::symlink_metadata(from)?;
    if !known.is_symlink() && !known.is_file() || to.is_dir() && !to.is_symlink() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let make = |draft: &Path| {
        if known.is_symlink() {
            link(&fs::read_link(from)?, draft)
        } else {
            fs::copy(from, draft).map(drop)
        }
    };
    let draft = tempfile::Builder::new().prefix(PREFIX).make_in(folder, make)?;
    draft.persist(to).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(windows)]
fn link(target: &Path, at: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, at)
}

const PREFIX: &str = ".gitxium-";

fn fill(file: &mut fs::File, data: &[u8]) -> io::Result<()> {
    file.set_len(0)?;
    file.write_all(data)?;
    file.sync_all()
}

/// Whether more than this name depends on the very file, or a new one would belong to somebody else.
#[cfg(unix)]
fn is_shared(known: &fs::Metadata, new: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    known.nlink() > 1 || new.uid() != known.uid() || new.gid() != known.gid()
}

#[cfg(not(unix))]
fn is_shared(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_replaced_and_nothing_is_left_behind() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("sub/f");
        replace(&path, b"one").unwrap();
        replace(&path, b"a longer second").unwrap();
        replace(&path, b"3").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"3");
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert!(replace(folder.path(), b"x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn permissions_and_other_names_stay() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let folder = tempfile::tempdir().unwrap();
        let (path, other) = (folder.path().join("f"), folder.path().join("other"));
        fs::write(&path, "one").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        replace(&path, b"two").unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o750);
        fs::hard_link(&path, &other).unwrap();
        replace(&path, b"three").unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"three");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o440)).unwrap();
        assert!(replace(&path, b"four").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"three");
    }
}
