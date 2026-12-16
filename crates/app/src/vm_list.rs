//! Reusable Zaziki UI state pill and in-place VM list row widgets.
//!
//! Updating rows in place avoids rebuilding GTK widgets at 1 Hz, keeping UI-thread
//! work well under 1 ms and preserving keyboard selection and focus.

use std::collections::HashMap;

use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Image, Label, ListBox, ListBoxRow, Orientation};
use vmui_core::{VmState, VmStats, VmSummary, format_mib, format_rate};

/// Status pill showing an icon, word, and muted colour for a `VmState`.
pub struct StatusPill {
    pub container: GtkBox,
    icon: Image,
    label: Label,
    last_class: std::cell::Cell<&'static str>,
}

impl StatusPill {
    pub fn new(state: VmState) -> Self {
        let container = GtkBox::new(Orientation::Horizontal, 5);
        container.add_css_class("status-pill");
        container.add_css_class(state.css_class());
        container.set_valign(Align::Center);

        let icon = Image::from_icon_name(state.icon_name());
        icon.set_pixel_size(12);
        let label = Label::new(Some(state.label()));

        container.append(&icon);
        container.append(&label);

        Self {
            container,
            icon,
            label,
            last_class: std::cell::Cell::new(state.css_class()),
        }
    }

    pub fn update(&self, state: VmState) {
        let prev = self.last_class.get();
        let next = state.css_class();
        if prev != next {
            self.container.remove_css_class(prev);
            self.container.add_css_class(next);
            self.last_class.set(next);
        }
        self.icon.set_icon_name(Some(state.icon_name()));
        self.label.set_text(state.label());
    }
}

pub struct VmRowWidgets {
    pub row: ListBoxRow,
    name_label: Label,
    pill: StatusPill,
    metrics_label: Label,
}

impl VmRowWidgets {
    pub fn new(vm: &VmSummary, stats: Option<&VmStats>) -> Self {
        let inner = GtkBox::new(Orientation::Vertical, 5);
        inner.add_css_class("vm-row-inner");

        let top = GtkBox::new(Orientation::Horizontal, 8);
        let name_label = Label::new(Some(&vm.name));
        name_label.add_css_class("heading-md");
        name_label.set_halign(Align::Start);
        name_label.set_hexpand(true);
        name_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        let pill = StatusPill::new(vm.state);

        top.append(&name_label);
        top.append(&pill.container);

        let metrics_label = Label::new(Some(&format_row_metrics(vm, stats)));
        metrics_label.add_css_class("mono-sm");
        metrics_label.set_halign(Align::Start);
        metrics_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        inner.append(&top);
        inner.append(&metrics_label);

        let row = ListBoxRow::new();
        row.set_child(Some(&inner));
        row.set_widget_name(&vm.uuid);

        Self {
            row,
            name_label,
            pill,
            metrics_label,
        }
    }

    pub fn update(&self, vm: &VmSummary, stats: Option<&VmStats>) {
        self.name_label.set_text(&vm.name);
        self.pill.update(vm.state);
        self.update_metrics(vm, stats);
    }

    /// Refresh only the metrics line (stats ticks); `set_text` is a no-op when unchanged.
    pub fn update_metrics(&self, vm: &VmSummary, stats: Option<&VmStats>) {
        self.metrics_label.set_text(&format_row_metrics(vm, stats));
    }
}

/// Update the metrics line of every VM that has a row (rows hold only the filtered, visible VMs)
/// without touching the list structure, names or status pills.
pub fn sync_row_metrics(
    rows: &HashMap<String, VmRowWidgets>,
    vms: &[VmSummary],
    stats: &HashMap<String, VmStats>,
) {
    for vm in vms {
        if let Some(row) = rows.get(&vm.uuid) {
            row.update_metrics(vm, stats.get(&vm.uuid));
        }
    }
}

fn format_row_metrics(vm: &VmSummary, stats: Option<&VmStats>) -> String {
    if vm.state.is_running() {
        let st = stats.copied().unwrap_or_default();
        let disk_total = st.disk_read_bps.saturating_add(st.disk_write_bps);
        let net_total = st.net_rx_bps.saturating_add(st.net_tx_bps);
        format!(
            "CPU {:>4.1}%  ·  RAM {}/{}  ·  D {}  ·  N {}",
            st.cpu_percent,
            format_mib(st.ram_used_mib),
            format_mib(vm.memory_mib),
            format_rate(disk_total),
            format_rate(net_total),
        )
    } else {
        format!(
            "{} vCPU  ·  {} RAM{}",
            vm.vcpus,
            format_mib(vm.memory_mib),
            if vm.is_windows_hint {
                "  ·  Windows"
            } else {
                ""
            }
        )
    }
}

/// Synchronize the sidebar `ListBox` against the latest filtered VM slice in place.
/// Returns the row to select after any caller-held `RefCell` borrows are released.
pub fn sync_vm_list(
    list_box: &ListBox,
    rows: &mut HashMap<String, VmRowWidgets>,
    order: &mut Vec<String>,
    vms: &[VmSummary],
    stats: &HashMap<String, VmStats>,
    filter: &str,
) -> Option<ListBoxRow> {
    let filter_lc = filter.trim().to_ascii_lowercase();
    let visible: Vec<&VmSummary> = vms
        .iter()
        .filter(|vm| filter_lc.is_empty() || vm.name.to_ascii_lowercase().contains(&filter_lc))
        .collect();

    let next_order: Vec<String> = visible.iter().map(|v| v.uuid.clone()).collect();

    if *order == next_order {
        // Fast path: update existing widgets in place without touching GTK hierarchy.
        for vm in visible {
            if let Some(w) = rows.get(&vm.uuid) {
                w.update(vm, stats.get(&vm.uuid));
            }
        }
        return None;
    }

    // Preserve currently selected UUID across list membership changes.
    let selected_uuid = list_box.selected_row().map(|r| r.widget_name().to_string());

    while let Some(child) = list_box.first_child() {
        list_box.remove(&child);
    }
    rows.clear();

    let mut row_to_select = None;
    for vm in visible {
        let w = VmRowWidgets::new(vm, stats.get(&vm.uuid));
        list_box.append(&w.row);
        if selected_uuid.as_deref() == Some(vm.uuid.as_str()) {
            row_to_select = Some(w.row.clone());
        }
        rows.insert(vm.uuid.clone(), w);
    }

    if row_to_select.is_none()
        && let Some(first_uuid) = next_order.first()
        && let Some(first) = rows.get(first_uuid)
    {
        row_to_select = Some(first.row.clone());
    }

    *order = next_order;
    row_to_select
}
