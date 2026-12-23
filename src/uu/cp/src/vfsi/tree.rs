// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! Opt-in direct copy of a stable tree to a new directory on one NFSv4.2 mount.
use super::{Backend, ResolvePath, plain_options};
use crate::{Options, SparseMode};
use std::{
    io,
    path::{Path, PathBuf},
};
use vnfs::directory::{
    Attributes, Permissions, SetAttrs, TreeBuildMode, TreeEntry, TreeOptions, WalkControl,
    WalkOptions,
};
use vnfs::files::{Capabilities, Vfsi, VfsiExt};

pub(crate) fn try_tree(
    sources: &[PathBuf],
    target: &Path,
    options: &Options,
) -> Option<io::Result<()>> {
    let [source] = sources else { return None };
    if !options.recursive
        || !plain_options(options)
        || options.dereference(true)
        || options.target_dir.is_some()
        || !uucore::vnfs::is_enabled()
        || std::env::var("VNFS_CP_TREE").as_deref() != Ok("1")
        || !source.symlink_metadata().ok()?.is_dir()
        || target.symlink_metadata().err()?.kind() != io::ErrorKind::NotFound
    {
        return None;
    }
    let mount = uucore::vnfs::nfs_mount_root(source)?;
    // NFSv4.1 would transfer the data one file at a time through the
    // client. Keep the existing recursive path on these mounts.
    if mount.minor_version() != 2
        || !mount.same_mount(&uucore::vnfs::nfs_mount(super::stream_parent(target))?)
    {
        return None;
    }
    let backend = Backend::open(&mount).ok()?;
    let from = backend.paths().map(source, ResolvePath::Follow).ok()?;
    let to = backend.paths().map(target, ResolvePath::NoFollow).ok()?;
    if to.starts_with(&from) {
        return None;
    }
    let Backend::Nfs { session, .. } = backend else {
        return None;
    };
    let fs = session.fs();
    if !fs.capabilities().ok()?.contains(Capabilities::SERVER_COPY) {
        return None;
    }
    copy_tree(fs, &from, &to, options.sparse_mode)
}

fn copy_tree(
    fs: &impl VfsiExt,
    from: &Path,
    to: &Path,
    sparse: SparseMode,
) -> Option<io::Result<()>> {
    const MAX_ENTRIES: usize = 100_000;
    const MAX_PATH_BYTES: usize = 64 << 20;
    const MAX_DEPTH: usize = 128;
    let mask = uucore::mode::get_umask();
    let mut entries = Vec::new();
    let mut copies = Vec::new();
    let mut links = Vec::new();
    let mut root = None;
    let mut path_budget = MAX_PATH_BYTES;
    let fields = Attributes::MODE | Attributes::SIZE | Attributes::BLOCKS;
    let walk = WalkOptions::tree()
        .with_include_root(true)
        .with_fields(fields)
        .with_follow_root_links(false)
        .with_max_entries(MAX_ENTRIES)
        .with_max_path_bytes(MAX_PATH_BYTES);
    // Discovery and eligibility checks have no output effects. Refuse entries
    // that need cp's special handling before creating the destination.
    let completion = fs
        .walk(from, walk, |event| {
            let a = event.entry.attrs();
            let rel = event.relative_path();
            path_budget = path_budget
                .checked_sub(rel.as_os_str().len())
                .ok_or(io::ErrorKind::Unsupported)?;
            let unsupported = || io::Error::from(io::ErrorKind::Unsupported);
            if event.depth > MAX_DEPTH {
                return Err(unsupported());
            }
            if a.is_symlink() && event.depth > 0 {
                links.push((rel.to_owned(), event.entry.path().to_owned()));
                return Ok(WalkControl::Continue);
            }
            let mode = a.mode().ok_or_else(unsupported)?;
            if mode & 0o7000 != 0 {
                return Err(unsupported());
            }
            let attrs = SetAttrs::new().permissions(Permissions::from_mode(mode & 0o777 & !mask));
            if event.depth == 0 && a.is_dir() {
                root = Some(attrs);
            } else if a.is_dir() {
                entries.push(TreeEntry::dir(rel).with_attrs(attrs));
            } else if a.is_file()
                && (sparse == SparseMode::Never
                    || a.blocks().ok_or_else(unsupported)?
                        >= a.len().ok_or_else(unsupported)?.div_ceil(512))
            {
                copies.push((rel.to_owned(), event.entry.path().to_owned(), attrs));
            } else {
                return Err(unsupported());
            }
            Ok(WalkControl::Continue)
        })
        .ok()?;
    if !matches!(completion, vnfs::directory::TraversalCompletion::Complete) {
        return None;
    }
    // READDIR can list files we cannot open. A Fresh build reserves
    // output names before copying, so decline before creating empty files.
    for batch in copies.chunks(128) {
        let paths = batch.iter().map(|(_, src, _)| src).collect::<Vec<_>>();
        let files = fs.vopen(&paths).ok()?;
        fs.vclose(files).ok()?;
    }
    entries.extend(
        copies
            .into_iter()
            .map(|(name, src, attrs)| TreeEntry::copy(name, src).with_attrs(attrs)),
    );
    for batch in links.chunks(128) {
        let paths = batch.iter().map(|(_, src)| src).collect::<Vec<_>>();
        let targets = fs.vread_link(&paths).ok()?;
        if targets.len() != batch.len() {
            return None;
        }
        for ((name, _), target) in batch.iter().zip(targets) {
            path_budget = path_budget.checked_sub(target.as_os_str().len())?;
            entries.push(TreeEntry::symlink(name, target));
        }
    }
    let opts = TreeOptions::new()
        .with_mode(TreeBuildMode::Fresh)
        .with_root_attrs(root?)
        .with_max_bytes(u64::MAX)
        .with_max_path_bytes(MAX_PATH_BYTES)
        .with_max_entries(MAX_ENTRIES)
        .with_max_depth(MAX_DEPTH);
    if std::env::var("VNFS_PROFILE").as_deref() == Ok("1") {
        eprintln!("[profile] cp_vfsi_method=tree entries={}", entries.len());
    }
    // Never replay a partially executed build.
    Some(
        fs.build_tree_with(to, entries, opts)
            .map_err(vnfs::error::IndexedError::into_cause),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener,
        },
    };
    #[test]
    fn fresh_tree_preserves_names_links_and_modes() {
        let dir = tempfile::tempdir().unwrap();
        let fs = vnfs::posix::Posix::new(dir.path()).unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("a:b"), b"body").unwrap();
        fs::set_permissions(src.join("a:b"), fs::Permissions::from_mode(0o751)).unwrap();
        symlink("../missing", src.join("dangling")).unwrap();
        let copy = || copy_tree(&fs, Path::new("src"), Path::new("dst"), SparseMode::Auto).unwrap();
        copy().unwrap();
        let dst = dir.path().join("dst");
        assert_eq!(fs::read(dst.join("a:b")).unwrap(), b"body");
        assert_eq!(
            fs::metadata(dst.join("a:b")).unwrap().permissions().mode() & 0o777,
            0o751 & !uucore::mode::get_umask()
        );
        assert!(dst.join("empty").is_dir());
        assert_eq!(
            fs::read_link(dst.join("dangling")).unwrap(),
            Path::new("../missing")
        );
        assert!(copy().is_err());
    }
    #[test]
    fn unreadable_source_falls_back_before_creation() {
        let dir = tempfile::tempdir().unwrap();
        let fs = vnfs::posix::Posix::new(dir.path()).unwrap();
        let src = dir.path().join("src");
        fs::create_dir(&src).unwrap();
        let file = src.join("private");
        fs::write(&file, b"secret").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0)).unwrap();
        if fs::File::open(&file).is_ok() {
            return; // Privileged test runner.
        }
        assert!(copy_tree(&fs, Path::new("src"), Path::new("dst"), SparseMode::Auto).is_none());
        assert!(!dir.path().join("dst").exists());
    }

    #[test]
    fn unsupported_tree_falls_back_before_creation() {
        let dir = tempfile::tempdir().unwrap();
        let fs = vnfs::posix::Posix::new(dir.path()).unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/regular"), b"body").unwrap();
        let _listener = UnixListener::bind(dir.path().join("src/socket")).unwrap();
        assert!(copy_tree(&fs, Path::new("src"), Path::new("dst"), SparseMode::Auto).is_none());
        assert!(!dir.path().join("dst").exists());
    }
}
