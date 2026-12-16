//! Read-only XML inspection helpers for extracting domain summaries and snapshots.

use std::path::PathBuf;

use crate::model::{GraphicsKind, SnapshotInfo};

#[derive(Debug, Default)]
pub struct ParsedDomainMeta {
    pub graphics: Vec<GraphicsKind>,
    pub disk_paths: Vec<PathBuf>,
    pub is_windows_hint: bool,
    pub has_3d_accel: bool,
    pub fallback_notes: Vec<String>,
    pub auto_install: Option<crate::auto_install::AutoInstallInfo>,
}

pub fn parse_domain_meta(xml: &str) -> ParsedDomainMeta {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return ParsedDomainMeta::default();
    };
    let root = doc.root_element();
    let mut meta = ParsedDomainMeta::default();

    // Detect Windows guest hints (Hyper-V features, libosinfo metadata, or name).
    if let Some(features) = root.children().find(|n| n.has_tag_name("features"))
        && features.children().any(|n| n.has_tag_name("hyperv"))
    {
        meta.is_windows_hint = true;
    }
    if let Some(metadata) = root.children().find(|n| n.has_tag_name("metadata")) {
        meta.auto_install = crate::auto_install::parse_auto_install_in(metadata);
        let lower = xml[metadata.range()].to_ascii_lowercase();
        if lower.contains("win11") || lower.contains("windows") {
            meta.is_windows_hint = true;
        }
        for node in metadata.descendants() {
            if node.tag_name().name() == "fallback-note"
                && let Some(text) = node.text()
            {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    meta.fallback_notes.push(trimmed.to_string());
                }
            }
        }
    }
    if let Some(name_node) = root.children().find(|n| n.has_tag_name("name"))
        && let Some(name) = name_node.text()
    {
        let lower = name.to_ascii_lowercase();
        if lower.contains("win11") || lower.contains("win10") || lower.contains("windows") {
            meta.is_windows_hint = true;
        }
    }

    if let Some(devices) = root.children().find(|n| n.has_tag_name("devices")) {
        let mut graphics_index: u32 = 0;

        for child in devices.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "graphics" => {
                    let gtype = child.attribute("type").unwrap_or("");
                    match gtype {
                        "dbus" => {
                            let p2p = child
                                .attribute("p2p")
                                .map(|v| v.eq_ignore_ascii_case("yes"))
                                .unwrap_or(false);
                            let address = child.attribute("address").map(str::to_string);
                            let gl = child
                                .children()
                                .find(|n| n.has_tag_name("gl"))
                                .and_then(|n| n.attribute("enable"))
                                .map(|v| v.eq_ignore_ascii_case("yes"))
                                .unwrap_or(false);
                            meta.graphics.push(GraphicsKind::Dbus {
                                p2p,
                                gl,
                                address,
                                graphics_index,
                            });
                        }
                        "vnc" => {
                            let port = child
                                .attribute("port")
                                .and_then(|v| v.parse::<i32>().ok())
                                .filter(|&p| p > 0)
                                .and_then(|p| u16::try_from(p).ok());
                            let mut listen = child.attribute("listen").map(str::to_string);
                            let mut socket = child.attribute("socket").map(str::to_string);
                            for l in child.children().filter(|n| n.has_tag_name("listen")) {
                                match l.attribute("type") {
                                    Some("address") => {
                                        if let Some(addr) = l.attribute("address") {
                                            listen = Some(addr.to_string());
                                        }
                                    }
                                    Some("socket") => {
                                        if let Some(sock) = l.attribute("socket") {
                                            socket = Some(sock.to_string());
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            meta.graphics.push(GraphicsKind::Vnc {
                                listen,
                                port,
                                socket,
                                graphics_index,
                            });
                        }
                        "spice" => {
                            meta.graphics.push(GraphicsKind::Spice { graphics_index });
                        }
                        _ => {}
                    }
                    graphics_index += 1;
                }
                "video" => {
                    if let Some(model) = child.children().find(|n| n.has_tag_name("model"))
                        && let Some(accel) =
                            model.children().find(|n| n.has_tag_name("acceleration"))
                        && accel
                            .attribute("accel3d")
                            .map(|v| v.eq_ignore_ascii_case("yes"))
                            .unwrap_or(false)
                    {
                        meta.has_3d_accel = true;
                    }
                }
                "disk" => {
                    let device = child.attribute("device").unwrap_or("disk");
                    if device == "disk"
                        && let Some(source) = child.children().find(|n| n.has_tag_name("source"))
                        && let Some(path) =
                            source.attribute("file").or_else(|| source.attribute("dev"))
                    {
                        meta.disk_paths.push(PathBuf::from(path));
                    }
                }
                _ => {}
            }
        }
    }

    // VMs VKing created already carry the same notice in their own notes.
    if meta.is_windows_hint
        && !meta.has_3d_accel
        && !meta
            .fallback_notes
            .iter()
            .any(|n| n.contains("3D acceleration"))
    {
        meta.fallback_notes.push(
            "Windows guest: 3D acceleration is disabled by default (virtio-gpu 3D lacks verified Windows drivers).".into(),
        );
    }

    meta
}

pub fn parse_snapshot_xml(xml: &str, name: String, is_current: bool) -> SnapshotInfo {
    let mut description = String::new();
    let mut state = String::from("unknown");
    let mut created_at: i64 = 0;

    if let Ok(doc) = roxmltree::Document::parse(xml) {
        let root = doc.root_element();
        if let Some(n) = root.children().find(|n| n.has_tag_name("description")) {
            description = n.text().unwrap_or("").trim().to_string();
        }
        if let Some(n) = root.children().find(|n| n.has_tag_name("state")) {
            state = n.text().unwrap_or("unknown").trim().to_string();
        }
        if let Some(n) = root.children().find(|n| n.has_tag_name("creationTime")) {
            created_at = n.text().unwrap_or("0").trim().parse().unwrap_or(0);
        }
    }

    SnapshotInfo {
        name,
        description,
        state,
        created_at,
        is_current,
    }
}

pub fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

/// Conservative pre-check that a QEMU D-Bus display `address` attribute refers to a single local
/// `unix:` transport (not `tcp:`, `unixexec:`, `autolaunch:`, `ibus:`, or a `;`-separated list).
/// The display crate performs the authoritative transport check when zbus parses the address.
pub fn is_unix_dbus_address(address: &str) -> bool {
    let trimmed = address.trim();
    trimmed.starts_with("unix:") && !trimmed.contains(';') && !trimmed.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_3d_note_is_not_repeated() {
        let xml = "<domain type='kvm'><name>win</name>\
            <metadata><vmui:meta xmlns:vmui='https://zaziki.dev/xmlns/vmui/1'>\
              <vmui:fallback-note>Windows 11 guest: 3D acceleration is disabled by default \
              (no verified Windows virtio-gpu 3D driver).</vmui:fallback-note>\
            </vmui:meta></metadata>\
            <features><hyperv mode='custom'><relaxed state='on'/></hyperv></features>\
            <devices><video><model type='virtio'/></video></devices></domain>";
        let meta = parse_domain_meta(xml);
        assert!(meta.is_windows_hint);
        let notes_3d = meta
            .fallback_notes
            .iter()
            .filter(|n| n.contains("3D acceleration"))
            .count();
        assert_eq!(notes_3d, 1, "{:?}", meta.fallback_notes);
    }

    #[test]
    fn dbus_display_address_precheck_accepts_only_single_unix_transport() {
        assert!(is_unix_dbus_address("unix:path=/run/user/1000/qemu/dbus"));
        assert!(is_unix_dbus_address("unix:abstract=/tmp/dbus-abc"));
        assert!(is_unix_dbus_address("  unix:dir=/run/user/1000  "));

        assert!(!is_unix_dbus_address(
            "unixexec:path=/bin/sh,argv1=-c,argv2=id"
        ));
        assert!(!is_unix_dbus_address("tcp:host=example.com,port=12345"));
        assert!(!is_unix_dbus_address("autolaunch:"));
        assert!(!is_unix_dbus_address("ibus:"));
        assert!(!is_unix_dbus_address(
            "unix:path=/tmp/a;unixexec:path=/bin/sh"
        ));
        assert!(!is_unix_dbus_address(
            "unix:path=/tmp/a\nunixexec:path=/bin/sh"
        ));
        assert!(!is_unix_dbus_address(""));
    }
}
