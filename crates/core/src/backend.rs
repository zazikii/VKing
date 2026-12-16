use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use async_channel::Receiver;

use crate::error::CoreResult;
use crate::model::{SnapshotInfo, UsbHostDevice, VmState, VmStats, VmSummary};
use crate::storage::StorageReport;

/// Options controlling VM deletion. Disks are NEVER deleted unless explicitly listed & opted in.
#[derive(Debug, Clone, Default)]
pub struct DeleteOptions {
    pub delete_disks: bool,
    pub disk_paths: Vec<PathBuf>,
}

/// Live graphical stream opened by the backend for `vmui-display`.
#[derive(Debug)]
pub enum GraphicsStream {
    DbusP2p { stream: UnixStream },
    DbusAddress { address: String },
    VncFd { stream: UnixStream },
    VncTcp { host: String, port: u16 },
}

/// Asynchronous events pushed from the backend (libvirt event loop + visibility-gated stats).
#[derive(Debug, Clone)]
pub enum BackendEvent {
    /// A VM's lifecycle changed (started, stopped, paused, defined, undefined, etc.).
    DomainLifecycle {
        uuid: String,
        name: String,
        state: Option<VmState>,
    },
    /// Full domain list snapshot refreshed after a lifecycle change or initial connect.
    DomainListUpdated(Vec<VmSummary>),
    /// Bulk stats snapshot from `virConnectGetAllDomainStats` (1 Hz when visible).
    StatsUpdated(HashMap<String, VmStats>),
    /// Backend connection status or error notification.
    BackendError(String),
}

/// Hypervisor backend abstraction. Currently implemented by `LibvirtBackend`;
/// designed so future backends (e.g., Proxmox) can implement the same contract.
pub trait Backend: Send + Sync {
    /// Subscribe to pushed lifecycle and stats events.
    fn events(&self) -> Receiver<BackendEvent>;

    /// Inform the backend whether VM stats are currently visible on screen.
    /// When `false`, bulk stats polling pauses completely so idle CPU stays ~0%.
    fn set_stats_visible(&self, visible: bool);

    /// List all known VMs (running and shut off, including VMs created in virt-manager).
    fn list_vms(&self) -> CoreResult<Vec<VmSummary>>;

    /// Fetch the raw XML description of a VM (`inactive = true` fetches persistent config).
    fn get_vm_xml(&self, uuid: &str, inactive: bool) -> CoreResult<String>;

    /// Define/update a VM from raw XML, validating with `VIR_DOMAIN_DEFINE_VALIDATE` first.
    fn define_vm_xml(&self, xml: &str, validate: bool) -> CoreResult<VmSummary>;

    /// Start a shut-off or saved VM.
    fn start_vm(&self, uuid: &str) -> CoreResult<()>;

    /// Request a graceful ACPI shutdown.
    fn shutdown_vm(&self, uuid: &str) -> CoreResult<()>;

    /// Request a graceful reboot.
    fn reboot_vm(&self, uuid: &str) -> CoreResult<()>;

    /// Pause (suspend) a running VM.
    fn pause_vm(&self, uuid: &str) -> CoreResult<()>;

    /// Resume a paused VM.
    fn resume_vm(&self, uuid: &str) -> CoreResult<()>;

    /// Save VM memory state to disk (managed save).
    fn save_vm_state(&self, uuid: &str) -> CoreResult<()>;

    /// Immediately power off a VM (destructive — UI must confirm first).
    fn force_off_vm(&self, uuid: &str) -> CoreResult<()>;

    /// Delete (undefine) a VM. Only removes disk files when `opts.delete_disks == true`.
    fn delete_vm(&self, uuid: &str, opts: DeleteOptions) -> CoreResult<()>;

    /// Open a graphical console connection (prefers QEMU D-Bus P2P via `virDomainOpenGraphicsFD`,
    /// falling back to VNC if configured).
    fn open_graphics(&self, uuid: &str) -> CoreResult<GraphicsStream>;

    /// List snapshots for a VM.
    fn list_snapshots(&self, uuid: &str) -> CoreResult<Vec<SnapshotInfo>>;

    /// Create a named snapshot for a VM.
    fn create_snapshot(&self, uuid: &str, name: &str, description: &str) -> CoreResult<()>;

    /// Revert a VM to an existing snapshot.
    fn restore_snapshot(&self, uuid: &str, snapshot_name: &str) -> CoreResult<()>;

    /// Delete an existing snapshot.
    fn delete_snapshot(&self, uuid: &str, snapshot_name: &str) -> CoreResult<()>;

    /// List host USB devices available for passthrough.
    fn list_host_usb_devices(&self) -> CoreResult<Vec<UsbHostDevice>>;

    /// List available libvirt virtual network names.
    fn list_networks(&self) -> CoreResult<Vec<String>>;

    /// Create a qcow2 volume via libvirt's storage API (no `qemu-img` shell call).
    fn create_qcow2_volume(
        &self,
        pool_dir: &std::path::Path,
        filename: &str,
        size_gib: u64,
    ) -> CoreResult<PathBuf>;

    /// Check that a new disk of `needed_bytes` can live in `dir` and that QEMU could use it
    /// (see `storage::check_storage_dir`). Refusals come back as `CoreError::Storage`.
    fn check_storage_dir(
        &self,
        dir: &std::path::Path,
        needed_bytes: u64,
    ) -> CoreResult<StorageReport>;

    /// Return raw domain capabilities XML from libvirt for capability probing.
    fn domain_capabilities_xml(&self) -> CoreResult<String>;

    /// Create a raw volume (mode 0600) in the pool for `pool_dir` and upload `data` into it via
    /// libvirt's storage stream API. Returns the volume's path.
    fn upload_volume(
        &self,
        pool_dir: &std::path::Path,
        filename: &str,
        data: Vec<u8>,
    ) -> CoreResult<PathBuf>;

    /// Delete the storage volume at `path`. A path libvirt does not know is not an error.
    fn delete_volume(&self, path: &std::path::Path) -> CoreResult<()>;

    /// Press and release keys in a running VM (Linux input keycodes).
    fn send_key(&self, uuid: &str, linux_keycodes: Vec<u32>) -> CoreResult<()>;

    /// Set (or with `None`, remove) a custom metadata element in namespace `ns_uri`.
    /// `element_xml` carries no prefix or `xmlns`; libvirt adds `ns_prefix`. Applies to the
    /// persistent config and, when the VM is running, to the live definition too.
    fn set_metadata_element(
        &self,
        uuid: &str,
        ns_uri: &str,
        ns_prefix: &str,
        element_xml: Option<String>,
    ) -> CoreResult<()>;
}
