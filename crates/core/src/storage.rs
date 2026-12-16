//! Checks a folder before VKing puts a new VM disk in it: it must exist, be writable, have room
//! for the whole disk, and (under `qemu:///system`) be usable by the account QEMU runs as.
//!
//! [`probe_dir`] reads the folder once into a plain [`DirProbe`]; [`evaluate`] judges that
//! snapshot without touching the file system, so every rule is testable without real drives.

use std::ffi::CString;
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::capabilities::{DEFAULT_STORAGE_DIR, check_btrfs_cow, detect_qemu_user};

/// One gibibyte, the unit VM disk sizes are given in.
pub const GIB: u64 = 1 << 30;

const MAY_EXEC: u32 = 1;
const MAY_WRITE: u32 = 2;

/// Quote `s` for a POSIX shell command line the user may paste (e.g. into `sudo`).
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Bytes as GiB with one decimal, e.g. `30.5 GiB`.
pub fn format_gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

/// The account libvirt runs QEMU as under `qemu:///system`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuAccount {
    pub name: String,
    pub uid: u32,
    /// Primary and supplementary groups.
    pub gids: Vec<u32>,
}

impl QemuAccount {
    /// `user =` in `/etc/libvirt/qemu.conf` (a name, `+uid` or `root`) wins; otherwise the
    /// dedicated account guessed by [`detect_qemu_user`]. `None` for root or an unknown account,
    /// so VKing never refuses a folder on a guess.
    pub fn detect() -> Option<QemuAccount> {
        let spec = qemu_user_spec(std::fs::read_to_string("/etc/libvirt/qemu.conf"))?;
        resolve_qemu_account(&spec)
    }

    /// The account for the uid/gid libvirt reports in its DAC security label (what QEMU really
    /// runs as, including qemu.conf's `group =`). `None` for root.
    pub fn from_ids(uid: u32, gid: u32) -> Option<QemuAccount> {
        if uid == 0 {
            return None;
        }
        let name = lookup_user_by_uid(uid).map(|(name, _, _)| name);
        let gids = name
            .as_deref()
            .map_or_else(|| vec![gid], |name| group_list(name, gid));
        Some(QemuAccount {
            name: name.unwrap_or_else(|| format!("uid {uid}")),
            uid,
            gids,
        })
    }
}

/// The qemu.conf `user` value, or the dedicated-account guess when qemu.conf has none or is
/// absent. A qemu.conf that exists but can't be read (root-only on some distros) means the
/// account is unknown: guessing could refuse folders for someone who set `user = "root"`.
fn qemu_user_spec(conf: std::io::Result<String>) -> Option<String> {
    match conf {
        Ok(text) => parse_qemu_conf_user(&text).or_else(detect_qemu_user),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => detect_qemu_user(),
        Err(_) => None,
    }
}

/// `(uid, gid)` from the `dac` security model's `<baselabel>` (`+952:+952`) in libvirt's
/// capabilities XML.
pub(crate) fn parse_dac_baselabel(caps_xml: &str) -> Option<(u32, u32)> {
    let doc = roxmltree::Document::parse(caps_xml).ok()?;
    let secmodel = doc.descendants().find(|n| {
        n.has_tag_name("secmodel")
            && n.children()
                .any(|c| c.has_tag_name("model") && c.text().map(str::trim) == Some("dac"))
    })?;
    let labels: Vec<_> = secmodel
        .children()
        .filter(|c| c.has_tag_name("baselabel"))
        .collect();
    let label = labels
        .iter()
        .find(|l| l.attribute("type") == Some("kvm"))
        .or(labels.first())?
        .text()?;
    let (uid, gid) = label.trim().split_once(':')?;
    let id = |s: &str| s.trim().trim_start_matches('+').parse::<u32>().ok();
    Some((id(uid)?, id(gid)?))
}

/// What libvirt knows about a folder and who will use it.
#[derive(Debug, Clone, Default)]
pub struct StorageContext {
    /// libvirt already has a storage pool whose target is this folder.
    pub libvirt_pool_exists: bool,
    /// The separate account QEMU runs as; `None` when QEMU runs as you (or as root).
    pub qemu_account: Option<QemuAccount>,
}

impl StorageContext {
    /// Context for the libvirt connection `uri`: only `qemu:///system` runs QEMU as a
    /// separate account.
    pub fn for_uri(uri: &str, libvirt_pool_exists: bool) -> StorageContext {
        Self::for_libvirt(uri, libvirt_pool_exists, None)
    }

    /// Like [`Self::for_uri`], preferring the uid/gid libvirt itself reports for QEMU
    /// (see [`QemuAccount::from_ids`]) over reading qemu.conf.
    pub fn for_libvirt(
        uri: &str,
        libvirt_pool_exists: bool,
        dac_label: Option<(u32, u32)>,
    ) -> StorageContext {
        let qemu_account = if uri == "qemu:///system" {
            dac_label.map_or_else(QemuAccount::detect, |(uid, gid)| {
                QemuAccount::from_ids(uid, gid)
            })
        } else {
            None
        };
        StorageContext {
            libvirt_pool_exists,
            qemu_account,
        }
    }
}

/// What a successful check learned about the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageReport {
    /// Bytes free for non-root writers; `None` if the file system could not be asked.
    pub free_bytes: Option<u64>,
    /// The folder is on btrfs with copy-on-write still on.
    pub btrfs_cow_enabled: bool,
}

/// Why a folder can't hold a new VM disk. Each message says what to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageDirError {
    Empty,
    NotAbsolute(PathBuf),
    Missing(PathBuf),
    NotADirectory(PathBuf),
    ReadOnly(PathBuf),
    NotWritable(PathBuf),
    NotEnoughSpace {
        dir: PathBuf,
        needed_bytes: u64,
        free_bytes: u64,
    },
    QemuCannotUse {
        dir: PathBuf,
        account: String,
        /// The first folder on the way that QEMU's account can't enter.
        cannot_enter: Option<PathBuf>,
        /// Set when the drive's file system (exFAT, FAT, NTFS) can't give the disk to QEMU.
        foreign_fs: Option<&'static str>,
    },
}

impl fmt::Display for StorageDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "Choose a folder for the VM disk."),
            Self::NotAbsolute(p) => write!(
                f,
                "The disk folder must be a full path starting with '/': {}",
                p.display()
            ),
            Self::Missing(p) => write!(
                f,
                "The disk folder {} does not exist. Create it first, or pick another folder.",
                p.display()
            ),
            Self::NotADirectory(p) => write!(f, "{} is not a folder.", p.display()),
            Self::ReadOnly(p) => write!(
                f,
                "{} is on a read-only filesystem. Pick a folder on a drive VKing can write to.",
                p.display()
            ),
            Self::NotWritable(p) => write!(
                f,
                "You can't write to {}. Pick a folder you own, or give your account write access to it.",
                p.display()
            ),
            Self::NotEnoughSpace {
                dir,
                needed_bytes,
                free_bytes,
            } => write!(
                f,
                "Not enough free space in {}: the disk can grow to {}, but only {} is free. \
                 Pick a smaller disk or another folder.",
                dir.display(),
                format_gib(*needed_bytes),
                format_gib(*free_bytes)
            ),
            Self::QemuCannotUse {
                dir,
                account,
                cannot_enter,
                foreign_fs,
            } => {
                write!(
                    f,
                    "VMs could not start from {}: QEMU runs as '{account}'.",
                    dir.display()
                )?;
                if let Some(blocker) = cannot_enter {
                    write!(
                        f,
                        "\n• It can't enter {}. Pick a folder QEMU can reach, for example on a \
                         drive mounted under /mnt through /etc/fstab.",
                        blocker.display()
                    )?;
                }
                if let Some(fs) = foreign_fs {
                    write!(
                        f,
                        "\n• The drive is {fs}, which can't give the disk file to '{account}', \
                         so QEMU couldn't write to it. Use a drive formatted as ext4, btrfs or xfs."
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for StorageDirError {}

/// Check that a new disk of `needed_bytes` can be created in `dir` and used by QEMU.
pub fn check_storage_dir(
    dir: &Path,
    needed_bytes: u64,
    ctx: &StorageContext,
) -> Result<StorageReport, StorageDirError> {
    if dir.as_os_str().is_empty() {
        return Err(StorageDirError::Empty);
    }
    if !dir.is_absolute() {
        return Err(StorageDirError::NotAbsolute(dir.to_path_buf()));
    }
    evaluate(dir, &probe_dir(dir), needed_bytes, ctx)
}

fn is_default_storage_dir(dir: &Path) -> bool {
    dir == Path::new(DEFAULT_STORAGE_DIR)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirKind {
    Missing,
    NotADirectory,
    /// Exists, but you can't look at it (a parent folder keeps you out).
    Unreachable,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AclTag {
    UserObj,
    User,
    GroupObj,
    Group,
    Mask,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AclEntry {
    tag: AclTag,
    /// `rwx` bits (`r` = 4, `w` = 2, `x` = 1).
    perm: u32,
    id: u32,
}

/// Owner, mode and access ACL of one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PermSnapshot {
    path: PathBuf,
    uid: u32,
    gid: u32,
    mode: u32,
    acl: Option<Vec<AclEntry>>,
}

/// Everything the rules need to know about a folder, read once.
#[derive(Debug, Clone)]
struct DirProbe {
    kind: DirKind,
    read_only: bool,
    /// From the folder, or its nearest existing parent when it doesn't exist.
    free_bytes: Option<u64>,
    user_can_write: bool,
    foreign_fs: Option<&'static str>,
    dir_perm: Option<PermSnapshot>,
    /// Existing folders on the literal and the resolved path, `/` first.
    path_folders: Vec<PermSnapshot>,
    btrfs_cow_enabled: bool,
}

fn evaluate(
    dir: &Path,
    probe: &DirProbe,
    needed_bytes: u64,
    ctx: &StorageContext,
) -> Result<StorageReport, StorageDirError> {
    // libvirt creates and owns its default folder: only the drive itself can be in the way.
    let libvirt_default = is_default_storage_dir(dir);
    if !libvirt_default {
        match probe.kind {
            DirKind::Missing => return Err(StorageDirError::Missing(dir.to_path_buf())),
            DirKind::NotADirectory => {
                return Err(StorageDirError::NotADirectory(dir.to_path_buf()));
            }
            DirKind::Unreachable | DirKind::Directory => {}
        }
    }
    if probe.read_only {
        return Err(StorageDirError::ReadOnly(dir.to_path_buf()));
    }
    if !libvirt_default && !probe.user_can_write && !ctx.libvirt_pool_exists {
        return Err(StorageDirError::NotWritable(dir.to_path_buf()));
    }
    if let Some(free) = probe.free_bytes
        && free < needed_bytes
    {
        return Err(StorageDirError::NotEnoughSpace {
            dir: dir.to_path_buf(),
            needed_bytes,
            free_bytes: free,
        });
    }
    if !libvirt_default && let Some(account) = &ctx.qemu_account {
        let cannot_enter = probe
            .path_folders
            .iter()
            .find(|folder| !account_may(folder, account, MAY_EXEC))
            .map(|folder| folder.path.clone());
        // Without Linux owners, libvirt can't hand the disk file to QEMU: QEMU then needs
        // write access through the mount's own permissions.
        let foreign_fs = probe.foreign_fs.filter(|_| {
            !probe
                .dir_perm
                .as_ref()
                .is_some_and(|perm| account_may(perm, account, MAY_WRITE | MAY_EXEC))
        });
        if cannot_enter.is_some() || foreign_fs.is_some() {
            return Err(StorageDirError::QemuCannotUse {
                dir: dir.to_path_buf(),
                account: account.name.clone(),
                cannot_enter,
                foreign_fs,
            });
        }
    }
    Ok(StorageReport {
        free_bytes: probe.free_bytes,
        btrfs_cow_enabled: probe.btrfs_cow_enabled,
    })
}

/// Whether `account` has all of the `want` bits on a folder, following acl(5).
fn account_may(perm: &PermSnapshot, account: &QemuAccount, want: u32) -> bool {
    let grants = |bits: u32| bits & want == want;
    if account.uid == 0 {
        return true;
    }
    if account.uid == perm.uid {
        return grants((perm.mode >> 6) & 7);
    }
    let in_group = |gid: u32| account.gids.contains(&gid);
    let Some(acl) = &perm.acl else {
        return if in_group(perm.gid) {
            grants((perm.mode >> 3) & 7)
        } else {
            grants(perm.mode & 7)
        };
    };
    let mask = acl
        .iter()
        .find(|e| e.tag == AclTag::Mask)
        .map_or(7, |e| e.perm);
    if let Some(entry) = acl
        .iter()
        .find(|e| e.tag == AclTag::User && e.id == account.uid)
    {
        return grants(entry.perm & mask);
    }
    let mut group_matched = false;
    for entry in acl {
        let matches = match entry.tag {
            AclTag::GroupObj => in_group(perm.gid),
            AclTag::Group => in_group(entry.id),
            _ => false,
        };
        if matches {
            if grants(entry.perm & mask) {
                return true;
            }
            group_matched = true;
        }
    }
    if group_matched {
        return false;
    }
    let other = acl
        .iter()
        .find(|e| e.tag == AclTag::Other)
        .map_or(perm.mode & 7, |e| e.perm);
    grants(other)
}

/// Parse a `system.posix_acl_access` value: `u32` version 2, then 8-byte entries
/// (`u16` tag, `u16` perm, `u32` id), little-endian.
fn parse_posix_acl_xattr(bytes: &[u8]) -> Option<Vec<AclEntry>> {
    let (header, body) = bytes.split_at_checked(4)?;
    let (entries, rest) = body.as_chunks::<8>();
    if u32::from_le_bytes(header.try_into().ok()?) != 2 || !rest.is_empty() {
        return None;
    }
    entries
        .iter()
        .map(|chunk| {
            let tag = match u16::from_le_bytes([chunk[0], chunk[1]]) {
                0x01 => AclTag::UserObj,
                0x02 => AclTag::User,
                0x04 => AclTag::GroupObj,
                0x08 => AclTag::Group,
                0x10 => AclTag::Mask,
                0x20 => AclTag::Other,
                _ => return None,
            };
            Some(AclEntry {
                tag,
                perm: u32::from(u16::from_le_bytes([chunk[2], chunk[3]]) & 7),
                id: u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            })
        })
        .collect()
}

/// The raw `user = ...` value in qemu.conf (`libvirt-qemu`, `+0`, `root`), if set.
fn parse_qemu_conf_user(conf: &str) -> Option<String> {
    conf.lines().map(str::trim).find_map(|line| {
        if line.starts_with('#') {
            return None;
        }
        let value = line.strip_prefix("user")?.trim_start().strip_prefix('=')?;
        let value = value.trim().trim_matches('"').trim_matches('\'');
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// Look up a qemu.conf `user` value (`name` or `+uid`); `None` for root or an unknown account.
fn resolve_qemu_account(spec: &str) -> Option<QemuAccount> {
    let (name, uid, gid) = match spec.strip_prefix('+') {
        Some(uid) => lookup_user_by_uid(uid.parse().ok()?)?,
        None => lookup_user_by_name(spec)?,
    };
    if uid == 0 {
        return None;
    }
    let gids = group_list(&name, gid);
    Some(QemuAccount { name, uid, gids })
}

const PASSWD_BUF: usize = 16 * 1024;

fn passwd_entry(
    lookup: impl FnOnce(&mut libc::passwd, &mut [libc::c_char], &mut *mut libc::passwd) -> i32,
) -> Option<(String, u32, u32)> {
    // SAFETY: an all-zero `passwd` is a valid out-parameter for the `get*_r` calls.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; PASSWD_BUF];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    if lookup(&mut pwd, &mut buf, &mut result) != 0 || result.is_null() {
        return None;
    }
    // SAFETY: on success `pw_name` points at a NUL-terminated string inside `buf`.
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }
        .to_string_lossy()
        .into_owned();
    Some((name, pwd.pw_uid, pwd.pw_gid))
}

fn lookup_user_by_name(name: &str) -> Option<(String, u32, u32)> {
    let cname = CString::new(name).ok()?;
    passwd_entry(|pwd, buf, result| {
        // SAFETY: all pointers are valid for the call and `buf.len()` is its real length.
        unsafe { libc::getpwnam_r(cname.as_ptr(), pwd, buf.as_mut_ptr(), buf.len(), result) }
    })
}

fn lookup_user_by_uid(uid: u32) -> Option<(String, u32, u32)> {
    passwd_entry(|pwd, buf, result| {
        // SAFETY: all pointers are valid for the call and `buf.len()` is its real length.
        unsafe { libc::getpwuid_r(uid, pwd, buf.as_mut_ptr(), buf.len(), result) }
    })
}

/// The account's primary and supplementary groups (just the primary one if the lookup fails).
fn group_list(name: &str, primary_gid: u32) -> Vec<u32> {
    let Ok(cname) = CString::new(name) else {
        return vec![primary_gid];
    };
    let mut groups: Vec<libc::gid_t> = vec![0; 64];
    for _ in 0..2 {
        let mut count = groups.len() as libc::c_int;
        // SAFETY: `groups` holds `count` writable entries and `cname` is NUL-terminated.
        let rc = unsafe {
            libc::getgrouplist(
                cname.as_ptr(),
                primary_gid,
                groups.as_mut_ptr(),
                &raw mut count,
            )
        };
        if rc >= 0 {
            groups.truncate(usize::try_from(count).unwrap_or(0));
            return groups;
        }
        groups.resize(usize::try_from(count).unwrap_or(0).max(groups.len() * 2), 0);
    }
    vec![primary_gid]
}

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

fn statvfs(path: &Path) -> Option<libc::statvfs> {
    let cpath = c_path(path)?;
    // SAFETY: an all-zero `statvfs` is valid memory for the kernel to fill.
    let mut buf: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `cpath` is NUL-terminated and `buf` is valid writable memory.
    (unsafe { libc::statvfs(cpath.as_ptr(), &raw mut buf) } == 0).then_some(buf)
}

/// File systems that can't store Linux file owners, so libvirt can't give a disk to QEMU.
pub(crate) fn foreign_fs_name(path: &Path) -> Option<&'static str> {
    let cpath = c_path(path)?;
    // SAFETY: an all-zero `statfs` is valid memory for the kernel to fill.
    let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `cpath` is NUL-terminated and `buf` is valid writable memory.
    if unsafe { libc::statfs(cpath.as_ptr(), &raw mut buf) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    foreign_fs_from_magic(buf.f_type as i64)
}

fn foreign_fs_from_magic(magic: i64) -> Option<&'static str> {
    match magic {
        0x2011_BAB0 => Some("exFAT"),
        0x4d44 => Some("FAT"),
        0x7366_746e | 0x5346_544e => Some("NTFS"),
        // ntfs-3g and exfat-fuse: ownership is faked, so libvirt's chown "succeeds" but QEMU
        // still gets only what the mount options allow.
        0x6573_5546 => Some("a FUSE filesystem (such as ntfs-3g)"),
        _ => None,
    }
}

fn user_can_write(path: &Path) -> bool {
    let Some(cpath) = c_path(path) else {
        return false;
    };
    // SAFETY: `cpath` is NUL-terminated.
    unsafe { libc::access(cpath.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn read_access_acl(path: &Path) -> Option<Vec<AclEntry>> {
    let cpath = c_path(path)?;
    let mut buf = vec![0u8; 4096];
    // SAFETY: the attribute name is NUL-terminated and `buf` has `buf.len()` writable bytes.
    let len = unsafe {
        libc::getxattr(
            cpath.as_ptr(),
            c"system.posix_acl_access".as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    let len = usize::try_from(len).ok()?;
    parse_posix_acl_xattr(&buf[..len])
}

fn perm_snapshot(path: &Path) -> Option<PermSnapshot> {
    let meta = std::fs::metadata(path).ok()?;
    Some(PermSnapshot {
        path: path.to_path_buf(),
        uid: meta.uid(),
        gid: meta.gid(),
        mode: meta.mode() & 0o7777,
        acl: read_access_acl(path),
    })
}

/// Existing folders QEMU walks through to reach `dir`: the path as typed and, if it goes
/// through symlinks, the resolved one too. `/` first.
fn path_folders(dir: &Path) -> Vec<PermSnapshot> {
    let mut paths: Vec<PathBuf> = dir.ancestors().map(Path::to_path_buf).collect();
    paths.reverse();
    if let Ok(resolved) = std::fs::canonicalize(dir) {
        let mut extra: Vec<PathBuf> = resolved.ancestors().map(Path::to_path_buf).collect();
        extra.reverse();
        for path in extra {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths.iter().filter_map(|p| perm_snapshot(p)).collect()
}

/// Read everything [`evaluate`] needs about `dir` (an absolute path).
fn probe_dir(dir: &Path) -> DirProbe {
    let kind = match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => DirKind::Directory,
        Ok(_) => DirKind::NotADirectory,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DirKind::Missing,
        Err(_) => DirKind::Unreachable,
    };
    // A missing folder is asked about through its nearest existing parent.
    let fs_probe = dir
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(Path::new("/"));
    let vfs = statvfs(fs_probe);
    let is_dir = kind == DirKind::Directory;
    let (is_btrfs, cow_enabled) = check_btrfs_cow(dir);
    DirProbe {
        kind,
        read_only: vfs
            .as_ref()
            .is_some_and(|v| v.f_flag & libc::ST_RDONLY != 0),
        #[allow(clippy::unnecessary_cast)]
        free_bytes: vfs.map(|v| (v.f_bavail as u64).saturating_mul(v.f_frsize as u64)),
        user_can_write: is_dir && user_can_write(dir),
        foreign_fs: foreign_fs_name(fs_probe),
        dir_perm: if is_dir { perm_snapshot(dir) } else { None },
        path_folders: if is_dir {
            path_folders(dir)
        } else {
            Vec::new()
        },
        btrfs_cow_enabled: is_btrfs && cow_enabled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vking-storage-{}-{tag}", std::process::id()))
    }

    fn other_account() -> QemuAccount {
        QemuAccount {
            name: "libvirt-qemu".into(),
            uid: 952,
            gids: vec![952],
        }
    }

    fn snapshot(
        path: &str,
        uid: u32,
        gid: u32,
        mode: u32,
        acl: Option<Vec<AclEntry>>,
    ) -> PermSnapshot {
        PermSnapshot {
            path: PathBuf::from(path),
            uid,
            gid,
            mode,
            acl,
        }
    }

    /// `user::rwx, user:1000:r-x, group::r-x, mask::r-x, other::---` (udisks' `/run/media/<user>`).
    fn run_media_acl() -> Vec<AclEntry> {
        vec![
            AclEntry {
                tag: AclTag::UserObj,
                perm: 7,
                id: u32::MAX,
            },
            AclEntry {
                tag: AclTag::User,
                perm: 5,
                id: 1000,
            },
            AclEntry {
                tag: AclTag::GroupObj,
                perm: 5,
                id: u32::MAX,
            },
            AclEntry {
                tag: AclTag::Mask,
                perm: 5,
                id: u32::MAX,
            },
            AclEntry {
                tag: AclTag::Other,
                perm: 0,
                id: u32::MAX,
            },
        ]
    }

    fn acl_xattr(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut out = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&perm.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        out
    }

    fn healthy_probe() -> DirProbe {
        DirProbe {
            kind: DirKind::Directory,
            read_only: false,
            free_bytes: Some(500 * GIB),
            user_can_write: true,
            foreign_fs: None,
            dir_perm: None,
            path_folders: Vec::new(),
            btrfs_cow_enabled: false,
        }
    }

    #[test]
    fn rejects_empty_and_relative_paths() {
        let ctx = StorageContext::default();
        assert_eq!(
            check_storage_dir(Path::new(""), 0, &ctx),
            Err(StorageDirError::Empty)
        );
        assert!(matches!(
            check_storage_dir(Path::new("vms"), 0, &ctx),
            Err(StorageDirError::NotAbsolute(_))
        ));
    }

    #[test]
    fn missing_folder_and_file_are_refused() {
        let ctx = StorageContext::default();
        let missing = temp_path("missing");
        assert!(matches!(
            check_storage_dir(&missing, 0, &ctx),
            Err(StorageDirError::Missing(_))
        ));

        let file = temp_path("file");
        std::fs::write(&file, b"x").unwrap();
        let res = check_storage_dir(&file, 0, &ctx);
        std::fs::remove_file(&file).unwrap();
        assert!(matches!(res, Err(StorageDirError::NotADirectory(_))));
    }

    #[test]
    fn writable_temp_folder_passes_and_reports_free_space() {
        let dir = temp_path("ok");
        std::fs::create_dir_all(&dir).unwrap();
        let res = check_storage_dir(&dir, 0, &StorageContext::default());
        std::fs::remove_dir(&dir).unwrap();
        let report = res.expect("temp folder is usable");
        assert!(report.free_bytes.is_some());
    }

    #[test]
    fn needs_free_space_for_the_full_disk() {
        let dir = temp_path("space");
        std::fs::create_dir_all(&dir).unwrap();
        let res = check_storage_dir(&dir, u64::MAX, &StorageContext::default());
        std::fs::remove_dir(&dir).unwrap();
        let err = res.unwrap_err();
        assert!(matches!(err, StorageDirError::NotEnoughSpace { .. }));
        assert!(err.to_string().contains("Pick a smaller disk"));
    }

    #[test]
    fn not_writable_unless_libvirt_has_a_pool() {
        let dir = Path::new("/srv/vms");
        let probe = DirProbe {
            user_can_write: false,
            ..healthy_probe()
        };
        assert_eq!(
            evaluate(dir, &probe, GIB, &StorageContext::default()),
            Err(StorageDirError::NotWritable(dir.to_path_buf()))
        );
        let pooled = StorageContext {
            libvirt_pool_exists: true,
            qemu_account: None,
        };
        assert!(evaluate(dir, &probe, GIB, &pooled).is_ok());
    }

    #[test]
    fn read_only_filesystem_is_refused() {
        let probe = DirProbe {
            read_only: true,
            ..healthy_probe()
        };
        let ctx = StorageContext::default();
        for dir in ["/mnt/vms", DEFAULT_STORAGE_DIR] {
            assert_eq!(
                evaluate(Path::new(dir), &probe, GIB, &ctx),
                Err(StorageDirError::ReadOnly(PathBuf::from(dir)))
            );
        }
    }

    #[test]
    fn default_folder_missing_uses_nearest_parent() {
        let default_dir = Path::new(DEFAULT_STORAGE_DIR);
        let ctx = StorageContext {
            libvirt_pool_exists: false,
            qemu_account: Some(other_account()),
        };
        let missing = DirProbe {
            kind: DirKind::Missing,
            user_can_write: false,
            ..healthy_probe()
        };
        assert!(evaluate(default_dir, &missing, 64 * GIB, &ctx).is_ok());

        let tight = DirProbe {
            free_bytes: Some(10 * GIB),
            ..missing
        };
        assert!(matches!(
            evaluate(default_dir, &tight, 64 * GIB, &ctx),
            Err(StorageDirError::NotEnoughSpace { .. })
        ));

        // The real probe falls back to the nearest existing parent for free space.
        let probe = probe_dir(&temp_path("absent").join("deeper"));
        assert_eq!(probe.kind, DirKind::Missing);
        assert!(probe.free_bytes.is_some());
    }

    #[test]
    fn parses_posix_acl_xattr() {
        let bytes = acl_xattr(&[
            (0x01, 7, u32::MAX),
            (0x02, 5, 1000),
            (0x04, 5, u32::MAX),
            (0x10, 5, u32::MAX),
            (0x20, 0, u32::MAX),
        ]);
        assert_eq!(parse_posix_acl_xattr(&bytes), Some(run_media_acl()));

        let mut old_version = bytes.clone();
        old_version[0] = 1;
        assert_eq!(parse_posix_acl_xattr(&old_version), None);
        assert_eq!(parse_posix_acl_xattr(&bytes[..bytes.len() - 3]), None);
    }

    #[test]
    fn acl_rules_match_acl5() {
        let qemu = other_account();
        let me = QemuAccount {
            name: "zaziki".into(),
            uid: 1000,
            gids: vec![1000],
        };
        let run_media = snapshot("/run/media/zaziki", 0, 0, 0o750, Some(run_media_acl()));
        assert!(!account_may(&run_media, &qemu, MAY_EXEC));
        assert!(account_may(&run_media, &me, MAY_EXEC));

        let open = snapshot("/mnt", 0, 0, 0o755, None);
        assert!(account_may(&open, &qemu, MAY_EXEC));
        assert!(!account_may(&open, &qemu, MAY_WRITE | MAY_EXEC));

        let owned = snapshot("/srv/qemu", 952, 952, 0o700, None);
        assert!(account_may(&owned, &qemu, MAY_WRITE | MAY_EXEC));

        let masked_group = snapshot(
            "/srv/shared",
            0,
            0,
            0o700,
            Some(vec![
                AclEntry {
                    tag: AclTag::UserObj,
                    perm: 7,
                    id: u32::MAX,
                },
                AclEntry {
                    tag: AclTag::GroupObj,
                    perm: 0,
                    id: u32::MAX,
                },
                AclEntry {
                    tag: AclTag::Group,
                    perm: 7,
                    id: 952,
                },
                AclEntry {
                    tag: AclTag::Mask,
                    perm: 0,
                    id: u32::MAX,
                },
                AclEntry {
                    tag: AclTag::Other,
                    perm: 5,
                    id: u32::MAX,
                },
            ]),
        );
        assert!(!account_may(&masked_group, &qemu, MAY_EXEC));
    }

    #[test]
    fn qemu_problems_are_reported_together() {
        let kioxia = snapshot("/run/media/zaziki/KIOXIA", 1000, 1000, 0o755, None);
        let probe = DirProbe {
            foreign_fs: Some("exFAT"),
            dir_perm: Some(kioxia.clone()),
            path_folders: vec![
                snapshot("/", 0, 0, 0o755, None),
                snapshot("/run", 0, 0, 0o755, None),
                snapshot("/run/media", 0, 0, 0o755, None),
                snapshot("/run/media/zaziki", 0, 0, 0o750, Some(run_media_acl())),
                kioxia,
            ],
            ..healthy_probe()
        };
        let ctx = StorageContext {
            libvirt_pool_exists: false,
            qemu_account: Some(other_account()),
        };
        let dir = Path::new("/run/media/zaziki/KIOXIA");
        let err = evaluate(dir, &probe, GIB, &ctx).unwrap_err();
        assert_eq!(
            err,
            StorageDirError::QemuCannotUse {
                dir: dir.to_path_buf(),
                account: "libvirt-qemu".into(),
                cannot_enter: Some(PathBuf::from("/run/media/zaziki")),
                foreign_fs: Some("exFAT"),
            }
        );
        let msg = err.to_string();
        assert!(msg.contains("It can't enter /run/media/zaziki"), "{msg}");
        assert!(msg.contains("ext4, btrfs or xfs"), "{msg}");
    }

    #[test]
    fn refuses_folder_behind_closed_symlink_target() {
        let account = QemuAccount {
            name: "vking-test-qemu".into(),
            uid: 4242,
            gids: vec![4242],
        };
        let ctx = StorageContext {
            libvirt_pool_exists: false,
            qemu_account: Some(account),
        };
        let base = temp_path("symlink");
        std::fs::create_dir_all(&base).unwrap();
        if check_storage_dir(&base, 0, &ctx).is_err() {
            // The temp folder itself is closed to other accounts here; nothing to learn.
            std::fs::remove_dir_all(&base).unwrap();
            return;
        }
        let closed = base.join("closed");
        let inner = closed.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&inner, &link).unwrap();

        let res = check_storage_dir(&link, 0, &ctx);
        let expected_blocker = std::fs::canonicalize(&closed).unwrap();
        std::fs::remove_dir_all(&base).unwrap();

        match res {
            Err(StorageDirError::QemuCannotUse { cannot_enter, .. }) => {
                assert_eq!(cannot_enter, Some(expected_blocker));
            }
            other => panic!("expected QemuCannotUse, got {other:?}"),
        }
    }

    #[test]
    fn qemu_conf_root_user_means_no_separate_account() {
        assert_eq!(
            parse_qemu_conf_user("user = \"+0\"\n").as_deref(),
            Some("+0")
        );
        assert_eq!(parse_qemu_conf_user("#user = \"libvirt-qemu\"\n"), None);
        assert_eq!(parse_qemu_conf_user("user_x = \"y\"\n"), None);
        assert_eq!(resolve_qemu_account("+0"), None);
        assert_eq!(resolve_qemu_account("root"), None);
    }

    #[test]
    fn dac_baselabel_gives_qemus_uid_and_gid() {
        let caps = "<capabilities><host>\
            <secmodel><model>none</model><doi>0</doi></secmodel>\
            <secmodel><model>dac</model><doi>0</doi>\
            <baselabel type='kvm'>+952:+990</baselabel>\
            <baselabel type='qemu'>+952:+990</baselabel></secmodel>\
            </host></capabilities>";
        assert_eq!(parse_dac_baselabel(caps), Some((952, 990)));
        assert_eq!(
            parse_dac_baselabel("<capabilities><host></host></capabilities>"),
            None
        );
    }

    #[test]
    fn account_from_libvirt_ids_skips_root() {
        assert_eq!(QemuAccount::from_ids(0, 0), None);
        let account = QemuAccount::from_ids(4_000_042, 4_000_043).expect("non-root account");
        assert_eq!(account.uid, 4_000_042);
        assert!(account.gids.contains(&4_000_043));
    }

    #[test]
    fn unreadable_qemu_conf_means_unknown_account() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(qemu_user_spec(Err(denied)), None);
        assert_eq!(
            qemu_user_spec(Ok("user = \"+0\"\n".into())).as_deref(),
            Some("+0")
        );
    }

    #[test]
    fn fuse_drives_count_as_foreign() {
        assert!(foreign_fs_from_magic(0x6573_5546).is_some());
        assert_eq!(foreign_fs_from_magic(0x2011_BAB0), Some("exFAT"));
        assert_eq!(foreign_fs_from_magic(0xEF53), None);
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("/mnt/vms"), "'/mnt/vms'");
        assert_eq!(shell_quote("/mnt/it's"), r"'/mnt/it'\''s'");
    }

    #[test]
    fn format_gib_rounds_to_one_decimal() {
        assert_eq!(format_gib(64 * GIB), "64.0 GiB");
        assert_eq!(format_gib(GIB / 2 * 61), "30.5 GiB");
    }
}
