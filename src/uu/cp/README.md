<!-- markdownlint-disable first-line-heading -->
<!-- spell-checker:ignore (markdown) markdownlint -->

# Feature list

<!-- spell-checker:ignore (options) linkgs reflink -->

## To Do

- [ ] cli-symbolic-links
- [ ] context
- [ ] copy-contents
- [ ] sparse

## Completed

- [x] archive
- [x] attributes-only
- [x] backup
- [x] dereference
- [x] force (Not implemented on Windows)
- [x] interactive
- [x] link
- [x] no-clobber
- [x] no-dereference
- [x] no-dereference-preserve-links
- [x] no-preserve
- [x] no-target-directory
- [x] one-file-system
- [x] parents
- [x] paths
- [x] preserve
- [x] preserve-default-attributes
- [x] recursive
- [x] reflink
- [x] remove-destination (On Windows, current only works for writeable files)
- [x] strip-trailing-slashes
- [x] suffix
- [x] symbolic-link
- [x] target-directory
- [x] update
- [x] verbose
- [x] version

## Experimental recursive NFS copy on Linux

For a stable source and a new destination directory on the same NFSv4.2
mount, plain `cp -R` can batch directory discovery, file copies, link
creation and final permissions. This requires the development version of
vnfs with `TreeBuildMode`, link entries and metadata support. The regular
`vnfs` build still works with the pinned release. To try the development
path in a disposable checkout with a local vnfs repository:

```sh
RUSTFLAGS="--cfg vnfs_tree" cargo build --release -p uu_cp --features vnfs \
  --config "patch.crates-io.vnfs.path='$HOME/vnfs/crates/vnfs'"
VNFS_IMPL=nfs VNFS_CP_TREE=1 VNFS_PROFILE=1 target/release/cp -R source new-directory
```

Look for `cp_vfsi_method=tree` in the profile. Use a trusted, quiescent
namespace with ordinary Unix permissions. The direct client has a separate
cache from the kernel. Default ACLs and concurrent changes can affect results.
The planner accepts up to 100,000 entries, depth 128 and 64 MiB of paths.
The port opens source files in batches to check readability before creating
output. Existing destinations, archive mode, special files, sparse files
detected in automatic mode and unsupported options stay on the normal path. After the build
starts, failures may leave partial output and the copy is never replayed.
