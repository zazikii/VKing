//! VM display widget crate (`vmui-display`).
//!
//! Full QEMU P2P D-Bus (DMABUF + SHM) and VNC fallback display widget is built in Milestone 3.

use gtk4::Label;

/// Placeholder display widget for Milestone 1 before the full display pipeline lands.
pub fn placeholder_widget(vm_name: &str) -> Label {
    Label::new(Some(&format!(
        "Display for '{vm_name}' will attach in Milestone 3."
    )))
}
