// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! Shared VFSI operations for Linux NFS mounts.

use std::io;
use std::path::Path;
use vnfs::helpers::ResolvePath;
use vnfs::mounted::Backend;
pub use vnfs::mounted::MountSession as Session;
pub use vnfs::nfs::mount::NfsMount;

fn selected() -> Option<Backend> {
    match std::env::var("VNFS_IMPL").as_deref() {
        Ok("local" | "dummy") => Some(Backend::Local),
        Ok("nfs") => Some(Backend::Nfs),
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

/// Bind a discovered mount to the transport chosen by this command.
pub fn open(mount: &NfsMount) -> io::Result<Session> {
    Session::open(mount, selected().ok_or(io::ErrorKind::Unsupported)?)
}
