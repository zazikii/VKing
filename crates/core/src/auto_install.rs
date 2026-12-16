//! Automatic Windows 11 install: domain-metadata state machine, answer-media XML patches,
//! and the transitions VKing applies as VMs start and stop.
//!
//! ```text
//! pending    --(popup OK: answer ISO uploaded + attached)-->  ready
//! ready      --(VM seen running)-->                            installing
//! installing --(VM seen shut off)-->  metadata removed, disc detached + deleted
//! ```

use std::path::{Path, PathBuf};

use crate::backend::Backend;
use crate::error::{CoreError, CoreResult};
use crate::iso9660::{build_single_file_iso, read_volume_id};
use crate::libvirt::parse::xml_escape;
use crate::model::{VmState, VmSummary};
use crate::win_unattend::{
    UnattendConfig, WindowsAccount, WindowsEdition, build_autounattend_xml, derive_computer_name,
    host_locale, host_windows_time_zone, language_from_volume_id,
};
use crate::xml_patch::{apply_splices, expand_line_range};

/// XML namespace of VKing's auto-install metadata element.
pub const AUTO_INSTALL_NS: &str = "https://zaziki.dev/xmlns/vking/auto-install/1";
/// Namespace prefix used when VKing writes the element.
pub const AUTO_INSTALL_PREFIX: &str = "vking";
const ELEMENT_NAME: &str = "auto-install";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AutoInstallState {
    /// Created; waiting for the account popup on first Start.
    Pending,
    /// Answer disc attached; Windows Setup runs on the next start.
    Ready,
    /// VM has booted with the answer disc at least once.
    Installing,
}

impl AutoInstallState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Installing => "installing",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Pending, Self::Ready, Self::Installing]
            .into_iter()
            .find(|st| st.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoInstallInfo {
    pub state: AutoInstallState,
    pub edition: WindowsEdition,
    /// Answer-file ISO volume, present from `Ready` on.
    pub media: Option<PathBuf>,
}

fn element_attrs(info: &AutoInstallInfo) -> String {
    let media = info
        .media
        .as_ref()
        .map(|p| format!(" media='{}'", xml_escape(&p.to_string_lossy())))
        .unwrap_or_default();
    format!(
        "state='{}' edition='{}'{media}",
        info.state.as_str(),
        info.edition.key()
    )
}

/// Element with prefix and namespace declaration, for embedding in domain XML.
pub fn auto_install_element_xml(info: &AutoInstallInfo) -> String {
    format!(
        "<{AUTO_INSTALL_PREFIX}:{ELEMENT_NAME} xmlns:{AUTO_INSTALL_PREFIX}='{AUTO_INSTALL_NS}' {}/>",
        element_attrs(info)
    )
}

/// Element without prefix or namespace, for `virDomainSetMetadata` (libvirt adds both).
pub fn auto_install_bare_element_xml(info: &AutoInstallInfo) -> String {
    format!("<{ELEMENT_NAME} {}/>", element_attrs(info))
}

fn find_metadata<'a, 'input>(
    doc: &'a roxmltree::Document<'input>,
) -> Option<roxmltree::Node<'a, 'input>> {
    doc.root_element()
        .children()
        .find(|n| n.has_tag_name("metadata"))
}

fn find_element<'a, 'input>(
    metadata: roxmltree::Node<'a, 'input>,
) -> Option<roxmltree::Node<'a, 'input>> {
    metadata
        .children()
        .find(|n| n.is_element() && n.has_tag_name((AUTO_INSTALL_NS, ELEMENT_NAME)))
}

/// Read the auto-install metadata from full domain XML.
pub fn parse_auto_install(xml: &str) -> Option<AutoInstallInfo> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    parse_auto_install_in(find_metadata(&doc)?)
}

/// Read the auto-install metadata from a parsed `<metadata>` node.
pub(crate) fn parse_auto_install_in(metadata: roxmltree::Node<'_, '_>) -> Option<AutoInstallInfo> {
    let el = find_element(metadata)?;
    Some(AutoInstallInfo {
        state: AutoInstallState::parse(el.attribute("state")?)?,
        edition: WindowsEdition::from_key(el.attribute("edition")?)?,
        media: el
            .attribute("media")
            .filter(|m| !m.is_empty())
            .map(PathBuf::from),
    })
}

fn parse_doc(xml: &str) -> CoreResult<roxmltree::Document<'_>> {
    roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))
}

/// Start of the line holding `pos` when only spaces/tabs precede it on that line.
fn line_start(xml: &str, pos: usize) -> usize {
    let bytes = xml.as_bytes();
    let mut start = pos;
    while start > 0 && (bytes[start - 1] == b' ' || bytes[start - 1] == b'\t') {
        start -= 1;
    }
    if start == 0 || bytes[start - 1] == b'\n' {
        start
    } else {
        pos
    }
}

/// Replace, remove (`None`) or insert the auto-install element, leaving other metadata intact.
pub fn set_auto_install_in_xml(xml: &str, info: Option<&AutoInstallInfo>) -> CoreResult<String> {
    let doc = parse_doc(xml)?;
    let metadata = find_metadata(&doc);
    let existing = metadata.and_then(find_element);
    let element = info.map(auto_install_element_xml);

    let edit = match (existing, element, metadata) {
        (Some(node), Some(el), _) => (node.range(), el),
        (Some(node), None, _) => (expand_line_range(xml, node.range()), String::new()),
        (None, None, _) => return Ok(xml.to_string()),
        (None, Some(el), Some(meta)) => {
            let range = meta.range();
            if xml[range.clone()].ends_with("/>") {
                (range, format!("<metadata>\n    {el}\n  </metadata>"))
            } else {
                let close = range.start
                    + xml[range.clone()]
                        .rfind("</metadata>")
                        .ok_or_else(|| CoreError::Xml("malformed </metadata>".into()))?;
                let at = line_start(xml, close);
                let snippet = if at == close {
                    format!("  {el}\n")
                } else {
                    format!("    {el}\n")
                };
                (at..at, snippet)
            }
        }
        (None, Some(el), None) => {
            let name = doc
                .root_element()
                .children()
                .find(|n| n.has_tag_name("name"))
                .ok_or_else(|| CoreError::Xml("missing <name>".into()))?;
            let at = name.range().end;
            (at..at, format!("\n  <metadata>\n    {el}\n  </metadata>"))
        }
    };
    Ok(apply_splices(xml, vec![edit]))
}

fn disks<'a, 'input>(
    doc: &'a roxmltree::Document<'input>,
) -> CoreResult<(
    roxmltree::Node<'a, 'input>,
    Vec<roxmltree::Node<'a, 'input>>,
)> {
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices>".into()))?;
    let disks = devices
        .children()
        .filter(|n| n.has_tag_name("disk"))
        .collect();
    Ok((devices, disks))
}

fn child_attr<'a>(node: roxmltree::Node<'a, '_>, child: &str, attr: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(child))
        .and_then(|c| c.attribute(attr))
}

/// Attach the answer-file ISO as a read-only SATA CD-ROM on the first free `sd*` target.
pub fn attach_answer_media(xml: &str, iso_path: &Path) -> CoreResult<String> {
    let doc = parse_doc(xml)?;
    let (devices, disks) = disks(&doc)?;
    let used: Vec<&str> = disks
        .iter()
        .filter_map(|d| child_attr(*d, "target", "dev"))
        .collect();
    let dev = ('a'..='z')
        .map(|c| format!("sd{c}"))
        .find(|d| !used.contains(&d.as_str()))
        .ok_or_else(|| CoreError::Other("no free SATA target for the answer disc".into()))?;
    let range = devices.range();
    let close = range.start
        + xml[range.clone()]
            .rfind("</devices>")
            .ok_or_else(|| CoreError::Xml("malformed </devices>".into()))?;
    let at = line_start(xml, close);
    let lead = if at == close { "\n" } else { "" };
    let snippet = format!(
        "{lead}    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n      <source file='{}'/>\n      <target dev='{dev}' bus='sata'/>\n      <readonly/>\n    </disk>\n",
        xml_escape(&iso_path.to_string_lossy())
    );
    Ok(apply_splices(xml, vec![(at..at, snippet)]))
}

/// Remove the CD-ROM whose source is `iso_path`; unchanged XML when it is not attached.
pub fn detach_answer_media(xml: &str, iso_path: &Path) -> CoreResult<String> {
    let doc = parse_doc(xml)?;
    let (_, disks) = disks(&doc)?;
    let wanted = iso_path.to_string_lossy();
    let Some(disk) = disks.iter().find(|d| {
        d.attribute("device") == Some("cdrom")
            && child_attr(**d, "source", "file") == Some(wanted.as_ref())
    }) else {
        return Ok(xml.to_string());
    };
    Ok(apply_splices(
        xml,
        vec![(expand_line_range(xml, disk.range()), String::new())],
    ))
}

/// What VKing must do after a VM list refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoInstallAction {
    /// Mark `installing`; press Enter at the boot prompt only when the start was seen live.
    MarkInstalling { uuid: String, send_boot_keys: bool },
    /// Detach and delete the answer disc and drop the metadata.
    Finish { uuid: String },
}

/// Decide transitions from the previous list (`None` on the first list after launch).
pub fn plan_auto_install_actions(
    prev: Option<&[VmSummary]>,
    next: &[VmSummary],
) -> Vec<AutoInstallAction> {
    next.iter()
        .filter_map(|vm| {
            let state = vm.auto_install.as_ref()?.state;
            match state {
                AutoInstallState::Ready if vm.state.is_active() => {
                    let started_live = prev.is_some_and(|list| {
                        list.iter()
                            .find(|p| p.uuid == vm.uuid)
                            .is_some_and(|p| !p.state.is_active())
                    });
                    Some(AutoInstallAction::MarkInstalling {
                        uuid: vm.uuid.clone(),
                        send_boot_keys: started_live,
                    })
                }
                AutoInstallState::Installing if vm.state == VmState::ShutOff => {
                    Some(AutoInstallAction::Finish {
                        uuid: vm.uuid.clone(),
                    })
                }
                _ => None,
            }
        })
        .collect()
}

/// Linux input keycode for Enter (`KEY_ENTER`).
pub const KEY_ENTER: u32 = 28;
/// How long after a live first start VKing keeps pressing Enter at the boot prompt.
pub const BOOT_KEY_WINDOW_SECS: u64 = 40;

/// Where the answer disc goes: next to the VM disk, unless that drive is exFAT/FAT/NTFS
/// (`foreign_fs`). Those drives ignore the disc's 0600 mode, so the password would be readable
/// by every account, and libvirt can't even create the file there (it can't set its owner).
/// libvirt's own folder keeps it private instead.
fn answer_media_dir(disk_dir: &Path, foreign_fs: Option<&str>) -> PathBuf {
    match foreign_fs {
        Some(_) => PathBuf::from(crate::capabilities::DEFAULT_STORAGE_DIR),
        None => disk_dir.to_path_buf(),
    }
}

/// Popup confirmed: build the answer file, upload it as an ISO next to the VM disk (see
/// [`answer_media_dir`]), attach it and mark the VM `ready`. Returns the answer disc path.
pub fn prepare_auto_install(
    backend: &dyn Backend,
    uuid: &str,
    account: WindowsAccount,
) -> CoreResult<PathBuf> {
    let xml = backend.get_vm_xml(uuid, true)?;
    let info = parse_auto_install(&xml)
        .filter(|i| i.state == AutoInstallState::Pending)
        .ok_or_else(|| {
            CoreError::Other("This VM is not waiting for an automatic Windows install.".into())
        })?;

    let doc = parse_doc(&xml)?;
    let vm_name = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("name"))
        .and_then(|n| n.text())
        .ok_or_else(|| CoreError::Xml("missing <name>".into()))?
        .to_string();
    let (_, disk_nodes) = disks(&doc)?;
    let system_disk = disk_nodes
        .iter()
        .find(|d| d.attribute("device").unwrap_or("disk") == "disk")
        .ok_or_else(|| CoreError::Other("The VM has no system disk to install to.".into()))?;
    let disk_path = child_attr(*system_disk, "source", "file")
        .ok_or_else(|| CoreError::Other("The VM's system disk has no file path.".into()))?;
    let pool_dir = Path::new(disk_path)
        .parent()
        .ok_or_else(|| CoreError::Other("The VM's system disk has no directory.".into()))?
        .to_path_buf();
    let virtio_drivers = child_attr(*system_disk, "target", "bus") == Some("virtio");
    let installer_iso = disk_nodes
        .iter()
        .find(|d| {
            d.attribute("device") == Some("cdrom") && child_attr(**d, "boot", "order") == Some("2")
        })
        .and_then(|d| child_attr(*d, "source", "file"));
    let ui_language = installer_iso
        .and_then(|path| std::fs::File::open(path).ok())
        .and_then(|mut file| read_volume_id(&mut file).ok())
        .and_then(|label| language_from_volume_id(&label))
        .unwrap_or_else(host_locale);

    let computer_name = derive_computer_name(&vm_name, &account.username);
    let iso = {
        let cfg = UnattendConfig {
            edition: info.edition,
            account,
            computer_name,
            ui_language,
            locale: host_locale(),
            time_zone: host_windows_time_zone().to_string(),
            virtio_drivers,
        };
        build_single_file_iso(
            "AUTOUNATTEND",
            "autounattend.xml",
            build_autounattend_xml(&cfg).as_bytes(),
        )
    };
    let media_dir = answer_media_dir(&pool_dir, crate::storage::foreign_fs_name(&pool_dir));
    let media = backend.upload_volume(&media_dir, &format!("{vm_name}-autounattend.iso"), iso)?;

    let ready = AutoInstallInfo {
        state: AutoInstallState::Ready,
        edition: info.edition,
        media: Some(media.clone()),
    };
    let defined = attach_answer_media(&xml, &media)
        .and_then(|x| set_auto_install_in_xml(&x, Some(&ready)))
        .and_then(|x| define_validated(backend, &x));
    if let Err(e) = defined {
        // Never leave the password-bearing disc behind when the VM could not be updated.
        let _ = backend.delete_volume(&media);
        return Err(e);
    }
    Ok(media)
}

/// Define with `VIR_DOMAIN_DEFINE_VALIDATE`, retrying without it only where libvirt reports
/// the flag as unsupported (`test:///default`).
fn define_validated(backend: &dyn Backend, xml: &str) -> CoreResult<()> {
    match backend.define_vm_xml(xml, true) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("unsupported flags") => {
            backend.define_vm_xml(xml, false).map(|_| ())
        }
        Err(e) => Err(e),
    }
}

/// The VM booted with the answer disc: record `installing` (live and persistent).
pub fn mark_installing(backend: &dyn Backend, uuid: &str) -> CoreResult<()> {
    let xml = backend.get_vm_xml(uuid, true)?;
    let mut info = parse_auto_install(&xml).ok_or_else(|| {
        CoreError::Other("No automatic Windows install is recorded for this VM.".into())
    })?;
    if info.state == AutoInstallState::Installing {
        return Ok(());
    }
    info.state = AutoInstallState::Installing;
    backend.set_metadata_element(
        uuid,
        AUTO_INSTALL_NS,
        AUTO_INSTALL_PREFIX,
        Some(auto_install_bare_element_xml(&info)),
    )
}

/// The VM shut off after installing: detach and delete the answer disc, drop the metadata.
pub fn finish_auto_install(backend: &dyn Backend, uuid: &str) -> CoreResult<()> {
    let xml = backend.get_vm_xml(uuid, true)?;
    let Some(info) = parse_auto_install(&xml) else {
        return Ok(()); // already finished
    };
    if info.state != AutoInstallState::Installing {
        return Err(CoreError::Other(format!(
            "Automatic install is '{}', not 'installing'; leaving the answer disc in place.",
            info.state.as_str()
        )));
    }
    let mut patched = set_auto_install_in_xml(&xml, None)?;
    if let Some(media) = &info.media {
        patched = detach_answer_media(&patched, media)?;
    }
    define_validated(backend, &patched)?;
    if let Some(media) = &info.media {
        backend.delete_volume(media).map_err(|e| {
            tracing::warn!(uuid, "answer disc not deleted: {e}");
            CoreError::Other(answer_disc_delete_message(media))
        })?;
    }
    Ok(())
}

/// User-facing message when the password-bearing answer disc could not be deleted.
pub(crate) fn answer_disc_delete_message(media: &Path) -> String {
    format!(
        "Could not delete the Windows answer-file disc at {}. Delete it manually: it contains \
         the account password.",
        media.display()
    )
}

/// Press Enter once per second for [`BOOT_KEY_WINDOW_SECS`] so the Windows installer's UEFI
/// "Press any key to boot from CD or DVD" prompt continues. Blocking; run off the UI thread.
pub fn send_boot_keypresses(backend: &dyn Backend, uuid: &str) {
    std::thread::sleep(std::time::Duration::from_secs(2));
    for _ in 2..BOOT_KEY_WINDOW_SECS {
        if let Err(e) = backend.send_key(uuid, vec![KEY_ENTER]) {
            tracing::debug!(uuid, "stopped boot key presses: {e}");
            return;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(test)]
mod libvirt_tests {
    use super::*;
    use crate::backend::DeleteOptions;
    use crate::libvirt::LibvirtBackend;

    fn define(backend: &LibvirtBackend, name: &str, metadata: &str, extra_devices: &str) -> String {
        let xml = format!(
            "<domain type='test'>\n  <name>{name}</name>\n  <metadata>\n    {metadata}\n  </metadata>\n  <memory unit='MiB'>512</memory>\n  <os>\n    <type arch='x86_64'>hvm</type>\n  </os>\n  <devices>\n{extra_devices}  </devices>\n</domain>\n"
        );
        backend.define_vm_xml(&xml, false).expect("define").uuid
    }

    fn cleanup(backend: &LibvirtBackend, uuid: &str) {
        let _ = backend.delete_vm(uuid, DeleteOptions::default());
    }

    fn current(backend: &LibvirtBackend, uuid: &str) -> Option<AutoInstallInfo> {
        parse_auto_install(&backend.get_vm_xml(uuid, true).expect("xml"))
    }

    #[test]
    fn metadata_element_round_trip_on_test_driver() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let uuid = define(&backend, "vking-test-ai-meta", "", "");
        backend
            .set_metadata_element(
                &uuid,
                AUTO_INSTALL_NS,
                AUTO_INSTALL_PREFIX,
                Some("<auto-install state='ready' edition='pro' media='/x.iso'/>".into()),
            )
            .expect("set metadata");
        assert_eq!(
            current(&backend, &uuid).map(|i| i.state),
            Some(AutoInstallState::Ready)
        );
        mark_installing(backend.as_ref(), &uuid).expect("mark installing");
        let info = current(&backend, &uuid).expect("still present");
        assert_eq!(info.state, AutoInstallState::Installing);
        assert_eq!(info.media.as_deref(), Some(Path::new("/x.iso")));
        backend
            .set_metadata_element(&uuid, AUTO_INSTALL_NS, AUTO_INSTALL_PREFIX, None)
            .expect("remove metadata");
        assert_eq!(current(&backend, &uuid), None);
        cleanup(&backend, &uuid);
    }

    #[test]
    fn delete_missing_volume_is_ok() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        backend
            .delete_volume(Path::new("/nonexistent/vking.iso"))
            .expect("missing volume is not an error");
    }

    #[test]
    fn prepare_requires_pending() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let uuid = define(&backend, "vking-test-ai-prep", "", "");
        let account = crate::win_unattend::validate_account("alex", "pw", "pw").unwrap();
        let err = prepare_auto_install(backend.as_ref(), &uuid, account).unwrap_err();
        assert!(err.to_string().contains("not waiting"), "{err}");
        cleanup(&backend, &uuid);
    }

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vking-test-{}-{tag}", std::process::id()))
    }

    #[test]
    fn delete_volume_never_reports_a_present_file_as_deleted() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let path = temp_path("stray-autounattend.iso");
        std::fs::write(&path, b"password").unwrap();
        let res = backend.delete_volume(&path);
        let still_there = path.exists();
        let _ = std::fs::remove_file(&path);
        assert!(
            still_there,
            "VKing must not delete files libvirt does not manage"
        );
        assert!(
            res.is_err(),
            "a file that still exists must not count as deleted"
        );
    }

    #[test]
    fn deleting_vm_deletes_its_answer_media() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let conn = virt::connect::Connect::open(Some("test:///default")).expect("conn");
        let pool = conn
            .lookup_storage_pool_by_name("default-pool")
            .expect("test pool");
        let vol = virt::storage_vol::StorageVol::create_xml(
            &pool,
            "<volume><name>vking-test-ai-del-autounattend.iso</name><capacity>4096</capacity></volume>",
            0,
        )
        .expect("create volume");
        let media = vol.path().expect("volume path");
        let uuid = define(
            &backend,
            "vking-test-ai-del",
            &format!(
                "<vking:auto-install xmlns:vking='{AUTO_INSTALL_NS}' state='ready' edition='pro' media='{media}'/>"
            ),
            "",
        );
        backend
            .delete_vm(&uuid, DeleteOptions::default())
            .expect("delete VM");
        assert!(
            conn.lookup_storage_vol_by_path(&media).is_err(),
            "answer disc must be gone with the VM"
        );
    }

    #[test]
    fn deleting_vm_stops_when_its_answer_media_cannot_be_deleted() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let path = temp_path("undeletable-autounattend.iso");
        std::fs::write(&path, b"password").unwrap();
        let uuid = define(
            &backend,
            "vking-test-ai-del-fail",
            &format!(
                "<vking:auto-install xmlns:vking='{AUTO_INSTALL_NS}' state='installing' edition='pro' media='{}'/>",
                path.display()
            ),
            "",
        );
        let err = backend
            .delete_vm(&uuid, DeleteOptions::default())
            .expect_err("must not drop the VM that tracks the disc");
        assert!(err.to_string().contains("answer-file disc"), "{err}");
        assert!(backend.get_vm_xml(&uuid, true).is_ok(), "VM still defined");
        std::fs::remove_file(&path).unwrap();
        backend
            .delete_vm(&uuid, DeleteOptions::default())
            .expect("delete once the disc is gone");
    }

    #[test]
    fn finish_detaches_media_and_clears_metadata() {
        let backend = LibvirtBackend::connect("test:///default").expect("connect");
        let media = "/nonexistent/vking-test-ai-finish-autounattend.iso";
        let uuid = define(
            &backend,
            "vking-test-ai-finish",
            &format!(
                "<vking:auto-install xmlns:vking='{AUTO_INSTALL_NS}' state='installing' edition='pro' media='{media}'/>"
            ),
            &format!(
                "    <disk type='file' device='cdrom'>\n      <source file='{media}'/>\n      <target dev='sdc' bus='sata'/>\n      <readonly/>\n    </disk>\n"
            ),
        );
        finish_auto_install(backend.as_ref(), &uuid).expect("finish");
        let xml = backend.get_vm_xml(&uuid, true).unwrap();
        assert!(parse_auto_install(&xml).is_none());
        assert!(!xml.contains(media));
        cleanup(&backend, &uuid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml_patch::validate_xml_syntax;

    const VMUI_META: &str = "    <vmui:meta xmlns:vmui='https://zaziki.dev/xmlns/vmui/1'>\n      <vmui:fallback-note>Windows 11 guest: 3D acceleration is disabled by default.</vmui:fallback-note>\n    </vmui:meta>\n";

    fn fixture(with_metadata: bool) -> String {
        let metadata = if with_metadata {
            format!("  <metadata>\n{VMUI_META}  </metadata>\n")
        } else {
            String::new()
        };
        format!(
            "<domain type='kvm'>\n  <name>win11</name>\n{metadata}  <memory unit='MiB'>8192</memory>\n  <devices>\n    <disk type='file' device='disk'>\n      <driver name='qemu' type='qcow2'/>\n      <source file='/var/lib/libvirt/images/win11.qcow2'/>\n      <target dev='vda' bus='virtio'/>\n      <boot order='1'/>\n    </disk>\n    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n      <source file='/isos/Win11.iso'/>\n      <target dev='sda' bus='sata'/>\n      <readonly/>\n      <boot order='2'/>\n    </disk>\n    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n      <source file='/isos/virtio-win.iso'/>\n      <target dev='sdb' bus='sata'/>\n      <readonly/>\n    </disk>\n  </devices>\n</domain>\n"
        )
    }

    fn info(state: AutoInstallState, media: Option<&str>) -> AutoInstallInfo {
        AutoInstallInfo {
            state,
            edition: WindowsEdition::Pro,
            media: media.map(PathBuf::from),
        }
    }

    const ODD_PATH: &str = "/var/lib/libvirt/images/it's win.iso";

    #[test]
    fn element_round_trip() {
        let ready = info(AutoInstallState::Ready, Some(ODD_PATH));
        let xml = set_auto_install_in_xml(&fixture(true), Some(&ready)).unwrap();
        validate_xml_syntax(&xml).expect("valid XML");
        assert_eq!(parse_auto_install(&xml), Some(ready));
        assert_eq!(
            auto_install_bare_element_xml(&info(AutoInstallState::Pending, None)),
            "<auto-install state='pending' edition='pro'/>"
        );
        assert_eq!(
            AutoInstallState::parse("installing"),
            Some(AutoInstallState::Installing)
        );
        assert_eq!(AutoInstallState::parse("done"), None);
    }

    #[test]
    fn libvirt_serialized_element_is_parsed() {
        // libvirt re-serializes custom metadata with double quotes and its own prefix.
        let xml = fixture(true).replace(
            "  </metadata>",
            "    <ai:auto-install xmlns:ai=\"https://zaziki.dev/xmlns/vking/auto-install/1\" state=\"installing\" edition=\"home\" media=\"/x.iso\"/>\n  </metadata>",
        );
        assert_eq!(
            parse_auto_install(&xml),
            Some(AutoInstallInfo {
                state: AutoInstallState::Installing,
                edition: WindowsEdition::Home,
                media: Some(PathBuf::from("/x.iso")),
            })
        );
    }

    #[test]
    fn set_replaces_and_removes_without_touching_other_metadata() {
        let base = fixture(true);
        let pending =
            set_auto_install_in_xml(&base, Some(&info(AutoInstallState::Pending, None))).unwrap();
        let installing = set_auto_install_in_xml(
            &pending,
            Some(&info(AutoInstallState::Installing, Some("/x.iso"))),
        )
        .unwrap();
        assert_eq!(installing.matches("<vking:auto-install ").count(), 1);
        assert_eq!(
            parse_auto_install(&installing).map(|i| i.state),
            Some(AutoInstallState::Installing)
        );
        let removed = set_auto_install_in_xml(&installing, None).unwrap();
        assert_eq!(parse_auto_install(&removed), None);
        assert!(removed.contains(VMUI_META));
        assert_eq!(removed, base);

        let no_meta = set_auto_install_in_xml(
            &fixture(false),
            Some(&info(AutoInstallState::Pending, None)),
        )
        .unwrap();
        validate_xml_syntax(&no_meta).expect("valid XML");
        assert!(no_meta.contains("<metadata>"));
        assert_eq!(
            parse_auto_install(&no_meta).map(|i| i.state),
            Some(AutoInstallState::Pending)
        );
        assert_eq!(set_auto_install_in_xml(&base, None).unwrap(), base);
    }

    #[test]
    fn attach_picks_free_sata_target_and_escapes_path() {
        let base = fixture(true);
        let attached = attach_answer_media(&base, Path::new(ODD_PATH)).unwrap();
        validate_xml_syntax(&attached).expect("valid XML");
        assert!(attached.contains("<target dev='sdc' bus='sata'/>"));
        assert!(attached.contains("it&apos;s win.iso"));
        assert_eq!(attached.matches("<readonly/>").count(), 3);
        assert_eq!(
            detach_answer_media(&attached, Path::new(ODD_PATH)).unwrap(),
            base
        );
        assert_eq!(
            detach_answer_media(&base, Path::new("/nope.iso")).unwrap(),
            base
        );
    }

    fn vm(uuid: &str, state: VmState, ai: Option<AutoInstallState>) -> VmSummary {
        VmSummary {
            uuid: uuid.into(),
            name: uuid.into(),
            state,
            vcpus: 4,
            memory_mib: 8192,
            persistent: true,
            has_managed_save: state == VmState::Saved,
            is_windows_hint: true,
            has_3d_accel: false,
            graphics: Vec::new(),
            disk_paths: Vec::new(),
            fallback_notes: Vec::new(),
            auto_install: ai.map(|s| info(s, Some("/x.iso"))),
        }
    }

    fn mark(uuid: &str, keys: bool) -> AutoInstallAction {
        AutoInstallAction::MarkInstalling {
            uuid: uuid.into(),
            send_boot_keys: keys,
        }
    }

    #[test]
    fn failed_first_start_keeps_ready_then_live_start_sends_keys() {
        use AutoInstallState::Ready;
        let off = [vm("a", VmState::ShutOff, Some(Ready))];
        assert_eq!(plan_auto_install_actions(Some(&off), &off), []);
        let running = [vm("a", VmState::Running, Some(Ready))];
        assert_eq!(
            plan_auto_install_actions(Some(&off), &running),
            [mark("a", true)]
        );
        // Still "ready" in the live XML on the next refresh: mark again, but no more keys.
        assert_eq!(
            plan_auto_install_actions(Some(&running), &running),
            [mark("a", false)]
        );
    }

    #[test]
    fn vking_restart_never_sends_keys() {
        use AutoInstallState::{Installing, Ready};
        assert_eq!(
            plan_auto_install_actions(None, &[vm("a", VmState::Running, Some(Ready))]),
            [mark("a", false)]
        );
        assert_eq!(
            plan_auto_install_actions(None, &[vm("a", VmState::ShutOff, Some(Installing))]),
            [AutoInstallAction::Finish { uuid: "a".into() }]
        );
    }

    #[test]
    fn pending_and_saved_do_nothing() {
        use AutoInstallState::{Installing, Pending};
        let next = [
            vm("a", VmState::Running, Some(Pending)),
            vm("b", VmState::Saved, Some(Installing)),
            vm("c", VmState::Paused, Some(Installing)),
            vm("d", VmState::Running, Some(Installing)),
            vm("e", VmState::ShutOff, None),
        ];
        assert_eq!(plan_auto_install_actions(None, &next), []);
    }
}

#[cfg(test)]
mod prepare_tests {
    use std::sync::Mutex;

    use super::*;
    use crate::backend::{BackendEvent, DeleteOptions, GraphicsStream};
    use crate::model::{SnapshotInfo, UsbHostDevice, VmState, VmSummary};
    use crate::storage::StorageReport;

    const PASSWORD: &str = "S3cret-pw!";

    /// Records what `prepare_auto_install` uploads, defines and deletes.
    struct FakeBackend {
        xml: String,
        fail_define: bool,
        uploads: Mutex<Vec<(PathBuf, String, Vec<u8>)>>,
        defined: Mutex<Vec<String>>,
        deleted: Mutex<Vec<PathBuf>>,
    }

    impl FakeBackend {
        fn new(fail_define: bool) -> Self {
            Self {
                xml: format!(
                    "<domain type='kvm'>\n  <name>win-fake</name>\n  <metadata>\n    <vking:auto-install xmlns:vking='{AUTO_INSTALL_NS}' state='pending' edition='pro'/>\n  </metadata>\n  <devices>\n    <disk type='file' device='disk'>\n      <driver name='qemu' type='qcow2'/>\n      <source file='/pool/win-fake.qcow2'/>\n      <target dev='vda' bus='virtio'/>\n      <boot order='1'/>\n    </disk>\n    <disk type='file' device='cdrom'>\n      <source file='/nonexistent/Win11.iso'/>\n      <target dev='sda' bus='sata'/>\n      <readonly/>\n      <boot order='2'/>\n    </disk>\n  </devices>\n</domain>\n"
                ),
                fail_define,
                uploads: Mutex::default(),
                defined: Mutex::default(),
                deleted: Mutex::default(),
            }
        }
    }

    impl Backend for FakeBackend {
        fn events(&self) -> async_channel::Receiver<BackendEvent> {
            unimplemented!()
        }
        fn set_stats_visible(&self, _: bool) {}
        fn list_vms(&self) -> CoreResult<Vec<VmSummary>> {
            unimplemented!()
        }
        fn get_vm_xml(&self, _: &str, _: bool) -> CoreResult<String> {
            Ok(self.xml.clone())
        }
        fn define_vm_xml(&self, xml: &str, _: bool) -> CoreResult<VmSummary> {
            if self.fail_define {
                return Err(CoreError::Other("define failed".into()));
            }
            self.defined.lock().unwrap().push(xml.to_string());
            Ok(VmSummary {
                uuid: "fake".into(),
                name: "win-fake".into(),
                state: VmState::ShutOff,
                vcpus: 1,
                memory_mib: 1,
                persistent: true,
                has_managed_save: false,
                is_windows_hint: true,
                has_3d_accel: false,
                graphics: Vec::new(),
                disk_paths: Vec::new(),
                fallback_notes: Vec::new(),
                auto_install: None,
            })
        }
        fn start_vm(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn shutdown_vm(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn reboot_vm(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn pause_vm(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn resume_vm(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn save_vm_state(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn force_off_vm(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn delete_vm(&self, _: &str, _: DeleteOptions) -> CoreResult<()> {
            unimplemented!()
        }
        fn open_graphics(&self, _: &str) -> CoreResult<GraphicsStream> {
            unimplemented!()
        }
        fn list_snapshots(&self, _: &str) -> CoreResult<Vec<SnapshotInfo>> {
            unimplemented!()
        }
        fn create_snapshot(&self, _: &str, _: &str, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn restore_snapshot(&self, _: &str, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn delete_snapshot(&self, _: &str, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
        fn list_host_usb_devices(&self) -> CoreResult<Vec<UsbHostDevice>> {
            unimplemented!()
        }
        fn list_networks(&self) -> CoreResult<Vec<String>> {
            unimplemented!()
        }
        fn create_qcow2_volume(&self, _: &Path, _: &str, _: u64) -> CoreResult<PathBuf> {
            unimplemented!()
        }
        fn check_storage_dir(&self, _: &Path, _: u64) -> CoreResult<StorageReport> {
            unimplemented!()
        }
        fn domain_capabilities_xml(&self) -> CoreResult<String> {
            unimplemented!()
        }
        fn upload_volume(
            &self,
            pool_dir: &Path,
            filename: &str,
            data: Vec<u8>,
        ) -> CoreResult<PathBuf> {
            self.uploads
                .lock()
                .unwrap()
                .push((pool_dir.to_path_buf(), filename.to_string(), data));
            Ok(pool_dir.join(filename))
        }
        fn delete_volume(&self, path: &Path) -> CoreResult<()> {
            self.deleted.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
        fn send_key(&self, _: &str, _: Vec<u32>) -> CoreResult<()> {
            unimplemented!()
        }
        fn set_metadata_element(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<String>,
        ) -> CoreResult<()> {
            unimplemented!()
        }
    }

    fn account() -> WindowsAccount {
        crate::win_unattend::validate_account("alex", PASSWORD, PASSWORD).unwrap()
    }

    #[test]
    fn prepare_uploads_attaches_and_marks_ready() {
        let fake = FakeBackend::new(false);
        let media = prepare_auto_install(&fake, "fake", account()).expect("prepare");
        assert_eq!(media, Path::new("/pool/win-fake-autounattend.iso"));

        let uploads = fake.uploads.lock().unwrap();
        assert_eq!(uploads.len(), 1);
        let (pool_dir, filename, iso) = &uploads[0];
        assert_eq!(pool_dir, Path::new("/pool"));
        assert_eq!(filename, "win-fake-autounattend.iso");
        let iso_text = String::from_utf8_lossy(iso);
        assert!(iso_text.contains("<Name>alex</Name>"));
        assert!(
            iso_text.contains("vioscsi"),
            "virtio drivers for a virtio disk"
        );

        let defined = fake.defined.lock().unwrap();
        assert_eq!(defined.len(), 1);
        let info = parse_auto_install(&defined[0]).expect("metadata");
        assert_eq!(info.state, AutoInstallState::Ready);
        assert_eq!(info.media.as_deref(), Some(media.as_path()));
        assert!(defined[0].contains("<source file='/pool/win-fake-autounattend.iso'/>"));
        assert!(!defined[0].contains(PASSWORD), "password only on the disc");
        assert!(fake.deleted.lock().unwrap().is_empty());
    }

    #[test]
    fn answer_disc_avoids_drives_that_cannot_keep_it_private() {
        let disk_dir = Path::new("/run/media/me/USB/VMs");
        // exFAT ignores the disc's 0600 mode (and libvirt can't create it there at all).
        assert_eq!(
            answer_media_dir(disk_dir, Some("exFAT")),
            Path::new(crate::capabilities::DEFAULT_STORAGE_DIR)
        );
        assert_eq!(answer_media_dir(disk_dir, None), disk_dir);
    }

    #[test]
    fn prepare_deletes_uploaded_media_when_define_fails() {
        let fake = FakeBackend::new(true);
        let err = prepare_auto_install(&fake, "fake", account()).expect_err("define fails");
        assert!(!err.to_string().contains(PASSWORD));
        assert_eq!(
            *fake.deleted.lock().unwrap(),
            [PathBuf::from("/pool/win-fake-autounattend.iso")]
        );
    }
}
