//! First-start and on-demand host setup check for KVM, libvirt, permissions,
//! default network, UEFI firmware, and btrfs copy-on-write.

use std::path::Path;

use crate::backend::Backend;
use crate::capabilities::{DEFAULT_STORAGE_DIR, probe_host_capabilities};
use crate::model::{SetupCheckItem, SetupSeverity};

/// Run all host setup checks. Execute on a worker thread (never on the UI thread).
pub fn run_setup_checks(
    backend: Option<&dyn Backend>,
    connection_error: Option<&str>,
) -> Vec<SetupCheckItem> {
    let caps = probe_host_capabilities(backend);
    let mut items = Vec::with_capacity(6);

    // 1. KVM availability
    let kvm_path = Path::new("/dev/kvm");
    let kvm_rw = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(kvm_path)
        .is_ok();
    if caps.kvm_available && kvm_rw {
        items.push(SetupCheckItem {
            id: "kvm",
            title: "KVM hardware acceleration",
            severity: SetupSeverity::Ok,
            detail: "/dev/kvm is present and accessible.".into(),
            fix_command: None,
        });
    } else if caps.kvm_available {
        items.push(SetupCheckItem {
            id: "kvm",
            title: "KVM hardware acceleration",
            severity: SetupSeverity::Warning,
            detail: "/dev/kvm exists, but your user cannot open it read/write.".into(),
            fix_command: Some("sudo usermod -aG kvm \"$USER\" && newgrp kvm".into()),
        });
    } else {
        items.push(SetupCheckItem {
            id: "kvm",
            title: "KVM hardware acceleration",
            severity: SetupSeverity::Error,
            detail: "/dev/kvm is missing. Enable AMD-V / Intel VT-x in BIOS/UEFI and load kvm."
                .into(),
            fix_command: Some("sudo modprobe kvm_amd || sudo modprobe kvm_intel".into()),
        });
    }

    // 2. libvirt daemon running
    if backend.is_some() {
        items.push(SetupCheckItem {
            id: "libvirt",
            title: "libvirt daemon",
            severity: SetupSeverity::Ok,
            detail: "Connected to libvirt successfully.".into(),
            fix_command: None,
        });
    } else {
        items.push(SetupCheckItem {
            id: "libvirt",
            title: "libvirt daemon",
            severity: SetupSeverity::Error,
            detail: connection_error
                .map(|e| format!("Could not connect to libvirt: {e}"))
                .unwrap_or_else(|| "libvirt daemon is not running or unreachable.".into()),
            fix_command: Some("sudo systemctl enable --now libvirtd.service".into()),
        });
    }

    // 3. User permissions (non-root + libvirt group or polkit)
    let in_libvirt_group = user_in_group("libvirt");
    if backend.is_some() && in_libvirt_group {
        items.push(SetupCheckItem {
            id: "permissions",
            title: "User permissions (libvirt group)",
            severity: SetupSeverity::Ok,
            detail: "Running as a regular user in the 'libvirt' group.".into(),
            fix_command: None,
        });
    } else if backend.is_some() {
        items.push(SetupCheckItem {
            id: "permissions",
            title: "User permissions (polkit / libvirt group)",
            severity: SetupSeverity::Warning,
            detail: "Connected via polkit, but user is not in the 'libvirt' group (password prompts may appear)."
                .into(),
            fix_command: Some("sudo usermod -aG libvirt \"$USER\" && newgrp libvirt".into()),
        });
    } else {
        items.push(SetupCheckItem {
            id: "permissions",
            title: "User permissions (libvirt group)",
            severity: SetupSeverity::Error,
            detail: format!(
                "Your user needs membership in the 'libvirt' group (never run {} as root).",
                crate::APP_NAME
            ),
            fix_command: Some("sudo usermod -aG libvirt \"$USER\" && newgrp libvirt".into()),
        });
    }

    // 4. Default virtual network
    if caps.default_network_active {
        items.push(SetupCheckItem {
            id: "network",
            title: "Libvirt 'default' NAT network",
            severity: SetupSeverity::Ok,
            detail: "The 'default' virtual network is available.".into(),
            fix_command: None,
        });
    } else {
        items.push(SetupCheckItem {
            id: "network",
            title: "Libvirt 'default' NAT network",
            severity: SetupSeverity::Warning,
            detail: "The 'default' network is inactive or missing (VMs will have no default internet)."
                .into(),
            fix_command: Some(
                "sudo pacman -S --needed dnsmasq iptables-nft && sudo virsh net-start default && sudo virsh net-autostart default"
                    .into(),
            ),
        });
    }

    // 5. Firewall check for virbr0 DHCP/DNS/NAT (CachyOS enables UFW by default)
    if let Some(fw_item) = check_firewall_virbr0() {
        items.push(fw_item);
    }

    // 6. UEFI firmware (OVMF)
    if caps.uefi_available {
        items.push(SetupCheckItem {
            id: "uefi",
            title: "UEFI firmware (OVMF)",
            severity: SetupSeverity::Ok,
            detail: if caps.secure_boot_available {
                "OVMF UEFI and Secure Boot firmware detected.".into()
            } else {
                "OVMF UEFI firmware detected.".into()
            },
            fix_command: None,
        });
    } else {
        items.push(SetupCheckItem {
            id: "uefi",
            title: "UEFI firmware (OVMF)",
            severity: SetupSeverity::Error,
            detail: "OVMF UEFI firmware was not detected (required for modern Linux & Windows 11 defaults)."
                .into(),
            fix_command: Some("sudo pacman -S --needed edk2-ovmf".into()),
        });
    }

    // 6. GPU driver & DMABUF / VirGL readiness
    if let Some(node) = caps.preferred_gl_render_node() {
        items.push(SetupCheckItem {
            id: "gpu_gl",
            title: "GPU render node (DMABUF / VirGL)",
            severity: SetupSeverity::Ok,
            detail: format!(
                "Zero-copy DMABUF / VirGL ready on {} ({}, driver: {}).",
                node.path.display(),
                node.vendor_name,
                node.driver_name,
            ),
            fix_command: None,
        });
    } else if caps.has_nvidia_proprietary_only() {
        items.push(SetupCheckItem {
            id: "gpu_gl",
            title: "GPU render node (NVIDIA proprietary driver)",
            severity: SetupSeverity::Warning,
            detail: "Only the proprietary NVIDIA driver ('nvidia') was detected. QEMU's GBM/EGL \
                     render-node init fails with EGL_NOT_INITIALIZED on NVIDIA proprietary drivers, \
                     so new Linux VMs automatically use the 2D D-Bus shared-memory display instead \
                     of DMABUF. (If your CPU has an AMD/Intel iGPU, enabling it in BIOS/UEFI \
                     provides a Mesa render node for zero-copy DMABUF.)"
                .into(),
            fix_command: Some("ls -l /dev/dri/by-path/ && lspci -k | grep -A3 -E 'VGA|3D'".into()),
        });
    }

    // 7. btrfs copy-on-write check on VM image directory
    if caps.storage_is_btrfs && caps.storage_btrfs_cow_enabled {
        items.push(SetupCheckItem {
            id: "btrfs_cow",
            title: "btrfs copy-on-write on image folder",
            severity: SetupSeverity::Warning,
            detail: format!(
                "{DEFAULT_STORAGE_DIR} is on btrfs with CoW enabled. Trade-off: disabling CoW makes VM disk I/O significantly faster and avoids fragmentation, but disables btrfs data checksums on new VM images."
            ),
            fix_command: Some(format!("sudo chattr +C {DEFAULT_STORAGE_DIR}")),
        });
    } else if caps.storage_is_btrfs {
        items.push(SetupCheckItem {
            id: "btrfs_cow",
            title: "btrfs copy-on-write on image folder",
            severity: SetupSeverity::Ok,
            detail: format!("Copy-on-write is disabled (No_COW) on {DEFAULT_STORAGE_DIR}."),
            fix_command: None,
        });
    }

    items
}

fn check_firewall_virbr0() -> Option<SetupCheckItem> {
    let ufw_conf = std::fs::read_to_string("/etc/ufw/ufw.conf").ok()?;
    let enabled = ufw_conf
        .lines()
        .any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"));
    if !enabled {
        return None;
    }

    // `/etc/ufw/user.rules` is often 0640 root:root; if readable and already mentions virbr0, pass cleanly.
    let has_virbr0_rule = std::fs::read_to_string("/etc/ufw/user.rules")
        .map(|rules| rules.contains("virbr0"))
        .unwrap_or(false);

    if has_virbr0_rule {
        Some(SetupCheckItem {
            id: "firewall",
            title: "Firewall (UFW / virbr0)",
            severity: SetupSeverity::Ok,
            detail: "UFW rules for libvirt bridge 'virbr0' are configured.".into(),
            fix_command: None,
        })
    } else {
        Some(SetupCheckItem {
            id: "firewall",
            title: "Firewall (UFW may block VM DHCP/DNS)",
            severity: SetupSeverity::Warning,
            detail: "UFW firewall is enabled. Without virbr0 rules, VMs cannot get an IP via DHCP \
                     or reach the internet ('autoconfiguration failed')."
                .into(),
            fix_command: Some(
                "sudo ufw allow in on virbr0 to any port 67 proto udp && \
                 sudo ufw allow in on virbr0 to any port 53 && \
                 sudo ufw route allow in on virbr0 && \
                 sudo ufw route allow out on virbr0 && sudo ufw reload"
                    .into(),
            ),
        })
    }
}

fn user_in_group(group_name: &str) -> bool {
    let Ok(group_file) = std::fs::read_to_string("/etc/group") else {
        return false;
    };
    let username = std::env::var("USER").unwrap_or_default();
    if username.is_empty() {
        return false;
    }
    for line in group_file.lines() {
        let mut parts = line.split(':');
        let Some(name) = parts.next() else { continue };
        if name != group_name {
            continue;
        }
        let _pass = parts.next();
        let _gid = parts.next();
        if let Some(members) = parts.next() {
            return members.split(',').any(|m| m.trim() == username);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_checks_return_all_core_items_and_fix_commands_for_issues() {
        let items = run_setup_checks(None, Some("daemon stopped"));
        assert!(items.iter().any(|i| i.id == "kvm"));
        assert!(items.iter().any(|i| i.id == "libvirt"));
        assert!(items.iter().any(|i| i.id == "permissions"));
        assert!(items.iter().any(|i| i.id == "network"));
        assert!(items.iter().any(|i| i.id == "uefi"));
        for item in items.iter().filter(|i| i.severity != SetupSeverity::Ok) {
            assert!(
                item.fix_command.is_some(),
                "non-Ok setup check '{}' must provide an exact fix command",
                item.id
            );
        }
    }
}
