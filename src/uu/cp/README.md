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

Plain `cp -R` can batch directory discovery, file copies, link creation and
final permissions on a single NFSv4.2 mount with server-side COPY. The
experimental path requires a development checkout of vnfs with
`TreeBuildMode::MergeOverwrite`. The normal build uses the pinned release.

```sh
RUSTFLAGS="--cfg vnfs_tree" cargo build --release -p uu_cp --features vnfs \
  --config "patch.crates-io.vnfs.path='$HOME/vnfs/crates/vnfs'"
export VNFS_IMPL=nfs VNFS_CP_TREE=1 VNFS_PROFILE=1
target/release/cp -R source new-directory
target/release/cp -R docs images existing-directory/
target/release/cp -Rn docs existing-directory/
```

Look for `cp_vfsi_method=tree` in the profile. An existing directory receives
one subtree per source basename. Independent sources share a single build.
Regular files are overwritten in place, preserving permissions and hard
links. With `-n`, existing regular files are skipped. Unrelated entries remain.

Use a trusted, stable namespace with ordinary Unix permissions. The direct
client and kernel have separate caches. Default ACLs and concurrent changes
can affect results. The planner checks source readability before writing
and limits each side to 100,000 entries, depth 128 and 64 MiB of paths.
Duplicate output names, overlapping inputs and outputs, link conflicts,
special files, sparse files detected in automatic mode, archive mode and
unsupported options use the normal copy path. Once the build starts, errors
can leave partial files and the copy is never replayed.
