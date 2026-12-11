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

/// Detect the system user that libvirt runs QEMU as (Arch/CachyOS defaults to `nobody`).
pub fn detect_qemu_user() -> String {
    if let Ok(conf) = std::fs::read_to_string("/etc/libvirt/qemu.conf") {
        for line in conf.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("user") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let user = val.trim().trim_matches('"').trim_matches('\'');
                    if !user.is_empty() && !user.starts_with('+') {
                        return user.to_string();
                    }
                }
            }
        }
    }
    if let Ok(passwd) = std::fs::read_to_string("/etc/passwd") {
        for candidate in ["libvirt-qemu", "qemu"] {
            let prefix = format!("{candidate}:");
            if passwd.lines().any(|l| l.starts_with(&prefix)) {
                return candidate.to_string();
            }
        }
    }
    "nobody".to_string()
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

/// Grant libvirt's QEMU user traverse-only (`--x`) POSIX ACLs on user-owned parent
/// directories and read-only (`r--`) access on `file_path` so ISOs inside `$HOME` can boot
/// without moving them or running as root.
pub fn grant_qemu_file_read_acl(file_path: &Path) -> crate::CoreResult<String> {
    grant_qemu_file_access(file_path, false)
}

/// Grant libvirt's QEMU user traverse-only (`--x`) POSIX ACLs on user-owned parent
/// directories and read (`r--`) or read-write (`rw-`) access on `file_path`.
/// Only modifies entries owned by the current user (`geteuid()`), never requiring root.
pub fn grant_qemu_file_access(file_path: &Path, writable: bool) -> crate::CoreResult<String> {
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;

    if !file_path.exists() {
        return Err(crate::CoreError::Other(format!(
            "file does not exist: {}",
            file_path.display()
        )));
    }
    if !binary_exists("setfacl") {
        return Err(crate::CoreError::Other(
            "`setfacl` is not installed (install `acl` or move the ISO to /var/lib/libvirt/images)"
                .into(),
        ));
    }

    let qemu_user = detect_qemu_user();
    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    let my_uid = unsafe { libc::geteuid() };

    let mut dirs_to_grant: Vec<PathBuf> = Vec::new();
    let mut cur = file_path.parent();
    while let Some(dir) = cur {
        if dir == Path::new("/") {
            break;
        }
        if let Ok(meta) = std::fs::metadata(dir)
            && meta.uid() == my_uid
        {
            dirs_to_grant.push(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    dirs_to_grant.reverse();

    if !dirs_to_grant.is_empty() {
        let out = Command::new("setfacl")
            .args(["-m", &format!("u:{qemu_user}:x")])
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
    }

    if let Ok(meta) = std::fs::metadata(file_path)
        && meta.uid() == my_uid
    {
        let perms = if writable { "rw" } else { "r" };
        let out = Command::new("setfacl")
            .args(["-m", &format!("u:{qemu_user}:{perms}")])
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
    }

    Ok(format!(
        "Granted '{qemu_user}' traverse/{} ACL for {}",
        if writable { "read-write" } else { "read" },
        file_path.display()
    ))
}

/// Best-effort automatic ACL preparation for user-owned VM files (ISOs, disk images,
/// and shared folders) before QEMU starts. Safe no-op on non-Linux or system-owned files.
#[cfg(target_os = "linux")]
pub fn ensure_qemu_path_accessible(path: &Path, writable: bool, is_dir: bool) {
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;

    if !path.exists() || !binary_exists("setfacl") {
        return;
    }
    // SAFETY: `geteuid` is always safe to call.
    let my_uid = unsafe { libc::geteuid() };

    let target_owned_by_me = std::fs::metadata(path)
        .map(|m| m.uid() == my_uid)
        .unwrap_or(false);

    let mut owned_ancestors: Vec<PathBuf> = Vec::new();
    let mut cur = if is_dir { Some(path) } else { path.parent() };
    while let Some(dir) = cur {
        if dir == Path::new("/") {
            break;
        }
        if let Ok(meta) = std::fs::metadata(dir)
            && meta.uid() == my_uid
        {
            owned_ancestors.push(dir.to_path_buf());
        }
        cur = dir.parent();
    }

    // Nothing owned by our user (e.g. /var/lib/libvirt/images/...) -> let libvirt handle it.
    if !target_owned_by_me && owned_ancestors.is_empty() {
        return;
    }

    if is_dir {
        let qemu_user = detect_qemu_user();
        owned_ancestors.reverse();
        if !owned_ancestors.is_empty() {
            let _ = Command::new("setfacl")
                .args(["-m", &format!("u:{qemu_user}:x")])
                .args(&owned_ancestors)
                .output();
        }
    } else {
        let _ = grant_qemu_file_access(path, writable);
    }
}

#[cfg(not(target_os = "linux"))]
pub fn ensure_qemu_path_accessible(_path: &Path, _writable: bool, _is_dir: bool) {}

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
}
