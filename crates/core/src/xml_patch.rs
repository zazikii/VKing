//! Span-based surgical XML editor for libvirt domain XML.
//!
//! Only the exact byte ranges of edited elements are spliced in the original XML
//! document. All untouched elements, XML comments, `xmlns:qemu` namespaces,
//! `<qemu:override>` blocks, `<metadata>` (e.g. `virt-manager` / `libosinfo`),
//! and PCI addresses are preserved byte-for-byte.

use std::ops::Range;

use crate::error::{CoreError, CoreResult};
use crate::libvirt::parse::xml_escape;
use crate::model::{DiskDevice, NetworkDevice, SharedFolder, UsbHostDevice, VmConfig};

/// Check XML well-formedness and ensure the root element is `<domain>`.
pub fn validate_xml_syntax(xml: &str) -> CoreResult<()> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| CoreError::Validation(format!("XML syntax error: {e}")))?;
    if !doc.root_element().has_tag_name("domain") {
        return Err(CoreError::Validation(
            "root XML element must be <domain>".into(),
        ));
    }
    Ok(())
}

/// Parse editable fields out of existing libvirt domain XML without modifying it.
pub fn parse_vm_config(uuid: &str, raw_xml: &str) -> CoreResult<VmConfig> {
    let doc = roxmltree::Document::parse(raw_xml)
        .map_err(|e| CoreError::Xml(format!("failed to parse domain XML: {e}")))?;
    let root = doc.root_element();

    let name = root
        .children()
        .find(|n| n.has_tag_name("name"))
        .and_then(|n| n.text())
        .unwrap_or("")
        .trim()
        .to_string();

    let vcpus = root
        .children()
        .find(|n| n.has_tag_name("vcpu"))
        .and_then(|n| n.text())
        .and_then(|t| t.trim().parse::<u32>().ok())
        .unwrap_or(1);

    let memory_mib = root
        .children()
        .find(|n| n.has_tag_name("memory"))
        .map(parse_memory_node_mib)
        .unwrap_or(1024);

    let cpu_mode = root
        .children()
        .find(|n| n.has_tag_name("cpu"))
        .and_then(|n| n.attribute("mode"))
        .map(str::to_string);

    let has_memfd_shared = root
        .children()
        .find(|n| n.has_tag_name("memoryBacking"))
        .map(|mb| {
            let memfd = mb
                .children()
                .any(|c| c.has_tag_name("source") && c.attribute("type") == Some("memfd"));
            let shared = mb
                .children()
                .any(|c| c.has_tag_name("access") && c.attribute("mode") == Some("shared"));
            memfd && shared
        })
        .unwrap_or(false);

    let mut boot_order: Vec<String> = Vec::new();
    if let Some(os) = root.children().find(|n| n.has_tag_name("os")) {
        for boot in os.children().filter(|n| n.has_tag_name("boot")) {
            if let Some(dev) = boot.attribute("dev") {
                boot_order.push(dev.to_string());
            }
        }
    }

    let mut disks = Vec::new();
    let mut networks = Vec::new();
    let mut usb_devices = Vec::new();
    let mut shared_folders = Vec::new();
    let mut has_dbus_graphics = false;
    let mut graphics_gl = false;
    let mut graphics_rendernode = None;
    let mut video_accel3d = false;

    if let Some(devices) = root.children().find(|n| n.has_tag_name("devices")) {
        for child in devices.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "disk" => {
                    let device = child.attribute("device").unwrap_or("disk").to_string();
                    let driver = child.children().find(|n| n.has_tag_name("driver"));
                    let source = child.children().find(|n| n.has_tag_name("source"));
                    let target = child.children().find(|n| n.has_tag_name("target"));
                    let boot = child
                        .children()
                        .find(|n| n.has_tag_name("boot"))
                        .and_then(|b| b.attribute("order"))
                        .and_then(|o| o.parse::<u32>().ok());
                    let readonly = child.children().any(|n| n.has_tag_name("readonly"));

                    disks.push(DiskDevice {
                        device,
                        target_dev: target
                            .and_then(|t| t.attribute("dev"))
                            .unwrap_or("vda")
                            .to_string(),
                        bus: target
                            .and_then(|t| t.attribute("bus"))
                            .unwrap_or("virtio")
                            .to_string(),
                        source_path: source
                            .and_then(|s| s.attribute("file").or_else(|| s.attribute("dev")))
                            .map(str::to_string),
                        format: driver.and_then(|d| d.attribute("type")).map(str::to_string),
                        cache: driver
                            .and_then(|d| d.attribute("cache"))
                            .map(str::to_string),
                        io: driver.and_then(|d| d.attribute("io")).map(str::to_string),
                        discard: driver
                            .and_then(|d| d.attribute("discard"))
                            .map(str::to_string),
                        readonly,
                        boot_order: boot,
                    });
                }
                "interface" => {
                    let iface_type = child.attribute("type").unwrap_or("network").to_string();
                    let source = child
                        .children()
                        .find(|n| n.has_tag_name("source"))
                        .and_then(|s| {
                            s.attribute("network")
                                .or_else(|| s.attribute("bridge"))
                                .or_else(|| s.attribute("dev"))
                        })
                        .unwrap_or("default")
                        .to_string();
                    let model = child
                        .children()
                        .find(|n| n.has_tag_name("model"))
                        .and_then(|m| m.attribute("type"))
                        .unwrap_or("virtio")
                        .to_string();
                    let mac = child
                        .children()
                        .find(|n| n.has_tag_name("mac"))
                        .and_then(|m| m.attribute("address"))
                        .map(str::to_string);
                    let queues = child
                        .children()
                        .find(|n| n.has_tag_name("driver"))
                        .and_then(|d| d.attribute("queues"))
                        .and_then(|q| q.parse::<u32>().ok());
                    networks.push(NetworkDevice {
                        interface_type: iface_type,
                        source,
                        model,
                        mac,
                        queues,
                    });
                }
                "hostdev" if child.attribute("type") == Some("usb") => {
                    if let Some(src) = child.children().find(|n| n.has_tag_name("source")) {
                        let vid = src
                            .children()
                            .find(|n| n.has_tag_name("vendor"))
                            .and_then(|v| v.attribute("id"));
                        let pid = src
                            .children()
                            .find(|n| n.has_tag_name("product"))
                            .and_then(|p| p.attribute("id"));
                        if let (Some(vid), Some(pid)) = (vid, pid) {
                            usb_devices.push(UsbHostDevice {
                                vendor_id: vid.to_string(),
                                product_id: pid.to_string(),
                                description: format!("USB {vid}:{pid}"),
                                attached: true,
                            });
                        }
                    }
                }
                "filesystem" => {
                    let src = child
                        .children()
                        .find(|n| n.has_tag_name("source"))
                        .and_then(|s| s.attribute("dir"))
                        .unwrap_or("")
                        .to_string();
                    let target = child
                        .children()
                        .find(|n| n.has_tag_name("target"))
                        .and_then(|t| t.attribute("dir"))
                        .unwrap_or("")
                        .to_string();
                    let driver = child
                        .children()
                        .find(|n| n.has_tag_name("driver"))
                        .and_then(|d| d.attribute("type"))
                        .unwrap_or("virtiofs")
                        .to_string();
                    let readonly = child.children().any(|n| n.has_tag_name("readonly"));
                    if !src.is_empty() || !target.is_empty() {
                        shared_folders.push(SharedFolder {
                            source_dir: src,
                            target_tag: target,
                            driver,
                            readonly,
                        });
                    }
                }
                "graphics" => {
                    let gtype = child.attribute("type").unwrap_or("");
                    if gtype == "dbus" {
                        has_dbus_graphics = true;
                    }
                    if matches!(gtype, "dbus" | "spice" | "egl-headless")
                        && let Some(gl) = child.children().find(|n| n.has_tag_name("gl"))
                    {
                        if gl.attribute("enable") == Some("yes") || gtype == "egl-headless" {
                            graphics_gl = true;
                        }
                        if let Some(rn) = gl.attribute("rendernode") {
                            graphics_rendernode = Some(rn.to_string());
                        }
                    }
                }
                "video" => {
                    if let Some(model) = child.children().find(|n| n.has_tag_name("model"))
                        && let Some(acc) = model.children().find(|n| n.has_tag_name("acceleration"))
                        && acc.attribute("accel3d") == Some("yes")
                    {
                        video_accel3d = true;
                    }
                }
                _ => {}
            }
        }
    }

    let clipboard_sharing = root
        .children()
        .find(|n| n.has_tag_name("metadata"))
        .and_then(|meta| {
            meta.descendants()
                .find(|n| n.is_element() && n.tag_name().name() == "clipboard-sharing")
                .and_then(|n| n.text())
        })
        .map(|t| {
            let t = t.trim();
            t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes") || t == "1"
        })
        .unwrap_or(false);

    if boot_order.is_empty() {
        boot_order = vec!["hd".into(), "cdrom".into(), "network".into()];
    }

    Ok(VmConfig {
        uuid: uuid.to_string(),
        name,
        vcpus,
        memory_mib,
        cpu_mode,
        boot_order,
        disks,
        networks,
        usb_devices,
        shared_folders,
        has_memfd_shared,
        has_dbus_graphics,
        graphics_gl,
        graphics_rendernode,
        video_accel3d,
        clipboard_sharing,
        raw_xml: raw_xml.to_string(),
    })
}

fn parse_memory_node_mib(node: roxmltree::Node<'_, '_>) -> u64 {
    let val = node
        .text()
        .and_then(|t| t.trim().parse::<u64>().ok())
        .unwrap_or(1_048_576);
    match node.attribute("unit").unwrap_or("KiB") {
        "b" | "bytes" => val / (1024 * 1024),
        "KB" => val / 1000,
        "k" | "KiB" => val / 1024,
        "M" | "MiB" | "MB" => val,
        "G" | "GiB" | "GB" => val * 1024,
        _ => val / 1024,
    }
}

/// Apply multiple non-overlapping byte-range edits in reverse offset order.
fn apply_splices(xml: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|b| std::cmp::Reverse(b.0.start));
    let mut out = xml.to_string();
    for (range, replacement) in edits {
        out.replace_range(range, &replacement);
    }
    out
}

/// Surgically update `<vcpu>` (and reconcile `<cpu><topology>` if it would conflict with `vcpus`).
pub fn patch_vcpus(xml: &str, vcpus: u32) -> CoreResult<String> {
    let vcpus = vcpus.max(1);
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let root = doc.root_element();
    let mut edits = Vec::new();

    if let Some(vcpu_node) = root.children().find(|n| n.has_tag_name("vcpu")) {
        let mut attrs = String::new();
        for attr in vcpu_node.attributes() {
            if attr.name() == "current" {
                continue;
            }
            attrs.push_str(&format!(" {}='{}'", attr.name(), xml_escape(attr.value())));
        }
        edits.push((vcpu_node.range(), format!("<vcpu{attrs}>{vcpus}</vcpu>")));
    } else if let Some(pos) = root.range().end.checked_sub("</domain>".len()) {
        edits.push((
            pos..pos,
            format!("  <vcpu placement='static'>{vcpus}</vcpu>\n"),
        ));
    }

    // If `<cpu><topology .../>` exists and doesn't multiply to `vcpus`, update cores to match.
    if let Some(cpu) = root.children().find(|n| n.has_tag_name("cpu"))
        && let Some(topo) = cpu.children().find(|n| n.has_tag_name("topology"))
    {
        let sockets: u32 = topo
            .attribute("sockets")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        let dies: u32 = topo
            .attribute("dies")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        let cores: u32 = topo
            .attribute("cores")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        let threads: u32 = topo
            .attribute("threads")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        if sockets * dies * cores * threads != vcpus {
            edits.push((
                topo.range(),
                format!("<topology sockets='1' dies='1' cores='{vcpus}' threads='1'/>"),
            ));
        }
    }

    Ok(apply_splices(xml, edits))
}

/// Surgically update `<memory>` and `<currentMemory>` to `memory_mib` MiB.
pub fn patch_memory_mib(xml: &str, memory_mib: u64) -> CoreResult<String> {
    let memory_mib = memory_mib.max(256);
    let kib = memory_mib * 1024;
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let root = doc.root_element();
    let mut edits = Vec::new();

    if let Some(mem) = root.children().find(|n| n.has_tag_name("memory")) {
        edits.push((mem.range(), format!("<memory unit='KiB'>{kib}</memory>")));
    } else if let Some(pos) = root.range().end.checked_sub("</domain>".len()) {
        edits.push((pos..pos, format!("  <memory unit='KiB'>{kib}</memory>\n")));
    }

    if let Some(cur) = root.children().find(|n| n.has_tag_name("currentMemory")) {
        edits.push((
            cur.range(),
            format!("<currentMemory unit='KiB'>{kib}</currentMemory>"),
        ));
    }

    Ok(apply_splices(xml, edits))
}

/// Surgically update boot order (`<os><boot dev='...'/></os>`), removing conflicting
/// per-device `<boot order='...'/>` tags if present.
pub fn patch_boot_order(xml: &str, order: &[String]) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let root = doc.root_element();
    let os = root
        .children()
        .find(|n| n.has_tag_name("os"))
        .ok_or_else(|| CoreError::Xml("missing <os> element".into()))?;

    let mut edits = Vec::new();

    // Remove existing <boot dev='...'/> elements inside <os>.
    for boot in os.children().filter(|n| n.has_tag_name("boot")) {
        edits.push((expand_line_range(xml, boot.range()), String::new()));
    }

    // Remove conflicting per-device <boot order='...'/> inside <devices>.
    if let Some(devices) = root.children().find(|n| n.has_tag_name("devices")) {
        for desc in devices.descendants().filter(|n| n.has_tag_name("boot")) {
            edits.push((expand_line_range(xml, desc.range()), String::new()));
        }
    }

    // Insert the new <boot dev='...'/> list right before </os>.
    let os_slice = &xml[os.range()];
    let close_rel = os_slice
        .rfind("</os>")
        .ok_or_else(|| CoreError::Xml("malformed <os> closing tag".into()))?;
    let insert_at = os.range().start + close_rel;

    let mut block = String::new();
    for dev in order {
        block.push_str(&format!("    <boot dev='{}'/>\n", xml_escape(dev)));
    }
    edits.push((insert_at..insert_at, block));

    Ok(apply_splices(xml, edits))
}

/// Mount or eject an ISO image on an existing CD-ROM `<disk>` identified by `target_dev`.
pub fn patch_cdrom_iso(xml: &str, target_dev: &str, iso_path: Option<&str>) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices> element".into()))?;

    let disk = devices
        .children()
        .find(|n| {
            n.has_tag_name("disk")
                && n.children()
                    .find(|c| c.has_tag_name("target"))
                    .and_then(|t| t.attribute("dev"))
                    == Some(target_dev)
        })
        .ok_or_else(|| CoreError::Xml(format!("disk '{target_dev}' not found")))?;

    if let Some(source) = disk.children().find(|n| n.has_tag_name("source")) {
        let replacement = match iso_path {
            Some(path) => format!("<source file='{}'/>", xml_escape(path)),
            None => String::new(),
        };
        Ok(apply_splices(xml, vec![(source.range(), replacement)]))
    } else if let Some(path) = iso_path {
        let disk_slice = &xml[disk.range()];
        let close_rel = disk_slice
            .rfind("</disk>")
            .ok_or_else(|| CoreError::Xml("malformed <disk>".into()))?;
        let insert_at = disk.range().start + close_rel;
        let snippet = format!("      <source file='{}'/>\n    ", xml_escape(path));
        Ok(apply_splices(xml, vec![(insert_at..insert_at, snippet)]))
    } else {
        Ok(xml.to_string())
    }
}

/// Add a disk or CD-ROM device right before `</devices>`.
pub fn add_disk(xml: &str, disk: &DiskDevice) -> CoreResult<String> {
    let source_xml = match &disk.source_path {
        Some(p) if !p.is_empty() => format!("      <source file='{}'/>\n", xml_escape(p)),
        _ => String::new(),
    };
    let fmt = disk.format.as_deref().unwrap_or(if disk.device == "cdrom" {
        "raw"
    } else {
        "qcow2"
    });
    let mut driver_attrs = format!("name='qemu' type='{}'", xml_escape(fmt));
    if let Some(c) = &disk.cache {
        driver_attrs.push_str(&format!(" cache='{}'", xml_escape(c)));
    }
    if let Some(io) = &disk.io {
        driver_attrs.push_str(&format!(" io='{}'", xml_escape(io)));
    }
    if let Some(d) = &disk.discard {
        driver_attrs.push_str(&format!(" discard='{}'", xml_escape(d)));
    }
    let ro_xml = if disk.readonly || disk.device == "cdrom" {
        "      <readonly/>\n"
    } else {
        ""
    };

    let snippet = format!(
        "    <disk type='file' device='{}'>\n\
           <driver {driver_attrs}/>\n\
         {source_xml}\
           <target dev='{}' bus='{}'/>\n\
         {ro_xml}\
         </disk>\n",
        xml_escape(&disk.device),
        xml_escape(&disk.target_dev),
        xml_escape(&disk.bus),
    );
    insert_into_devices(xml, &snippet)
}

/// Remove a `<disk>` identified by its `<target dev='...'/>`.
pub fn remove_disk(xml: &str, target_dev: &str) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices>".into()))?;

    let disk = devices
        .children()
        .find(|n| {
            n.has_tag_name("disk")
                && n.children()
                    .find(|c| c.has_tag_name("target"))
                    .and_then(|t| t.attribute("dev"))
                    == Some(target_dev)
        })
        .ok_or_else(|| CoreError::Xml(format!("disk '{target_dev}' not found")))?;

    Ok(apply_splices(
        xml,
        vec![(expand_line_range(xml, disk.range()), String::new())],
    ))
}

/// Surgically update the Nth `<interface>`'s source network, model, and multiqueue count
/// while preserving its `<mac>` and `<address>` children.
pub fn patch_network(
    xml: &str,
    index: usize,
    source_network: &str,
    model: &str,
    queues: Option<u32>,
) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices>".into()))?;

    let iface = devices
        .children()
        .filter(|n| n.has_tag_name("interface"))
        .nth(index)
        .ok_or_else(|| CoreError::Xml(format!("network interface #{index} not found")))?;

    let mut edits = Vec::new();
    if let Some(src) = iface.children().find(|n| n.has_tag_name("source")) {
        let attr = if iface.attribute("type") == Some("bridge") {
            "bridge"
        } else {
            "network"
        };
        edits.push((
            src.range(),
            format!("<source {attr}='{}'/>", xml_escape(source_network)),
        ));
    }
    if let Some(mdl) = iface.children().find(|n| n.has_tag_name("model")) {
        edits.push((
            mdl.range(),
            format!("<model type='{}'/>", xml_escape(model)),
        ));
    }
    if let Some(q) = queues {
        let q = q.clamp(1, 8);
        if let Some(drv) = iface.children().find(|n| n.has_tag_name("driver")) {
            edits.push((drv.range(), format!("<driver name='vhost' queues='{q}'/>")));
        } else {
            let slice = &xml[iface.range()];
            if let Some(close_rel) = slice.rfind("</interface>") {
                let at = iface.range().start + close_rel;
                edits.push((
                    at..at,
                    format!("      <driver name='vhost' queues='{q}'/>\n    "),
                ));
            }
        }
    }

    Ok(apply_splices(xml, edits))
}

/// Attach or detach a USB host device (`<hostdev mode='subsystem' type='usb' managed='yes'>`).
pub fn toggle_usb_hostdev(
    xml: &str,
    vendor_id: &str,
    product_id: &str,
    attach: bool,
) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices>".into()))?;

    let existing = devices.children().find(|n| {
        if !n.has_tag_name("hostdev") || n.attribute("type") != Some("usb") {
            return false;
        }
        let Some(src) = n.children().find(|c| c.has_tag_name("source")) else {
            return false;
        };
        let vid = src
            .children()
            .find(|c| c.has_tag_name("vendor"))
            .and_then(|v| v.attribute("id"));
        let pid = src
            .children()
            .find(|c| c.has_tag_name("product"))
            .and_then(|p| p.attribute("id"));
        vid == Some(vendor_id) && pid == Some(product_id)
    });

    if attach {
        if existing.is_some() {
            return Ok(xml.to_string());
        }
        let snippet = format!(
            "    <hostdev mode='subsystem' type='usb' managed='yes'>\n\
               <source>\n\
                 <vendor id='{}'/>\n\
                 <product id='{}'/>\n\
               </source>\n\
             </hostdev>\n",
            xml_escape(vendor_id),
            xml_escape(product_id),
        );
        insert_into_devices(xml, &snippet)
    } else if let Some(node) = existing {
        Ok(apply_splices(
            xml,
            vec![(expand_line_range(xml, node.range()), String::new())],
        ))
    } else {
        Ok(xml.to_string())
    }
}

fn normalize_lexical_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};

    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Validate a host directory path for a `virtiofs` shared folder.
/// Refuses host root `/` because `virtiofsd` runs as host root under `qemu:///system`.
pub fn validate_shared_folder_path(source_dir: &str) -> CoreResult<()> {
    let trimmed = source_dir.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Validation(
            "Shared folder host path cannot be empty.".into(),
        ));
    }
    let raw = std::path::Path::new(trimmed);
    let lexical = normalize_lexical_path(raw);
    let canonical = std::fs::canonicalize(raw).unwrap_or_else(|_| lexical.clone());
    if lexical == std::path::Path::new("/") || canonical == std::path::Path::new("/") {
        return Err(CoreError::Validation(
            "Refusing to share host root '/' with a VM: under qemu:///system, virtiofsd runs \
             as root. Use a dedicated folder such as ~/vm-share/<vm-name> instead."
                .into(),
        ));
    }
    Ok(())
}

/// Return `true` if `candidate` equals `home` or is an ancestor directory of `home`.
pub fn is_home_or_ancestor(candidate: &std::path::Path, home: &std::path::Path) -> bool {
    let cand_norm = normalize_lexical_path(candidate);
    let home_norm = normalize_lexical_path(home);
    cand_norm == home_norm || home_norm.starts_with(&cand_norm)
}

/// Return a warning message if `source_dir` is `$HOME` or an ancestor of `$HOME`.
pub fn shared_folder_home_warning(source_dir: &str, vm_name: &str) -> Option<String> {
    let home_raw = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let home = std::fs::canonicalize(&home_raw).unwrap_or(home_raw);
    let cand_raw = std::path::Path::new(source_dir.trim());
    let cand = std::fs::canonicalize(cand_raw).unwrap_or_else(|_| cand_raw.to_path_buf());
    if is_home_or_ancestor(&cand, &home) {
        let safe_name = if vm_name.trim().is_empty() {
            "vm"
        } else {
            vm_name.trim()
        };
        Some(format!(
            "Sharing '{}' exposes your home directory (including SSH keys, browser profiles, \
             and shell rc files) to root-level access from inside the guest via virtiofsd.\n\n\
             Use a dedicated folder such as ~/vm-share/{safe_name} instead (and consider \
             mounting shared host filesystems with nosuid,nodev).",
            cand.display()
        ))
    } else {
        None
    }
}

/// Add a `virtiofs` shared folder and ensure shared `memfd` memory backing exists.
pub fn add_shared_folder(xml: &str, folder: &SharedFolder) -> CoreResult<String> {
    validate_shared_folder_path(&folder.source_dir)?;
    let with_memfd = ensure_memfd_shared_backing(xml)?;
    let ro_xml = if folder.readonly {
        "      <readonly/>\n"
    } else {
        ""
    };
    let snippet = format!(
        "    <filesystem type='mount' accessmode='passthrough'>\n\
           <driver type='virtiofs'/>\n\
           <source dir='{}'/>\n\
           <target dir='{}'/>\n\
         {ro_xml}\
         </filesystem>\n",
        xml_escape(folder.source_dir.trim()),
        xml_escape(folder.target_tag.trim()),
    );
    insert_into_devices(&with_memfd, &snippet)
}

/// Surgically enable or disable OpenGL / VirtIO 3D acceleration (`<gl>`, `blob='on'`,
/// and `<acceleration accel3d='yes'/>`) while preserving all other XML byte-for-byte.
pub fn patch_graphics_3d_gl(
    xml: &str,
    enable_gl_3d: bool,
    rendernode: Option<&str>,
) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices> element".into()))?;

    let mut splices: Vec<(Range<usize>, String)> = Vec::new();
    let rn_attr = match rendernode {
        Some(rn) if !rn.trim().is_empty() => format!(" rendernode='{}'", xml_escape(rn.trim())),
        _ => String::new(),
    };

    // 1. Patch `<graphics type='dbus'|'spice'>` `<gl .../>` child.
    let graphics_node = devices
        .children()
        .find(|n| n.has_tag_name("graphics") && n.attribute("type") == Some("dbus"))
        .or_else(|| {
            devices
                .children()
                .find(|n| n.has_tag_name("graphics") && n.attribute("type") == Some("spice"))
        });

    if let Some(gfx) = graphics_node {
        let gl_child = gfx.children().find(|n| n.has_tag_name("gl"));
        if enable_gl_3d {
            let gl_tag = format!("<gl enable='yes'{rn_attr}/>");
            if let Some(gl) = gl_child {
                splices.push((gl.range(), gl_tag));
            } else {
                let slice = &xml[gfx.range()];
                if let Some(prefix) = slice.strip_suffix("/>") {
                    let replacement = format!("{prefix}>\n      {gl_tag}\n    </graphics>");
                    splices.push((gfx.range(), replacement));
                } else if let Some(close_rel) = slice.rfind("</graphics>") {
                    let pos = gfx.range().start + close_rel;
                    splices.push((pos..pos, format!("  {gl_tag}\n    ")));
                }
            }
        } else if let Some(gl) = gl_child {
            splices.push((expand_line_range(xml, gl.range()), String::new()));
        }
    }

    // 2. Patch primary `<video><model ...>` (`blob='on'` + `<acceleration accel3d='yes'/>`).
    let video_node = devices
        .children()
        .find(|n| {
            n.has_tag_name("video")
                && n.children()
                    .find(|c| c.has_tag_name("model"))
                    .and_then(|m| m.attribute("primary"))
                    == Some("yes")
        })
        .or_else(|| devices.children().find(|n| n.has_tag_name("video")));

    if let Some(video) = video_node
        && let Some(model) = video.children().find(|n| n.has_tag_name("model"))
    {
        let mut attrs: Vec<(String, String)> = Vec::new();
        for a in model.attributes() {
            match a.name() {
                "blob" => continue,
                // Libvirt 12+ auto-populates `device='virtio-vga-gl'` / `'virtio-gpu-gl'` when
                // 3D is active and rejects those frontends if 3D is later disabled (and vice versa).
                "device" => match (enable_gl_3d, a.value()) {
                    (false, "virtio-vga-gl") | (true, "virtio-vga") => continue,
                    (false, "virtio-gpu-gl") => {
                        attrs.push(("device".into(), "virtio-gpu".into()));
                    }
                    (true, "virtio-gpu") => {
                        attrs.push(("device".into(), "virtio-gpu-gl".into()));
                    }
                    _ => attrs.push(("device".into(), a.value().to_string())),
                },
                // Drop QXL-only attributes if switching `<model type='...'>` to `virtio`.
                "ram" | "vgamem" | "vram64" if enable_gl_3d => continue,
                _ => attrs.push((a.name().to_string(), a.value().to_string())),
            }
        }

        if enable_gl_3d {
            if let Some(t) = attrs.iter_mut().find(|(k, _)| k == "type") {
                if t.1 != "virtio" {
                    t.1 = "virtio".into();
                }
            } else {
                attrs.insert(0, ("type".into(), "virtio".into()));
            }
            attrs.push(("blob".into(), "on".into()));
        }

        let attr_str: String = attrs
            .iter()
            .map(|(k, v)| format!(" {k}='{}'", xml_escape(v)))
            .collect();

        let other_children: Vec<&str> = model
            .children()
            .filter(|c| c.is_element() && !c.has_tag_name("acceleration"))
            .map(|c| &xml[c.range()])
            .collect();

        let replacement = if enable_gl_3d {
            let mut inner = String::new();
            for c in &other_children {
                inner.push_str(&format!("        {c}\n"));
            }
            inner.push_str("        <acceleration accel3d='yes'/>\n");
            format!("<model{attr_str}>\n{inner}      </model>")
        } else if other_children.is_empty() {
            format!("<model{attr_str}/>")
        } else {
            let mut inner = String::new();
            for c in &other_children {
                inner.push_str(&format!("        {c}\n"));
            }
            format!("<model{attr_str}>\n{inner}      </model>")
        };

        splices.push((model.range(), replacement));
    }

    // 3. When disabling 3D, remove incompatible Venus `<qemu:override>` entries on `video0`
    //    (2D `virtio-vga` does not accept the `venus` property) and drop stale 3D warning notes.
    if !enable_gl_3d {
        collect_venus_override_removals(xml, &doc, &mut splices);
        for node in doc.descendants().filter(|n| n.is_element()) {
            if node.tag_name().name() == "fallback-note"
                && node
                    .text()
                    .is_some_and(|t| t.contains("disable 3D Acceleration"))
            {
                splices.push((expand_line_range(xml, node.range()), String::new()));
            }
        }
    }

    Ok(apply_splices(xml, splices))
}

/// If a domain has 3D acceleration disabled (`accel3d` off) yet still carries a leftover
/// `<qemu:override>` setting `venus` on `video0`, surgically remove that incompatible
/// override (and stale 3D warning notes) and return `Ok(Some(patched_xml))`.
pub fn strip_incompatible_venus_override(xml: &str) -> CoreResult<Option<String>> {
    let cfg = parse_vm_config("", xml)?;
    if cfg.video_accel3d || cfg.graphics_gl {
        return Ok(None);
    }
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let mut splices: Vec<(Range<usize>, String)> = Vec::new();
    collect_venus_override_removals(xml, &doc, &mut splices);
    if splices.is_empty() {
        return Ok(None);
    }
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() == "fallback-note"
            && node
                .text()
                .is_some_and(|t| t.contains("disable 3D Acceleration"))
        {
            splices.push((expand_line_range(xml, node.range()), String::new()));
        }
    }
    Ok(Some(apply_splices(xml, splices)))
}

fn collect_venus_override_removals(
    xml: &str,
    doc: &roxmltree::Document<'_>,
    splices: &mut Vec<(Range<usize>, String)>,
) {
    for ov in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "override")
    {
        let devs: Vec<roxmltree::Node<'_, '_>> = ov
            .children()
            .filter(|c| c.is_element() && c.tag_name().name() == "device")
            .collect();
        let venus_devs: Vec<roxmltree::Node<'_, '_>> = devs
            .iter()
            .copied()
            .filter(|d| {
                d.descendants().any(|p| {
                    p.is_element()
                        && p.tag_name().name() == "property"
                        && p.attribute("name") == Some("venus")
                })
            })
            .collect();
        if venus_devs.is_empty() {
            continue;
        }
        if venus_devs.len() == devs.len() {
            splices.push((expand_line_range(xml, ov.range()), String::new()));
        } else {
            for dev in venus_devs {
                splices.push((expand_line_range(xml, dev.range()), String::new()));
            }
        }
    }
}

/// Surgically persist the per-VM clipboard sharing preference inside `<metadata>`
/// (`<vmui:clipboard-sharing>true|false</vmui:clipboard-sharing>`) without disturbing
/// existing `virt-manager` / `libosinfo` metadata, comments, or other XML.
pub fn patch_clipboard_sharing(xml: &str, enabled: bool) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let root = doc.root_element();
    let val = if enabled { "true" } else { "false" };
    let leaf = format!("<vmui:clipboard-sharing>{val}</vmui:clipboard-sharing>");

    if let Some(metadata) = root.children().find(|n| n.has_tag_name("metadata")) {
        // Case 1: existing <vmui:clipboard-sharing> element -> replace in place.
        if let Some(existing) = metadata
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "clipboard-sharing")
        {
            return Ok(apply_splices(xml, vec![(existing.range(), leaf)]));
        }

        // Case 2: existing <vmui:meta ...> block -> insert child inside it.
        if let Some(vmeta) = metadata
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "meta")
        {
            let slice = &xml[vmeta.range()];
            if let Some(prefix) = slice.strip_suffix("/>") {
                let replacement = format!("{prefix}>\n      {leaf}\n    </vmui:meta>");
                return Ok(apply_splices(xml, vec![(vmeta.range(), replacement)]));
            }
            if let Some(close_rel) = slice.rfind("</") {
                let pos = vmeta.range().start + close_rel;
                return Ok(apply_splices(
                    xml,
                    vec![(pos..pos, format!("  {leaf}\n    "))],
                ));
            }
        }

        // Case 3: <metadata> exists (e.g. virt-manager libosinfo) without <vmui:meta>.
        let slice = &xml[metadata.range()];
        if let Some(prefix) = slice.strip_suffix("/>") {
            let replacement = format!(
                "{prefix}>\n    <vmui:meta xmlns:vmui='https://zaziki.dev/xmlns/vmui/1'>\n      \
                 {leaf}\n    </vmui:meta>\n  </metadata>"
            );
            return Ok(apply_splices(xml, vec![(metadata.range(), replacement)]));
        }
        if let Some(close_rel) = slice.rfind("</metadata>") {
            let pos = metadata.range().start + close_rel;
            let snippet = format!(
                "  <vmui:meta xmlns:vmui='https://zaziki.dev/xmlns/vmui/1'>\n      \
                 {leaf}\n    </vmui:meta>\n  "
            );
            return Ok(apply_splices(xml, vec![(pos..pos, snippet)]));
        }
    }

    // Case 4: no <metadata> block yet -> insert after <uuid> or <name>.
    let anchor = root
        .children()
        .find(|n| n.has_tag_name("uuid"))
        .or_else(|| root.children().find(|n| n.has_tag_name("name")));
    let snippet = format!(
        "\n  <metadata>\n    <vmui:meta xmlns:vmui='https://zaziki.dev/xmlns/vmui/1'>\n      \
         {leaf}\n    </vmui:meta>\n  </metadata>"
    );
    if let Some(node) = anchor {
        let pos = node.range().end;
        Ok(apply_splices(xml, vec![(pos..pos, snippet)]))
    } else if let Some(pos) = root.range().end.checked_sub("</domain>".len()) {
        Ok(apply_splices(xml, vec![(pos..pos, format!("{snippet}\n"))]))
    } else {
        Ok(xml.to_string())
    }
}

/// Remove a `<filesystem>` matching `target_tag`.
pub fn remove_shared_folder(xml: &str, target_tag: &str) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices>".into()))?;

    let node = devices
        .children()
        .find(|n| {
            n.has_tag_name("filesystem")
                && n.children()
                    .find(|c| c.has_tag_name("target"))
                    .and_then(|t| t.attribute("dir"))
                    == Some(target_tag)
        })
        .ok_or_else(|| CoreError::Xml(format!("shared folder '{target_tag}' not found")))?;

    Ok(apply_splices(
        xml,
        vec![(expand_line_range(xml, node.range()), String::new())],
    ))
}

fn ensure_memfd_shared_backing(xml: &str) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let root = doc.root_element();
    let has_memfd = root
        .children()
        .find(|n| n.has_tag_name("memoryBacking"))
        .map(|mb| {
            mb.children()
                .any(|c| c.has_tag_name("source") && c.attribute("type") == Some("memfd"))
                && mb
                    .children()
                    .any(|c| c.has_tag_name("access") && c.attribute("mode") == Some("shared"))
        })
        .unwrap_or(false);
    if has_memfd {
        return Ok(xml.to_string());
    }

    let snippet = "  <memoryBacking>\n    <source type='memfd'/>\n    <access mode='shared'/>\n  </memoryBacking>\n";
    if let Some(mb) = root.children().find(|n| n.has_tag_name("memoryBacking")) {
        Ok(apply_splices(
            xml,
            vec![(mb.range(), snippet.trim().into())],
        ))
    } else if let Some(pos) = root.range().end.checked_sub("</domain>".len()) {
        Ok(apply_splices(xml, vec![(pos..pos, snippet.into())]))
    } else {
        Ok(xml.to_string())
    }
}

fn insert_into_devices(xml: &str, snippet: &str) -> CoreResult<String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| CoreError::Xml(format!("invalid XML: {e}")))?;
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .ok_or_else(|| CoreError::Xml("missing <devices> element".into()))?;
    let slice = &xml[devices.range()];
    let close_rel = slice
        .rfind("</devices>")
        .ok_or_else(|| CoreError::Xml("malformed </devices>".into()))?;
    let insert_at = devices.range().start + close_rel;
    Ok(apply_splices(
        xml,
        vec![(insert_at..insert_at, snippet.into())],
    ))
}

/// Expand a node's byte range to consume leading indentation and trailing newline when deleting.
fn expand_line_range(xml: &str, range: Range<usize>) -> Range<usize> {
    let bytes = xml.as_bytes();
    let mut start = range.start;
    while start > 0 && (bytes[start - 1] == b' ' || bytes[start - 1] == b'\t') {
        start -= 1;
    }
    let mut end = range.end;
    if end < bytes.len() && bytes[end] == b'\r' {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b'\n' {
        end += 1;
    }
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIRT_MANAGER_XML: &str = r#"<domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>
  <!-- Custom user comment that MUST survive surgical edits -->
  <name>arch-virt-manager</name>
  <uuid>11111111-2222-3333-4444-555555555555</uuid>
  <metadata>
    <libosinfo:libosinfo xmlns:libosinfo="http://libosinfo.org/xmlns/libvirt/domain/1.0">
      <libosinfo:os id="http://archlinux.org/archlinux/rolling"/>
    </libosinfo:libosinfo>
  </metadata>
  <memory unit='KiB'>4194304</memory>
  <currentMemory unit='KiB'>4194304</currentMemory>
  <vcpu placement='static'>4</vcpu>
  <os firmware='efi'>
    <type arch='x86_64' machine='pc-q35-9.2'>hvm</type>
    <boot dev='hd'/>
  </os>
  <cpu mode='host-passthrough'>
    <topology sockets='1' dies='1' cores='4' threads='1'/>
  </cpu>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2' cache='none' io='io_uring' discard='unmap'/>
      <source file='/var/lib/libvirt/images/arch.qcow2'/>
      <target dev='vda' bus='virtio'/>
      <address type='pci' domain='0x0000' bus='0x04' slot='0x00' function='0x0'/>
    </disk>
    <disk type='file' device='cdrom'>
      <driver name='qemu' type='raw'/>
      <target dev='sda' bus='sata'/>
      <readonly/>
    </disk>
    <interface type='network'>
      <mac address='52:54:00:aa:bb:cc'/>
      <source network='default'/>
      <model type='virtio'/>
      <address type='pci' domain='0x0000' bus='0x01' slot='0x00' function='0x0'/>
    </interface>
  </devices>
  <qemu:override>
    <qemu:device alias='video0'>
      <qemu:frontend>
        <qemu:property name='venus' type='bool' value='true'/>
      </qemu:frontend>
    </qemu:device>
  </qemu:override>
</domain>
"#;

    #[test]
    fn surgical_edits_preserve_virt_manager_xml() {
        let mut xml = VIRT_MANAGER_XML.to_string();
        xml = patch_vcpus(&xml, 6).unwrap();
        xml = patch_memory_mib(&xml, 8192).unwrap();
        xml = patch_cdrom_iso(&xml, "sda", Some("/isos/cachyos.iso")).unwrap();
        xml = patch_network(&xml, 0, "default", "virtio", Some(6)).unwrap();
        xml = toggle_usb_hostdev(&xml, "0x046d", "0xc52b", true).unwrap();
        xml = add_shared_folder(
            &xml,
            &SharedFolder {
                source_dir: "/home/user/vm-share/arch".into(),
                target_tag: "hostshare".into(),
                driver: "virtiofs".into(),
                readonly: true,
            },
        )
        .unwrap();
        xml = patch_boot_order(&xml, &["cdrom".into(), "hd".into()]).unwrap();

        validate_xml_syntax(&xml).expect("patched XML must stay well-formed");

        // Untouched virt-manager artifacts remain byte-for-byte intact!
        assert!(xml.contains("<!-- Custom user comment that MUST survive surgical edits -->"));
        assert!(xml.contains("<libosinfo:os id=\"http://archlinux.org/archlinux/rolling\"/>"));
        assert!(xml.contains("<mac address='52:54:00:aa:bb:cc'/>"));
        assert!(xml.contains(
            "<address type='pci' domain='0x0000' bus='0x04' slot='0x00' function='0x0'/>"
        ));
        assert!(xml.contains("<qemu:property name='venus' type='bool' value='true'/>"));

        // Edited fields took effect accurately.
        let cfg = parse_vm_config("test-uuid", &xml).unwrap();
        assert_eq!(cfg.vcpus, 6);
        assert_eq!(cfg.memory_mib, 8192);
        assert_eq!(cfg.boot_order, vec!["cdrom", "hd"]);
        assert_eq!(cfg.networks[0].queues, Some(6));
        assert_eq!(cfg.usb_devices.len(), 1);
        assert_eq!(cfg.shared_folders.len(), 1);
        assert!(cfg.shared_folders[0].readonly);
        assert!(cfg.has_memfd_shared);
        assert_eq!(
            cfg.disks[1].source_path.as_deref(),
            Some("/isos/cachyos.iso")
        );
    }

    #[test]
    fn shared_folders_enforce_root_refusal_readonly_and_home_warning() {
        // Refuses host root in normalized forms.
        for bad in ["/", "///", "/.", "/tmp/.."] {
            assert!(
                add_shared_folder(
                    VIRT_MANAGER_XML,
                    &SharedFolder {
                        source_dir: bad.into(),
                        target_tag: "rootshare".into(),
                        driver: "virtiofs".into(),
                        readonly: true,
                    },
                )
                .is_err(),
                "expected '{bad}' to be rejected"
            );
        }

        // Read-only emits <readonly/>, read-write omits it.
        let ro_xml = add_shared_folder(
            VIRT_MANAGER_XML,
            &SharedFolder {
                source_dir: "/home/alice/vm-share/dev".into(),
                target_tag: "ro_tag".into(),
                driver: "virtiofs".into(),
                readonly: true,
            },
        )
        .unwrap();
        assert!(ro_xml.contains("<readonly/>"));
        let ro_cfg = parse_vm_config("u", &ro_xml).unwrap();
        assert_eq!(ro_cfg.shared_folders.len(), 1);
        assert!(ro_cfg.shared_folders[0].readonly);

        let rw_xml = add_shared_folder(
            VIRT_MANAGER_XML,
            &SharedFolder {
                source_dir: "/home/alice/vm-share/dev".into(),
                target_tag: "rw_tag".into(),
                driver: "virtiofs".into(),
                readonly: false,
            },
        )
        .unwrap();
        let rw_cfg = parse_vm_config("u", &rw_xml).unwrap();
        assert_eq!(rw_cfg.shared_folders.len(), 1);
        assert!(!rw_cfg.shared_folders[0].readonly);

        // Home and ancestors of home are flagged; dedicated subdirectories are not.
        let home = std::path::Path::new("/home/alice");
        assert!(is_home_or_ancestor(
            std::path::Path::new("/home/alice"),
            home
        ));
        assert!(is_home_or_ancestor(
            std::path::Path::new("/home/alice/"),
            home
        ));
        assert!(is_home_or_ancestor(std::path::Path::new("/home"), home));
        assert!(!is_home_or_ancestor(
            std::path::Path::new("/home/alice/vm-share/dev"),
            home
        ));
    }

    #[test]
    fn surgical_clipboard_sharing_metadata_preserves_virt_manager_xml() {
        // Default is off when absent.
        let initial_cfg = parse_vm_config("u", VIRT_MANAGER_XML).unwrap();
        assert!(!initial_cfg.clipboard_sharing);

        // Adds <vmui:meta> inside existing virt-manager <metadata> without disturbing <libosinfo>.
        let enabled_xml = patch_clipboard_sharing(VIRT_MANAGER_XML, true).unwrap();
        validate_xml_syntax(&enabled_xml).expect("valid XML after enabling clipboard");
        assert!(
            enabled_xml.contains("<libosinfo:os id=\"http://archlinux.org/archlinux/rolling\"/>")
        );
        assert!(
            enabled_xml.contains("<!-- Custom user comment that MUST survive surgical edits -->")
        );
        assert!(
            parse_vm_config("u", &enabled_xml)
                .unwrap()
                .clipboard_sharing
        );

        // Toggling off updates in place.
        let disabled_xml = patch_clipboard_sharing(&enabled_xml, false).unwrap();
        validate_xml_syntax(&disabled_xml).expect("valid XML after disabling clipboard");
        assert!(
            !parse_vm_config("u", &disabled_xml)
                .unwrap()
                .clipboard_sharing
        );
        assert_eq!(disabled_xml.matches("clipboard-sharing").count(), 2); // open + close tag only

        // Domain without <metadata> at all gets a fresh <metadata> block.
        let bare = "<domain type='kvm'>\n  <name>bare</name>\n  <memory unit='MiB'>512</memory>\n  <vcpu>1</vcpu>\n  <os><type arch='x86_64'>hvm</type></os>\n  <devices/>\n</domain>\n";
        let bare_on = patch_clipboard_sharing(bare, true).unwrap();
        validate_xml_syntax(&bare_on).expect("valid bare XML with metadata");
        assert!(parse_vm_config("u", &bare_on).unwrap().clipboard_sharing);

        // Domain with existing <vmui:meta> (e.g. fallback notes) inserts cleanly inside it.
        let with_notes = "<domain type='kvm'>\n  <name>noted</name>\n  <metadata>\n    <vmui:meta xmlns:vmui='https://zaziki.dev/xmlns/vmui/1'>\n      <vmui:fallback-note>test note</vmui:fallback-note>\n    </vmui:meta>\n  </metadata>\n  <memory unit='MiB'>512</memory>\n  <vcpu>1</vcpu>\n  <os><type arch='x86_64'>hvm</type></os>\n  <devices/>\n</domain>\n";
        let noted_on = patch_clipboard_sharing(with_notes, true).unwrap();
        validate_xml_syntax(&noted_on).expect("valid XML with existing vmui:meta");
        assert!(noted_on.contains("<vmui:fallback-note>test note</vmui:fallback-note>"));
        assert!(parse_vm_config("u", &noted_on).unwrap().clipboard_sharing);
    }

    #[test]
    fn surgical_graphics_3d_toggle_preserves_pci_and_comments() {
        let base = r#"<domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>
  <!-- keep me -->
  <name>test-gpu</name>
  <memory unit='MiB'>4096</memory>
  <vcpu>4</vcpu>
  <os><type arch='x86_64' machine='q35'>hvm</type></os>
  <devices>
    <graphics type='dbus' p2p='yes'>
      <gl enable='yes' rendernode='/dev/dri/renderD128'/>
    </graphics>
    <video>
      <model type='virtio' device='virtio-vga-gl' heads='1' primary='yes' blob='on'>
        <acceleration accel3d='yes'/>
      </model>
      <address type='pci' domain='0x0000' bus='0x00' slot='0x01' function='0x0'/>
    </video>
  </devices>
  <qemu:override>
    <qemu:device alias='video0'>
      <qemu:frontend>
        <qemu:property name='venus' type='bool' value='true'/>
        <qemu:property name='hostmem' type='unsigned' value='2147483648'/>
      </qemu:frontend>
    </qemu:device>
  </qemu:override>
</domain>
"#;
        let off = patch_graphics_3d_gl(base, false, None).unwrap();
        validate_xml_syntax(&off).expect("valid XML after turning 3D off");
        assert!(off.contains("<!-- keep me -->"));
        assert!(off.contains(
            "<address type='pci' domain='0x0000' bus='0x00' slot='0x01' function='0x0'/>"
        ));
        assert!(!off.contains("<gl "));
        assert!(!off.contains("blob='on'"));
        assert!(!off.contains("virtio-vga-gl"));
        assert!(!off.contains("accel3d='yes'"));
        assert!(!off.contains("name='venus'"));
        assert!(!off.contains("<qemu:override>"));
        let cfg_off = parse_vm_config("u", &off).unwrap();
        assert!(cfg_off.has_dbus_graphics);
        assert!(!cfg_off.graphics_gl);
        assert!(!cfg_off.video_accel3d);

        // Verify standalone cleanup helper for existing 2D VMs with leftover Venus override.
        let broken_2d_with_venus = base
            .replace("<gl enable='yes' rendernode='/dev/dri/renderD128'/>", "")
            .replace("device='virtio-vga-gl' ", "")
            .replace(" blob='on'", "")
            .replace("<acceleration accel3d='yes'/>", "");
        let healed = strip_incompatible_venus_override(&broken_2d_with_venus)
            .unwrap()
            .expect("should heal leftover venus override on 2D VM");
        validate_xml_syntax(&healed).expect("valid healed XML");
        assert!(!healed.contains("name='venus'"));
        assert!(healed.contains("<!-- keep me -->"));

        let on = patch_graphics_3d_gl(&off, true, Some("/dev/dri/renderD129")).unwrap();
        validate_xml_syntax(&on).expect("valid XML after turning 3D back on");
        let cfg_on = parse_vm_config("u", &on).unwrap();
        assert!(cfg_on.graphics_gl);
        assert!(cfg_on.video_accel3d);
        assert_eq!(
            cfg_on.graphics_rendernode.as_deref(),
            Some("/dev/dri/renderD129")
        );
        assert!(on.contains("blob='on'"));
        assert!(on.contains("<!-- keep me -->"));
    }
}
