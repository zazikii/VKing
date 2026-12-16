# Choose where a VM's disk goes — design

## Intent

Let a user put a new VM's disk in a folder of their choice (for example on another drive)
instead of always `/var/lib/libvirt/images`, and refuse folders where the disk could not be
created or the VM could not start, with an error that says how to fix it.

## How it works today

- Settings already has **Default VM disk storage directory**, saved without any check.
- The Create VM wizard always uses that default; there is no per-VM choice, and the review
  page does not show where the disk goes.
- `ensure_storage_pool` (worker) turns any folder into a libvirt `dir` pool on first use
  (`default` for `/var/lib/libvirt/images`, `vking-<folder>` otherwise), so libvirt already
  creates and deletes the disks.
- The Windows auto-installer uploads its answer disc into the system disk's own folder, so it
  follows the chosen folder with no change.
- The wizard's btrfs CoW notice always names `/var/lib/libvirt/images`.

Under `qemu:///system` QEMU runs as a separate account (`libvirt-qemu` here). Disks in folders
that account cannot enter, or on filesystems that cannot give it the file (exFAT, FAT, NTFS),
are created fine but the VM never starts ("Permission denied"). Auto-mounted drives under
`/run/media/<user>` hit the first problem (that folder is `0750` + an ACL for the user only).

## Goals

- Per-VM **Disk folder** in wizard step 2, prefilled from the Settings default.
- The Settings default is checked on Save when it changed.
- Checks: full path; exists; is a folder; filesystem not read-only; you can write to it (or
  libvirt already has a pool there); free space ≥ the full disk size; under `qemu:///system`,
  QEMU's account can enter every folder on the way (mode bits and POSIX ACLs) and, on
  exFAT/FAT/NTFS, can write in the folder.
- Every refusal names the problem and the fix.
- Unchanged for people who never change the folder.

## Non-goals / anti-goals

- No `sudo`, ACL changes or chowns by VKing. Fix hints never suggest opening `$HOME`.
- No change to how existing VMs, pools or disk deletion work.
- No new crate dependencies; no GTK ≥ 4.16 API.

## Approaches

1. **Check in the UI only** (wizard and Settings call a core function directly). Cannot see
   libvirt's pools, so a root-owned folder that is already a libvirt pool would be refused.
2. **Check inside `create_qcow2_volume`** in the worker. Covers every caller, but runs file
   system I/O on the libvirt worker thread and gives no early feedback in step 2.
3. **Pure check in core plus a `Backend::check_storage_dir` method** (chosen). Core holds the
   logic as a pure function over a probed snapshot of the folder (testable without a real
   drive); the libvirt backend supplies "is there a pool here" and "which account runs QEMU",
   and runs the file system probe on the caller's thread. The wizard calls it on step 2 Next
   and again just before creating the disk; Settings calls it on Save.

## Rules (decided)

- **Refuse, do not warn,** when QEMU could not use the folder (user's choice). The message
  lists every QEMU problem found, each with its fix (mount the drive somewhere QEMU can reach,
  for example under `/mnt` via `/etc/fstab`; use ext4/btrfs/xfs for VM disks).
- **Free space:** available-to-non-root bytes (`f_bavail`) must be ≥ the full virtual disk
  size, because the qcow2 file grows to it and QEMU writes as a non-root account.
- **The default folder `/var/lib/libvirt/images`:** libvirt creates and owns it, so only the
  read-only and free-space checks apply (on the nearest existing parent if it does not exist
  yet). Nothing else changes for people who never change the folder.
- **A folder libvirt already has a pool for:** the "you can write to it" check is skipped
  (libvirt writes the volume, not you); QEMU checks still apply, because VKing creates pools
  on its own and a pool is no proof QEMU can use the folder.
- **Which account runs QEMU:** only under `qemu:///system`. `user =` in
  `/etc/libvirt/qemu.conf` (a name, `+uid`, or `root`) wins; otherwise the existing
  `detect_qemu_user` guess. Root, or no account found, skips the QEMU checks (no false
  refusals).
- **btrfs notice:** moves to the review step and names the chosen folder.
- **Review step:** shows the disk path and the free space in that folder.

## Left to the builder

Message wording, widget layout within step 2, and test layout.
