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
`vnfs` feature includes the tree planner. It uses `TreeBuilder::add_trees_with`
for bounded discovery, link resolution and readability checks. cp selects
which entries and attributes to copy before any writes.

```sh
cargo build --release -p uu_cp --features vnfs
export VNFS_IMPL=nfs VNFS_CP_TREE=1 VNFS_PROFILE=1
target/release/cp -R source new-directory
target/release/cp -R docs images existing-directory/
target/release/cp -Rn docs existing-directory/
target/release/cp -R -t existing-directory/ docs images
target/release/cp -RT --preserve=mode,timestamps source exact-target
target/release/cp -R --preserve=links source new-copy
```

TreeBuilder requires both `VNFS_IMPL=nfs` and `VNFS_CP_TREE=1`. Look for
`cp_vfsi_method=tree` in the profile. Set `VNFS_CP_TREE=0` to disable it.

An existing directory receives one subtree per basename, including with `-t`.
With `-T`, the destination itself becomes the root. Independent sources share
one build. By default, existing regular files retain permissions and hard
links during overwrite. With `-n` they are skipped. Unrelated entries remain.

- `--preserve=mode` copies ordinary Unix permissions without applying the
  process umask. Detected source ACLs use the regular copy path.
- `--preserve=timestamps` copies access and modification times. Directory
  times are applied after the children. Symlinks use the regular path.
- `--preserve=links` copies a regular file once and recreates its hard links
  across source directories. This requires new output subtrees and hard-link
  support. Existing subtrees, `-n` and symlinks use the regular path.

These attributes can be combined. Requests for ownership, extended attributes
or security contexts, including `-p` and `-a`, use the regular path.

Use a trusted, stable namespace with ordinary Unix permissions. The direct
client and kernel have separate caches. Default ACLs and concurrent changes
can affect results. The planner checks source readability before writing
and allows up to 100,000 source files and links. Each side is limited to
116,384 entries including directories, depth 128 and 64 MiB of paths.
The dedicated NFS session rejects symlink expansion during path recovery
and allows 30 seconds per RPC.
This cannot prevent replacement by another directory or hard link. Do not
enable it when other writers can change the source or destination namespace.
Duplicate output names, overlapping inputs and outputs, link conflicts,
special files, detected sparse files and
unsupported options use the normal copy path. Once the build starts, errors
can leave partial files and the copy is never replayed.

## Staged server copies on Linux

With `VNFS_IMPL=nfs VNFS_CP_SERVER_COPY=1`, a batch of independent regular
files targeting fresh names on one NFSv4.2 mount can use `vstage_copy`.
The SDK reserves private siblings exclusively. As cp reaches each operand,
it publishes the completed file by creating a hard link through the kernel
mount. A racing destination is never replaced by this publication. Skipped
stages are discarded. Failed or uncertain copies stop the batch without
replay. A crash or an ambiguous reply may leave a private file behind.

Both staged and recursive server copies require `--sparse=auto` and
`--reflink=auto` (the defaults). The server controls whether it creates holes
or shares extents.

Use only with a trusted, stable directory and hard-link support. The direct
client and the kernel do not share cached data or metadata.
