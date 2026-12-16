# Storage Folder Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let users pick the folder a new VM's disk goes in (wizard, with the Settings default as the starting value) and refuse folders where the disk can't be created or QEMU couldn't use it.

**Architecture:** A new GTK-free `vmui_core::storage` module probes a folder once (stat, statvfs/statfs, `access`, POSIX ACL xattrs) into a plain snapshot and judges it with a pure function, so every rule is unit-tested without real drives. `Backend::check_storage_dir` adds what only libvirt knows (is there a pool for this folder, does QEMU run as a separate account). The wizard calls it on step 2 Next and again right before creating the disk; Settings calls it on Save when the folder changed.

**Tech Stack:** Rust 2024, `libc` (already a core dependency), `virt` 0.4, gtk4-rs with `v4_14`.

**Spec:** `docs/superpowers/specs/2026-12-16-storage-folder-design.md`

## Global Constraints

- GTK floor 4.14 (`v4_14`); no API that needs GTK 4.16+.
- No new crate dependencies (no `tempfile`; tests use `std::env::temp_dir()` + `std::process::id()`).
- VKing never runs `sudo`, changes ACLs or chowns; fix hints never suggest opening `$HOME`.
- Default folder stays `/var/lib/libvirt/images` (`capabilities::DEFAULT_STORAGE_DIR`); for it only the read-only and free-space checks apply.
- Work and commit on `main`; author `Zaziki <moritz@wielers.eu>` via `git -c user.email=moritz@wielers.eu`; commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. No push.
- Version bump to `0.3.2` with `scripts/bump-version.sh 0.3.2`.
- `export PATH=$HOME/.cargo/bin:$PATH` before cargo.

## Review Focus

- **Folder reached through a symlink** (e.g. `~/vms` → a drive): QEMU must be able to enter the symlink's parents *and* the target's parents; refuse naming the folder it can't enter. Test: `refuses_folder_behind_closed_symlink_target` (Task 1).
- **Fresh install where `/var/lib/libvirt/images` doesn't exist yet:** must not be refused; free space comes from the nearest existing parent. Test: `default_folder_missing_uses_nearest_parent` (Task 1).
- **`user = "+0"` or `"root"` in qemu.conf:** QEMU runs as root, no QEMU refusal. Test: `qemu_conf_root_user_means_no_separate_account` (Task 1).
- **User presses Back while the step-2 check runs:** the late result must not jump the wizard to step 3. Guard: act on the result only while the current step is still 2 (Task 3, reviewed by reading).
- **Saving unrelated Settings with an old, now-invalid folder:** must not be blocked. Rule: check the folder only when it differs from the saved one (Task 3, reviewed by reading).

---

### Task 1: Core folder check (`vmui_core::storage`)

**Files:**
- Create: `crates/core/src/storage.rs` (logic + `#[cfg(test)] mod tests`)
- Modify: `crates/core/src/lib.rs` (`pub mod storage;`), `crates/core/src/error.rs` (new variant)

**Interfaces:**
- Produces (all in `vmui_core::storage`):
  - `pub const GIB: u64 = 1 << 30;`
  - `pub fn format_gib(bytes: u64) -> String` — one decimal, e.g. `"30.5 GiB"`, `"64.0 GiB"`.
  - `pub struct QemuAccount { pub name: String, pub uid: u32, pub gids: Vec<u32> }` with `pub fn detect() -> Option<QemuAccount>`: `user =` from `/etc/libvirt/qemu.conf` (`name`, `+uid`, `root`) wins, else `capabilities::detect_qemu_user()`; looked up with `getpwnam_r`/`getpwuid_r` + `getgrouplist`; `None` when uid is 0 or lookup fails.
  - `pub struct StorageContext { pub libvirt_pool_exists: bool, pub qemu_account: Option<QemuAccount> }` (`Default`), with `pub fn for_uri(uri: &str, libvirt_pool_exists: bool) -> StorageContext` (detects the account only for `qemu:///system`).
  - `pub struct StorageReport { pub free_bytes: Option<u64>, pub btrfs_cow_enabled: bool }`
  - `pub enum StorageDirError` (`thiserror`, `Clone, PartialEq`): `Empty`, `NotAbsolute(PathBuf)`, `Missing(PathBuf)`, `NotADirectory(PathBuf)`, `ReadOnly(PathBuf)`, `NotWritable(PathBuf)`, `NotEnoughSpace { dir: PathBuf, needed_bytes: u64, free_bytes: u64 }`, `QemuCannotUse { dir: PathBuf, account: String, cannot_enter: Option<PathBuf>, foreign_fs: Option<&'static str> }`.
  - `pub fn check_storage_dir(dir: &Path, needed_bytes: u64, ctx: &StorageContext) -> Result<StorageReport, StorageDirError>`
  - `CoreError::Storage(#[from] StorageDirError)` displayed as `{0}`.
- Private, unit-tested: `parse_qemu_conf_user(conf: &str) -> Option<String>` (raw value incl. `+0`), `parse_posix_acl_xattr(bytes: &[u8]) -> Option<Vec<AclEntry>>`, `account_may(perm: &PermSnapshot, account: &QemuAccount, want: u32) -> bool`, `probe_dir(dir: &Path) -> DirProbe`, `evaluate(dir: &Path, probe: &DirProbe, needed_bytes: u64, ctx: &StorageContext) -> Result<StorageReport, StorageDirError>`.

Rules `evaluate` applies, in order: `Empty`/`NotAbsolute` (done before probing); default folder → only read-only + free space (on nearest existing parent if missing); otherwise `Missing`, `NotADirectory`, `ReadOnly` (`ST_RDONLY`), `NotWritable` (`access(W_OK|X_OK)` fails and `!libvirt_pool_exists`), `NotEnoughSpace` (`f_bavail * f_frsize < needed_bytes`; skipped when statvfs failed), then with a QEMU account: first folder on the literal or canonical path (from `/` down to `dir`) it can't enter (`--x`), and on exFAT/FAT/NTFS (`f_type` `0x2011_BAB0`, `0x4d44`, `0x7366_746e`, `0x5346_544e`) whether it can write in `dir` (`-wx`). Both QEMU problems go into one `QemuCannotUse`.

ACL rules (acl(5)): owner → owner bits; matching `ACL_USER` → entry & mask; any matching owning-group/`ACL_GROUP` entry granting it (& mask) → yes, else if any group matched → no; else other bits. Without an ACL, plain mode bits. xattr `system.posix_acl_access`: `u32` version 2, then 8-byte entries `u16 tag, u16 perm, u32 id` (LE); tags `USER_OBJ=1, USER=2, GROUP_OBJ=4, GROUP=8, MASK=0x10, OTHER=0x20`.

Message copy (exact):
- `Empty`: `Choose a folder for the VM disk.`
- `NotAbsolute`: `The disk folder must be a full path starting with '/': {p}`
- `Missing`: `The disk folder {p} does not exist. Create it first, or pick another folder.`
- `NotADirectory`: `{p} is not a folder.`
- `ReadOnly`: `{p} is on a read-only filesystem. Pick a folder on a drive VKing can write to.`
- `NotWritable`: `You can't write to {p}. Pick a folder you own, or give your account write access to it.`
- `NotEnoughSpace`: `Not enough free space in {p}: the disk can grow to {needed}, but only {free} is free. Pick a smaller disk or another folder.`
- `QemuCannotUse`: `VMs could not start from {p}: QEMU runs as '{account}'.` then per problem a line `• It can't enter {q}. Pick a folder QEMU can reach, for example on a drive mounted under /mnt through /etc/fstab.` and/or `• The drive is {fs}, which can't give the disk file to '{account}', so QEMU couldn't write to it. Use a drive formatted as ext4, btrfs or xfs.`

- [ ] **Step 1: Write the failing tests** in `storage.rs` `mod tests` (temp dirs `std::env::temp_dir().join(format!("vking-storage-{}-{tag}", std::process::id()))`, removed at the end):
  - `rejects_empty_and_relative_paths`: `check_storage_dir(Path::new(""), 0, &ctx)` → `Err(Empty)`; `"vms"` → `Err(NotAbsolute(_))`.
  - `missing_folder_and_file_are_refused`: missing temp path → `Err(Missing(_))`; a temp file → `Err(NotADirectory(_))`.
  - `writable_temp_folder_passes_and_reports_free_space`: needed 0 → `Ok(r)` with `r.free_bytes.is_some()`.
  - `needs_free_space_for_the_full_disk`: needed `u64::MAX` → `Err(NotEnoughSpace { .. })`, and its message contains `"Pick a smaller disk"`.
  - `not_writable_unless_libvirt_has_a_pool`: synthetic `DirProbe` (directory, `user_can_write: false`) → `Err(NotWritable(_))`; same with `libvirt_pool_exists: true` → `Ok(_)`.
  - `read_only_filesystem_is_refused`: synthetic probe `read_only: true` → `Err(ReadOnly(_))`, also for the default folder.
  - `default_folder_missing_uses_nearest_parent`: synthetic probe for `/var/lib/libvirt/images` with `kind: Missing`, `user_can_write: false`, free 500 GiB → `Ok(_)`; free 10 GiB with needed 64 GiB → `Err(NotEnoughSpace { .. })`.
  - `parses_posix_acl_xattr`: bytes for `user::rwx, user:1000:r-x, group::r-x, mask::r-x, other::---` → 5 entries; version 1 or truncated → `None`.
  - `acl_rules_match_acl5`: `/run/media/zaziki`-like snapshot (root:root `0o750`, ACL above) → `account_may(.., uid 952, X) == false`, uid 1000 → `true`; plain `0o755` → 952 may enter; `0o700` owned by 952 → may; group entry with mask `---` → may not.
  - `qemu_problems_are_reported_together`: synthetic probe on exFAT (`foreign_fs: Some("exFAT")`, dir `0o755` uid 1000) under a parent 952 can't enter → `Err(QemuCannotUse { cannot_enter: Some(parent), foreign_fs: Some("exFAT"), .. })`; message contains both `It can't enter` and `ext4, btrfs or xfs`.
  - `refuses_folder_behind_closed_symlink_target`: real `tmp/closed` (`0o700`) / `inner`, symlink `tmp/link` → `tmp/closed/inner`; `check_storage_dir(link, 0, ctx with QemuAccount { uid: 4242, gids: vec![4242], .. })` → `QemuCannotUse` with `cannot_enter == Some(tmp/closed)` (skip the test when `geteuid() == 0`).
  - `qemu_conf_root_user_means_no_separate_account`: `parse_qemu_conf_user("user = \"+0\"\n") == Some("+0")`, `"#user = \"x\""` → `None`; resolving `"+0"` and `"root"` gives no account.
  - `format_gib_rounds_to_one_decimal`: `format_gib(64 * GIB) == "64.0 GiB"`, `format_gib(GIB / 2 * 61) == "30.5 GiB"`.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p vmui-core storage::`
Expected: compile errors (module not defined).

- [ ] **Step 3: Implement `crates/core/src/storage.rs`** per the Interfaces, rules and copy above; register `pub mod storage;` in `lib.rs`; add `CoreError::Storage`. Every `unsafe` libc call gets a `// SAFETY:` comment like `capabilities.rs`. Reuse `capabilities::check_btrfs_cow` for `btrfs_cow_enabled`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p vmui-core storage::` — Expected: all pass. Then `cargo clippy -p vmui-core --all-targets -- -D warnings` — Expected: no warnings.

- [ ] **Step 5: Commit** `core: check a VM disk folder (exists, writable, free space, QEMU can use it)`

### Task 2: `Backend::check_storage_dir`

**Files:**
- Modify: `crates/core/src/backend.rs`, `crates/core/src/libvirt/worker.rs`, `crates/core/src/libvirt/mod.rs` (tests), `crates/core/src/auto_install.rs` (`FakeBackend`)

**Interfaces:**
- Consumes: Task 1's `check_storage_dir`, `StorageContext::for_uri`, `StorageReport`, `CoreError::Storage`.
- Produces: trait method `fn check_storage_dir(&self, dir: &Path, needed_bytes: u64) -> CoreResult<StorageReport>;` — "Check that a new disk of `needed_bytes` can live in `dir` and that QEMU could use it."

`LibvirtBackend` keeps its URI (`uri: String` field). Its impl asks the worker `WorkerCmd::HasStoragePool { dir, reply }` (`conn.lookup_storage_pool_by_target_path(..).is_ok()`), builds `StorageContext::for_uri(&self.uri, pool)`, then runs the file system check on the caller's thread (never on the worker). `FakeBackend` returns `unimplemented!()` like its other unused methods.

- [ ] **Step 1: Write the failing tests** in `libvirt/mod.rs` `mod tests` (`test:///default`):
  - `custom_folder_disk_is_created_in_its_own_pool_and_deletable`: temp dir `T`; `create_qcow2_volume(T, "vking-test-folder.qcow2", 1)` → `T.join("vking-test-folder.qcow2")`; `check_storage_dir(T, GIB)` → `Ok(_)`; `delete_volume(that path)` → `Ok(())`.
  - `check_storage_dir_refuses_missing_folder`: `/nonexistent/vking-test` → `Err(e)` with `e.to_string().contains("does not exist")`.
  - `known_pool_waives_the_write_check`: skip when `geteuid() == 0`; `check_storage_dir("/usr", 0)` → `Err(e)` containing `"You can't write"`; after `create_qcow2_volume("/usr", "vking-test-usr.qcow2", 1)` (test driver, nothing written) → `Ok(_)`.

- [ ] **Step 2: Run them and see them fail** — `cargo test -p vmui-core libvirt::tests` → compile error (no method).

- [ ] **Step 3: Implement** the trait method, `WorkerCmd::HasStoragePool`, its `handle_command` arm, the `uri` field, and the `FakeBackend` stub.

- [ ] **Step 4: Run them and see them pass** — `cargo test -p vmui-core` → all pass.

- [ ] **Step 5: Commit** `core: Backend::check_storage_dir (libvirt pool + QEMU account aware)`

### Task 3: Wizard disk folder and Settings check

**Files:**
- Modify: `crates/app/src/create_wizard.rs`, `crates/app/src/settings_dialog.rs`, `crates/app/src/window.rs`

**Interfaces:**
- Consumes: `Backend::check_storage_dir`, `storage::{GIB, format_gib, StorageReport, StorageContext, check_storage_dir}`.
- Produces: `open_settings_dialog(parent, settings_state, backend: Option<Arc<dyn Backend>>, uri, on_open_setup, on_open_shortcuts, on_update_finished)` (new third parameter).

Wizard:
- Step 2, after the vCPU/RAM/Disk row: heading `Disk folder`; row of an `Entry` (text = `defaults.default_storage_dir`, `hexpand`) and `Browse...` (`FileDialog::select_folder`, title `Select VM Disk Folder`); `text-secondary` hint `New disks go here, in a libvirt storage pool. Set the default in Settings.`
- `build_spec` takes `storage_dir` from that entry (trimmed; no fallback).
- Step 2 Next, after the name check: Next insensitive with label `Checking...`; on a thread `backend.check_storage_dir(&dir, disk_size_gib.saturating_mul(GIB))`; on the reply restore `Next`; act only if the current step is still 2: `Ok(report)` → keep it in `Rc<RefCell<Option<StorageReport>>>`, go to step 3; `Err(e)` → error banner with `e.to_string()`.
- The btrfs banner moves from step 2 to step 4 (above the fallback banner); shown when `report.btrfs_cow_enabled`; text names the chosen folder; command `sudo chattr +C '<folder>'`.
- Review adds `Folder:   {dir} ({format_gib(free)} free)` after the Disk line (`(free space unknown)` when `None`).
- Create thread: call `check_storage_dir` again before `create_qcow2_volume`; its error surfaces as `Failed to create VM: …`.

Settings:
- Hint under the folder row: `New VMs put their disks here unless you pick another folder when creating one.`
- Save: if the folder differs from the saved one, button insensitive + status `Checking folder...`, check on a thread (`backend.check_storage_dir(dir, 0)`, or without a backend `storage::check_storage_dir(dir, 0, &StorageContext::for_uri(&uri, false))`), save on `Ok`, status `Not saved: {e}` on `Err`; otherwise save at once as today.
- `window.rs` passes `st.borrow().backend.clone()` when opening Settings.

- [ ] **Step 1: Build** — `cargo build -p vmui-app` → compiles.
- [ ] **Step 2: Lint** — `cargo clippy --workspace --all-targets -- -D warnings` → no warnings.
- [ ] **Step 3: Smoke run** — `timeout 8 cargo run -p vmui-app -- --uri test:///default` starts without panics in the log.
- [ ] **Step 4: Commit** `app: pick the disk folder per VM in the wizard; check it there and in Settings`

### Task 4: Docs and release 0.3.2

**Files:**
- Modify: `README.md`, `docs/ARCHITECTURE.md`, `docs/TROUBLESHOOTING.md`, `Cargo.toml`, `Cargo.lock`

- [ ] **Step 1: Docs.** README: wizard step 2 mentions the disk folder; a short "Disk folder" note with the checks and the `/run/media` + exFAT caveat; test-suite sentence mentions folder checks. ARCHITECTURE: a "Storage folders" section (pool per folder, `storage::check_storage_dir` probe/evaluate split, `Backend::check_storage_dir`, default-folder rule). TROUBLESHOOTING: "VM disks on another drive" with the `/etc/fstab` mount example (`UUID=… /mnt/vms ext4 defaults,nofail 0 2`) and why exFAT/FAT/NTFS don't work.
- [ ] **Step 2: Bump** — `scripts/bump-version.sh 0.3.2` → prints `0.3.1 -> 0.3.2`.
- [ ] **Step 3: Verify** — `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` → all clean/passing.
- [ ] **Step 4: Commit** `release: v0.3.2 (choose the VM disk folder, checked before use)`
