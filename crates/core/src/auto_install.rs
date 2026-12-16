//! Automatic Windows 11 install: domain-metadata state machine, answer-media XML patches,
//! and the transitions VKing applies as VMs start and stop.
//!
//! ```text
//! pending    --(popup OK: answer ISO uploaded + attached)-->  ready
//! ready      --(VM seen running)-->                            installing
//! installing --(VM seen shut off)-->  metadata removed, disc detached + deleted
//! ```

use std::path::{Path, PathBuf};

use crate::error::{CoreError, CoreResult};
use crate::libvirt::parse::xml_escape;
use crate::model::{VmState, VmSummary};
use crate::win_unattend::WindowsEdition;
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
