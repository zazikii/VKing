//! Dedicated libvirt worker thread implementing `Backend`.
//!
//! All libvirt FFI calls run exclusively on this worker thread — the GTK UI thread
//! communicates solely over channels and never touches `virt` directly.

use std::collections::HashMap;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver as StdReceiver, RecvTimeoutError, Sender as StdSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use async_channel::{Receiver, Sender};
use tracing::{debug, warn};
use virt::connect::Connect;
use virt::domain::Domain;
use virt::storage_pool::StoragePool;
use virt::storage_vol::StorageVol;
use virt::stream::Stream;
use virt::sys;

use crate::backend::{Backend, BackendEvent, DeleteOptions, GraphicsStream};
use crate::error::{CoreError, CoreResult};
use crate::libvirt::events::{LifecycleSubscription, RawLifecycleEvent, ensure_event_loop_running};
use crate::libvirt::parse::{
    is_unix_dbus_address, parse_domain_meta, parse_snapshot_xml, xml_escape,
};
use crate::libvirt::stats::StatsTracker;
use crate::libvirt::stats_schedule::{StatsAction, StatsSchedule};
use crate::model::{GraphicsKind, SnapshotInfo, UsbHostDevice, VmState, VmSummary};
use crate::storage::{StorageContext, StorageReport, check_storage_dir, parse_dac_baselabel};

/// How long `virDomainSendKey` holds each key down.
const SEND_KEY_HOLD_MS: u32 = 60;
/// Chunk size for `virStreamSend` when uploading volume contents.
const UPLOAD_CHUNK: usize = 64 * 1024;

/// Local libvirt URIs accepted by VKing v1 (remote hosts are out of scope so local
/// disk cleanup and host diagnostics can never run against a remote host's paths).
pub const ALLOWED_LOCAL_URIS: &[&str] = &["qemu:///system", "qemu:///session", "test:///default"];

/// Ensure `uri` is one of the allowed local libvirt URIs.
pub fn validate_local_uri(uri: &str) -> CoreResult<()> {
    if ALLOWED_LOCAL_URIS.contains(&uri) {
        Ok(())
    } else {
        Err(CoreError::Validation(format!(
            "unsupported libvirt URI '{uri}': {} only supports local URIs ({})",
            crate::APP_NAME,
            ALLOWED_LOCAL_URIS.join(", ")
        )))
    }
}

enum WorkerCmd {
    SetStatsVisible(bool),
    LifecycleSignal(RawLifecycleEvent),
    ListVms(StdSender<CoreResult<Vec<VmSummary>>>),
    GetVmXml {
        uuid: String,
        inactive: bool,
        reply: StdSender<CoreResult<String>>,
    },
    DefineVmXml {
        xml: String,
        validate: bool,
        reply: StdSender<CoreResult<VmSummary>>,
    },
    StartVm {
        uuid: String,
        reply: StdSender<CoreResult<()>>,
    },
    ShutdownVm {
        uuid: String,
        reply: StdSender<CoreResult<()>>,
    },
    RebootVm {
        uuid: String,
        reply: StdSender<CoreResult<()>>,
    },
    PauseVm {
        uuid: String,
        reply: StdSender<CoreResult<()>>,
    },
    ResumeVm {
        uuid: String,
        reply: StdSender<CoreResult<()>>,
    },
    SaveVmState {
        uuid: String,
        reply: StdSender<CoreResult<()>>,
    },
    ForceOffVm {
        uuid: String,
        reply: StdSender<CoreResult<()>>,
    },
    DeleteVm {
        uuid: String,
        opts: DeleteOptions,
        reply: StdSender<CoreResult<()>>,
    },
    OpenGraphics {
        uuid: String,
        reply: StdSender<CoreResult<GraphicsStream>>,
    },
    ListSnapshots {
        uuid: String,
        reply: StdSender<CoreResult<Vec<SnapshotInfo>>>,
    },
    CreateSnapshot {
        uuid: String,
        name: String,
        description: String,
        reply: StdSender<CoreResult<()>>,
    },
    RestoreSnapshot {
        uuid: String,
        snapshot_name: String,
        reply: StdSender<CoreResult<()>>,
    },
    DeleteSnapshot {
        uuid: String,
        snapshot_name: String,
        reply: StdSender<CoreResult<()>>,
    },
    ListHostUsb(StdSender<CoreResult<Vec<UsbHostDevice>>>),
    ListNetworks(StdSender<CoreResult<Vec<String>>>),
    CreateQcow2Volume {
        pool_dir: PathBuf,
        filename: String,
        size_gib: u64,
        reply: StdSender<CoreResult<PathBuf>>,
    },
    /// Whether libvirt has a pool for `dir`, and the uid/gid it runs QEMU as.
    StorageFacts {
        dir: PathBuf,
        reply: StdSender<CoreResult<PoolAndQemuIds>>,
    },
    DomainCapabilitiesXml(StdSender<CoreResult<String>>),
    UploadVolume {
        pool_dir: PathBuf,
        filename: String,
        data: Vec<u8>,
        reply: StdSender<CoreResult<PathBuf>>,
    },
    DeleteVolume {
        path: PathBuf,
        reply: StdSender<CoreResult<()>>,
    },
    SendKey {
        uuid: String,
        keycodes: Vec<u32>,
        reply: StdSender<CoreResult<()>>,
    },
    SetMetadataElement {
        uuid: String,
        ns_uri: String,
        ns_prefix: String,
        element_xml: Option<String>,
        reply: StdSender<CoreResult<()>>,
    },
    Shutdown,
}

/// Whether libvirt has a pool for a folder, and QEMU's `(uid, gid)` from its DAC label.
type PoolAndQemuIds = (bool, Option<(u32, u32)>);

pub struct LibvirtBackend {
    uri: String,
    cmd_tx: StdSender<WorkerCmd>,
    event_rx: Receiver<BackendEvent>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl LibvirtBackend {
    /// Connect to libvirt (e.g. `qemu:///system` or `test:///default`) on a dedicated worker thread.
    pub fn connect(uri: impl Into<String>) -> CoreResult<Arc<Self>> {
        let uri = uri.into();
        validate_local_uri(&uri)?;
        ensure_event_loop_running();

        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (event_tx, event_rx) = async_channel::unbounded::<BackendEvent>();
        let (init_tx, init_rx) = mpsc::channel::<CoreResult<()>>();

        let cmd_tx_for_events = cmd_tx.clone();
        let worker_uri = uri.clone();
        let worker = std::thread::Builder::new()
            .name("vmui-libvirt-worker".into())
            .spawn(move || {
                worker_main(worker_uri, cmd_rx, cmd_tx_for_events, event_tx, init_tx);
            })?;

        init_rx
            .recv()
            .map_err(|_| CoreError::WorkerDisconnected)??;

        Ok(Arc::new(Self {
            uri,
            cmd_tx,
            event_rx,
            worker: Mutex::new(Some(worker)),
        }))
    }

    fn call<T>(&self, build: impl FnOnce(StdSender<CoreResult<T>>) -> WorkerCmd) -> CoreResult<T> {
        let (tx, rx) = mpsc::channel();
        self.cmd_tx
            .send(build(tx))
            .map_err(|_| CoreError::WorkerDisconnected)?;
        rx.recv().map_err(|_| CoreError::WorkerDisconnected)?
    }
}

impl Drop for LibvirtBackend {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
        if let Ok(mut guard) = self.worker.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Backend for LibvirtBackend {
    fn events(&self) -> Receiver<BackendEvent> {
        self.event_rx.clone()
    }

    fn set_stats_visible(&self, visible: bool) {
        let _ = self.cmd_tx.send(WorkerCmd::SetStatsVisible(visible));
    }

    fn list_vms(&self) -> CoreResult<Vec<VmSummary>> {
        self.call(WorkerCmd::ListVms)
    }

    fn get_vm_xml(&self, uuid: &str, inactive: bool) -> CoreResult<String> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::GetVmXml {
            uuid,
            inactive,
            reply,
        })
    }

    fn define_vm_xml(&self, xml: &str, validate: bool) -> CoreResult<VmSummary> {
        let xml = xml.to_string();
        self.call(|reply| WorkerCmd::DefineVmXml {
            xml,
            validate,
            reply,
        })
    }

    fn start_vm(&self, uuid: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::StartVm { uuid, reply })
    }

    fn shutdown_vm(&self, uuid: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::ShutdownVm { uuid, reply })
    }

    fn reboot_vm(&self, uuid: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::RebootVm { uuid, reply })
    }

    fn pause_vm(&self, uuid: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::PauseVm { uuid, reply })
    }

    fn resume_vm(&self, uuid: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::ResumeVm { uuid, reply })
    }

    fn save_vm_state(&self, uuid: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::SaveVmState { uuid, reply })
    }

    fn force_off_vm(&self, uuid: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::ForceOffVm { uuid, reply })
    }

    fn delete_vm(&self, uuid: &str, opts: DeleteOptions) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::DeleteVm { uuid, opts, reply })
    }

    fn open_graphics(&self, uuid: &str) -> CoreResult<GraphicsStream> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::OpenGraphics { uuid, reply })
    }

    fn list_snapshots(&self, uuid: &str) -> CoreResult<Vec<SnapshotInfo>> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::ListSnapshots { uuid, reply })
    }

    fn create_snapshot(&self, uuid: &str, name: &str, description: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        let name = name.to_string();
        let description = description.to_string();
        self.call(|reply| WorkerCmd::CreateSnapshot {
            uuid,
            name,
            description,
            reply,
        })
    }

    fn restore_snapshot(&self, uuid: &str, snapshot_name: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        let snapshot_name = snapshot_name.to_string();
        self.call(|reply| WorkerCmd::RestoreSnapshot {
            uuid,
            snapshot_name,
            reply,
        })
    }

    fn delete_snapshot(&self, uuid: &str, snapshot_name: &str) -> CoreResult<()> {
        let uuid = uuid.to_string();
        let snapshot_name = snapshot_name.to_string();
        self.call(|reply| WorkerCmd::DeleteSnapshot {
            uuid,
            snapshot_name,
            reply,
        })
    }

    fn list_host_usb_devices(&self) -> CoreResult<Vec<UsbHostDevice>> {
        self.call(WorkerCmd::ListHostUsb)
    }

    fn list_networks(&self) -> CoreResult<Vec<String>> {
        self.call(WorkerCmd::ListNetworks)
    }

    fn create_qcow2_volume(
        &self,
        pool_dir: &Path,
        filename: &str,
        size_gib: u64,
    ) -> CoreResult<PathBuf> {
        let pool_dir = pool_dir.to_path_buf();
        let filename = filename.to_string();
        self.call(|reply| WorkerCmd::CreateQcow2Volume {
            pool_dir,
            filename,
            size_gib,
            reply,
        })
    }

    fn check_storage_dir(&self, dir: &Path, needed_bytes: u64) -> CoreResult<StorageReport> {
        let pool_dir = dir.to_path_buf();
        let (pool_exists, dac_label) = self.call(|reply| WorkerCmd::StorageFacts {
            dir: pool_dir,
            reply,
        })?;
        // File system probing runs here, on the caller's thread, never on the worker.
        let ctx = StorageContext::for_libvirt(&self.uri, pool_exists, dac_label);
        Ok(check_storage_dir(dir, needed_bytes, &ctx)?)
    }

    fn upload_volume(&self, pool_dir: &Path, filename: &str, data: Vec<u8>) -> CoreResult<PathBuf> {
        let pool_dir = pool_dir.to_path_buf();
        let filename = filename.to_string();
        self.call(|reply| WorkerCmd::UploadVolume {
            pool_dir,
            filename,
            data,
            reply,
        })
    }

    fn delete_volume(&self, path: &Path) -> CoreResult<()> {
        let path = path.to_path_buf();
        self.call(|reply| WorkerCmd::DeleteVolume { path, reply })
    }

    fn send_key(&self, uuid: &str, linux_keycodes: Vec<u32>) -> CoreResult<()> {
        let uuid = uuid.to_string();
        self.call(|reply| WorkerCmd::SendKey {
            uuid,
            keycodes: linux_keycodes,
            reply,
        })
    }

    fn set_metadata_element(
        &self,
        uuid: &str,
        ns_uri: &str,
        ns_prefix: &str,
        element_xml: Option<String>,
    ) -> CoreResult<()> {
        let uuid = uuid.to_string();
        let ns_uri = ns_uri.to_string();
        let ns_prefix = ns_prefix.to_string();
        self.call(|reply| WorkerCmd::SetMetadataElement {
            uuid,
            ns_uri,
            ns_prefix,
            element_xml,
            reply,
        })
    }

    fn domain_capabilities_xml(&self) -> CoreResult<String> {
        self.call(WorkerCmd::DomainCapabilitiesXml)
    }
}

fn worker_main(
    uri: String,
    cmd_rx: StdReceiver<WorkerCmd>,
    cmd_tx_self: StdSender<WorkerCmd>,
    event_tx: Sender<BackendEvent>,
    init_tx: StdSender<CoreResult<()>>,
) {
    let conn = match Connect::open(Some(&uri)) {
        Ok(c) => c,
        Err(e) => {
            let _ = init_tx.send(Err(CoreError::Libvirt(e)));
            return;
        }
    };

    // Register lifecycle events on the dedicated libvirt event loop thread.
    let event_tx_cb = event_tx.clone();
    let _subscription = match LifecycleSubscription::register(&conn, move |ev| {
        let _ = event_tx_cb.try_send(BackendEvent::DomainLifecycle {
            uuid: ev.uuid.clone(),
            name: ev.name.clone(),
            state: ev.state,
        });
        let _ = cmd_tx_self.send(WorkerCmd::LifecycleSignal(ev));
    }) {
        Ok(sub) => Some(sub),
        Err(err) => {
            warn!(
                "lifecycle event subscription unavailable ({err}); updates will still occur on user actions"
            );
            None
        }
    };

    let _ = init_tx.send(Ok(()));

    // Bulk stats run only while the window is visible and a VM is active.
    let mut schedule = StatsSchedule::new();
    let mut stats_tracker = StatsTracker::default();

    // Emit initial domain list immediately.
    if let Ok(list) = collect_vm_summaries(&conn) {
        let mut published = None;
        publish_vm_list(list, &event_tx, &mut published);
        if let Some(any_active) = published {
            schedule.set_any_active(any_active, Instant::now());
        }
    }

    'worker: loop {
        let cmd = match schedule.wait(Instant::now()) {
            Some(wait) => match cmd_rx.recv_timeout(wait) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            // Window hidden or no VM active: block until a command or lifecycle event (~0% CPU).
            None => match cmd_rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            },
        };

        // Whether any VM is active in the latest list published while handling this command.
        let mut published = None;
        if let Some(cmd) = cmd {
            match cmd {
                WorkerCmd::Shutdown => break,
                WorkerCmd::SetStatsVisible(visible) => {
                    debug!("libvirt bulk stats visible={visible}");
                    let action = schedule.set_visible(visible, Instant::now());
                    apply_stats_action(action, &conn, &mut stats_tracker, &event_tx);
                }
                WorkerCmd::LifecycleSignal(_ev) => {
                    // Coalesce any burst of lifecycle signals already queued. `Shutdown` must
                    // break out of the worker loop — treating it as a handled no-op here would
                    // drop the only shutdown request and make `Drop for LibvirtBackend` block
                    // forever in `join()`.
                    while let Ok(next) = cmd_rx.try_recv() {
                        match next {
                            WorkerCmd::LifecycleSignal(_) => {}
                            WorkerCmd::Shutdown => break 'worker,
                            other => handle_command(&conn, other, &event_tx, &mut published),
                        }
                    }
                    match collect_vm_summaries(&conn) {
                        Ok(list) => publish_vm_list(list, &event_tx, &mut published),
                        Err(e) => {
                            let _ = event_tx.try_send(BackendEvent::BackendError(e.to_string()));
                        }
                    }
                }
                other => handle_command(&conn, other, &event_tx, &mut published),
            }
        }
        if let Some(any_active) = published {
            let action = schedule.set_any_active(any_active, Instant::now());
            apply_stats_action(action, &conn, &mut stats_tracker, &event_tx);
        }

        if schedule.take_due(Instant::now()) {
            send_stats_sample(&conn, &mut stats_tracker, &event_tx);
        }
    }

    // `_subscription` drops before `conn` so `virConnectDomainEventDeregisterAny` runs cleanly.
    drop(_subscription);
    drop(conn);
}

fn send_stats_sample(
    conn: &Connect,
    stats_tracker: &mut StatsTracker,
    event_tx: &Sender<BackendEvent>,
) {
    match stats_tracker.sample_all(conn) {
        Ok(stats) => {
            let _ = event_tx.try_send(BackendEvent::StatsUpdated(stats));
        }
        Err(err) => warn!("bulk stats error: {err}"),
    }
}

fn apply_stats_action(
    action: StatsAction,
    conn: &Connect,
    stats_tracker: &mut StatsTracker,
    event_tx: &Sender<BackendEvent>,
) {
    match action {
        StatsAction::Nothing => {}
        StatsAction::SampleNow => send_stats_sample(conn, stats_tracker, event_tx),
        StatsAction::Clear => {
            *stats_tracker = StatsTracker::default();
            let _ = event_tx.try_send(BackendEvent::StatsUpdated(HashMap::new()));
        }
    }
}

/// Run one command. When it publishes a VM list, `published` is set to whether any VM is active.
fn handle_command(
    conn: &Connect,
    cmd: WorkerCmd,
    event_tx: &Sender<BackendEvent>,
    published: &mut Option<bool>,
) {
    match cmd {
        WorkerCmd::ListVms(reply) => {
            let _ = reply.send(collect_vm_summaries(conn));
        }
        WorkerCmd::GetVmXml {
            uuid,
            inactive,
            reply,
        } => {
            let res = lookup_domain(conn, &uuid).and_then(|dom| {
                let flags = if inactive {
                    sys::VIR_DOMAIN_XML_INACTIVE | sys::VIR_DOMAIN_XML_SECURE
                } else {
                    sys::VIR_DOMAIN_XML_SECURE
                };
                dom.xml_desc(flags).map_err(CoreError::from)
            });
            let _ = reply.send(res);
        }
        WorkerCmd::DefineVmXml {
            xml,
            validate,
            reply,
        } => {
            let res = (|| {
                let flags = if validate {
                    sys::VIR_DOMAIN_DEFINE_VALIDATE
                } else {
                    0
                };
                let dom = conn.define_domain_xml_flags(&xml, flags)?;
                summarize_domain(&dom)
            })();
            if res.is_ok()
                && let Ok(list) = collect_vm_summaries(conn)
            {
                publish_vm_list(list, event_tx, published);
            }
            let _ = reply.send(res);
        }
        WorkerCmd::StartVm { uuid, reply } => {
            let res = start_domain_impl(conn, &uuid);
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::ShutdownVm { uuid, reply } => {
            let res =
                lookup_domain(conn, &uuid).and_then(|d| d.shutdown().map_err(CoreError::from));
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::RebootVm { uuid, reply } => {
            let res = lookup_domain(conn, &uuid).and_then(|d| d.reboot(0).map_err(CoreError::from));
            let _ = reply.send(res);
        }
        WorkerCmd::PauseVm { uuid, reply } => {
            let res = lookup_domain(conn, &uuid).and_then(|d| d.suspend().map_err(CoreError::from));
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::ResumeVm { uuid, reply } => {
            let res = lookup_domain(conn, &uuid).and_then(|d| d.resume().map_err(CoreError::from));
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::SaveVmState { uuid, reply } => {
            let res =
                lookup_domain(conn, &uuid).and_then(|d| d.managed_save(0).map_err(CoreError::from));
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::ForceOffVm { uuid, reply } => {
            let res = lookup_domain(conn, &uuid).and_then(|d| d.destroy().map_err(CoreError::from));
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::DeleteVm { uuid, opts, reply } => {
            let res = delete_domain_impl(conn, &uuid, &opts);
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::OpenGraphics { uuid, reply } => {
            let res = open_graphics_impl(conn, &uuid);
            let _ = reply.send(res);
        }
        WorkerCmd::ListSnapshots { uuid, reply } => {
            let res = list_snapshots_impl(conn, &uuid);
            let _ = reply.send(res);
        }
        WorkerCmd::CreateSnapshot {
            uuid,
            name,
            description,
            reply,
        } => {
            let res = lookup_domain(conn, &uuid).and_then(|dom| {
                let xml = format!(
                    "<domainsnapshot><name>{}</name><description>{}</description></domainsnapshot>",
                    xml_escape(&name),
                    xml_escape(&description),
                );
                dom.create_snapshot_xml(&xml, 0)
                    .map(|_| ())
                    .map_err(CoreError::from)
            });
            let _ = reply.send(res);
        }
        WorkerCmd::RestoreSnapshot {
            uuid,
            snapshot_name,
            reply,
        } => {
            let res = lookup_domain(conn, &uuid).and_then(|dom| {
                let snap = Domain::lookup_snapshot_by_name(&dom, &snapshot_name, 0)?;
                snap.revert(0).map_err(CoreError::from)
            });
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::DeleteSnapshot {
            uuid,
            snapshot_name,
            reply,
        } => {
            let res = lookup_domain(conn, &uuid).and_then(|dom| {
                let snap = Domain::lookup_snapshot_by_name(&dom, &snapshot_name, 0)?;
                snap.delete(0).map_err(CoreError::from)
            });
            let _ = reply.send(res);
        }
        WorkerCmd::ListHostUsb(reply) => {
            let _ = reply.send(list_host_usb_impl(conn));
        }
        WorkerCmd::ListNetworks(reply) => {
            let res = conn
                .list_all_networks(0)
                .map(|nets| nets.into_iter().filter_map(|n| n.name().ok()).collect())
                .map_err(CoreError::from);
            let _ = reply.send(res);
        }
        WorkerCmd::CreateQcow2Volume {
            pool_dir,
            filename,
            size_gib,
            reply,
        } => {
            let _ = reply.send(create_qcow2_volume_impl(
                conn, &pool_dir, &filename, size_gib,
            ));
        }
        WorkerCmd::DomainCapabilitiesXml(reply) => {
            let res = conn
                .domain_capabilities(None, Some("x86_64"), Some("q35"), Some("kvm"), 0)
                .or_else(|_| conn.domain_capabilities(None, None, None, None, 0))
                .map_err(CoreError::from);
            let _ = reply.send(res);
        }
        WorkerCmd::StorageFacts { dir, reply } => {
            let pool_exists = find_pool_for_dir(conn, &dir).is_some();
            let dac_label = conn
                .capabilities()
                .ok()
                .and_then(|caps| parse_dac_baselabel(&caps));
            let _ = reply.send(Ok((pool_exists, dac_label)));
        }
        WorkerCmd::UploadVolume {
            pool_dir,
            filename,
            data,
            reply,
        } => {
            let _ = reply.send(upload_volume_impl(conn, &pool_dir, &filename, &data));
        }
        WorkerCmd::DeleteVolume { path, reply } => {
            let _ = reply.send(delete_volume_impl(conn, &path));
        }
        WorkerCmd::SendKey {
            uuid,
            keycodes,
            reply,
        } => {
            let res = lookup_domain(conn, &uuid).and_then(|dom| {
                let mut codes = keycodes;
                dom.send_key(
                    sys::VIR_KEYCODE_SET_LINUX,
                    SEND_KEY_HOLD_MS,
                    codes.as_mut_ptr(),
                    codes.len() as i32,
                    0,
                )
                .map_err(CoreError::from)
            });
            let _ = reply.send(res);
        }
        WorkerCmd::SetMetadataElement {
            uuid,
            ns_uri,
            ns_prefix,
            element_xml,
            reply,
        } => {
            let res = lookup_domain(conn, &uuid).and_then(|dom| {
                let mut flags = sys::VIR_DOMAIN_AFFECT_CONFIG;
                if dom.is_active().unwrap_or(false) {
                    flags |= sys::VIR_DOMAIN_AFFECT_LIVE;
                }
                dom.set_metadata(
                    sys::VIR_DOMAIN_METADATA_ELEMENT as i32,
                    element_xml.as_deref(),
                    Some(&ns_prefix),
                    Some(&ns_uri),
                    flags,
                )
                .map_err(CoreError::from)
            });
            push_refresh_on_ok(conn, &res, event_tx, published);
            let _ = reply.send(res);
        }
        WorkerCmd::SetStatsVisible(_) | WorkerCmd::LifecycleSignal(_) | WorkerCmd::Shutdown => {}
    }
}

fn push_refresh_on_ok(
    conn: &Connect,
    res: &CoreResult<()>,
    event_tx: &Sender<BackendEvent>,
    published: &mut Option<bool>,
) {
    if res.is_ok()
        && let Ok(list) = collect_vm_summaries(conn)
    {
        publish_vm_list(list, event_tx, published);
    }
}

/// Send a fresh VM list to the UI and record in `published` whether any VM in it is active, so
/// the stats schedule follows every list the worker publishes (with or without lifecycle events).
fn publish_vm_list(
    list: Vec<VmSummary>,
    event_tx: &Sender<BackendEvent>,
    published: &mut Option<bool>,
) {
    *published = Some(list.iter().any(|vm| vm.state.is_active()));
    let _ = event_tx.try_send(BackendEvent::DomainListUpdated(list));
}

fn lookup_domain(conn: &Connect, uuid: &str) -> CoreResult<Domain> {
    conn.lookup_domain_by_uuid_string(uuid)
        .map_err(|_| CoreError::VmNotFound(uuid.to_string()))
}

fn collect_vm_summaries(conn: &Connect) -> CoreResult<Vec<VmSummary>> {
    let domains = conn.list_all_domains(0)?;
    let mut out = Vec::with_capacity(domains.len());
    for dom in domains {
        if let Ok(summary) = summarize_domain(&dom) {
            out.push(summary);
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok(out)
}

fn summarize_domain(dom: &Domain) -> CoreResult<VmSummary> {
    let uuid = dom.uuid_string()?;
    let name = dom.name()?;
    let info = dom.info()?;
    let persistent = dom.is_persistent().unwrap_or(true);
    let has_managed_save = dom.has_managed_save(0).unwrap_or(false);

    let state = match info.state {
        virt::enumutil::Enum::Known(virt::domain::DomainState::Running)
        | virt::enumutil::Enum::Known(virt::domain::DomainState::Blocked) => VmState::Running,
        virt::enumutil::Enum::Known(virt::domain::DomainState::Paused)
        | virt::enumutil::Enum::Known(virt::domain::DomainState::PMSuspended) => VmState::Paused,
        virt::enumutil::Enum::Known(virt::domain::DomainState::Shutdown) => VmState::ShuttingDown,
        virt::enumutil::Enum::Known(virt::domain::DomainState::Shutoff) => {
            if has_managed_save {
                VmState::Saved
            } else {
                VmState::ShutOff
            }
        }
        virt::enumutil::Enum::Known(virt::domain::DomainState::Crashed) => VmState::Crashed,
        _ => VmState::Unknown,
    };

    let xml = dom.xml_desc(0).unwrap_or_default();
    let meta = parse_domain_meta(&xml);

    Ok(VmSummary {
        uuid,
        name,
        state,
        vcpus: info.nr_virt_cpu,
        memory_mib: info.max_mem / 1024,
        persistent,
        has_managed_save,
        is_windows_hint: meta.is_windows_hint,
        has_3d_accel: meta.has_3d_accel,
        graphics: meta.graphics,
        disk_paths: meta.disk_paths,
        fallback_notes: meta.fallback_notes,
        auto_install: meta.auto_install,
    })
}

fn delete_domain_impl(conn: &Connect, uuid: &str, opts: &DeleteOptions) -> CoreResult<()> {
    let dom = lookup_domain(conn, uuid)?;
    // The automatic-install answer disc holds the account password and is not one of the
    // VM's disks: always delete it, and keep the VM (which tracks it) if that fails.
    let answer_media = dom
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
        .ok()
        .and_then(|xml| crate::auto_install::parse_auto_install(&xml))
        .and_then(|info| info.media);
    if dom.is_active().unwrap_or(false) {
        dom.destroy()?;
    }
    if let Some(media) = &answer_media
        && let Err(e) = delete_volume_impl(conn, media)
    {
        warn!(uuid, "answer disc not deleted: {e}");
        return Err(CoreError::Other(format!(
            "{} Then delete the VM again.",
            crate::auto_install::answer_disc_delete_message(media)
        )));
    }

    let undefine_flags = sys::VIR_DOMAIN_UNDEFINE_MANAGED_SAVE
        | sys::VIR_DOMAIN_UNDEFINE_SNAPSHOTS_METADATA
        | sys::VIR_DOMAIN_UNDEFINE_NVRAM
        | sys::VIR_DOMAIN_UNDEFINE_TPM;

    if dom.is_persistent().unwrap_or(true) {
        // Some drivers (like `test:///default`) reject flags such as NVRAM/TPM; fall back gracefully.
        if dom.undefine_flags(undefine_flags).is_err() {
            dom.undefine()?;
        }
    }

    if opts.delete_disks {
        for path in &opts.disk_paths {
            if let Ok(vol) = conn.lookup_storage_vol_by_path(&path.to_string_lossy()) {
                let _ = vol.delete(0);
            } else if path.exists() {
                std::fs::remove_file(path)?;
            }
        }
    }

    Ok(())
}

fn open_graphics_impl(conn: &Connect, uuid: &str) -> CoreResult<GraphicsStream> {
    let dom = lookup_domain(conn, uuid)?;
    if !dom.is_active().unwrap_or(false) {
        return Err(CoreError::GraphicsUnavailable(
            "VM is not running; start it first.".into(),
        ));
    }

    let xml = dom.xml_desc(0)?;
    let meta = parse_domain_meta(&xml);

    // 1. Prefer QEMU D-Bus P2P via virDomainOpenGraphicsFD.
    for g in &meta.graphics {
        if let GraphicsKind::Dbus {
            p2p: true,
            graphics_index,
            ..
        } = g
        {
            let fd =
                dom.open_graphics_fd(*graphics_index, sys::VIR_DOMAIN_OPEN_GRAPHICS_SKIPAUTH)?;
            // SAFETY: `virDomainOpenGraphicsFD` transfers ownership of a valid Unix socket FD.
            let stream = unsafe { UnixStream::from_raw_fd(fd as RawFd) };
            return Ok(GraphicsStream::DbusP2p { stream });
        }
    }

    // 2. Non-P2P D-Bus address if configured. Only local unix: sockets are accepted:
    //    domain XML is untrusted input and zbus would otherwise honour `unixexec:`
    //    (spawns a process) or `tcp:` (dials a remote host).
    let mut refused_display: Option<String> = None;
    for g in &meta.graphics {
        if let GraphicsKind::Dbus {
            address: Some(addr),
            ..
        } = g
        {
            if is_unix_dbus_address(addr) {
                return Ok(GraphicsStream::DbusAddress {
                    address: addr.clone(),
                });
            }
            let reason = "refusing QEMU D-Bus display address from VM XML: only local unix: sockets are allowed".to_string();
            warn!("{reason}");
            refused_display = Some(reason);
        }
    }

    // 3. VNC fallback: prefer virDomainOpenGraphicsFD, then TCP loopback port.
    let mut refused_vnc: Option<String> = None;
    for g in &meta.graphics {
        if let GraphicsKind::Vnc {
            listen,
            port,
            graphics_index,
            ..
        } = g
        {
            if let Ok(fd) =
                dom.open_graphics_fd(*graphics_index, sys::VIR_DOMAIN_OPEN_GRAPHICS_SKIPAUTH)
            {
                // SAFETY: Valid Unix socket FD returned by libvirt.
                let stream = unsafe { UnixStream::from_raw_fd(fd as RawFd) };
                return Ok(GraphicsStream::VncFd { stream });
            }
            if let Some(port) = *port {
                match vnc_loopback_host(listen.as_deref()) {
                    Ok(host) => return Ok(GraphicsStream::VncTcp { host, port }),
                    Err(reason) => {
                        warn!("{reason}");
                        refused_vnc = Some(reason);
                    }
                }
            }
        }
    }

    if let Some(reason) = refused_vnc.or(refused_display) {
        return Err(CoreError::GraphicsUnavailable(reason));
    }

    Err(CoreError::GraphicsUnavailable(
        "VM has no D-Bus or VNC graphics device configured (add `<graphics type='dbus' p2p='yes'>` in Edit VM).".into(),
    ))
}

/// Resolve the loopback host for the VNC TCP fallback.
///
/// Domain XML is untrusted input (imported VM definitions), so `<graphics type='vnc' listen='...'>`
/// must never make VKing dial a non-loopback host. Listen-any wildcard addresses are mapped to
/// their loopback equivalent; explicit non-loopback addresses are refused.
fn vnc_loopback_host(listen: Option<&str>) -> Result<String, String> {
    let Some(raw) = listen.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok("127.0.0.1".to_string());
    };
    if raw.eq_ignore_ascii_case("localhost") {
        return Ok("127.0.0.1".to_string());
    }
    if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
        if ip.is_loopback() {
            return Ok(ip.to_string());
        }
        if ip.is_unspecified() {
            return Ok(if ip.is_ipv6() { "::1" } else { "127.0.0.1" }.to_string());
        }
    }
    Err(format!(
        "refusing VNC TCP fallback to non-loopback listen address '{raw}'"
    ))
}

fn list_snapshots_impl(conn: &Connect, uuid: &str) -> CoreResult<Vec<SnapshotInfo>> {
    let dom = lookup_domain(conn, uuid)?;
    let snaps = dom.list_all_snapshots(0)?;
    let mut out = Vec::with_capacity(snaps.len());
    for snap in snaps {
        let name = snap.name()?;
        let is_current = snap.is_current(0).unwrap_or(false);
        let xml = snap.xml_desc(0).unwrap_or_default();
        out.push(parse_snapshot_xml(&xml, name, is_current));
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    Ok(out)
}

fn list_host_usb_impl(conn: &Connect) -> CoreResult<Vec<UsbHostDevice>> {
    let devices = conn
        .list_all_node_devices(sys::VIR_CONNECT_LIST_NODE_DEVICES_CAP_USB_DEV)
        .unwrap_or_default();
    let mut out = Vec::new();
    for dev in devices {
        let Ok(xml) = dev.xml_desc(0) else {
            continue;
        };
        let Ok(doc) = roxmltree::Document::parse(&xml) else {
            continue;
        };
        let mut vendor_id = None;
        let mut product_id = None;
        let mut vendor_name = String::new();
        let mut product_name = String::new();

        for node in doc.descendants() {
            if node.has_tag_name("vendor") {
                vendor_id = node.attribute("id").map(str::to_string);
                vendor_name = node.text().unwrap_or("").trim().to_string();
            } else if node.has_tag_name("product") {
                product_id = node.attribute("id").map(str::to_string);
                product_name = node.text().unwrap_or("").trim().to_string();
            }
        }

        if let (Some(vid), Some(pid)) = (vendor_id, product_id) {
            // Skip Linux Foundation root hubs (0x1d6b).
            if vid.eq_ignore_ascii_case("0x1d6b") {
                continue;
            }
            let desc = match (vendor_name.is_empty(), product_name.is_empty()) {
                (false, false) => format!("{vendor_name} {product_name}"),
                (false, true) => vendor_name,
                (true, false) => product_name,
                (true, true) => format!("USB Device {vid}:{pid}"),
            };
            out.push(UsbHostDevice {
                vendor_id: vid,
                product_id: pid,
                description: desc,
                attached: false,
            });
        }
    }
    Ok(out)
}

fn derive_pool_name(pool_dir: &Path) -> String {
    let suffix: String = pool_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("images")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if suffix.is_empty() {
        "vking-images".to_string()
    } else {
        format!("vking-{suffix}")
    }
}

fn define_dir_storage_pool(
    conn: &Connect,
    pool_name: &str,
    pool_dir_str: &str,
) -> CoreResult<StoragePool> {
    let pool_xml = format!(
        "<pool type='dir'>\n\
           <name>{}</name>\n\
           <target>\n\
             <path>{}</path>\n\
           </target>\n\
         </pool>",
        xml_escape(pool_name),
        xml_escape(pool_dir_str),
    );
    let pool = conn.define_storage_pool_xml(&pool_xml, 0).map_err(|e| {
        CoreError::Other(format!(
            "failed to auto-define libvirt storage pool '{pool_name}' for '{pool_dir_str}': {e}"
        ))
    })?;
    // `build(0)` ensures the target directory exists while preserving existing attributes (e.g. btrfs +C).
    let _ = pool.build(0);
    pool.create(0).map_err(|e| {
        CoreError::Other(format!(
            "failed to start libvirt storage pool '{pool_name}' for '{pool_dir_str}': {e}"
        ))
    })?;
    let _ = pool.set_autostart(true);
    debug!(
        pool = pool_name,
        path = pool_dir_str,
        "auto-provisioned libvirt storage pool"
    );
    Ok(pool)
}

/// The `<target><path>` of a pool, if its XML can be read.
fn pool_target_path(pool: &StoragePool) -> Option<PathBuf> {
    let xml = pool.xml_desc(0).ok()?;
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let target = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("target"))?;
    let path = target.children().find(|n| n.has_tag_name("path"))?.text()?;
    Some(PathBuf::from(path.trim()))
}

/// The pool whose target folder is `dir`. Drivers without `virStoragePoolLookupByTargetPath`
/// (such as `test:///`) get a scan of every pool's XML instead.
fn find_pool_for_dir(conn: &Connect, dir: &Path) -> Option<StoragePool> {
    if let Ok(pool) = conn.lookup_storage_pool_by_target_path(&dir.to_string_lossy()) {
        return Some(pool);
    }
    conn.list_all_storage_pools(0)
        .ok()?
        .into_iter()
        .find(|pool| pool_target_path(pool).is_some_and(|path| path == dir))
}

/// A `vking-<folder>` pool name no other pool uses yet (`vking-vms`, then `vking-vms-2`, ...).
fn free_pool_name(conn: &Connect, dir: &Path) -> String {
    let base = derive_pool_name(dir);
    std::iter::once(base.clone())
        .chain((2..=999).map(|n| format!("{base}-{n}")))
        .find(|name| conn.lookup_storage_pool_by_name(name).is_err())
        .unwrap_or(base)
}

fn ensure_storage_pool(conn: &Connect, pool_dir: &Path) -> CoreResult<StoragePool> {
    let pool_dir_str = pool_dir.to_string_lossy();
    let is_default_dir = pool_dir == Path::new(crate::capabilities::DEFAULT_STORAGE_DIR);

    let pool = match find_pool_for_dir(conn, pool_dir) {
        Some(p) => p,
        None if is_default_dir => match conn.lookup_storage_pool_by_name("default") {
            Ok(p) => p,
            Err(_) => define_dir_storage_pool(conn, "default", &pool_dir_str)?,
        },
        // Never reuse a same-named pool: `/mnt/a/vms` and `/mnt/b/vms` both derive `vking-vms`.
        None => define_dir_storage_pool(conn, &free_pool_name(conn, pool_dir), &pool_dir_str)?,
    };

    if !pool.is_active().unwrap_or(false) {
        let _ = pool.build(0);
        pool.create(0).map_err(|e| {
            CoreError::Other(format!(
                "failed to activate libvirt storage pool for '{pool_dir_str}': {e}"
            ))
        })?;
        let _ = pool.set_autostart(true);
    }

    let _ = pool.refresh(0);
    Ok(pool)
}

fn prepare_domain_for_start(conn: &Connect, dom: &Domain) {
    let xml = dom
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE | sys::VIR_DOMAIN_XML_SECURE)
        .or_else(|_| dom.xml_desc(sys::VIR_DOMAIN_XML_INACTIVE))
        .or_else(|_| dom.xml_desc(0));
    let Ok(mut xml) = xml else {
        return;
    };

    // Auto-heal leftover Venus `<qemu:override>` on a 2D VM (e.g. after switching off 3D),
    // since 2D `virtio-vga` rejects `venus=true`.
    if let Ok(Some(healed)) = crate::xml_patch::strip_incompatible_venus_override(&xml)
        && conn.define_domain_xml_flags(&healed, 0).is_ok()
    {
        debug!("removed incompatible Venus <qemu:override> from 2D VM before start");
        xml = healed;
    }

    let Ok(doc) = roxmltree::Document::parse(&xml) else {
        return;
    };
    let Some(devices) = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
    else {
        return;
    };

    for child in devices.children().filter(|n| n.is_element()) {
        // Auto-start inactive libvirt virtual networks (e.g. 'default') referenced by this VM.
        if child.tag_name().name() == "interface"
            && child.attribute("type") == Some("network")
            && let Some(net_name) = child
                .children()
                .find(|n| n.has_tag_name("source"))
                .and_then(|s| s.attribute("network"))
            && let Ok(net) = conn.lookup_network_by_name(net_name)
            && !net.is_active().unwrap_or(true)
        {
            if let Err(e) = net.create() {
                warn!(network = net_name, "failed to auto-start network: {e}");
            } else {
                debug!(network = net_name, "auto-started inactive libvirt network");
                let _ = net.set_autostart(true);
            }
        }
    }
}

fn start_domain_impl(conn: &Connect, uuid: &str) -> CoreResult<()> {
    let dom = lookup_domain(conn, uuid)?;
    prepare_domain_for_start(conn, &dom);
    dom.create()?;
    Ok(())
}

fn pick_unique_volume_name(pool: &StoragePool, requested: &str) -> String {
    if pool.lookup_storage_vol_by_name(requested).is_err() {
        return requested.to_string();
    }
    let (stem, ext) = match requested.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (requested, String::new()),
    };
    for idx in 2..=999 {
        let candidate = format!("{stem}-{idx}{ext}");
        if pool.lookup_storage_vol_by_name(&candidate).is_err() {
            return candidate;
        }
    }
    requested.to_string()
}

fn create_qcow2_volume_impl(
    conn: &Connect,
    pool_dir: &Path,
    filename: &str,
    size_gib: u64,
) -> CoreResult<PathBuf> {
    let pool = ensure_storage_pool(conn, pool_dir)?;
    let unique_name = pick_unique_volume_name(&pool, filename);

    let capacity_bytes = size_gib.saturating_mul(1024 * 1024 * 1024);
    let vol_xml = format!(
        "<volume type='file'>\n\
           <name>{}</name>\n\
           <capacity unit='bytes'>{capacity_bytes}</capacity>\n\
           <allocation unit='bytes'>0</allocation>\n\
           <target>\n\
             <format type='qcow2'/>\n\
             <compat>1.1</compat>\n\
             <features><lazy_refcounts/></features>\n\
           </target>\n\
         </volume>",
        xml_escape(&unique_name),
    );

    let vol = StorageVol::create_xml(&pool, &vol_xml, 0)?;
    let path = vol.path()?;
    Ok(PathBuf::from(path))
}

fn upload_volume_impl(
    conn: &Connect,
    pool_dir: &Path,
    filename: &str,
    data: &[u8],
) -> CoreResult<PathBuf> {
    let pool = ensure_storage_pool(conn, pool_dir)?;
    let unique_name = pick_unique_volume_name(&pool, filename);
    let len = data.len() as u64;
    // Mode 0600: the answer disc can hold a password; only root/QEMU may read it.
    let vol_xml = format!(
        "<volume type='file'>\n\
           <name>{}</name>\n\
           <capacity unit='bytes'>{len}</capacity>\n\
           <allocation unit='bytes'>0</allocation>\n\
           <target>\n\
             <format type='raw'/>\n\
             <permissions><mode>0600</mode></permissions>\n\
           </target>\n\
         </volume>",
        xml_escape(&unique_name),
    );
    let vol = StorageVol::create_xml(&pool, &vol_xml, 0)?;
    let uploaded = (|| -> CoreResult<PathBuf> {
        let stream = Stream::new(conn, 0)?;
        if let Err(e) = vol.upload(&stream, 0, len, 0) {
            let _ = stream.abort();
            return Err(e.into());
        }
        if let Err(e) = send_all(&stream, data) {
            let _ = stream.abort();
            return Err(e);
        }
        stream.finish()?;
        Ok(PathBuf::from(vol.path()?))
    })();
    if uploaded.is_err() {
        let _ = vol.delete(0);
    }
    uploaded
}

fn send_all(stream: &Stream, data: &[u8]) -> CoreResult<()> {
    for chunk in data.chunks(UPLOAD_CHUNK) {
        let mut offset = 0;
        while offset < chunk.len() {
            match stream.send(&chunk[offset..])? {
                n if n > 0 => offset += n as usize,
                _ => {
                    return Err(CoreError::Other(
                        "libvirt closed the upload stream early".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn delete_volume_impl(conn: &Connect, path: &Path) -> CoreResult<()> {
    let path_str = path.to_string_lossy();
    let vol = conn.lookup_storage_vol_by_path(&path_str).or_else(|e| {
        // The pool may not have been refreshed since the volume appeared: refresh the pool
        // that already owns the directory (never define a new one here) and retry.
        let parent = path.parent().map(|p| p.to_string_lossy().to_string());
        match parent.and_then(|p| conn.lookup_storage_pool_by_target_path(&p).ok()) {
            Some(pool) => {
                let _ = pool.refresh(0);
                conn.lookup_storage_vol_by_path(&path_str)
            }
            None => Err(e),
        }
    });
    match vol {
        Ok(vol) => vol.delete(0).map_err(CoreError::from),
        // Never unlink the file ourselves: the path comes from domain XML. Report success only
        // when nothing is left behind, so a password-bearing disc is never silently kept.
        Err(_) => match path.try_exists() {
            Ok(false) => Ok(()),
            Ok(true) => Err(CoreError::Other(format!(
                "libvirt does not manage {} as a storage volume",
                path.display()
            ))),
            Err(e) => Err(CoreError::Other(format!(
                "could not check {}: {e}",
                path.display()
            ))),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a lifecycle subscription, the lists that user commands publish are the worker's
    /// only news about VMs starting or stopping, so each one must reach the stats schedule.
    #[test]
    fn every_published_vm_list_reports_whether_a_vm_is_active() {
        let conn = Connect::open(Some("test:///default")).expect("connect");
        let (event_tx, event_rx) = async_channel::unbounded();
        let run = |cmd: WorkerCmd| -> (Option<bool>, Option<bool>) {
            let mut published = None;
            handle_command(&conn, cmd, &event_tx, &mut published);
            let sent = match event_rx.try_recv() {
                Ok(BackendEvent::DomainListUpdated(list)) => {
                    Some(list.iter().any(|vm| vm.state.is_active()))
                }
                _ => None,
            };
            (published, sent)
        };

        let xml = "<domain type='test'><name>vking-stats-wiring</name>\
                   <memory unit='MiB'>256</memory><vcpu>1</vcpu>\
                   <os><type arch='x86_64'>hvm</type></os></domain>";
        let (reply, define_rx) = mpsc::channel();
        let (published, sent) = run(WorkerCmd::DefineVmXml {
            xml: xml.to_string(),
            validate: false,
            reply,
        });
        let uuid = define_rx.recv().unwrap().expect("define").uuid;
        assert!(sent.is_some());
        assert_eq!(published, sent);

        let (reply, _rx) = mpsc::channel();
        let (published, sent) = run(WorkerCmd::StartVm {
            uuid: uuid.clone(),
            reply,
        });
        assert_eq!(sent, Some(true));
        assert_eq!(published, Some(true));

        let (reply, _rx) = mpsc::channel();
        let (published, sent) = run(WorkerCmd::ForceOffVm {
            uuid: uuid.clone(),
            reply,
        });
        assert!(sent.is_some());
        assert_eq!(published, sent);

        let (reply, _rx) = mpsc::channel();
        assert_eq!(run(WorkerCmd::ListVms(reply)), (None, None));

        if let Ok(dom) = conn.lookup_domain_by_uuid_string(&uuid) {
            let _ = dom.undefine();
        }
    }

    #[test]
    fn vnc_tcp_fallback_only_dials_loopback_hosts() {
        assert_eq!(vnc_loopback_host(None).as_deref(), Ok("127.0.0.1"));
        assert_eq!(vnc_loopback_host(Some("")).as_deref(), Ok("127.0.0.1"));
        assert_eq!(
            vnc_loopback_host(Some("0.0.0.0")).as_deref(),
            Ok("127.0.0.1")
        );
        assert_eq!(vnc_loopback_host(Some("::")).as_deref(), Ok("::1"));
        assert_eq!(
            vnc_loopback_host(Some("127.0.0.1")).as_deref(),
            Ok("127.0.0.1")
        );
        assert_eq!(
            vnc_loopback_host(Some("localhost")).as_deref(),
            Ok("127.0.0.1")
        );
        assert_eq!(vnc_loopback_host(Some("::1")).as_deref(), Ok("::1"));

        // Explicit non-loopback listen addresses from untrusted domain XML are refused.
        assert!(vnc_loopback_host(Some("192.168.1.10")).is_err());
        assert!(vnc_loopback_host(Some("10.0.0.5")).is_err());
        assert!(vnc_loopback_host(Some("evil.example.com")).is_err());
    }
}
