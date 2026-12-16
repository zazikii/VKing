use std::path::PathBuf;

pub use crate::auto_install::{AutoInstallInfo, AutoInstallState};
pub use crate::win_unattend::WindowsEdition;

/// High-level VM power state. Always rendered with an icon, word, and status colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VmState {
    Running,
    Paused,
    ShuttingDown,
    ShutOff,
    Saved,
    Crashed,
    Unknown,
}

impl VmState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Paused => "Paused",
            Self::ShuttingDown => "Stopping",
            Self::ShutOff => "Stopped",
            Self::Saved => "Saved",
            Self::Crashed => "Crashed",
            Self::Unknown => "Unknown",
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Running => "media-playback-start-symbolic",
            Self::Paused => "media-playback-pause-symbolic",
            Self::ShuttingDown => "system-shutdown-symbolic",
            Self::ShutOff => "media-playback-stop-symbolic",
            Self::Saved => "document-save-symbolic",
            Self::Crashed => "dialog-error-symbolic",
            Self::Unknown => "dialog-question-symbolic",
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Self::Running => "state-running",
            Self::Paused => "state-paused",
            Self::ShuttingDown => "state-paused",
            Self::ShutOff => "state-stopped",
            Self::Saved => "state-saved",
            Self::Crashed => "state-error",
            Self::Unknown => "state-stopped",
        }
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::ShuttingDown)
    }
}

/// Graphics protocols exposed in a domain's XML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphicsKind {
    Dbus {
        p2p: bool,
        gl: bool,
        address: Option<String>,
        graphics_index: u32,
    },
    Vnc {
        listen: Option<String>,
        port: Option<u16>,
        socket: Option<String>,
        graphics_index: u32,
    },
    Spice {
        graphics_index: u32,
    },
}

/// Summary metadata for a VM shown in the VM list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSummary {
    pub uuid: String,
    pub name: String,
    pub state: VmState,
    pub vcpus: u32,
    pub memory_mib: u64,
    pub persistent: bool,
    pub has_managed_save: bool,
    pub is_windows_hint: bool,
    pub has_3d_accel: bool,
    pub graphics: Vec<GraphicsKind>,
    pub disk_paths: Vec<PathBuf>,
    pub fallback_notes: Vec<String>,
    /// Automatic Windows install progress from `<vking:auto-install>` metadata, if any.
    pub auto_install: Option<AutoInstallInfo>,
}

/// Live performance metrics for one VM collected via `virConnectGetAllDomainStats`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VmStats {
    pub cpu_percent: f64,
    pub ram_used_mib: u64,
    pub ram_total_mib: u64,
    pub disk_read_bps: u64,
    pub disk_write_bps: u64,
    pub net_rx_bps: u64,
    pub net_tx_bps: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskDevice {
    pub device: String, // "disk" | "cdrom"
    pub target_dev: String,
    pub bus: String,
    pub source_path: Option<String>,
    pub format: Option<String>,
    pub cache: Option<String>,
    pub io: Option<String>,
    pub discard: Option<String>,
    pub readonly: bool,
    pub boot_order: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkDevice {
    pub interface_type: String,
    pub source: String,
    pub model: String,
    pub mac: Option<String>,
    pub queues: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbHostDevice {
    pub vendor_id: String,
    pub product_id: String,
    pub description: String,
    pub attached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolder {
    pub source_dir: String,
    pub target_tag: String,
    pub driver: String,
    pub readonly: bool,
}

/// Structured view of editable VM settings parsed from existing XML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmConfig {
    pub uuid: String,
    pub name: String,
    pub vcpus: u32,
    pub memory_mib: u64,
    pub cpu_mode: Option<String>,
    pub boot_order: Vec<String>,
    pub disks: Vec<DiskDevice>,
    pub networks: Vec<NetworkDevice>,
    pub usb_devices: Vec<UsbHostDevice>,
    pub shared_folders: Vec<SharedFolder>,
    pub has_memfd_shared: bool,
    pub has_dbus_graphics: bool,
    pub graphics_gl: bool,
    pub graphics_rendernode: Option<String>,
    pub video_accel3d: bool,
    pub raw_xml: String,
}

/// Snapshot metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub name: String,
    pub description: String,
    pub state: String,
    pub created_at: i64,
    pub is_current: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestOs {
    Linux,
    Windows11,
}

impl GuestOs {
    pub fn label(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Windows11 => "Windows 11",
        }
    }
}

/// Parameters submitted by the 4-step Create VM wizard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateVmSpec {
    pub name: String,
    pub os: GuestOs,
    pub iso_path: PathBuf,
    pub virtio_win_iso: Option<PathBuf>,
    pub vcpus: u32,
    pub memory_mib: u64,
    pub disk_size_gib: u64,
    pub storage_dir: PathBuf,
    pub enable_3d_accel: bool,
    pub enable_venus_experimental: bool,
    pub rendernode: Option<String>,
    pub start_immediately: bool,
    /// Windows 11 only: install unattended with this edition (account asked on first start).
    pub auto_install: Option<WindowsEdition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuRenderNode {
    pub path: PathBuf,
    pub vendor_name: String,
    pub vendor_id: String,
    pub driver_name: String,
    pub is_boot_vga: bool,
}

impl GpuRenderNode {
    /// True when driven by the proprietary NVIDIA kernel module (`nvidia`), where
    /// QEMU's GBM/EGL render-node initialization (`qemu_egl_rn_init`) fails with
    /// `EGL_NOT_INITIALIZED` under libvirt.
    pub fn is_nvidia_proprietary(&self) -> bool {
        self.driver_name == "nvidia"
    }

    /// True when this render node uses a Mesa-backed DRM driver (AMD, Intel, Nouveau, etc.)
    /// suitable for QEMU VirGL/EGL zero-copy DMABUF.
    pub fn supports_virgl_dmabuf(&self) -> bool {
        !self.is_nvidia_proprietary()
    }
}

/// Probed host virtualization capabilities used to validate VM defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCapabilities {
    pub kvm_available: bool,
    pub host_cpus: u32,
    pub host_memory_mib: u64,
    pub uefi_available: bool,
    pub secure_boot_available: bool,
    /// Secure Boot firmware with Microsoft's keys already enrolled (libvirt's `enrolledKeys`).
    pub secure_boot_keys_available: bool,
    pub virtio_gpu_3d: bool,
    pub virtio_gpu_blob: bool,
    pub dbus_graphics: bool,
    pub io_uring_supported: bool,
    pub swtpm_available: bool,
    pub virtiofsd_available: bool,
    pub default_network_active: bool,
    pub render_nodes: Vec<GpuRenderNode>,
    pub storage_dir: PathBuf,
    pub storage_is_btrfs: bool,
    pub storage_btrfs_cow_enabled: bool,
}

impl HostCapabilities {
    /// Best detected DRI render node backed by a Mesa-compatible driver (AMD/Intel/etc.).
    /// Prefers the primary desktop GPU (`boot_vga == 1`) among Mesa GPUs so zero-copy
    /// Wayland DMABUF stays on the same GPU driving the compositor.
    pub fn preferred_gl_render_node(&self) -> Option<&GpuRenderNode> {
        self.render_nodes
            .iter()
            .filter(|n| n.supports_virgl_dmabuf())
            .min_by_key(|n| (!n.is_boot_vga, n.path.clone()))
    }

    /// True when at least one DRI render node exists, and all of them use the
    /// proprietary NVIDIA driver (`nvidia`).
    pub fn has_nvidia_proprietary_only(&self) -> bool {
        !self.render_nodes.is_empty()
            && self
                .render_nodes
                .iter()
                .all(GpuRenderNode::is_nvidia_proprietary)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupSeverity {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCheckItem {
    pub id: &'static str,
    pub title: &'static str,
    pub severity: SetupSeverity,
    pub detail: String,
    pub fix_command: Option<String>,
}

/// Format bytes/sec into a compact human-readable rate (e.g., `12.4 MB/s`).
pub fn format_rate(bps: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let v = bps as f64;
    if v >= GIB {
        format!("{:.1} GB/s", v / GIB)
    } else if v >= MIB {
        format!("{:.1} MB/s", v / MIB)
    } else if v >= KIB {
        format!("{:.0} KB/s", v / KIB)
    } else {
        format!("{bps} B/s")
    }
}

/// Format MiB into a concise memory string (`4.0 GiB` or `512 MiB`).
pub fn format_mib(mib: u64) -> String {
    if mib >= 1024 {
        format!("{:.1} GiB", mib as f64 / 1024.0)
    } else {
        format!("{mib} MiB")
    }
}
