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

/// Only explicitly selected backends should trigger mount discovery.
pub fn is_enabled() -> bool {
    Backend::from_env().is_some()
}

/// Enable diagnostic messages only on explicit request.
pub fn profiling() -> bool {
    std::env::var("VNFS_PROFILE").as_deref() == Ok("1")
}

/// Emit process-wide counters at the command's reporting boundary.
pub fn print_stats() {
    if std::env::var("VNFS_STATS").as_deref() == Ok("1") {
        eprint!("{}", vnfs::diagnostics::take_and_reset());
    }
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
    Session::open(
        mount,
        Backend::from_env().ok_or(io::ErrorKind::Unsupported)?,
    )
}
