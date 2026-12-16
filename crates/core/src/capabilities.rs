//! Host virtualization capability probing (KVM, libvirt domain capabilities,
//! UEFI/Secure Boot, VirtIO-GPU 3D/blob, io_uring, swtpm, virtiofsd, DRI render nodes,
//! and native btrfs CoW inspection via `statfs` + `FS_IOC_GETFLAGS`).

use std::path::{Path, PathBuf};

use crate::backend::Backend;
use crate::model::{GpuRenderNode, HostCapabilities};

pub const DEFAULT_STORAGE_DIR: &str = "/var/lib/libvirt/images";

/// Probe host and libvirt capabilities. Safe to call on a worker thread (never call on UI thread).
pub fn probe_host_capabilities(backend: Option<&dyn Backend>) -> HostCapabilities {
    let domcaps_xml = backend
        .and_then(|b| b.domain_capabilities_xml().ok())
        .unwrap_or_default();

    let default_network_active = backend
        .and_then(|b| b.list_networks().ok())
        .map(|nets| nets.iter().any(|n| n == "default"))
        .unwrap_or(false);

    let mut caps = parse_domain_capabilities(&domcaps_xml);
    caps.kvm_available = Path::new("/dev/kvm").exists();
    caps.host_cpus = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(4);
    caps.host_memory_mib = read_host_memory_mib().unwrap_or(16_384);
    caps.swtpm_available = caps.swtpm_available || binary_exists("swtpm");
    caps.virtiofsd_available = [
        "/usr/lib/virtiofsd",
        "/usr/libexec/virtiofsd",
        "/usr/lib/qemu/virtiofsd",
        "/usr/bin/virtiofsd",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
        || binary_exists("virtiofsd");
    caps.io_uring_supported = probe_io_uring_supported();
    caps.default_network_active = default_network_active;
    caps.render_nodes = detect_render_nodes();

    let storage_dir = PathBuf::from(DEFAULT_STORAGE_DIR);
    let (is_btrfs, cow_enabled) = check_btrfs_cow(&storage_dir);
    caps.storage_dir = storage_dir;
    caps.storage_is_btrfs = is_btrfs;
    caps.storage_btrfs_cow_enabled = cow_enabled;

    // Require at least one Mesa-compatible DRI render node for default host-side GL/3D acceleration.
    // Proprietary NVIDIA (`nvidia`) fails QEMU's GBM/EGL render-node init with EGL_NOT_INITIALIZED.
    if caps.preferred_gl_render_node().is_none() {
        caps.virtio_gpu_3d = false;
    }

    caps
}

/// Parse libvirt `virConnectGetDomainCapabilities` XML into capability flags.
pub fn parse_domain_capabilities(xml: &str) -> HostCapabilities {
    let mut caps = HostCapabilities {
        kvm_available: false,
        host_cpus: 4,
        host_memory_mib: 16_384,
        uefi_available: false,
        secure_boot_available: false,
        secure_boot_keys_available: false,
        virtio_gpu_3d: false,
        virtio_gpu_blob: false,
        dbus_graphics: false,
        io_uring_supported: false,
        swtpm_available: false,
        virtiofsd_available: false,
        default_network_active: false,
        render_nodes: Vec::new(),
        storage_dir: PathBuf::from(DEFAULT_STORAGE_DIR),
        storage_is_btrfs: false,
        storage_btrfs_cow_enabled: false,
    };

    let Ok(doc) = roxmltree::Document::parse(xml) else {
        // Fallback check for common Arch/CachyOS OVMF paths when domainCapabilities isn't available.
        caps.uefi_available = find_ovmf_firmware().is_some();
        return caps;
    };

    for node in doc.descendants().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "os" => {
                for en in node.children().filter(|c| c.has_tag_name("enum")) {
                    if en.attribute("name") == Some("firmware")
                        && en.children().any(|v| v.text() == Some("efi"))
                    {
                        caps.uefi_available = true;
                    }
                }
                if let Some(features) = node.children().find(|c| c.has_tag_name("firmwareFeatures"))
                {
                    let offers_yes = |name: &str| {
                        features.children().any(|en| {
                            en.has_tag_name("enum")
                                && en.attribute("name") == Some(name)
                                && en.children().any(|v| v.text() == Some("yes"))
                        })
                    };
                    if offers_yes("secureBoot") {
                        caps.secure_boot_available = true;
                    }
                    caps.secure_boot_keys_available = offers_yes("enrolledKeys");
                }
                if let Some(loader) = node.children().find(|c| c.has_tag_name("loader")) {
                    if loader
                        .children()
                        .any(|c| c.has_tag_name("value") && c.text().unwrap_or("").contains("OVMF"))
                    {
                        caps.uefi_available = true;
                    }
                    for en in loader.children().filter(|c| c.has_tag_name("enum")) {
                        if en.attribute("name") == Some("secure")
                            && en.children().any(|v| v.text() == Some("yes"))
                        {
                            caps.secure_boot_available = true;
                        }
                    }
                }
            }
            "graphics" => {
                for en in node.children().filter(|c| c.has_tag_name("enum")) {
                    if en.attribute("name") == Some("type")
                        && en.children().any(|v| v.text() == Some("dbus"))
                    {
                        caps.dbus_graphics = true;
                    }
                }
            }
            "video" => {
                for en in node.children().filter(|c| c.has_tag_name("enum")) {
                    if en.attribute("name") == Some("modelType")
                        && en.children().any(|v| v.text() == Some("virtio"))
                    {
                        caps.virtio_gpu_3d = true;
                        caps.virtio_gpu_blob = true;
                    }
                }
            }
            "tpm" if node.attribute("supported") == Some("yes") => {
                for en in node.children().filter(|c| c.has_tag_name("enum")) {
                    if en.attribute("name") == Some("backendModel")
                        && en.children().any(|v| v.text() == Some("emulator"))
                    {
                        caps.swtpm_available = true;
                    }
                }
            }
            _ => {}
        }
    }

    if !caps.uefi_available && find_ovmf_firmware().is_some() {
        caps.uefi_available = true;
    }

    caps
}

pub fn find_ovmf_firmware() -> Option<PathBuf> {
    const CANDIDATES: &[&str] = &[
        // Arch / CachyOS / EndeavourOS / Manjaro
        "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
        "/usr/share/edk2-ovmf/x64/OVMF_CODE.4m.fd",
        "/usr/share/edk2/x64/OVMF_CODE.fd",
        // Debian / Ubuntu / Mint / Pop!_OS
        "/usr/share/OVMF/OVMF_CODE_4M.fd",
        "/usr/share/OVMF/OVMF_CODE.fd",
        // Fedora / RHEL / Nobara
        "/usr/share/edk2/ovmf/OVMF_CODE.fd",
        "/usr/share/edk2/ovmf/OVMF_CODE.cc.fd",
        // openSUSE
        "/usr/share/qemu/ovmf-x86_64-4m-code.bin",
        "/usr/share/qemu/ovmf-x86_64-code.bin",
        // NixOS
        "/run/libvirt/nix-ovmf/OVMF_CODE.fd",
    ];
    CANDIDATES.iter().map(PathBuf::from).find(|p| p.exists())
}

pub fn detect_render_nodes() -> Vec<GpuRenderNode> {
    let mut nodes = Vec::new();
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return nodes;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("renderD") {
            continue;
        }
        let vendor_path = format!("/sys/class/drm/{name}/device/vendor");
        let vendor_id = std::fs::read_to_string(&vendor_path)
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".into());
        let driver_path = format!("/sys/class/drm/{name}/device/driver");
        let driver_name = std::fs::read_link(&driver_path)
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
            .unwrap_or_else(|| "unknown".into());
        let boot_vga_path = format!("/sys/class/drm/{name}/device/boot_vga");
        let is_boot_vga = std::fs::read_to_string(&boot_vga_path)
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        let vendor_name = match vendor_id.as_str() {
            "0x1002" => "AMD GPU".into(),
            "0x10de" => "NVIDIA GPU".into(),
            "0x8086" => "Intel GPU".into(),
            other => format!("GPU ({other})"),
        };
        nodes.push(GpuRenderNode {
            path: entry.path(),
            vendor_name,
            vendor_id,
            driver_name,
            is_boot_vga,
        });
    }
    nodes.sort_by(|a, b| a.path.cmp(&b.path));
    nodes
}

/// Check if `dir` resides on btrfs and whether Copy-on-Write is still enabled (i.e., `FS_NOCOW_FL` absent).
#[cfg(target_os = "linux")]
pub fn check_btrfs_cow(dir: &Path) -> (bool, bool) {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;

    const BTRFS_SUPER_MAGIC: i64 = 0x9123_683e;
    const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
    const FS_NOCOW_FL: libc::c_long = 0x0080_0000;

    let probe_path = if dir.exists() {
        dir
    } else if let Some(parent) = dir.parent() {
        parent
    } else {
        return (false, false);
    };

    let Ok(cpath) = CString::new(probe_path.to_string_lossy().as_bytes()) else {
        return (false, false);
    };

    let mut statfs_buf: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `cpath` is NUL-terminated and `statfs_buf` is valid writable memory.
    if unsafe { libc::statfs(cpath.as_ptr(), &raw mut statfs_buf) } != 0 {
        return (false, false);
    }

    #[allow(clippy::unnecessary_cast)]
    if statfs_buf.f_type as i64 != BTRFS_SUPER_MAGIC {
        return (false, false);
    }

    let Ok(file) = std::fs::File::open(probe_path) else {
        return (true, true);
    };
    let mut flags: libc::c_long = 0;
    // SAFETY: `FS_IOC_GETFLAGS` writes a `c_long` bitmask into `flags`.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_GETFLAGS, &raw mut flags) };
    if rc != 0 {
        return (true, true);
    }
    let nocow_set = (flags & FS_NOCOW_FL) != 0;
    (true, !nocow_set)
}

#[cfg(not(target_os = "linux"))]
pub fn check_btrfs_cow(_dir: &Path) -> (bool, bool) {
    (false, false)
}

#[cfg(target_os = "linux")]
fn probe_io_uring_supported() -> bool {
    // Check kernel io_uring sysctl (`0` = enabled for all, `1` = restricted, `2` = disabled).
    if let Ok(val) = std::fs::read_to_string("/proc/sys/kernel/io_uring_disabled") {
        return val.trim() != "2";
    }
    true
}

#[cfg(not(target_os = "linux"))]
fn probe_io_uring_supported() -> bool {
    false
}

#[cfg(target_os = "linux")]
fn read_host_memory_mib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kib / 1024);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn read_host_memory_mib() -> Option<u64> {
    None
}

pub fn binary_exists(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(name).is_file())
}

/// Record of explicit POSIX ACLs granted for a VM so they can be revoked on deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantedAcl {
    pub qemu_user: String,
    pub paths: Vec<PathBuf>,
    pub summary: String,
}

fn parse_qemu_user_from_sources(qemu_conf: Option<&str>, passwd: Option<&str>) -> Option<String> {
    if let Some(conf) = qemu_conf {
        for line in conf.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("user") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let user = val.trim().trim_matches('"').trim_matches('\'');
                    if !user.is_empty() && !user.starts_with('+') && user != "nobody" {
                        return Some(user.to_string());
                    }
                }
            }
        }
    }
    if let Some(passwd) = passwd {
        for candidate in ["libvirt-qemu", "qemu"] {
            let prefix = format!("{candidate}:");
            if passwd.lines().any(|l| l.starts_with(&prefix)) {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

/// Detect the dedicated system user that libvirt runs QEMU as (`libvirt-qemu`, `qemu`, or an
/// explicit non-`nobody` `user = ...` in `/etc/libvirt/qemu.conf`).
///
/// Returns `None` rather than falling back to `nobody`, which is a shared catch-all account.
pub fn detect_qemu_user() -> Option<String> {
    let conf = std::fs::read_to_string("/etc/libvirt/qemu.conf").ok();
    let passwd = std::fs::read_to_string("/etc/passwd").ok();
    parse_qemu_user_from_sources(conf.as_deref(), passwd.as_deref())
}

/// Extract the blocked path from a QEMU `Could not open '<path>': Permission denied` error.
pub fn extract_permission_denied_path(err_msg: &str) -> Option<PathBuf> {
    if !err_msg.contains("Permission denied") {
        return None;
    }
    let marker = "Could not open '";
    let start = err_msg.find(marker)? + marker.len();
    let rest = &err_msg[start..];
    let end = rest.find('\'')?;
    let path = &rest[..end];
    if path.starts_with('/') {
        Some(PathBuf::from(path))
    } else {
        None
    }
}

/// Return `true` if any component of `path` starts with `.` (e.g. `.ssh`, `.gnupg`, `.config`).
pub fn has_hidden_path_component(path: &Path) -> bool {
    use std::path::Component;

    path.components().any(|c| match c {
        Component::Normal(seg) => seg.to_string_lossy().starts_with('.'),
        _ => false,
    })
}

/// Verify that `target_path` is explicitly declared in `xml` as read-only media
/// (`<disk device='cdrom'>` or a `<disk>` containing `<readonly/>`).
///
/// Prevents the one-click ACL banner from ever granting access to arbitrary backing files
/// or writable disks mentioned in QEMU error text.
pub fn xml_has_readonly_media_path(xml: &str, target_path: &Path) -> bool {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return false;
    };
    let Some(devices) = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
    else {
        return false;
    };
    let canon_target = std::fs::canonicalize(target_path).ok();

    for disk in devices.children().filter(|n| n.has_tag_name("disk")) {
        let is_readonly_media = disk.attribute("device") == Some("cdrom")
            || disk.children().any(|c| c.has_tag_name("readonly"));
        if !is_readonly_media {
            continue;
        }
        let Some(src_file) = disk
            .children()
            .find(|c| c.has_tag_name("source"))
            .and_then(|s| s.attribute("file"))
        else {
            continue;
        };
        let src_path = Path::new(src_file);
        if src_path == target_path {
            return true;
        }
        if let (Some(ct), Ok(cs)) = (&canon_target, std::fs::canonicalize(src_path))
            && ct == &cs
        {
            return true;
        }
    }
    false
}

/// Pure planner that decides which user-owned ancestor directories may receive a traverse ACL.
///
/// Never includes `$HOME` itself or any ancestor of `$HOME`, and refuses hidden dot-paths.
/// If `file_path` lies inside `$HOME` and `$HOME` is not already world-traversable
/// (e.g. `0700` on Arch/CachyOS), refuses with an explanation instead of weakening `$HOME` isolation.
fn plan_acl_dirs(
    file_path: &Path,
    home_dir: Option<&Path>,
    is_owned_by_me: impl Fn(&Path) -> bool,
    home_is_traversable: bool,
) -> Result<Vec<PathBuf>, String> {
    if has_hidden_path_component(file_path) {
        return Err(format!(
            "Refusing to grant QEMU ACL access to hidden path '{}' (dot-files and dot-folders \
             such as .ssh, .gnupg, and .config are blocked). Move the media into {DEFAULT_STORAGE_DIR}.",
            file_path.display()
        ));
    }
    if let Some(home) = home_dir
        && (file_path == home || file_path.starts_with(home))
        && !home_is_traversable
    {
        return Err(format!(
            "Refusing to add a POSIX ACL to your home directory ({}) because it is restricted \
             (e.g. mode 0700) and opening it would expose other files to all QEMU VMs. \
             Move '{}' into {DEFAULT_STORAGE_DIR} (or a dedicated folder outside a 0700 $HOME) instead.",
            home.display(),
            file_path.display(),
        ));
    }

    let mut dirs_to_grant: Vec<PathBuf> = Vec::new();
    let mut cur = file_path.parent();
    while let Some(dir) = cur {
        if dir == Path::new("/") {
            break;
        }
        // Never apply an ACL to $HOME itself or any ancestor of $HOME.
        if let Some(home) = home_dir
            && (dir == home || home.starts_with(dir))
        {
            break;
        }
        if is_owned_by_me(dir) {
            dirs_to_grant.push(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    dirs_to_grant.reverse();
    Ok(dirs_to_grant)
}

/// Check whether VKing can safely grant a read-only POSIX ACL for `file_path` to a dedicated
/// QEMU account without opening `$HOME` or falling back to `nobody`.
pub fn check_qemu_acl_eligibility(file_path: &Path) -> Result<(String, Vec<PathBuf>), String> {
    use std::os::unix::fs::MetadataExt;

    if !file_path.exists() {
        return Err(format!("file does not exist: {}", file_path.display()));
    }
    if has_hidden_path_component(file_path) {
        return Err(format!(
            "Refusing to grant QEMU ACL access to hidden path '{}' (dot-files and dot-folders \
             such as .ssh, .gnupg, and .config are blocked). Move the media into {DEFAULT_STORAGE_DIR}.",
            file_path.display()
        ));
    }
    if !binary_exists("setfacl") {
        return Err(format!(
            "`setfacl` is not installed (install `acl` or move '{}' to {DEFAULT_STORAGE_DIR})",
            file_path.display()
        ));
    }
    let qemu_user = detect_qemu_user().ok_or_else(|| {
        format!(
            "No dedicated QEMU user ('libvirt-qemu' or 'qemu') was detected in \
             /etc/libvirt/qemu.conf or /etc/passwd. VKing refuses to grant file ACLs to the \
             shared 'nobody' account. Move '{}' to {DEFAULT_STORAGE_DIR} (or configure a \
             dedicated user in /etc/libvirt/qemu.conf).",
            file_path.display()
        )
    })?;

    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    let my_uid = unsafe { libc::geteuid() };
    let home_dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| std::fs::canonicalize(&h).unwrap_or(h));
    let canonical_file =
        std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());

    let home_is_traversable = home_dir
        .as_deref()
        .and_then(|h| std::fs::metadata(h).ok())
        .map(|m| (m.mode() & 0o001) != 0)
        .unwrap_or(false);

    let dirs = plan_acl_dirs(
        &canonical_file,
        home_dir.as_deref(),
        |d| {
            std::fs::metadata(d)
                .map(|m| m.uid() == my_uid)
                .unwrap_or(false)
        },
        home_is_traversable,
    )?;

    Ok((qemu_user, dirs))
}

/// Explicitly grant a detected dedicated QEMU user traverse-only (`--x`) POSIX ACLs on eligible
/// non-`$HOME` user-owned parent directories and read-only (`r--`) access on `file_path`.
///
/// Never modifies `$HOME` (or its parents), never falls back to `nobody`, and never grants `rw`.
pub fn grant_qemu_file_read_acl(file_path: &Path) -> crate::CoreResult<GrantedAcl> {
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;

    let (qemu_user, dirs_to_grant) =
        check_qemu_acl_eligibility(file_path).map_err(crate::CoreError::Other)?;
    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    let my_uid = unsafe { libc::geteuid() };

    let mut granted_paths: Vec<PathBuf> = Vec::new();

    if !dirs_to_grant.is_empty() {
        let out = Command::new("setfacl")
            .args(["-m", &format!("u:{qemu_user}:x"), "--"])
            .args(&dirs_to_grant)
            .output()
            .map_err(|e| crate::CoreError::Other(format!("failed to run setfacl: {e}")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(crate::CoreError::Other(format!(
                "setfacl on parent directories failed: {}",
                stderr.trim()
            )));
        }
        granted_paths.extend(dirs_to_grant);
    }

    if let Ok(meta) = std::fs::metadata(file_path)
        && meta.uid() == my_uid
    {
        let out = Command::new("setfacl")
            .args(["-m", &format!("u:{qemu_user}:r"), "--"])
            .arg(file_path)
            .output()
            .map_err(|e| crate::CoreError::Other(format!("failed to run setfacl: {e}")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(crate::CoreError::Other(format!(
                "setfacl on '{}' failed: {}",
                file_path.display(),
                stderr.trim()
            )));
        }
        granted_paths.push(file_path.to_path_buf());
    }

    let summary = format!(
        "Granted '{qemu_user}' read-only ACL for {}",
        file_path.display()
    );
    Ok(GrantedAcl {
        qemu_user,
        paths: granted_paths,
        summary,
    })
}

/// Best-effort revocation of previously granted POSIX ACL entries (`setfacl -x u:<qemu> -- ...`).
pub fn revoke_qemu_acl(qemu_user: &str, paths: &[PathBuf]) {
    use std::process::Command;

    if qemu_user.is_empty() || paths.is_empty() || !binary_exists("setfacl") {
        return;
    }
    let existing: Vec<&PathBuf> = paths.iter().filter(|p| p.exists()).collect();
    if existing.is_empty() {
        return;
    }
    let _ = Command::new("setfacl")
        .args(["-x", &format!("u:{qemu_user}"), "--"])
        .args(&existing)
        .output();
}

/// Persistent state file tracking explicit QEMU ACL grants across app restarts
/// (`$XDG_STATE_HOME/vking/acl-grants.tsv`, default `~/.local/state/vking/acl-grants.tsv`).
pub fn acl_grants_state_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("vking").join("acl-grants.tsv");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("vking")
            .join("acl-grants.tsv");
    }
    PathBuf::from(".local/state/vking/acl-grants.tsv")
}

pub fn load_persisted_acl_grants() -> std::collections::HashMap<String, Vec<GrantedAcl>> {
    let Ok(raw) = std::fs::read_to_string(acl_grants_state_path()) else {
        return std::collections::HashMap::new();
    };
    parse_persisted_acl_grants(&raw)
}

pub fn save_persisted_acl_grants(
    grants: &std::collections::HashMap<String, Vec<GrantedAcl>>,
) -> crate::CoreResult<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let path = acl_grants_state_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tsv.tmp.{}", std::process::id()));
    let content = serialize_persisted_acl_grants(grants);
    let mut file = std::fs::File::create(&tmp)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn parse_persisted_acl_grants(raw: &str) -> std::collections::HashMap<String, Vec<GrantedAcl>> {
    let mut map: std::collections::HashMap<String, Vec<GrantedAcl>> =
        std::collections::HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(3, '\t');
        let (Some(uuid), Some(qemu_user), Some(path_str)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if uuid.is_empty() || qemu_user.is_empty() || path_str.is_empty() {
            continue;
        }
        let path = PathBuf::from(path_str);
        let entries = map.entry(uuid.to_string()).or_default();
        if let Some(existing) = entries.iter_mut().find(|g| g.qemu_user == qemu_user) {
            if !existing.paths.contains(&path) {
                existing.paths.push(path);
            }
        } else {
            entries.push(GrantedAcl {
                qemu_user: qemu_user.to_string(),
                paths: vec![path],
                summary: String::new(),
            });
        }
    }
    map
}

pub fn serialize_persisted_acl_grants(
    grants: &std::collections::HashMap<String, Vec<GrantedAcl>>,
) -> String {
    let mut out = String::from("# VKing persisted QEMU ACL grants (uuid<TAB>qemu_user<TAB>path)\n");
    let mut uuids: Vec<&String> = grants.keys().collect();
    uuids.sort();
    for uuid in uuids {
        if uuid.contains(['\t', '\n', '\r']) {
            continue;
        }
        if let Some(list) = grants.get(uuid) {
            for grant in list {
                if grant.qemu_user.contains(['\t', '\n', '\r']) {
                    continue;
                }
                for path in &grant.paths {
                    let p = path.to_string_lossy();
                    if p.contains(['\t', '\n', '\r']) {
                        continue;
                    }
                    out.push_str(&format!("{uuid}\t{}\t{p}\n", grant.qemu_user));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_libvirt_domain_capabilities_xml() {
        let sample = r#"
        <domainCapabilities>
          <os supported='yes'>
            <enum name='firmware'>
              <value>bios</value>
              <value>efi</value>
            </enum>
            <loader supported='yes'>
              <value>/usr/share/edk2/x64/OVMF_CODE.4m.fd</value>
              <enum name='secure'>
                <value>yes</value>
                <value>no</value>
              </enum>
            </loader>
          </os>
          <devices>
            <graphics supported='yes'>
              <enum name='type'>
                <value>vnc</value>
                <value>dbus</value>
              </enum>
            </graphics>
            <video supported='yes'>
              <enum name='modelType'>
                <value>vga</value>
                <value>virtio</value>
              </enum>
            </video>
            <tpm supported='yes'>
              <enum name='backendModel'>
                <value>emulator</value>
              </enum>
            </tpm>
          </devices>
        </domainCapabilities>"#;

        let caps = parse_domain_capabilities(sample);
        assert!(caps.uefi_available);
        assert!(caps.secure_boot_available);
        assert!(caps.dbus_graphics);
        assert!(caps.virtio_gpu_3d);
        assert!(caps.virtio_gpu_blob);
        assert!(caps.swtpm_available);
    }

    #[test]
    fn reads_enrolled_secure_boot_keys_from_firmware_features() {
        let with_keys = |enrolled: &str| {
            format!(
                "<domainCapabilities><os supported='yes'>\
                   <enum name='firmware'><value>efi</value></enum>\
                   <firmwareFeatures supported='yes'>\
                     <enum name='secureBoot'><value>yes</value><value>no</value></enum>\
                     <enum name='enrolledKeys'>{enrolled}</enum>\
                   </firmwareFeatures>\
                 </os></domainCapabilities>"
            )
        };
        // Arch's edk2-ovmf: Secure Boot firmware, but no variant with Microsoft's keys.
        let caps = parse_domain_capabilities(&with_keys("<value>no</value>"));
        assert!(caps.uefi_available);
        assert!(caps.secure_boot_available);
        assert!(!caps.secure_boot_keys_available);

        let caps = parse_domain_capabilities(&with_keys("<value>yes</value><value>no</value>"));
        assert!(caps.secure_boot_keys_available);
    }

    #[test]
    fn extracts_iso_path_from_qemu_permission_denied_error() {
        let err = "libvirt error: error: internal error: process exited while connecting to monitor: \
                   2026-12-11T19:18:16Z qemu-system-x86_64: -blockdev {\"driver\":\"file\"}: \
                   Could not open '/home/zaziki/Downloads/ubuntu-26.04.1-live-server-amd64.iso': Permission denied";
        assert_eq!(
            extract_permission_denied_path(err),
            Some(PathBuf::from(
                "/home/zaziki/Downloads/ubuntu-26.04.1-live-server-amd64.iso"
            ))
        );
        assert_eq!(extract_permission_denied_path("some other error"), None);
    }

    #[test]
    fn detect_qemu_user_refuses_nobody_fallback() {
        assert_eq!(
            parse_qemu_user_from_sources(Some("user = \"libvirt-qemu\"\n"), None),
            Some("libvirt-qemu".into())
        );
        // Explicit `nobody` in qemu.conf must be rejected; falls back to dedicated passwd entry if any.
        assert_eq!(
            parse_qemu_user_from_sources(
                Some("user = \"nobody\"\n"),
                Some("nobody:x:65534:65534::/:/sbin/nologin\n")
            ),
            None
        );
        // Dedicated account in /etc/passwd is accepted.
        assert_eq!(
            parse_qemu_user_from_sources(
                None,
                Some("root:x:0:0::/root:/bin/bash\nqemu:x:107:107::/:/sbin/nologin\n")
            ),
            Some("qemu".into())
        );
        // No dedicated account -> None (never returns "nobody").
        assert_eq!(
            parse_qemu_user_from_sources(
                None,
                Some("root:x:0:0::/root:/bin/bash\nnobody:x:65534:65534::/:/sbin/nologin\n")
            ),
            None
        );
    }

    #[test]
    fn acl_planner_never_opens_home_directory() {
        let home = Path::new("/home/alice");
        let iso_in_home = Path::new("/home/alice/Downloads/ubuntu.iso");

        // Restricted 0700 $HOME: must refuse instead of adding ACL on $HOME.
        let err = plan_acl_dirs(iso_in_home, Some(home), |_| true, false).unwrap_err();
        assert!(err.contains("Refusing to add a POSIX ACL to your home directory"));

        // Already-traversable $HOME (e.g. 0711): only subdirs beneath $HOME are returned, never $HOME or /home.
        let dirs = plan_acl_dirs(iso_in_home, Some(home), |_| true, true).unwrap();
        assert_eq!(dirs, vec![PathBuf::from("/home/alice/Downloads")]);

        // Dedicated path outside $HOME: user-owned ancestors outside $HOME are allowed.
        let outside = Path::new("/srv/isos/linux/arch.iso");
        let dirs_out = plan_acl_dirs(
            outside,
            Some(home),
            |p| p == Path::new("/srv/isos/linux") || p == Path::new("/srv/isos"),
            false,
        )
        .unwrap();
        assert_eq!(
            dirs_out,
            vec![PathBuf::from("/srv/isos"), PathBuf::from("/srv/isos/linux")]
        );

        // Hidden dot-paths (.ssh, .gnupg, .config, etc.) must always be refused.
        assert!(has_hidden_path_component(Path::new(
            "/home/alice/.ssh/id_ed25519"
        )));
        assert!(has_hidden_path_component(Path::new("/srv/.gnupg/key.iso")));
        assert!(!has_hidden_path_component(Path::new(
            "/srv/isos/ubuntu-26.04.iso"
        )));
        assert!(
            plan_acl_dirs(
                Path::new("/home/alice/.ssh/id_ed25519"),
                Some(home),
                |_| true,
                true
            )
            .is_err()
        );
    }

    #[test]
    fn xml_readonly_media_check_blocks_writable_disks_and_unknown_paths() {
        let xml = r#"<domain type='kvm'>
          <name>test</name>
          <devices>
            <disk type='file' device='disk'>
              <source file='/srv/disks/writable.qcow2'/>
              <target dev='vda' bus='virtio'/>
            </disk>
            <disk type='file' device='disk'>
              <source file='/srv/disks/base-ro.qcow2'/>
              <target dev='vdb' bus='virtio'/>
              <readonly/>
            </disk>
            <disk type='file' device='cdrom'>
              <source file='/srv/isos/linux.iso'/>
              <target dev='sda' bus='sata'/>
              <readonly/>
            </disk>
          </devices>
        </domain>"#;

        assert!(xml_has_readonly_media_path(
            xml,
            Path::new("/srv/isos/linux.iso")
        ));
        assert!(xml_has_readonly_media_path(
            xml,
            Path::new("/srv/disks/base-ro.qcow2")
        ));
        assert!(!xml_has_readonly_media_path(
            xml,
            Path::new("/srv/disks/writable.qcow2")
        ));
        assert!(!xml_has_readonly_media_path(
            xml,
            Path::new("/home/alice/secrets.txt")
        ));
    }

    #[test]
    fn persisted_acl_grants_round_trip() {
        let mut grants = std::collections::HashMap::new();
        grants.insert(
            "vm-uuid-1".to_string(),
            vec![GrantedAcl {
                qemu_user: "libvirt-qemu".to_string(),
                paths: vec![
                    PathBuf::from("/srv/isos"),
                    PathBuf::from("/srv/isos/ubuntu.iso"),
                ],
                summary: String::new(),
            }],
        );
        let text = serialize_persisted_acl_grants(&grants);
        let parsed = parse_persisted_acl_grants(&text);
        assert_eq!(parsed, grants);
    }
}
