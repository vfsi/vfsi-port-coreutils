// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! A filesystem-metadata abstraction so `ls` can render entries sourced
//! either from `std::fs` or (when the `vnfs` feature is enabled) from the
//! vectorized filesystem backend. This keeps the output layer independent of
//! how each entry's attributes were obtained.

use std::fs::DirEntry;
use std::io;
use std::path::Path;
use std::time::SystemTime;
#[cfg(all(feature = "vnfs", target_os = "linux"))]
use vnfs::directory::{Attrs as VnfsMetadata, FileType as VfType};

#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
#[cfg(all(unix, not(all(feature = "vnfs", target_os = "linux"))))]
use std::os::unix::fs::MetadataExt;

#[cfg(unix)]
fn is_block_device(file_type: std::fs::FileType) -> bool {
    file_type.is_block_device()
}

#[cfg(not(unix))]
fn is_block_device(_: std::fs::FileType) -> bool {
    false
}

#[cfg(unix)]
fn is_char_device(file_type: std::fs::FileType) -> bool {
    file_type.is_char_device()
}

#[cfg(not(unix))]
fn is_char_device(_: std::fs::FileType) -> bool {
    false
}

#[cfg(unix)]
fn is_fifo(file_type: std::fs::FileType) -> bool {
    file_type.is_fifo()
}

#[cfg(not(unix))]
fn is_fifo(_: std::fs::FileType) -> bool {
    false
}

#[cfg(unix)]
fn is_socket(file_type: std::fs::FileType) -> bool {
    file_type.is_socket()
}

#[cfg(not(unix))]
fn is_socket(_: std::fs::FileType) -> bool {
    false
}

/// A coarse file type, derived from `std::fs::FileType` or an `NFSv4` type code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LsFileType {
    Dir,
    File,
    Symlink,
    BlockDevice,
    CharDevice,
    Fifo,
    Socket,
    Unknown,
}

impl LsFileType {
    pub fn from_std(ft: std::fs::FileType) -> Self {
        if ft.is_dir() {
            Self::Dir
        } else if ft.is_file() {
            Self::File
        } else if ft.is_symlink() {
            Self::Symlink
        } else if cfg!(unix) && is_block_device(ft) {
            Self::BlockDevice
        } else if cfg!(unix) && is_char_device(ft) {
            Self::CharDevice
        } else if cfg!(unix) && is_fifo(ft) {
            Self::Fifo
        } else if cfg!(unix) && is_socket(ft) {
            Self::Socket
        } else {
            Self::Unknown
        }
    }

    /// File type reported by the application-facing vnfs API.
    #[cfg(all(feature = "vnfs", target_os = "linux"))]
    pub fn from_vf_type(ftype: VfType) -> Self {
        match ftype {
            VfType::Regular => Self::File,
            VfType::Directory => Self::Dir,
            VfType::Symlink => Self::Symlink,
            VfType::BlockDevice => Self::BlockDevice,
            VfType::CharDevice => Self::CharDevice,
            VfType::Fifo => Self::Fifo,
            VfType::Socket => Self::Socket,
            VfType::Other(_) => Self::Unknown,
        }
    }

    pub fn is_dir(self) -> bool {
        matches!(self, Self::Dir)
    }
    pub fn is_file(self) -> bool {
        matches!(self, Self::File)
    }
    pub fn is_symlink(self) -> bool {
        matches!(self, Self::Symlink)
    }
    #[cfg(unix)]
    pub fn is_block_device(self) -> bool {
        matches!(self, Self::BlockDevice)
    }
    #[cfg(unix)]
    pub fn is_char_device(self) -> bool {
        matches!(self, Self::CharDevice)
    }
    #[cfg(unix)]
    pub fn is_fifo(self) -> bool {
        matches!(self, Self::Fifo)
    }
    #[cfg(unix)]
    pub fn is_socket(self) -> bool {
        matches!(self, Self::Socket)
    }
}

#[cfg(not(all(feature = "vnfs", target_os = "linux")))]
type Metadata = std::fs::Metadata;
#[cfg(all(feature = "vnfs", target_os = "linux"))]
use vnfs::helpers::Metadata;

/// Rendering policy for fields already checked at listing admission.
#[derive(Debug, Clone)]
pub struct LsMeta(Metadata);

impl From<std::fs::Metadata> for LsMeta {
    fn from(m: std::fs::Metadata) -> Self {
        #[cfg(all(feature = "vnfs", target_os = "linux"))]
        let m = Metadata::Std(m);
        Self(m)
    }
}

#[cfg(all(feature = "vnfs", target_os = "linux"))]
impl From<VnfsMetadata> for LsMeta {
    fn from(m: VnfsMetadata) -> Self {
        Self(Metadata::Vfs(m))
    }
}

#[cfg(unix)]
macro_rules! field {
    ($name:ident, $ty:ty, $fallback:expr) => {
        pub fn $name(&self) -> $ty {
            #[cfg(all(feature = "vnfs", target_os = "linux"))]
            return self.0.$name().unwrap_or($fallback);
            #[cfg(not(all(feature = "vnfs", target_os = "linux")))]
            self.0.$name()
        }
    };
}

#[cfg(unix)]
impl LsMeta {
    field!(nlink, u64, 1);
    field!(uid, u32, 0);
    field!(gid, u32, 0);
    #[cfg(not(target_os = "illumos"))]
    field!(rdev, u64, 0);
    field!(ino, u64, 0);
    field!(blocks, u64, 0);
    field!(mode, u32, 0);
}

impl LsMeta {
    #[allow(clippy::unnecessary_wraps)]
    pub fn len(&self) -> Option<u64> {
        #[cfg(all(feature = "vnfs", target_os = "linux"))]
        return self.0.len().ok();
        #[cfg(not(all(feature = "vnfs", target_os = "linux")))]
        Some(self.0.len())
    }

    pub fn file_type(&self) -> LsFileType {
        #[cfg(all(feature = "vnfs", target_os = "linux"))]
        return LsFileType::from_vf_type(self.0.file_type());
        #[cfg(not(all(feature = "vnfs", target_os = "linux")))]
        LsFileType::from_std(self.0.file_type())
    }

    pub fn is_dir(&self) -> bool {
        self.0.is_dir()
    }

    pub fn mtime(&self) -> Option<SystemTime> {
        self.0.modified().ok()
    }

    pub fn atime(&self) -> Option<SystemTime> {
        self.0.accessed().ok()
    }

    pub fn ctime(&self) -> Option<SystemTime> {
        #[cfg(all(feature = "vnfs", target_os = "linux"))]
        return self.0.changed().ok();
        #[cfg(all(unix, not(all(feature = "vnfs", target_os = "linux"))))]
        {
            use std::time::{Duration, UNIX_EPOCH};
            let seconds = self.0.ctime();
            let delta = Duration::from_secs(seconds.unsigned_abs());
            let base = if seconds < 0 {
                UNIX_EPOCH.checked_sub(delta)
            } else {
                UNIX_EPOCH.checked_add(delta)
            };
            base?.checked_add(Duration::from_nanos(self.0.ctime_nsec() as u64))
        }
        #[cfg(not(unix))]
        None
    }

    #[allow(clippy::unnecessary_wraps)]
    pub fn as_std_metadata(&self) -> Option<&std::fs::Metadata> {
        #[cfg(all(feature = "vnfs", target_os = "linux"))]
        return match &self.0 {
            Metadata::Std(m) => Some(m),
            Metadata::Vfs(_) => None,
        };
        #[cfg(not(all(feature = "vnfs", target_os = "linux")))]
        Some(&self.0)
    }

    pub fn from_path(path: &Path, dereference: bool) -> io::Result<Self> {
        let md = if dereference {
            std::fs::metadata(path)
        } else {
            std::fs::symlink_metadata(path)
        }?;
        Ok(Self::from(md))
    }
}

/// A directory entry, either from `std::fs` or from the vectorized backend.
// Keep listing attributes inline to avoid another heap allocation per entry.
#[allow(clippy::large_enum_variant)]
pub enum LsDirEntry {
    Std(DirEntry),
    #[cfg(all(feature = "vnfs", target_os = "linux"))]
    Vf(vnfs::directory::DirEntry),
}

/// A directory listing source that abstracts `std::fs::read_dir` over the
/// vectorized backend.
pub struct LsReadDir {
    inner: LsReadDirInner,
}

enum LsReadDirInner {
    Std(std::fs::ReadDir),
    #[cfg(all(feature = "vnfs", target_os = "linux"))]
    Vf(std::vec::IntoIter<vnfs::directory::DirEntry>),
}

impl LsReadDir {
    pub fn from_std(rd: std::fs::ReadDir) -> Self {
        Self {
            inner: LsReadDirInner::Std(rd),
        }
    }

    #[cfg(all(feature = "vnfs", target_os = "linux"))]
    pub fn from_vf(entries: Vec<vnfs::directory::DirEntry>) -> Self {
        Self {
            inner: LsReadDirInner::Vf(entries.into_iter()),
        }
    }
}

impl Iterator for LsReadDir {
    type Item = io::Result<LsDirEntry>;

    fn next(&mut self) -> Option<io::Result<LsDirEntry>> {
        match &mut self.inner {
            LsReadDirInner::Std(rd) => rd.next().map(|r| r.map(LsDirEntry::Std)),
            #[cfg(all(feature = "vnfs", target_os = "linux"))]
            LsReadDirInner::Vf(it) => it.next().map(|entry| Ok(LsDirEntry::Vf(entry))),
        }
    }
}
