// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! Recursive copies of independent, stable trees on one NFSv4.2 mount.
use super::{PathMapper, ResolvePath, plain_options};
use crate::{ClobberMode, Options, OverwriteMode, Preserve};
use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
};
use vnfs::directory::{
    Attributes, Attrs, AttrsOptions, FsObjId, Permissions, SetAttrs, TreeBuildMode, TreeImport,
    TreeImportOptions, TreeOptions, WalkControl, WalkOptions,
};
use vnfs::files::{Capabilities, Vfsi, VfsiExt};

// Count directory scaffolding separately so a full file budget fits even
// when the source has many subdirectories. Both scans remain bounded.
const MAX_FILES: usize = 100_000;
const MAX_ENTRIES: usize = MAX_FILES + 16_384;
const MAX_PATH_BYTES: usize = 64 << 20;
const MAX_DEPTH: usize = 128;

#[derive(Default, Clone, Copy)]
struct Policy<'a> {
    skip: bool,
    exact: bool,
    preserve_mode: Option<&'a PathMapper>,
    times: bool,
    links: bool,
}

impl<'a> Policy<'a> {
    // Decline unsupported combinations before mount discovery or session setup.
    fn supported(options: &Options) -> bool {
        let a = options.attributes;
        let supported = crate::Attributes {
            mode: a.mode,
            timestamps: a.timestamps,
            links: a.links,
            ..crate::Attributes::NONE
        };
        a == supported
            && ![a.mode, a.timestamps, a.links]
                .iter()
                .any(|v| matches!(v, Preserve::No { explicit: true }))
            && match options.overwrite {
                OverwriteMode::Clobber(ClobberMode::Standard) => true,
                OverwriteMode::NoClobber => !options.preserve_hard_links(),
                _ => false,
            }
    }

    fn from_options(options: &Options, paths: &'a PathMapper) -> Self {
        Self {
            skip: options.overwrite == OverwriteMode::NoClobber,
            exact: options.no_target_dir,
            preserve_mode: options.preserve_mode().0.then_some(paths),
            times: matches!(options.attributes.timestamps, Preserve::Yes { .. }),
            links: options.preserve_hard_links(),
        }
    }

    fn metadata(self, a: &Attrs, existing: bool, mask: u32) -> io::Result<Option<SetAttrs>> {
        let mut attrs = SetAttrs::new();
        if self.preserve_mode.is_some() || !existing {
            let bits = a.mode().ok_or(io::ErrorKind::Unsupported)? & 0o777;
            attrs = attrs.permissions(Permissions::from_mode(if self.preserve_mode.is_some() {
                bits
            } else {
                bits & !mask
            }));
        } else if !self.times {
            return Ok(None);
        }
        if self.times {
            attrs = attrs
                .accessed(a.accessed().ok_or(io::ErrorKind::Unsupported)?)
                .modified(a.modified().ok_or(io::ErrorKind::Unsupported)?);
        }
        Ok(Some(attrs))
    }
}

pub(crate) fn try_tree(
    sources: &[PathBuf],
    target: &Path,
    options: &Options,
) -> Option<io::Result<()>> {
    if !options.recursive
        || !plain_options(options)
        || !super::server_copy_options(options)
        || options.dereference(true)
        || !Policy::supported(options)
        || std::env::var("VNFS_IMPL").as_deref() != Ok("nfs")
        || std::env::var("VNFS_CP_TREE").as_deref() != Ok("1")
    {
        return None;
    }
    if sources.is_empty()
        || sources.len() > MAX_ENTRIES
        || !sources.iter().all(|p| plain_directory(p))
    {
        return None;
    }
    let mount = uucore::vnfs::nfs_mount_root(&sources[0])?;
    if mount.minor_version() != 2 {
        return None;
    }
    let parent = match target.components().as_path().symlink_metadata() {
        Ok(meta) if meta.is_dir() => true,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && sources.len() == 1
                && options.target_dir.is_none() =>
        {
            false
        }
        _ => return None,
    };
    let anchor = if parent {
        target
    } else {
        super::stream_parent(target)
    };
    if !mount.same_mount(&uucore::vnfs::nfs_mount(anchor)?) {
        return None;
    }
    for source in &sources[1..] {
        if !mount.same_mount(&uucore::vnfs::nfs_mount(source)?) {
            return None;
        }
    }
    // Never recover a rejected parent lookup by following a substituted
    // symlink. Allow slow server-side COPY and metadata operations more
    // time on this dedicated connection, without replaying mutations.
    let session = mount
        .builder()
        .ok()?
        .reject_symlink_traversal(true)
        .request_timeout(std::time::Duration::from_secs(30))
        .connect_session()
        .ok()?;
    let policy = Policy::from_options(options, session.paths());
    let to = session
        .map(
            target,
            if parent {
                ResolvePath::Follow
            } else {
                ResolvePath::NoFollow
            },
        )
        .ok()?;
    let mut roots = Vec::with_capacity(sources.len());
    for source in sources {
        roots.push(session.map(source, ResolvePath::Follow).ok()?);
    }
    let fs = session.fs();
    if !fs.capabilities().ok()?.contains(Capabilities::SERVER_COPY) {
        return None;
    }
    let result = copy_trees(fs, &roots, &to, parent && !policy.exact, policy)?;
    // The kernel can cache our initial negative lookup even after the
    // direct client creates the tree. Refresh the containing directory
    // after any attempted build, including partial failures. Older kernels
    // may lack statx, so preserve the original build result either way.
    let _ = statx(
        CWD,
        anchor,
        AtFlags::STATX_FORCE_SYNC,
        StatxFlags::BASIC_STATS,
    );
    Some(result)
}

fn plain_directory(source: &Path) -> bool {
    // A trailing slash makes lstat follow a final symlink. Canonicalizing
    // link/ would then choose the referent's basename under an existing parent.
    !crate::copydir::ends_with_dot_component(source)
        && source.file_name().is_some()
        && source
            .components()
            .as_path()
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
}

fn walk_options(fields: Attributes) -> WalkOptions {
    WalkOptions::tree()
        .with_include_root(true)
        .with_fields(fields)
        .with_follow_root_links(false)
        .with_max_entries(MAX_ENTRIES)
        .with_max_path_bytes(MAX_PATH_BYTES)
}

struct DestinationPlan {
    root: PathBuf,
    prefixes: Vec<PathBuf>,
    existing: HashMap<PathBuf, Attrs>,
    mode: TreeBuildMode,
}

// Resolve every root and inspect all collisions before creating any output.
// A missing single root still uses Fresh even when its parent already exists.
fn plan_destinations(
    fs: &impl Vfsi,
    sources: &[PathBuf],
    target: &Path,
    parent: bool,
    policy: Policy<'_>,
) -> Option<DestinationPlan> {
    if sources.is_empty() || (!parent && sources.len() != 1) || sources.len() > MAX_ENTRIES {
        return None;
    }
    let mut destinations = Vec::with_capacity(sources.len());
    if parent {
        let mut names = HashSet::new();
        for source in sources {
            let name = source.file_name()?;
            if !names.insert(name) {
                return None;
            }
            destinations.push(target.join(name));
        }
    } else {
        destinations.push(target.to_owned());
    }
    let outputs = destinations
        .iter()
        .map(PathBuf::as_path)
        .collect::<HashSet<_>>();
    // Check both directions across all mappings, including a source under
    // a different operand's output. Inputs have already been canonicalized.
    let inputs = sources.iter().map(PathBuf::as_path).collect::<HashSet<_>>();
    if destinations
        .iter()
        .any(|d| d.ancestors().any(|p| inputs.contains(p)))
        || sources
            .iter()
            .any(|s| s.ancestors().any(|p| outputs.contains(p)))
    {
        return None;
    }
    let mut existing = HashMap::new();
    let mut remaining = MAX_PATH_BYTES;
    let mut prefixes = Vec::with_capacity(sources.len());
    let attrs = fs
        .vattrs_each(&destinations, AttrsOptions::nofollow(Attributes::MODE))
        .ok()?;
    if attrs.len() != destinations.len() {
        return None;
    }
    for (dest, result) in destinations.iter().zip(attrs) {
        let prefix = if sources.len() == 1 {
            PathBuf::new()
        } else {
            PathBuf::from(dest.file_name()?)
        };
        match result {
            Err(e)
                if e.state() == vnfs::error::FailureState::Failed
                    && e.cause().kind() == io::ErrorKind::NotFound => {}
            Ok(a) if (parent || policy.exact) && a.is_dir() => {
                let done = fs
                    .walk(
                        dest,
                        walk_options(Attributes::MODE | Attributes::identity()),
                        |event| {
                            let name = prefix.join(event.relative_path());
                            if existing.len() >= MAX_ENTRIES || event.depth > MAX_DEPTH {
                                return Err(io::ErrorKind::Unsupported.into());
                            }
                            remaining = remaining
                                .checked_sub(name.as_os_str().len())
                                .ok_or(io::ErrorKind::Unsupported)?;
                            existing.insert(name, event.entry.attrs().clone());
                            Ok(WalkControl::Continue)
                        },
                    )
                    .ok()?;
                if !matches!(done, vnfs::directory::TraversalCompletion::Complete) {
                    return None;
                }
            }
            _ => return None,
        }
        prefixes.push(prefix);
    }
    let single = sources.len() == 1;
    let mode = if single && existing.is_empty() {
        TreeBuildMode::Fresh
    } else if policy.skip {
        TreeBuildMode::MergeSkip
    } else if existing.is_empty() {
        TreeBuildMode::MergeStrict
    } else {
        TreeBuildMode::MergeOverwrite
    };
    Some(DestinationPlan {
        root: if single {
            destinations.pop()?
        } else {
            target.to_owned()
        },
        prefixes,
        existing,
        mode,
    })
}

fn identity(attrs: &Attrs) -> io::Result<FsObjId> {
    attrs.fs_obj_id().ok_or(io::ErrorKind::Unsupported.into())
}

fn copy_trees(
    fs: &impl VfsiExt,
    sources: &[PathBuf],
    target: &Path,
    parent: bool,
    policy: Policy<'_>,
) -> Option<io::Result<()>> {
    let DestinationPlan {
        root: root_path,
        prefixes,
        existing: old,
        mode,
    } = plan_destinations(fs, sources, target, parent, policy)?;
    // An existing name can select the wrong primary or replace an unrelated
    // inode. Leave these combinations to cp's ordered link handling.
    if policy.links && (policy.skip || !old.is_empty()) {
        return None;
    }
    let mask = uucore::mode::get_umask();
    let mut source_ids = HashSet::new();
    let mut overwritten = HashSet::new();
    let mut remaining_files = MAX_FILES;
    let mut entries = 0;
    let mut fields = Attributes::MODE | Attributes::SIZE | Attributes::BLOCKS;
    if policy.times {
        fields |= Attributes::ATIME | Attributes::MTIME;
    }
    if policy.links || !old.is_empty() {
        fields |= Attributes::identity();
    }
    let options = TreeOptions::new()
        .with_mode(mode)
        .with_max_bytes(u64::MAX)
        .with_max_path_bytes(MAX_PATH_BYTES)
        .with_max_entries(MAX_ENTRIES)
        .with_max_depth(MAX_DEPTH);
    let imports = TreeImportOptions::new()
        .with_fields(fields)
        .with_hard_links(policy.links);
    let roots = prefixes.into_iter().zip(sources).collect::<Vec<_>>();
    let plan = fs
        .tree_builder(root_path)
        .with_options(options)
        .add_trees_with(&roots, imports, |rel, entry| {
            let unsupported = || io::Error::from(io::ErrorKind::Unsupported);
            let a = entry.attrs();
            let existing = old.get(rel);
            if !a.is_dir() {
                remaining_files = remaining_files.checked_sub(1).ok_or_else(unsupported)?;
            }
            if a.is_symlink() && existing.is_none() && !policy.times && !policy.links {
                entries += 1;
                return Ok(TreeImport::Copy);
            }
            // TreeBuilder handles Unix mode bits. Leave extended ACLs
            // to the existing ACL-aware path before any file is written.
            if let Some(paths) = policy.preserve_mode
                && uucore::fsxattr::has_acl(paths.local_path(entry.path())?, false)
            {
                return Err(unsupported());
            }
            if a.mode().ok_or_else(unsupported)? & 0o7000 != 0 {
                return Err(unsupported());
            }
            if a.is_dir() {
                if existing.is_some_and(|prior| !prior.is_dir()) {
                    return Err(unsupported());
                }
            } else if a.is_file()
                && a.blocks().ok_or_else(unsupported)?
                    >= a.len().ok_or_else(unsupported)?.div_ceil(512)
            {
                if !old.is_empty() {
                    source_ids.insert(identity(a)?);
                }
                if let Some(prior) = existing {
                    if !prior.is_file()
                        || prior.mode().ok_or_else(unsupported)? & 0o7000 != 0
                        || !overwritten.insert(identity(prior)?)
                    {
                        return Err(unsupported());
                    }
                    if policy.skip {
                        return Ok(TreeImport::Skip);
                    }
                }
            } else {
                return Err(unsupported());
            }
            let action = match policy.metadata(a, existing.is_some(), mask)? {
                Some(attrs) => TreeImport::WithAttrs(attrs),
                None if a.is_dir() => return Ok(TreeImport::Skip),
                None => TreeImport::Copy,
            };
            entries += usize::from(!rel.as_os_str().is_empty());
            Ok(action)
        });
    plan.status().ok()?;
    if !source_ids.is_disjoint(&overwritten) {
        return None;
    }
    if uucore::vnfs::profiling() {
        eprintln!("[profile] cp_vfsi_method=tree entries={entries}");
    }
    // Never replay a partially executed build.
    Some(plan.build().map_err(vnfs::error::IndexedError::into_cause))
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
    fn copy_tree(fs: &impl VfsiExt, from: &Path, to: &Path) -> Option<io::Result<()>> {
        copy_trees(fs, &[from.to_owned()], to, false, Policy::default())
    }
    #[test]
    fn source_basename_survives_trailing_separators() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("real")).unwrap();
        symlink("real", root.join("alias")).unwrap();
        assert!(plain_directory(&root.join("real/")));
        for name in ["alias", "alias//", "real/.", "real/.."] {
            assert!(!plain_directory(&root.join(name)), "{name}");
        }
    }

    #[test]
    fn preserve_options_reject_archive_and_explicit_exclusions() {
        let mut options = Options {
            attributes: crate::Attributes::ALL,
            ..Options::default()
        };
        assert!(!Policy::supported(&options));
        options.attributes = crate::Attributes::DEFAULT;
        assert!(!Policy::supported(&options));
        options.attributes = crate::Attributes::LINKS;
        assert!(Policy::supported(&options));
        options.overwrite = OverwriteMode::NoClobber;
        assert!(!Policy::supported(&options));
        options.overwrite = OverwriteMode::default();
        options.attributes.mode = Preserve::No { explicit: true };
        assert!(!Policy::supported(&options));
    }

    #[test]
    fn exact_target_preserves_file_and_directory_metadata() {
        use std::time::{Duration, UNIX_EPOCH};
        let dir = tempfile::tempdir().unwrap();
        let client = vnfs::posix::Posix::new(dir.path()).unwrap();
        let path = |name: &str| dir.path().join(name);
        for root in ["src", "dest"] {
            fs::create_dir_all(path(root).join("sub")).unwrap();
            fs::write(path(root).join("sub/data"), root).unwrap();
        }
        fs::write(path("src/sub/new"), b"new").unwrap();
        let stamp = UNIX_EPOCH + Duration::new(1_600_000_000, 123_456_789);
        for name in ["src", "src/sub", "src/sub/data", "src/sub/new"] {
            let mode = if path(name).is_dir() { 0o775 } else { 0o664 };
            fs::set_permissions(path(name), fs::Permissions::from_mode(mode)).unwrap();
            fs::File::open(path(name))
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        }
        let options = Options {
            no_target_dir: true,
            attributes: crate::Attributes {
                mode: Preserve::Yes { required: true },
                timestamps: Preserve::Yes { required: true },
                ..crate::Attributes::NONE
            },
            ..Options::default()
        };
        let paths = PathMapper::new(dir.path()).unwrap();
        let policy = Policy::from_options(&options, &paths);
        copy_trees(&client, &["src".into()], Path::new("dest"), false, policy)
            .unwrap()
            .unwrap();
        for name in ["dest", "dest/sub", "dest/sub/data", "dest/sub/new"] {
            let m = fs::metadata(path(name)).unwrap();
            assert_eq!(m.modified().unwrap(), stamp, "{name}");
            assert_eq!(
                m.permissions().mode() & 0o777,
                if m.is_dir() { 0o775 } else { 0o664 }
            );
        }
        assert_eq!(fs::read(path("dest/sub/data")).unwrap(), b"src");
        assert!(!path("dest/src").exists());
    }

    #[test]
    fn timestamp_only_preserves_existing_permissions_and_skips_conflicts() {
        use std::time::{Duration, UNIX_EPOCH};
        let dir = tempfile::tempdir().unwrap();
        let client = vnfs::posix::Posix::new(dir.path()).unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::create_dir(path("src")).unwrap();
        fs::create_dir_all(path("dest/src")).unwrap();
        let stamp = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        fs::write(path("src/data"), b"new").unwrap();
        fs::File::open(path("src/data"))
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        let out = path("dest/src/data");
        fs::write(&out, b"old").unwrap();
        fs::set_permissions(&out, fs::Permissions::from_mode(0o600)).unwrap();
        let old_time = fs::metadata(&out).unwrap().modified().unwrap();
        for skip in [true, false] {
            copy_trees(
                &client,
                &["src".into()],
                Path::new("dest"),
                true,
                Policy {
                    times: true,
                    skip,
                    ..Policy::default()
                },
            )
            .unwrap()
            .unwrap();
            let meta = fs::metadata(&out).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
            assert_eq!(
                meta.modified().unwrap(),
                if skip { old_time } else { stamp }
            );
            assert_eq!(fs::read(&out).unwrap(), if skip { b"old" } else { b"new" });
        }
    }

    #[test]
    fn linked_files_share_a_new_inode_across_roots() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let client = vnfs::posix::Posix::new(dir.path()).unwrap();
        let path = |name: &str| dir.path().join(name);
        for name in ["one", "two", "dest"] {
            fs::create_dir(path(name)).unwrap();
        }
        fs::write(path("one/data"), b"one").unwrap();
        fs::hard_link(path("one/data"), path("two/alias")).unwrap();
        let copy = |skip| {
            copy_trees(
                &client,
                &["one".into(), "two".into()],
                Path::new("dest"),
                true,
                Policy {
                    links: true,
                    skip,
                    ..Policy::default()
                },
            )
        };
        assert!(copy(true).is_none());
        assert!(!path("dest/one").exists());
        copy(false).unwrap().unwrap();
        let ino = |name| fs::metadata(path(name)).unwrap().ino();
        assert_eq!(ino("dest/one/data"), ino("dest/two/alias"));
        assert_ne!(ino("dest/one/data"), ino("one/data"));
        assert!(copy(false).is_none());
        assert_eq!(fs::read(path("dest/two/alias")).unwrap(), b"one");
    }

    #[test]
    fn existing_parent_and_multiple_independent_roots() {
        let dir = tempfile::tempdir().unwrap();
        let client = vnfs::posix::Posix::new(dir.path()).unwrap();
        for name in ["one", "two", "three", "dest"] {
            fs::create_dir(dir.path().join(name)).unwrap();
            fs::write(dir.path().join(name).join("data"), name).unwrap();
        }
        for group in [vec!["one".into()], vec!["two".into(), "three".into()]] {
            copy_trees(&client, &group, Path::new("dest"), true, Policy::default())
                .unwrap()
                .unwrap();
        }
        for name in ["one", "two", "three"] {
            assert_eq!(
                fs::read_to_string(dir.path().join("dest").join(name).join("data")).unwrap(),
                name
            );
        }
        assert_eq!(fs::read(dir.path().join("dest/data")).unwrap(), b"dest");
    }

    #[test]
    fn merge_preserves_existing_modes_and_hard_links() {
        use std::os::unix::fs::MetadataExt;
        for skip in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let client = vnfs::posix::Posix::new(dir.path()).unwrap();
            let source = dir.path().join("src");
            let target = dir.path().join("dest/src");
            fs::create_dir_all(&target).unwrap();
            fs::create_dir(&source).unwrap();
            fs::write(source.join("data"), b"new").unwrap();
            fs::write(source.join("extra"), b"added").unwrap();
            let file = target.join("data");
            fs::write(&file, b"old contents").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
            let alias = dir.path().join("alias");
            fs::hard_link(&file, &alias).unwrap();
            copy_trees(
                &client,
                &["src".into()],
                Path::new("dest"),
                true,
                Policy {
                    skip,
                    ..Policy::default()
                },
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                fs::read_to_string(&alias).unwrap(),
                if skip { "old contents" } else { "new" }
            );
            assert_eq!(
                file.metadata().unwrap().ino(),
                alias.metadata().unwrap().ino()
            );
            assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
            assert_eq!(target.metadata().unwrap().mode() & 0o777, 0o700);
            assert_eq!(fs::read(target.join("extra")).unwrap(), b"added");
        }
    }

    #[test]
    fn unsafe_merges_fall_back_before_any_write() {
        let dir = tempfile::tempdir().unwrap();
        let client = vnfs::posix::Posix::new(dir.path()).unwrap();
        for name in ["a/src", "b/src", "dest/src"] {
            fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        fs::write(dir.path().join("a/src/data"), b"source").unwrap();
        fs::write(dir.path().join("a/src/new"), b"new").unwrap();
        let dest = dir.path().join("dest/src");
        let plan = |sources: &[PathBuf], target: &str| {
            copy_trees(&client, sources, Path::new(target), true, Policy::default())
        };
        assert!(plan(&["a/src".into(), "b/src".into()], "dest").is_none());
        assert!(plan(&["a/src".into()], "a/src").is_none());
        // A different operand's destination would contain the second source.
        fs::create_dir(dest.join("nested")).unwrap();
        assert!(
            plan_destinations(
                &client,
                &["a/src".into(), "dest/src/nested".into()],
                Path::new("dest"),
                true,
                Policy::default(),
            )
            .is_none()
        );
        let file = dest.join("data");
        symlink("../../a/src/data", &file).unwrap();
        assert!(plan(&["a/src".into()], "dest").is_none());
        fs::remove_file(&file).unwrap();
        fs::hard_link(dir.path().join("a/src/data"), &file).unwrap();
        assert!(plan(&["a/src".into()], "dest").is_none());
        assert!(!dest.join("new").exists());
        assert_eq!(fs::read(file).unwrap(), b"source");
    }

    #[test]
    fn fresh_tree_preserves_names_links_and_modes() {
        let dir = tempfile::tempdir().unwrap();
        let fs = vnfs::posix::Posix::new(dir.path()).unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("a:b"), b"body").unwrap();
        fs::set_permissions(src.join("a:b"), fs::Permissions::from_mode(0o751)).unwrap();
        symlink("../missing", src.join("dangling")).unwrap();
        let copy = || copy_tree(&fs, Path::new("src"), Path::new("dst"));
        copy().unwrap().unwrap();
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
        assert!(copy().is_none());
        assert_eq!(fs::read(dst.join("a:b")).unwrap(), b"body");
    }
    #[test]
    fn unreadable_source_falls_back_before_creation() {
        let dir = tempfile::tempdir().unwrap();
        let fs = vnfs::posix::Posix::new(dir.path()).unwrap();
        let src = dir.path().join("src");
        fs::create_dir(&src).unwrap();
        let file = src.join("private");
        fs::write(&file, b"secret").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&file).is_ok() {
            return; // Privileged test runner.
        }
        assert!(copy_tree(&fs, Path::new("src"), Path::new("dst")).is_none());
        assert!(!dir.path().join("dst").exists());
    }

    #[test]
    fn unsupported_tree_falls_back_before_creation() {
        let dir = tempfile::tempdir().unwrap();
        let fs = vnfs::posix::Posix::new(dir.path()).unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/regular"), b"body").unwrap();
        let _listener = UnixListener::bind(dir.path().join("src/socket")).unwrap();
        assert!(copy_tree(&fs, Path::new("src"), Path::new("dst")).is_none());
        assert!(!dir.path().join("dst").exists());
    }
}
