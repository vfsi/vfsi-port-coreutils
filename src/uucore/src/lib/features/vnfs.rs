// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! Shared VFSI operations for Linux NFS mounts.

use std::path::{Path, PathBuf};

use vnfs::Result as VfResult;
use vnfs::directory::{Attributes, DirEntry, DirectoryListing, ListDirOptions};
use vnfs::files::{Capabilities, CopyOptions, ReadOptions, StreamOptions, Vfsi, VfsiExt};
use vnfs::helpers::{PathMapper, ResolvePath};
use vnfs::nfs::mount::NfsMountSession;
use vnfs::posix::Posix;

pub use vnfs::nfs::mount::NfsMount;

enum Implementation {
    Dummy,
    Nfs,
}

fn selected() -> Option<Implementation> {
    match std::env::var("VNFS_IMPL").as_deref() {
        Ok("dummy") => Some(Implementation::Dummy),
        Ok("nfs") => Some(Implementation::Nfs),
        _ => None,
    }
}

/// Only explicitly selected backends should trigger mount discovery.
pub fn is_enabled() -> bool {
    selected().is_some()
}

/// Find the longest NFS mount (if any) that contains `path`.
///
/// The path is canonicalized first so that relative operands and symlinked
/// directories resolve to the same mount a kernel traversal would see.
pub fn nfs_mount(path: &Path) -> Option<NfsMount> {
    NfsMount::discover_operand(path, ResolvePath::Follow)
        .ok()
        .map(|(mount, _)| mount)
}

/// Discover the whole mount for utilities operating on one operand.
pub fn nfs_mount_root(path: &Path) -> Option<NfsMount> {
    nfs_mount(path)?.into_mount_root().ok()
}

/// One command's mounted namespace and backend. Output paths remain kernel
/// paths; direct NFS I/O still has a separate cache from the kernel client.
pub enum Session {
    Dummy {
        fs: Posix,
        paths: PathMapper,
    },
    Nfs {
        session: Box<NfsMountSession>,
        copy_capabilities: std::cell::OnceCell<Capabilities>,
    },
}

impl Session {
    pub fn open(root: &NfsMount) -> std::io::Result<Self> {
        match selected() {
            Some(Implementation::Dummy) => Ok(Self::Dummy {
                fs: Posix::new(root.local_path())?,
                paths: PathMapper::new(root.local_path())?,
            }),
            Some(Implementation::Nfs) => {
                let session = root.connect_session()?;
                Ok(Self::Nfs {
                    session: Box::new(session),
                    copy_capabilities: std::cell::OnceCell::new(),
                })
            }
            None => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "VNFS_IMPL disabled",
            )),
        }
    }
    /// Reuse only an unchanged mount/root/policy/credential discovery snapshot.
    /// A command may retain a matching session while keeping data caches scoped
    /// to that command. No filesystem effects are submitted by this check.
    pub fn matches(&self, root: &NfsMount) -> bool {
        match self {
            Self::Dummy { paths, .. } => paths.local_root() == root.local_path(),
            Self::Nfs { session, .. } => session.mount() == root,
        }
    }

    pub fn paths(&self) -> &PathMapper {
        match self {
            Self::Dummy { paths, .. } => paths,
            Self::Nfs { session, .. } => session.paths(),
        }
    }

    pub fn attrs_nofollow(
        &self,
        paths: &[PathBuf],
        fields: Attributes,
    ) -> VfResult<Vec<vnfs::directory::Attrs>> {
        let options = vnfs::directory::AttrsOptions::nofollow(fields).with_required_fields(fields);
        match self {
            Self::Dummy { fs, .. } => fs.attrs_targets_with_options(paths, options),
            Self::Nfs { session, .. } => session.fs().attrs_targets_with_options(paths, options),
        }
        .map_err(vnfs::error::IndexedError::into_cause)
    }

    fn listing_options(fields: Attributes) -> ListDirOptions {
        // Named attributes are optional even when requested.
        ListDirOptions::new()
            .with_fields(fields)
            .with_required_fields(fields - Attributes::NAMED_ATTR)
    }

    pub fn read_dir(&self, path: &Path, fields: Attributes) -> VfResult<Vec<DirEntry>> {
        let options = Self::listing_options(fields);
        match self {
            Self::Dummy { fs, .. } => fs.list_with_options(path, options),
            Self::Nfs { session, .. } => session.fs().list_with_options(path, options),
        }
    }

    pub fn read_dirs<P: AsRef<Path>>(
        &self,
        dirs: &[P],
        fields: Attributes,
    ) -> vnfs::VecResult<DirectoryListing> {
        let options = Self::listing_options(fields);
        match self {
            Self::Dummy { fs, .. } => fs.list_dirs_each(dirs, options),
            Self::Nfs { session, .. } => session.fs().list_dirs_each(dirs, options),
        }
    }

    pub fn read_files(&self, paths: &[PathBuf], limit: usize) -> VfResult<Vec<Vec<u8>>> {
        let limit = std::num::NonZeroUsize::new(limit)
            .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let options = ReadOptions::new().with_max_total_bytes(limit);
        match self {
            Self::Dummy { fs, .. } => fs.read_files_with_options(paths, options),
            Self::Nfs { session, .. } => session.fs().read_files_with_options(paths, options),
        }
        .map_err(vnfs::error::IndexedError::into_cause)
    }
    pub fn copy_to_writer(&self, path: &Path, writer: &mut impl std::io::Write) -> VfResult<u64> {
        match self {
            Self::Dummy { fs, .. } => {
                vnfs::helpers::copy_to_writer(fs, path, writer, StreamOptions::default())
            }
            Self::Nfs { session, .. } => {
                vnfs::helpers::copy_to_writer(session.fs(), path, writer, StreamOptions::default())
            }
        }
    }
    /// Copy into caller-admitted writers; destination policy stays with the utility.
    pub fn copy_to_writers<W: std::io::Write>(
        &self,
        paths: &[PathBuf],
        writers: &mut [W],
        options: vnfs::helpers::WriterCopyOptions,
    ) -> VfResult<Vec<u64>> {
        match self {
            Self::Dummy { fs, .. } => vnfs::helpers::copy_to_writers(fs, paths, writers, options),
            Self::Nfs { session, .. } => {
                vnfs::helpers::copy_to_writers(session.fs(), paths, writers, options)
            }
        }
        .map_err(vnfs::error::IndexedError::into_cause)
    }
    /// None means server COPY was not submitted and another method may be used.
    /// An outer rejection means no COPY input was dispatched. Inner failures
    /// retain each input's certainty; Failed/Unknown do not authorize replay.
    pub fn try_server_copy(&self, pairs: &[(PathBuf, PathBuf)]) -> Option<vnfs::VecResult<()>> {
        let Self::Nfs {
            session,
            copy_capabilities,
        } = self
        else {
            return None;
        };
        let capabilities = if let Some(capabilities) = copy_capabilities.get() {
            *capabilities
        } else {
            let capabilities = match session.fs().capabilities() {
                Ok(capabilities) => capabilities,
                Err(error) => return Some(Err(error)),
            };
            let _ = copy_capabilities.set(capabilities);
            capabilities
        };
        capabilities
            .contains(Capabilities::SERVER_COPY)
            .then(|| session.fs().vcopy(pairs, CopyOptions::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shallow_collection_preserves_empty_and_duplicate_roots() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("empty")).unwrap();
        std::fs::create_dir(root.path().join("full")).unwrap();
        std::fs::write(root.path().join("full/file"), b"data").unwrap();
        let backend = Session::Dummy {
            fs: Posix::new(root.path()).unwrap(),
            paths: PathMapper::new(root.path()).unwrap(),
        };
        let dirs = [
            Path::new("/full"),
            Path::new("/missing"),
            Path::new("/empty"),
            Path::new("/full"),
        ];
        let listings = backend.read_dirs(&dirs, Attributes::MODE).unwrap();
        let single = backend.read_dir(dirs[0], Attributes::MODE).unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].path(), Path::new("/full/file"));
        assert_eq!(
            backend
                .read_dir(dirs[1], Attributes::MODE)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(listings.len(), dirs.len());
        for index in [0, 2, 3] {
            assert_eq!(listings[index].as_ref().unwrap().path, dirs[index]);
        }
        assert_eq!(
            listings[1].as_ref().unwrap_err().cause().kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(listings[2].as_ref().unwrap().entries.is_empty());
        let first = &listings[0].as_ref().unwrap().entries;
        let duplicate = &listings[3].as_ref().unwrap().entries;
        assert_eq!(first.len(), 1);
        assert_eq!(duplicate.len(), 1);
        assert_eq!(first[0].path(), duplicate[0].path());
        assert!(
            backend
                .read_dirs::<&Path>(&[], Attributes::MODE)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    #[ignore = "requires VFSI_TEST_MOUNT pointing at a writable NFS fixture"]
    fn copy_capabilities_are_lazy_and_cached_after_a_successful_query() {
        let root = std::env::var("VFSI_TEST_MOUNT").expect("required NFS fixture");
        let mount = NfsMount::discover(&root).unwrap();
        let backend = Session::Nfs {
            session: Box::new(mount.connect_session().unwrap()),
            copy_capabilities: std::cell::OnceCell::new(),
        };
        let Session::Nfs {
            copy_capabilities, ..
        } = &backend
        else {
            unreachable!()
        };
        assert!(copy_capabilities.get().is_none());
        backend
            .read_dirs(&[Path::new("/")], Attributes::MODE)
            .unwrap()
            .pop()
            .unwrap()
            .unwrap();
        assert!(
            copy_capabilities.get().is_none(),
            "listing must not query COPY capabilities"
        );
        if let Some(result) = backend.try_server_copy(&[]) {
            result.unwrap();
        }
        assert!(copy_capabilities.get().is_some());
        if let Some(result) = backend.try_server_copy(&[]) {
            result.unwrap();
        }
    }
}
