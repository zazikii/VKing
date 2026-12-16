//! 4-step Create VM wizard with host capability probing, Linux & Windows 11 defaults,
//! experimental Vulkan Venus opt-in, and btrfs CoW trade-off notice.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CheckButton, DropDown, Entry, EventControllerKey, FileDialog,
    Label, Orientation, SpinButton, Stack, StackTransitionType, StringList, Switch, Window, gdk,
    glib,
};
use vmui_core::capabilities::probe_host_capabilities;
use vmui_core::settings::AppSettings;
use vmui_core::storage::{GIB, StorageReport, format_gib, shell_quote};
use vmui_core::vm_builder::build_new_vm_xml;
use vmui_core::win_unattend::WindowsEdition;
use vmui_core::{APP_NAME, Backend, CreateVmSpec, GuestOs, HostCapabilities};

use crate::theme::bind_reduced_motion;

pub fn open_create_vm_wizard(
    parent: &impl IsA<Window>,
    backend: Arc<dyn Backend>,
    defaults: &AppSettings,
    on_created: impl Fn(String, Option<String>, Option<String>) + 'static,
) {
    let dialog = Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(format!("{APP_NAME} — Create Virtual Machine"))
        .default_width(620)
        .default_height(520)
        .build();
    dialog.add_css_class("zaziki-root");
    bind_reduced_motion(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(18);
    root.set_margin_end(18);

    // Header + step indicator
    let hdr = GtkBox::new(Orientation::Horizontal, 8);
    let title_lbl = Label::new(Some("Create Virtual Machine"));
    title_lbl.add_css_class("heading-xl");
    title_lbl.set_hexpand(true);
    title_lbl.set_halign(Align::Start);

    let step_lbl = Label::new(Some("Step 1 of 4 — Media & OS"));
    step_lbl.add_css_class("mono-sm");
    hdr.append(&title_lbl);
    hdr.append(&step_lbl);
    root.append(&hdr);

    let err_lbl = Label::new(None);
    err_lbl.add_css_class("error-banner");
    err_lbl.set_halign(Align::Fill);
    err_lbl.set_xalign(0.0);
    err_lbl.set_wrap(true);
    err_lbl.set_selectable(true);
    err_lbl.set_visible(false);
    root.append(&err_lbl);

    let stack = Stack::new();
    stack.set_transition_type(StackTransitionType::SlideLeftRight);
    stack.set_transition_duration(120);
    stack.set_vexpand(true);

    // Probe host capabilities off the UI thread while displaying step 1 immediately.
    let caps_state: Rc<RefCell<Option<HostCapabilities>>> = Rc::new(RefCell::new(None));
    let (caps_tx, caps_rx) = async_channel::bounded(1);
    {
        let backend_bg = Arc::clone(&backend);
        std::thread::spawn(move || {
            let caps = probe_host_capabilities(Some(backend_bg.as_ref()));
            let _ = caps_tx.send_blocking(caps);
        });
    }

    // =========================================================================
    // Step 1: Media & OS
    // =========================================================================
    let step1 = GtkBox::new(Orientation::Vertical, 12);
    step1.add_css_class("zaziki-card");

    let iso_lbl = Label::new(Some("Installer ISO image"));
    iso_lbl.add_css_class("heading-md");
    iso_lbl.set_halign(Align::Start);
    step1.append(&iso_lbl);

    let iso_row = GtkBox::new(Orientation::Horizontal, 8);
    let iso_entry = Entry::builder()
        .placeholder_text("/path/to/linux-or-windows.iso")
        .hexpand(true)
        .build();
    let iso_browse = Button::with_label("Browse...");
    iso_row.append(&iso_entry);
    iso_row.append(&iso_browse);
    step1.append(&iso_row);

    let os_lbl = Label::new(Some("Guest operating system"));
    os_lbl.add_css_class("heading-md");
    os_lbl.set_halign(Align::Start);
    os_lbl.set_margin_top(6);
    step1.append(&os_lbl);

    let os_dd = DropDown::new(
        Some(StringList::new(&["Linux", "Windows 11"])),
        gtk4::Expression::NONE,
    );
    os_dd.set_halign(Align::Start);
    step1.append(&os_dd);

    // Windows 11 virtio-win prompt + explicit no-3D notice
    let win_box = GtkBox::new(Orientation::Vertical, 8);
    win_box.set_visible(false);

    let win_note = Label::new(Some(
        "Windows 11 defaults: Q35, UEFI + Secure Boot, TPM 2.0 (swtpm), Hyper-V enlightenments.\n\
         Note: 3D acceleration is disabled by default for Windows guests (no verified virtio-gpu 3D driver).",
    ));
    win_note.add_css_class("warn-banner");
    win_note.set_wrap(true);
    win_note.set_xalign(0.0);
    win_box.append(&win_note);

    // Automatic install: local account asked in a popup on first start, everything else unattended.
    let auto_row = GtkBox::new(Orientation::Horizontal, 10);
    let auto_txt = GtkBox::new(Orientation::Vertical, 2);
    auto_txt.set_hexpand(true);
    let auto_title = Label::new(Some("Install Windows automatically"));
    auto_title.add_css_class("heading-md");
    auto_title.set_halign(Align::Start);
    let auto_desc = Label::new(Some(
        "VKing asks for a username and password the first time you start the VM. \
         Everything else installs on its own.",
    ));
    auto_desc.add_css_class("text-secondary");
    auto_desc.set_halign(Align::Start);
    auto_desc.set_wrap(true);
    auto_desc.set_xalign(0.0);
    auto_txt.append(&auto_title);
    auto_txt.append(&auto_desc);
    let auto_switch = Switch::new();
    auto_switch.set_valign(Align::Center);
    auto_switch.set_active(true);
    auto_row.append(&auto_txt);
    auto_row.append(&auto_switch);
    win_box.append(&auto_row);

    let edition_row = GtkBox::new(Orientation::Horizontal, 10);
    let edition_lbl = Label::new(Some("Windows edition"));
    edition_lbl.add_css_class("text-secondary");
    let edition_labels: Vec<&str> = WindowsEdition::ALL.iter().map(|e| e.label()).collect();
    let edition_dd = DropDown::new(
        Some(StringList::new(&edition_labels)),
        gtk4::Expression::NONE,
    );
    edition_dd.set_selected(
        WindowsEdition::ALL
            .iter()
            .position(|e| *e == WindowsEdition::Pro)
            .unwrap_or(0) as u32,
    );
    edition_row.append(&edition_lbl);
    edition_row.append(&edition_dd);
    win_box.append(&edition_row);

    let vwin_lbl = Label::new(Some(
        "virtio-win driver ISO (recommended for VirtIO disk & network during Windows setup):",
    ));
    vwin_lbl.add_css_class("text-secondary");
    vwin_lbl.set_halign(Align::Start);
    win_box.append(&vwin_lbl);

    let vwin_row = GtkBox::new(Orientation::Horizontal, 8);
    let vwin_entry = Entry::builder()
        .placeholder_text("Optional: /path/to/virtio-win.iso")
        .hexpand(true)
        .build();
    let vwin_browse = Button::with_label("Browse...");
    vwin_row.append(&vwin_entry);
    vwin_row.append(&vwin_browse);
    win_box.append(&vwin_row);

    let no_virtio_warn = Label::new(Some(
        "Without a virtio-win ISO the disk uses SATA and the network card uses Intel e1000e. \
         Both work, but are slower than VirtIO.",
    ));
    no_virtio_warn.add_css_class("warn-banner");
    no_virtio_warn.set_wrap(true);
    no_virtio_warn.set_xalign(0.0);
    win_box.append(&no_virtio_warn);
    step1.append(&win_box);

    // The SATA/e1000e warning only applies to automatic installs without virtio-win.
    let update_auto_ui: Rc<dyn Fn()> = {
        let switch_w = auto_switch.downgrade();
        let edition_w = edition_dd.downgrade();
        let vwin_w = vwin_entry.downgrade();
        let warn_w = no_virtio_warn.downgrade();
        Rc::new(move || {
            let auto_on = switch_w.upgrade().is_some_and(|s| s.is_active());
            let no_virtio = vwin_w.upgrade().is_none_or(|e| e.text().trim().is_empty());
            if let Some(dd) = edition_w.upgrade() {
                dd.set_sensitive(auto_on);
            }
            if let Some(w) = warn_w.upgrade() {
                w.set_visible(auto_on && no_virtio);
            }
        })
    };
    update_auto_ui();
    {
        let upd = Rc::clone(&update_auto_ui);
        auto_switch.connect_active_notify(move |_| upd());
    }
    {
        let upd = Rc::clone(&update_auto_ui);
        vwin_entry.connect_changed(move |_| upd());
    }

    stack.add_named(&step1, Some("step1"));

    // =========================================================================
    // Step 2: Resources & Storage (plus btrfs CoW trade-off check)
    // =========================================================================
    let step2 = GtkBox::new(Orientation::Vertical, 12);
    step2.add_css_class("zaziki-card");

    let name_lbl = Label::new(Some("VM name"));
    name_lbl.add_css_class("heading-md");
    name_lbl.set_halign(Align::Start);
    let name_entry = Entry::builder().placeholder_text("cachyos-vm").build();
    step2.append(&name_lbl);
    step2.append(&name_entry);

    let res_grid = GtkBox::new(Orientation::Horizontal, 16);
    let (vcpu_box, vcpu_spin) = labeled_spin(
        "vCPUs",
        1.0,
        64.0,
        1.0,
        f64::from(defaults.default_vcpus.clamp(1, 64)),
    );
    let (ram_box, ram_spin) = labeled_spin(
        "RAM (MiB)",
        1024.0,
        262_144.0,
        1024.0,
        defaults.default_memory_mib.clamp(1024, 262_144) as f64,
    );
    let (disk_box, disk_spin) = labeled_spin("Disk (GiB)", 10.0, 4096.0, 5.0, 40.0);
    res_grid.append(&vcpu_box);
    res_grid.append(&ram_box);
    res_grid.append(&disk_box);
    step2.append(&res_grid);

    let folder_lbl = Label::new(Some("Disk folder"));
    folder_lbl.add_css_class("heading-md");
    folder_lbl.set_halign(Align::Start);
    folder_lbl.set_margin_top(6);
    step2.append(&folder_lbl);
    let folder_row = GtkBox::new(Orientation::Horizontal, 8);
    let folder_entry = Entry::builder()
        .text(defaults.default_storage_dir.to_string_lossy().as_ref())
        .hexpand(true)
        .build();
    let folder_browse = Button::with_label("Browse...");
    folder_row.append(&folder_entry);
    folder_row.append(&folder_browse);
    step2.append(&folder_row);
    let folder_hint = Label::new(Some(
        "New disks go here, in a libvirt storage pool. Set the default in Settings.",
    ));
    folder_hint.add_css_class("text-secondary");
    folder_hint.set_halign(Align::Start);
    folder_hint.set_wrap(true);
    folder_hint.set_xalign(0.0);
    step2.append(&folder_hint);

    // Result of the step 2 folder check, shown on the review page.
    let storage_report: Rc<RefCell<Option<StorageReport>>> = Rc::new(RefCell::new(None));

    stack.add_named(&step2, Some("step2"));

    // =========================================================================
    // Step 3: Graphics, GPU Render Node & Experimental Venus
    // =========================================================================
    let step3 = GtkBox::new(Orientation::Vertical, 12);
    step3.add_css_class("zaziki-card");

    let caps_summary = Label::new(Some("Probing host QEMU/libvirt capabilities..."));
    caps_summary.add_css_class("mono-sm");
    caps_summary.set_halign(Align::Start);
    caps_summary.set_wrap(true);
    step3.append(&caps_summary);

    let gpu_driver_warn = Label::new(None);
    gpu_driver_warn.add_css_class("warn-banner");
    gpu_driver_warn.set_halign(Align::Fill);
    gpu_driver_warn.set_xalign(0.0);
    gpu_driver_warn.set_wrap(true);
    gpu_driver_warn.set_visible(false);
    step3.append(&gpu_driver_warn);

    let gl_row = GtkBox::new(Orientation::Horizontal, 10);
    let gl_txt = GtkBox::new(Orientation::Vertical, 2);
    gl_txt.set_hexpand(true);
    let gl_title = Label::new(Some("3D Acceleration (VirGL / DMABUF)"));
    gl_title.add_css_class("heading-md");
    gl_title.set_halign(Align::Start);
    let gl_desc = Label::new(Some(
        "Zero-copy GPU frames on AMD/Intel Mesa. Off uses 2D D-Bus shared-memory display.",
    ));
    gl_desc.add_css_class("text-secondary");
    gl_desc.set_halign(Align::Start);
    gl_desc.set_wrap(true);
    gl_txt.append(&gl_title);
    gl_txt.append(&gl_desc);

    let accel3d_switch = Switch::new();
    accel3d_switch.set_valign(Align::Center);
    accel3d_switch.set_active(true);
    gl_row.append(&gl_txt);
    gl_row.append(&accel3d_switch);
    step3.append(&gl_row);

    let gpu_lbl = Label::new(Some("Host GPU render node (for GL / DMABUF)"));
    gpu_lbl.add_css_class("heading-md");
    gpu_lbl.set_halign(Align::Start);
    let gpu_model = StringList::new(&["Auto (prefer Mesa GPU)"]);
    let gpu_dd = DropDown::new(Some(gpu_model.clone()), gtk4::Expression::NONE);
    gpu_dd.set_halign(Align::Start);
    let gpu_paths: Rc<RefCell<Vec<Option<String>>>> = Rc::new(RefCell::new(vec![None]));
    step3.append(&gpu_lbl);
    step3.append(&gpu_dd);

    let venus_row = GtkBox::new(Orientation::Horizontal, 10);
    venus_row.add_css_class("info-banner");
    let venus_txt = GtkBox::new(Orientation::Vertical, 2);
    venus_txt.set_hexpand(true);
    let venus_title = Label::new(Some("Vulkan in guest (Venus) — Experimental"));
    venus_title.add_css_class("heading-md");
    venus_title.set_halign(Align::Start);
    let venus_desc = Label::new(Some(
        "Linux guests only. Sets `venus` and `hostmem` through <qemu:override>.",
    ));
    venus_desc.add_css_class("text-secondary");
    venus_desc.set_halign(Align::Start);
    venus_txt.append(&venus_title);
    venus_txt.append(&venus_desc);

    let venus_switch = Switch::new();
    venus_switch.set_valign(Align::Center);
    venus_row.append(&venus_txt);
    venus_row.append(&venus_switch);
    step3.append(&venus_row);

    stack.add_named(&step3, Some("step3"));

    // =========================================================================
    // Step 4: Review & Start
    // =========================================================================
    let step4 = GtkBox::new(Orientation::Vertical, 12);
    step4.add_css_class("zaziki-card");

    let review_lbl = Label::new(None);
    review_lbl.add_css_class("mono-sm");
    review_lbl.set_halign(Align::Start);
    review_lbl.set_wrap(true);
    review_lbl.set_xalign(0.0);
    step4.append(&review_lbl);

    let btrfs_box = GtkBox::new(Orientation::Vertical, 6);
    btrfs_box.add_css_class("warn-banner");
    btrfs_box.set_visible(false);
    let btrfs_lbl = Label::new(None);
    btrfs_lbl.set_wrap(true);
    btrfs_lbl.set_xalign(0.0);
    let btrfs_cmd = Label::new(None);
    btrfs_cmd.add_css_class("code-box");
    btrfs_cmd.set_selectable(true);
    btrfs_cmd.set_halign(Align::Start);
    btrfs_box.append(&btrfs_lbl);
    btrfs_box.append(&btrfs_cmd);
    step4.append(&btrfs_box);

    let fallback_lbl = Label::new(None);
    fallback_lbl.add_css_class("warn-banner");
    fallback_lbl.set_wrap(true);
    fallback_lbl.set_xalign(0.0);
    fallback_lbl.set_visible(false);
    step4.append(&fallback_lbl);

    let start_check = CheckButton::with_label("Start VM immediately after creation");
    start_check.set_active(true);
    step4.append(&start_check);

    stack.add_named(&step4, Some("step4"));
    root.append(&stack);

    // Footer navigation buttons
    let footer = GtkBox::new(Orientation::Horizontal, 8);
    let cancel_btn = Button::with_label("Cancel");
    let spacer = GtkBox::new(Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let back_btn = Button::with_label("Back");
    back_btn.set_sensitive(false);
    let next_btn = Button::with_label("Next");
    next_btn.add_css_class("primary-action");

    footer.append(&cancel_btn);
    footer.append(&spacer);
    footer.append(&back_btn);
    footer.append(&next_btn);
    root.append(&footer);

    // Wire ISO browse dialogs
    {
        let dlg_w = dialog.downgrade();
        let entry_w = iso_entry.downgrade();
        let name_w = name_entry.downgrade();
        iso_browse.connect_clicked(move |_| {
            let Some(d) = dlg_w.upgrade() else { return };
            let fd = FileDialog::builder().title("Select Installer ISO").build();
            let entry_w = entry_w.clone();
            let name_w = name_w.clone();
            fd.open(Some(&d), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    if let Some(e) = entry_w.upgrade() {
                        e.set_text(&path.to_string_lossy());
                    }
                    if let Some(ne) = name_w.upgrade()
                        && ne.text().trim().is_empty()
                        && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                    {
                        let clean: String = stem
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                    c
                                } else {
                                    '-'
                                }
                            })
                            .take(32)
                            .collect();
                        ne.set_text(&clean);
                    }
                }
            });
        });
    }
    {
        let dlg_w = dialog.downgrade();
        let entry_w = vwin_entry.downgrade();
        vwin_browse.connect_clicked(move |_| {
            let Some(d) = dlg_w.upgrade() else { return };
            let fd = FileDialog::builder()
                .title("Select virtio-win Driver ISO")
                .build();
            let entry_w = entry_w.clone();
            fd.open(Some(&d), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                    && let Some(e) = entry_w.upgrade()
                {
                    e.set_text(&path.to_string_lossy());
                }
            });
        });
    }

    {
        let dlg_w = dialog.downgrade();
        let entry_w = folder_entry.downgrade();
        folder_browse.connect_clicked(move |_| {
            let Some(d) = dlg_w.upgrade() else { return };
            let fd = FileDialog::builder().title("Select VM Disk Folder").build();
            let entry_w = entry_w.clone();
            fd.select_folder(Some(&d), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                    && let Some(e) = entry_w.upgrade()
                {
                    e.set_text(&path.to_string_lossy());
                }
            });
        });
    }

    // OS selection updates Windows 11 defaults, 3D switch & Venus switch
    {
        let win_box_w = win_box.downgrade();
        let ram_w = ram_spin.downgrade();
        let disk_w = disk_spin.downgrade();
        let accel3d_w = accel3d_switch.downgrade();
        let gpu_dd_w = gpu_dd.downgrade();
        let venus_w = venus_switch.downgrade();
        let caps_st = Rc::clone(&caps_state);
        os_dd.connect_selected_notify(move |dd| {
            let is_win = dd.selected() == 1;
            let host_supports_3d = caps_st
                .borrow()
                .as_ref()
                .map(|c| c.virtio_gpu_3d && c.virtio_gpu_blob)
                .unwrap_or(true);
            if let Some(wb) = win_box_w.upgrade() {
                wb.set_visible(is_win);
            }
            if let Some(r) = ram_w.upgrade() {
                r.set_value(if is_win { 8192.0 } else { 4096.0 });
            }
            if let Some(d) = disk_w.upgrade() {
                d.set_value(if is_win { 64.0 } else { 40.0 });
            }
            if let Some(a3) = accel3d_w.upgrade() {
                if is_win {
                    a3.set_active(false);
                    a3.set_sensitive(false);
                } else {
                    a3.set_sensitive(true);
                    a3.set_active(host_supports_3d);
                }
            }
            if let Some(gd) = gpu_dd_w.upgrade() {
                gd.set_sensitive(!is_win && host_supports_3d);
            }
            if let Some(vs) = venus_w.upgrade() {
                if is_win || !host_supports_3d {
                    vs.set_active(false);
                }
                vs.set_sensitive(!is_win && host_supports_3d);
            }
        });
    }

    // 3D acceleration switch gates render node dropdown & Venus switch
    {
        let gpu_dd_w = gpu_dd.downgrade();
        let venus_w = venus_switch.downgrade();
        let os_dd_w = os_dd.downgrade();
        accel3d_switch.connect_active_notify(move |sw| {
            let on = sw.is_active();
            let is_linux = os_dd_w.upgrade().is_none_or(|dd| dd.selected() == 0);
            if let Some(gd) = gpu_dd_w.upgrade() {
                gd.set_sensitive(on && is_linux);
            }
            if let Some(vs) = venus_w.upgrade() {
                if !on {
                    vs.set_active(false);
                }
                vs.set_sensitive(on && is_linux);
            }
        });
    }

    // Receive probed host capabilities asynchronously
    {
        let caps_st = Rc::clone(&caps_state);
        let caps_lbl_w = caps_summary.downgrade();
        let gpu_warn_w = gpu_driver_warn.downgrade();
        let accel3d_w = accel3d_switch.downgrade();
        let gpu_dd_w = gpu_dd.downgrade();
        let venus_w = venus_switch.downgrade();
        let os_dd_w = os_dd.downgrade();
        let vcpu_w = vcpu_spin.downgrade();
        let gpu_paths_rc = Rc::clone(&gpu_paths);
        glib::spawn_future_local(async move {
            let Ok(caps) = caps_rx.recv().await else {
                return;
            };
            if let Some(v) = vcpu_w.upgrade() {
                let default_v = caps.host_cpus.clamp(1, 4);
                v.set_range(1.0, f64::from(caps.host_cpus.max(1)));
                v.set_value(f64::from(default_v));
            }
            for node in &caps.render_nodes {
                gpu_model.append(&format!(
                    "{} — {} ({})",
                    node.path.display(),
                    node.vendor_name,
                    node.driver_name
                ));
                gpu_paths_rc
                    .borrow_mut()
                    .push(Some(node.path.to_string_lossy().to_string()));
            }
            let is_linux = os_dd_w.upgrade().is_none_or(|dd| dd.selected() == 0);
            let can_3d = caps.virtio_gpu_3d && caps.virtio_gpu_blob;
            if is_linux {
                if let Some(a3) = accel3d_w.upgrade() {
                    a3.set_active(can_3d);
                }
                if let Some(gd) = gpu_dd_w.upgrade() {
                    gd.set_sensitive(can_3d);
                }
                if let Some(vs) = venus_w.upgrade() {
                    if !can_3d {
                        vs.set_active(false);
                    }
                    vs.set_sensitive(can_3d);
                }
            }
            if let Some(gw) = gpu_warn_w.upgrade() {
                if caps.has_nvidia_proprietary_only() {
                    gw.set_text(
                        "Proprietary NVIDIA driver ('nvidia') detected: QEMU VirGL/EGL \
                         render-node init fails with EGL_NOT_INITIALIZED. 3D Acceleration \
                         has been defaulted to Off so new VMs run reliably via 2D D-Bus \
                         shared-memory display.",
                    );
                    gw.set_visible(true);
                } else {
                    gw.set_visible(false);
                }
            }
            if let Some(lbl) = caps_lbl_w.upgrade() {
                lbl.set_text(&format!(
                    "Host probe: KVM={}  UEFI={}  SecureBoot={}  io_uring={}  VirtIO-3D/blob={}  swtpm={}  virtiofsd={}",
                    yn(caps.kvm_available),
                    yn(caps.uefi_available),
                    yn(caps.secure_boot_available),
                    yn(caps.io_uring_supported),
                    yn(caps.virtio_gpu_3d && caps.virtio_gpu_blob),
                    yn(caps.swtpm_available),
                    yn(caps.virtiofsd_available),
                ));
            }
            *caps_st.borrow_mut() = Some(caps);
        });
    }

    // Helper to collect current form into CreateVmSpec
    let build_spec = {
        let iso_entry = iso_entry.clone();
        let vwin_entry = vwin_entry.clone();
        let os_dd = os_dd.clone();
        let name_entry = name_entry.clone();
        let vcpu_spin = vcpu_spin.clone();
        let ram_spin = ram_spin.clone();
        let disk_spin = disk_spin.clone();
        let accel3d_switch = accel3d_switch.clone();
        let venus_switch = venus_switch.clone();
        let gpu_dd = gpu_dd.clone();
        let gpu_paths = Rc::clone(&gpu_paths);
        let start_check = start_check.clone();
        let folder_entry = folder_entry.clone();
        let auto_switch = auto_switch.clone();
        let edition_dd = edition_dd.clone();

        Rc::new(move || -> CreateVmSpec {
            let os = if os_dd.selected() == 1 {
                GuestOs::Windows11
            } else {
                GuestOs::Linux
            };
            let vwin_text = vwin_entry.text().trim().to_string();
            let rendernode = gpu_paths
                .borrow()
                .get(gpu_dd.selected() as usize)
                .cloned()
                .flatten();
            let storage_dir = PathBuf::from(folder_entry.text().trim());
            let enable_3d = os == GuestOs::Linux && accel3d_switch.is_active();
            CreateVmSpec {
                name: name_entry.text().trim().to_string(),
                os,
                iso_path: PathBuf::from(iso_entry.text().trim()),
                virtio_win_iso: (!vwin_text.is_empty()).then(|| PathBuf::from(vwin_text)),
                vcpus: vcpu_spin.value_as_int().max(1) as u32,
                memory_mib: ram_spin.value_as_int().max(512) as u64,
                disk_size_gib: disk_spin.value_as_int().max(10) as u64,
                storage_dir,
                enable_3d_accel: enable_3d,
                enable_venus_experimental: enable_3d && venus_switch.is_active(),
                rendernode,
                start_immediately: start_check.is_active(),
                auto_install: (os == GuestOs::Windows11 && auto_switch.is_active()).then(|| {
                    WindowsEdition::ALL
                        .get(edition_dd.selected() as usize)
                        .copied()
                        .unwrap_or(WindowsEdition::Pro)
                }),
            }
        })
    };

    let current_step = Rc::new(Cell::new(1u8));
    let update_step_ui: Rc<dyn Fn(u8)> = {
        let cur = Rc::clone(&current_step);
        let stack_w = stack.downgrade();
        let step_lbl_w = step_lbl.downgrade();
        let back_w = back_btn.downgrade();
        let next_w = next_btn.downgrade();
        let review_w = review_lbl.downgrade();
        let fb_w = fallback_lbl.downgrade();
        let err_w = err_lbl.downgrade();
        let build_spec = Rc::clone(&build_spec);
        let caps_st = Rc::clone(&caps_state);
        let report_st = Rc::clone(&storage_report);
        let btrfs_box_w = btrfs_box.downgrade();
        let btrfs_lbl_w = btrfs_lbl.downgrade();
        let btrfs_cmd_w = btrfs_cmd.downgrade();

        Rc::new(move |step: u8| {
            cur.set(step);
            if let Some(e) = err_w.upgrade() {
                e.set_visible(false);
            }
            if let Some(s) = stack_w.upgrade() {
                s.set_visible_child_name(&format!("step{step}"));
            }
            if let Some(lbl) = step_lbl_w.upgrade() {
                let title = match step {
                    1 => "Step 1 of 4 — Media & OS",
                    2 => "Step 2 of 4 — Resources & Storage",
                    3 => "Step 3 of 4 — Graphics & Acceleration",
                    _ => "Step 4 of 4 — Review & Start",
                };
                lbl.set_text(title);
            }
            if let Some(b) = back_w.upgrade() {
                b.set_sensitive(step > 1);
            }
            if let Some(n) = next_w.upgrade() {
                n.set_label(if step == 4 { "Create VM" } else { "Next" });
            }
            if step == 4 {
                let spec = build_spec();
                let caps = caps_st
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| probe_host_capabilities(None));
                let preview_disk = spec.storage_dir.join(format!("{}.qcow2", spec.name));
                let report = report_st.borrow().clone();
                let free_text = match report.as_ref().and_then(|r| r.free_bytes) {
                    Some(free) => format!("{} free", format_gib(free)),
                    None => "free space unknown".to_string(),
                };
                let folder = spec.storage_dir.display().to_string();
                if let Some(bb) = btrfs_box_w.upgrade() {
                    bb.set_visible(report.as_ref().is_some_and(|r| r.btrfs_cow_enabled));
                }
                if let Some(l) = btrfs_lbl_w.upgrade() {
                    l.set_text(&format!(
                        "{folder} is on btrfs with copy-on-write enabled.\n\
                         Trade-off: Disabling CoW makes VM disks much faster and prevents \
                         fragmentation, but btrfs will not verify data checksums for new images \
                         stored there.\n\
                         Run this command if you want to disable CoW before creating images:"
                    ));
                }
                if let Some(l) = btrfs_cmd_w.upgrade() {
                    l.set_text(&format!("sudo chattr +C {}", shell_quote(&folder)));
                }
                let generated = build_new_vm_xml(&spec, &preview_disk, &caps);
                let display_summary = if generated.xml.contains("<gl enable='yes'") {
                    "D-Bus P2P + GL/3D (DMABUF)"
                } else if generated.xml.contains("<graphics type='dbus'") {
                    "D-Bus P2P (2D shared memory)"
                } else {
                    "Local VNC"
                };
                if let Some(r) = review_w.upgrade() {
                    r.set_text(&format!(
                        "Name:     {}\n\
                         OS:       {}\n\
                         ISO:      {}\n\
                         CPU/RAM:  {} vCPU (host-passthrough), {} MiB (memfd shared)\n\
                         Disk:     {} GiB qcow2 (virtio + dedicated iothread, cache=none, discard=unmap)\n\
                         Folder:   {} ({})\n\
                         Network:  default (virtio, {} queue(s))\n\
                         Display:  {}\n\
                         Venus:    {}\n\
                         Install:  {}",
                        spec.name,
                        spec.os.label(),
                        spec.iso_path.display(),
                        spec.vcpus,
                        spec.memory_mib,
                        spec.disk_size_gib,
                        folder,
                        free_text,
                        spec.vcpus.clamp(1, 8),
                        display_summary,
                        if spec.enable_venus_experimental {
                            "Enabled (experimental <qemu:override>)"
                        } else {
                            "Off"
                        },
                        match spec.auto_install {
                            Some(edition) => format!(
                                "Automatic — Windows 11 {}, local account (asked on first start)",
                                edition.label()
                            ),
                            None => "Manual".to_string(),
                        }
                    ));
                }
                if let Some(fb) = fb_w.upgrade() {
                    if generated.fallback_notes.is_empty() {
                        fb.set_visible(false);
                    } else {
                        fb.set_text(&generated.fallback_notes.join("\n"));
                        fb.set_visible(true);
                    }
                }
            }
        })
    };

    // Cancel / Back / Next handlers
    {
        let dlg_w = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_w.upgrade() {
                d.close();
            }
        });
    }
    {
        let cur = Rc::clone(&current_step);
        let upd = Rc::clone(&update_step_ui);
        back_btn.connect_clicked(move |_| {
            let s = cur.get();
            if s > 1 {
                upd(s - 1);
            }
        });
    }
    {
        let cur = Rc::clone(&current_step);
        let upd = Rc::clone(&update_step_ui);
        let build_spec = Rc::clone(&build_spec);
        let caps_st = Rc::clone(&caps_state);
        let err_w = err_lbl.downgrade();
        let next_w = next_btn.downgrade();
        let dlg_w = dialog.downgrade();
        let on_created = Rc::new(on_created);
        let report_st = Rc::clone(&storage_report);

        next_btn.connect_clicked(move |_| {
            let step = cur.get();
            let spec = build_spec();

            if step == 1 {
                if spec.iso_path.as_os_str().is_empty() {
                    if let Some(e) = err_w.upgrade() {
                        e.set_text("Please select an installer ISO image.");
                        e.set_visible(true);
                    }
                    return;
                }
                upd(2);
                return;
            }
            if step == 2 {
                if spec.name.is_empty()
                    || !spec
                        .name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
                {
                    if let Some(e) = err_w.upgrade() {
                        e.set_text("Enter a valid VM name (letters, numbers, '-', '_', '.').");
                        e.set_visible(true);
                    }
                    return;
                }
                if let Some(nb) = next_w.upgrade() {
                    nb.set_sensitive(false);
                    nb.set_label("Checking...");
                }
                let backend_bg = Arc::clone(&backend);
                let dir = spec.storage_dir.clone();
                let needed = spec.disk_size_gib.saturating_mul(GIB);
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let _ = tx.send_blocking(backend_bg.check_storage_dir(&dir, needed));
                });
                let cur = Rc::clone(&cur);
                let upd = Rc::clone(&upd);
                let err_w = err_w.clone();
                let next_w = next_w.clone();
                let report_st = Rc::clone(&report_st);
                glib::spawn_future_local(async move {
                    let Ok(res) = rx.recv().await else { return };
                    if let Some(nb) = next_w.upgrade() {
                        nb.set_sensitive(true);
                        nb.set_label("Next");
                    }
                    // The user may have gone Back while the check ran.
                    if cur.get() != 2 {
                        return;
                    }
                    match res {
                        Ok(report) => {
                            *report_st.borrow_mut() = Some(report);
                            upd(3);
                        }
                        Err(e) => {
                            if let Some(err) = err_w.upgrade() {
                                err.set_text(&e.to_string());
                                err.set_visible(true);
                            }
                        }
                    }
                });
                return;
            }
            if step == 3 {
                upd(4);
                return;
            }

            // Step 4: Create disk volume + define XML + start VM on worker thread!
            if let Some(nb) = next_w.upgrade() {
                nb.set_sensitive(false);
                nb.set_label("Creating...");
            }
            let caps = caps_st
                .borrow()
                .clone()
                .unwrap_or_else(|| probe_host_capabilities(None));
            let backend_bg = Arc::clone(&backend);
            let (tx, rx) = async_channel::bounded(1);

            std::thread::spawn(move || {
                let res = (|| -> vmui_core::CoreResult<(String, Option<String>, Option<String>)> {
                    backend_bg.check_storage_dir(
                        &spec.storage_dir,
                        spec.disk_size_gib.saturating_mul(GIB),
                    )?;
                    let vol_name = format!("{}.qcow2", spec.name);
                    let disk_path = backend_bg.create_qcow2_volume(
                        &spec.storage_dir,
                        &vol_name,
                        spec.disk_size_gib,
                    )?;
                    let generated = build_new_vm_xml(&spec, &disk_path, &caps);
                    let vm = backend_bg.define_vm_xml(&generated.xml, true)?;
                    // Automatic installs never start here: the account popup comes first.
                    let account_prompt = (spec.auto_install.is_some() && spec.start_immediately)
                        .then(|| spec.name.clone());
                    let start_error = if spec.start_immediately && spec.auto_install.is_none() {
                        match backend_bg.start_vm(&vm.uuid) {
                            Ok(()) => None,
                            Err(e) => {
                                let msg = e.to_string();
                                if msg.contains("Permission denied") {
                                    Some(format!(
                                        "{msg} (Hint: move the ISO into /var/lib/libvirt/images \
                                         so QEMU can read it without opening your home directory.)"
                                    ))
                                } else {
                                    Some(msg)
                                }
                            }
                        }
                    } else {
                        None
                    };
                    Ok((vm.uuid, start_error, account_prompt))
                })();
                let _ = tx.send_blocking(res);
            });

            let err_w = err_w.clone();
            let next_w = next_w.clone();
            let dlg_w = dlg_w.clone();
            let on_created = Rc::clone(&on_created);
            glib::spawn_future_local(async move {
                match rx.recv().await {
                    Ok(Ok((uuid, start_error, account_prompt))) => {
                        on_created(uuid, start_error, account_prompt);
                        if let Some(d) = dlg_w.upgrade() {
                            d.close();
                        }
                    }
                    Ok(Err(e)) => {
                        if let Some(err) = err_w.upgrade() {
                            err.set_text(&format!("Failed to create VM: {e}"));
                            err.set_visible(true);
                        }
                        if let Some(nb) = next_w.upgrade() {
                            nb.set_sensitive(true);
                            nb.set_label("Create VM");
                        }
                    }
                    Err(_) => {}
                }
            });
        });
    }

    let keys = EventControllerKey::new();
    let dlg_esc = dialog.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(d) = dlg_esc.upgrade() {
                d.close();
            }
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    dialog.add_controller(keys);

    dialog.set_child(Some(&root));
    dialog.present();
}

fn labeled_spin(title: &str, min: f64, max: f64, step: f64, default: f64) -> (GtkBox, SpinButton) {
    let b = GtkBox::new(Orientation::Vertical, 4);
    b.set_hexpand(true);
    let l = Label::new(Some(title));
    l.add_css_class("text-secondary");
    l.set_halign(Align::Start);
    let s = SpinButton::with_range(min, max, step);
    s.set_value(default);
    b.append(&l);
    b.append(&s);
    (b, s)
}

fn yn(v: bool) -> &'static str {
    if v { "yes" } else { "no" }
}
