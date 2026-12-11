//! Edit VM panel: surgical hardware editors (CPU, RAM, disks, network, USB, shared folders,
//! boot order) plus a validated `JetBrains Mono` raw XML editor.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CheckButton, DropDown, Entry, FileDialog, Label, Orientation,
    ScrolledWindow, SpinButton, StringList, Switch, TextView, Window, glib,
};
use vmui_core::capabilities::detect_render_nodes;
use vmui_core::xml_patch::{
    add_disk, add_shared_folder, parse_vm_config, patch_boot_order, patch_cdrom_iso,
    patch_graphics_3d_gl, patch_memory_mib, patch_network, patch_vcpus, remove_disk,
    remove_shared_folder, shared_folder_home_warning, toggle_usb_hostdev,
    validate_shared_folder_path, validate_xml_syntax,
};
use vmui_core::{Backend, DiskDevice, GpuRenderNode, SharedFolder, UsbHostDevice, VmConfig};

use crate::dialogs::confirm_action;

/// Populate `host` with the Edit VM panel for `uuid`. All libvirt I/O happens off the UI thread.
pub fn populate_edit_panel(
    host: &GtkBox,
    parent: &Window,
    backend: Arc<dyn Backend>,
    uuid: String,
    on_error: Rc<dyn Fn(String)>,
) {
    while let Some(c) = host.first_child() {
        host.remove(&c);
    }

    let loading = Label::new(Some("Loading VM configuration..."));
    loading.add_css_class("text-secondary");
    loading.set_halign(Align::Start);
    host.append(&loading);

    let (tx, rx) = async_channel::bounded(1);
    let backend_bg = Arc::clone(&backend);
    let uuid_bg = uuid.clone();
    std::thread::spawn(move || {
        let xml_res = backend_bg
            .get_vm_xml(&uuid_bg, true)
            .or_else(|_| backend_bg.get_vm_xml(&uuid_bg, false));
        let nets = backend_bg
            .list_networks()
            .unwrap_or_else(|_| vec!["default".into()]);
        let host_usb = backend_bg.list_host_usb_devices().unwrap_or_default();
        let render_nodes = detect_render_nodes();
        let _ = tx.send_blocking((xml_res, nets, host_usb, render_nodes));
    });

    let host_weak = host.downgrade();
    let parent_weak = parent.downgrade();
    glib::spawn_future_local(async move {
        let Ok((xml_res, networks, host_usb, render_nodes)) = rx.recv().await else {
            return;
        };
        let Some(host) = host_weak.upgrade() else {
            return;
        };
        let Some(parent) = parent_weak.upgrade() else {
            return;
        };
        while let Some(c) = host.first_child() {
            host.remove(&c);
        }

        let raw_xml = match xml_res {
            Ok(x) => x,
            Err(e) => {
                on_error(format!("Failed to load VM XML: {e}"));
                return;
            }
        };

        let cfg = match parse_vm_config(&uuid, &raw_xml) {
            Ok(c) => c,
            Err(e) => {
                on_error(format!("Failed to parse VM XML: {e}"));
                return;
            }
        };

        build_editor_ui(
            &host,
            &parent,
            backend,
            uuid,
            cfg,
            networks,
            host_usb,
            render_nodes,
            on_error,
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn build_editor_ui(
    host: &GtkBox,
    parent: &Window,
    backend: Arc<dyn Backend>,
    uuid: String,
    cfg: VmConfig,
    available_networks: Vec<String>,
    host_usb: Vec<UsbHostDevice>,
    render_nodes: Vec<GpuRenderNode>,
    on_error: Rc<dyn Fn(String)>,
) {
    let current_xml = Rc::new(RefCell::new(cfg.raw_xml.clone()));

    let status_lbl = Label::new(None);
    status_lbl.add_css_class("info-banner");
    status_lbl.set_halign(Align::Start);
    status_lbl.set_wrap(true);
    status_lbl.set_visible(false);
    host.append(&status_lbl);

    let content = GtkBox::new(Orientation::Vertical, 14);
    content.set_margin_bottom(24);

    let scroller = ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&content)
        .build();
    host.append(&scroller);

    // Raw XML editor TextView created up front so surgical saves can keep it in sync.
    let xml_view = TextView::new();
    xml_view.add_css_class("xml-editor");
    xml_view.set_monospace(true);
    xml_view.buffer().set_text(&cfg.raw_xml);

    // Helper: save patched XML via libvirt (with schema validation), reload on success.
    let apply_xml: Rc<dyn Fn(String, String, bool)> = {
        let backend = Arc::clone(&backend);
        let cur_xml = Rc::clone(&current_xml);
        let status_weak = status_lbl.downgrade();
        let xml_buf = xml_view.buffer();
        let err_cb = Rc::clone(&on_error);
        let host_weak = host.downgrade();
        let parent_weak = parent.downgrade();
        let uuid_reload = uuid.clone();

        Rc::new(move |new_xml: String, ok_msg: String, reload_panel: bool| {
            if let Err(e) = validate_xml_syntax(&new_xml) {
                err_cb(e.to_string());
                return;
            }
            let backend_bg = Arc::clone(&backend);
            let xml_bg = new_xml.clone();
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                // Validate via VIR_DOMAIN_DEFINE_VALIDATE before committing to libvirt.
                let res = backend_bg
                    .define_vm_xml(&xml_bg, true)
                    .or_else(|first_err| {
                        // `test:///default` does not support VIR_DOMAIN_DEFINE_VALIDATE flag;
                        // only fall back if libvirt reports unsupported flags.
                        let msg = first_err.to_string();
                        if msg.contains("unsupported flags") {
                            backend_bg.define_vm_xml(&xml_bg, false)
                        } else {
                            Err(first_err)
                        }
                    });
                let _ = tx.send_blocking(res);
            });

            let cur_xml = Rc::clone(&cur_xml);
            let status_weak = status_weak.clone();
            let xml_buf = xml_buf.clone();
            let err_cb = Rc::clone(&err_cb);
            let host_weak = host_weak.clone();
            let parent_weak = parent_weak.clone();
            let backend_re = Arc::clone(&backend);
            let uuid_re = uuid_reload.clone();

            glib::spawn_future_local(async move {
                match rx.recv().await {
                    Ok(Ok(_)) => {
                        *cur_xml.borrow_mut() = new_xml.clone();
                        xml_buf.set_text(&new_xml);
                        if let Some(s) = status_weak.upgrade() {
                            s.set_text(&ok_msg);
                            s.set_visible(true);
                        }
                        if reload_panel
                            && let (Some(h), Some(p)) = (host_weak.upgrade(), parent_weak.upgrade())
                        {
                            populate_edit_panel(&h, &p, backend_re, uuid_re, err_cb);
                        }
                    }
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        if msg.contains("read-only mode") && msg.contains("virtiofs") {
                            err_cb(
                                "Your libvirt is older than 11.0 and cannot share folders \
                                 read-only. Upgrade libvirt to 11.0+ for read-only virtiofs \
                                 support."
                                    .into(),
                            );
                        } else {
                            err_cb(format!("Validation / save failed: {msg}"));
                        }
                    }
                    Err(_) => {}
                }
            });
        })
    };

    // =========================================================================
    // 1. CPU & Memory card
    // =========================================================================
    let cpu_card = section_card("CPU & Memory");
    let cpu_row = GtkBox::new(Orientation::Horizontal, 12);

    let vcpu_lbl = Label::new(Some("vCPUs"));
    vcpu_lbl.add_css_class("text-secondary");
    let vcpu_spin = SpinButton::with_range(1.0, 128.0, 1.0);
    vcpu_spin.set_value(f64::from(cfg.vcpus));

    let ram_lbl = Label::new(Some("Memory (MiB)"));
    ram_lbl.add_css_class("text-secondary");
    let ram_spin = SpinButton::with_range(512.0, 524_288.0, 512.0);
    ram_spin.set_value(cfg.memory_mib as f64);

    let save_cpu_btn = Button::with_label("Save CPU & RAM");
    save_cpu_btn.add_css_class("primary-action");
    {
        let cur = Rc::clone(&current_xml);
        let apply = Rc::clone(&apply_xml);
        let err_cb = Rc::clone(&on_error);
        let v_spin = vcpu_spin.clone();
        let r_spin = ram_spin.clone();
        save_cpu_btn.connect_clicked(move |_| {
            let vcpus = v_spin.value_as_int().max(1) as u32;
            let ram = r_spin.value_as_int().max(512) as u64;
            let res = patch_vcpus(&cur.borrow(), vcpus).and_then(|x| patch_memory_mib(&x, ram));
            match res {
                Ok(patched) => apply(
                    patched,
                    format!("Saved {vcpus} vCPUs and {ram} MiB RAM (changes apply on next boot)."),
                    false,
                ),
                Err(e) => err_cb(e.to_string()),
            }
        });
    }

    cpu_row.append(&vcpu_lbl);
    cpu_row.append(&vcpu_spin);
    cpu_row.append(&ram_lbl);
    cpu_row.append(&ram_spin);
    cpu_row.append(&save_cpu_btn);
    cpu_card.append(&cpu_row);
    content.append(&cpu_card);

    // =========================================================================
    // 1b. Display & 3D Acceleration card
    // =========================================================================
    let disp_card = section_card("Display & 3D Acceleration");
    let nvidia_prop_only = !render_nodes.is_empty()
        && render_nodes
            .iter()
            .all(GpuRenderNode::is_nvidia_proprietary);

    if nvidia_prop_only {
        let nv_warn = Label::new(Some(
            "Proprietary NVIDIA driver ('nvidia') detected on this host. QEMU VirGL/EGL \
             render-node init fails with EGL_NOT_INITIALIZED on NVIDIA proprietary drivers — \
             turn off 3D Acceleration and click Save Display to use 2D D-Bus shared memory.",
        ));
        nv_warn.add_css_class("warn-banner");
        nv_warn.set_halign(Align::Fill);
        nv_warn.set_xalign(0.0);
        nv_warn.set_wrap(true);
        disp_card.append(&nv_warn);
    }

    let disp_row = GtkBox::new(Orientation::Horizontal, 12);
    let gl_lbl = Label::new(Some("3D Acceleration (GL / DMABUF)"));
    gl_lbl.add_css_class("text-secondary");
    let gl_switch = Switch::new();
    gl_switch.set_valign(Align::Center);
    gl_switch.set_active(cfg.graphics_gl || cfg.video_accel3d);

    let rn_lbl = Label::new(Some("Render node"));
    rn_lbl.add_css_class("text-secondary");
    let rn_model = StringList::new(&["Auto"]);
    let mut rn_paths: Vec<Option<String>> = vec![None];
    let mut selected_rn_idx = 0u32;
    for node in &render_nodes {
        let p = node.path.to_string_lossy().to_string();
        rn_model.append(&format!(
            "{} — {} ({})",
            node.path.display(),
            node.vendor_name,
            node.driver_name
        ));
        if cfg.graphics_rendernode.as_deref() == Some(p.as_str()) {
            selected_rn_idx = rn_paths.len() as u32;
        }
        rn_paths.push(Some(p));
    }
    if let Some(existing_rn) = &cfg.graphics_rendernode
        && selected_rn_idx == 0
    {
        rn_model.append(existing_rn);
        selected_rn_idx = rn_paths.len() as u32;
        rn_paths.push(Some(existing_rn.clone()));
    }
    let rn_dd = DropDown::new(Some(rn_model), gtk4::Expression::NONE);
    rn_dd.set_selected(selected_rn_idx);
    rn_dd.set_sensitive(gl_switch.is_active());
    let rn_paths = Rc::new(rn_paths);

    {
        let rn_dd_w = rn_dd.downgrade();
        gl_switch.connect_active_notify(move |sw| {
            if let Some(dd) = rn_dd_w.upgrade() {
                dd.set_sensitive(sw.is_active());
            }
        });
    }

    let save_disp_btn = Button::with_label("Save Display");
    save_disp_btn.add_css_class("primary-action");
    {
        let cur = Rc::clone(&current_xml);
        let apply = Rc::clone(&apply_xml);
        let err_cb = Rc::clone(&on_error);
        let gl_sw = gl_switch.clone();
        let rn_dd = rn_dd.clone();
        let rn_paths = Rc::clone(&rn_paths);
        save_disp_btn.connect_clicked(move |_| {
            let enable = gl_sw.is_active();
            let chosen_rn = if enable {
                rn_paths.get(rn_dd.selected() as usize).cloned().flatten()
            } else {
                None
            };
            match patch_graphics_3d_gl(&cur.borrow(), enable, chosen_rn.as_deref()) {
                Ok(patched) => {
                    let msg = if enable {
                        "Saved display settings (3D GL / DMABUF enabled — applies on next boot)."
                            .to_string()
                    } else {
                        "Saved display settings (2D D-Bus shared memory — click Start to boot)."
                            .to_string()
                    };
                    apply(patched, msg, false);
                }
                Err(e) => err_cb(e.to_string()),
            }
        });
    }

    disp_row.append(&gl_lbl);
    disp_row.append(&gl_switch);
    disp_row.append(&rn_lbl);
    disp_row.append(&rn_dd);
    disp_row.append(&save_disp_btn);
    disp_card.append(&disp_row);
    content.append(&disp_card);

    // =========================================================================
    // 2. Disks & Optical Drives card
    // =========================================================================
    let disk_card = section_card("Disks & Optical Media");
    for disk in &cfg.disks {
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.add_css_class("info-banner");

        let desc = format!(
            "{} ({}/{})  {}",
            disk.target_dev,
            disk.device,
            disk.bus,
            disk.source_path.as_deref().unwrap_or("<empty>")
        );
        let lbl = Label::new(Some(&desc));
        lbl.add_css_class("mono-sm");
        lbl.set_hexpand(true);
        lbl.set_halign(Align::Start);
        lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        row.append(&lbl);

        if disk.device == "cdrom" {
            let mount_btn = Button::with_label("Mount ISO...");
            let cur = Rc::clone(&current_xml);
            let apply = Rc::clone(&apply_xml);
            let err_cb = Rc::clone(&on_error);
            let dev_name = disk.target_dev.clone();
            let parent_w = parent.downgrade();
            mount_btn.connect_clicked(move |_| {
                let Some(p) = parent_w.upgrade() else { return };
                let dlg = FileDialog::builder().title("Select ISO Image").build();
                let cur = Rc::clone(&cur);
                let apply = Rc::clone(&apply);
                let err_cb = Rc::clone(&err_cb);
                let dev_name = dev_name.clone();
                dlg.open(Some(&p), gtk4::gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res
                        && let Some(path) = file.path()
                    {
                        let pstr = path.to_string_lossy().to_string();
                        match patch_cdrom_iso(&cur.borrow(), &dev_name, Some(&pstr)) {
                            Ok(patched) => {
                                apply(patched, format!("Mounted {pstr} on {dev_name}."), true)
                            }
                            Err(e) => err_cb(e.to_string()),
                        }
                    }
                });
            });
            row.append(&mount_btn);

            let eject_btn = Button::with_label("Eject");
            let cur = Rc::clone(&current_xml);
            let apply = Rc::clone(&apply_xml);
            let err_cb = Rc::clone(&on_error);
            let dev_name = disk.target_dev.clone();
            eject_btn.connect_clicked(move |_| {
                match patch_cdrom_iso(&cur.borrow(), &dev_name, None) {
                    Ok(patched) => apply(patched, format!("Ejected media from {dev_name}."), true),
                    Err(e) => err_cb(e.to_string()),
                }
            });
            row.append(&eject_btn);
        }

        if cfg.disks.len() > 1 {
            let rm_btn = Button::with_label("Remove");
            rm_btn.add_css_class("destructive-action");
            let cur = Rc::clone(&current_xml);
            let apply = Rc::clone(&apply_xml);
            let err_cb = Rc::clone(&on_error);
            let dev_name = disk.target_dev.clone();
            rm_btn.connect_clicked(move |_| match remove_disk(&cur.borrow(), &dev_name) {
                Ok(patched) => apply(patched, format!("Detached disk {dev_name}."), true),
                Err(e) => err_cb(e.to_string()),
            });
            row.append(&rm_btn);
        }

        disk_card.append(&row);
    }

    let add_iso_btn = Button::with_label("+ Attach Existing Image / ISO");
    add_iso_btn.set_halign(Align::Start);
    {
        let cur = Rc::clone(&current_xml);
        let apply = Rc::clone(&apply_xml);
        let err_cb = Rc::clone(&on_error);
        let existing_devs: Vec<String> = cfg.disks.iter().map(|d| d.target_dev.clone()).collect();
        let parent_w = parent.downgrade();
        add_iso_btn.connect_clicked(move |_| {
            let Some(p) = parent_w.upgrade() else { return };
            let dlg = FileDialog::builder()
                .title("Select Disk Image or ISO")
                .build();
            let cur = Rc::clone(&cur);
            let apply = Rc::clone(&apply);
            let err_cb = Rc::clone(&err_cb);
            let existing_devs = existing_devs.clone();
            dlg.open(Some(&p), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    let is_iso = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("iso"))
                        .unwrap_or(false);
                    let target_dev =
                        next_target_dev(&existing_devs, if is_iso { "sd" } else { "vd" });
                    let new_disk = DiskDevice {
                        device: if is_iso {
                            "cdrom".into()
                        } else {
                            "disk".into()
                        },
                        target_dev: target_dev.clone(),
                        bus: if is_iso {
                            "sata".into()
                        } else {
                            "virtio".into()
                        },
                        source_path: Some(path.to_string_lossy().to_string()),
                        format: Some(if is_iso { "raw".into() } else { "qcow2".into() }),
                        cache: if is_iso { None } else { Some("none".into()) },
                        io: None,
                        discard: if is_iso { None } else { Some("unmap".into()) },
                        readonly: is_iso,
                        boot_order: None,
                    };
                    match add_disk(&cur.borrow(), &new_disk) {
                        Ok(patched) => apply(patched, format!("Attached {target_dev}."), true),
                        Err(e) => err_cb(e.to_string()),
                    }
                }
            });
        });
    }
    disk_card.append(&add_iso_btn);
    content.append(&disk_card);

    // =========================================================================
    // 3. Network card
    // =========================================================================
    let net_card = section_card("Network");
    if cfg.networks.is_empty() {
        let lbl = Label::new(Some("No network interfaces configured."));
        lbl.add_css_class("text-secondary");
        lbl.set_halign(Align::Start);
        net_card.append(&lbl);
    } else {
        for (idx, nic) in cfg.networks.iter().enumerate() {
            let row = GtkBox::new(Orientation::Horizontal, 8);
            let mut nets = available_networks.clone();
            if !nets.contains(&nic.source) {
                nets.insert(0, nic.source.clone());
            }
            let net_list = StringList::new(&nets.iter().map(String::as_str).collect::<Vec<_>>());
            let net_dd = DropDown::new(Some(net_list), gtk4::Expression::NONE);
            if let Some(pos) = nets.iter().position(|n| n == &nic.source) {
                net_dd.set_selected(pos as u32);
            }

            let models = ["virtio", "e1000e", "rtl8139"];
            let model_list = StringList::new(&models);
            let model_dd = DropDown::new(Some(model_list), gtk4::Expression::NONE);
            if let Some(pos) = models.iter().position(|&m| m == nic.model) {
                model_dd.set_selected(pos as u32);
            }

            let q_lbl = Label::new(Some("Queues"));
            q_lbl.add_css_class("text-secondary");
            let q_spin = SpinButton::with_range(1.0, 8.0, 1.0);
            q_spin.set_value(f64::from(nic.queues.unwrap_or(1)));

            let save_net = Button::with_label("Save");
            {
                let cur = Rc::clone(&current_xml);
                let apply = Rc::clone(&apply_xml);
                let err_cb = Rc::clone(&on_error);
                let nets = nets.clone();
                let net_dd = net_dd.clone();
                let model_dd = model_dd.clone();
                let q_spin = q_spin.clone();
                save_net.connect_clicked(move |_| {
                    let src = nets
                        .get(net_dd.selected() as usize)
                        .map(String::as_str)
                        .unwrap_or("default");
                    let mdl = models
                        .get(model_dd.selected() as usize)
                        .copied()
                        .unwrap_or("virtio");
                    let queues = q_spin.value_as_int().clamp(1, 8) as u32;
                    match patch_network(&cur.borrow(), idx, src, mdl, Some(queues)) {
                        Ok(patched) => apply(
                            patched,
                            format!("Updated NIC #{idx} ({src}, {mdl}, {queues} queue(s))."),
                            false,
                        ),
                        Err(e) => err_cb(e.to_string()),
                    }
                });
            }

            row.append(&net_dd);
            row.append(&model_dd);
            row.append(&q_lbl);
            row.append(&q_spin);
            row.append(&save_net);
            net_card.append(&row);
        }
    }
    content.append(&net_card);

    // =========================================================================
    // 4. USB Devices card
    // =========================================================================
    let usb_card = section_card("USB Host Devices");
    let mut merged_usb = host_usb;
    for attached in &cfg.usb_devices {
        if let Some(existing) = merged_usb
            .iter_mut()
            .find(|u| u.vendor_id == attached.vendor_id && u.product_id == attached.product_id)
        {
            existing.attached = true;
        } else {
            merged_usb.push(attached.clone());
        }
    }
    if merged_usb.is_empty() {
        let lbl = Label::new(Some("No pass-through USB devices reported by libvirt."));
        lbl.add_css_class("text-secondary");
        lbl.set_halign(Align::Start);
        usb_card.append(&lbl);
    } else {
        for dev in merged_usb {
            let row = GtkBox::new(Orientation::Horizontal, 10);
            row.add_css_class("info-banner");
            let lbl = Label::new(Some(&format!(
                "{}  ({}:{})",
                dev.description, dev.vendor_id, dev.product_id
            )));
            lbl.set_hexpand(true);
            lbl.set_halign(Align::Start);
            let sw = Switch::new();
            sw.set_active(dev.attached);
            let cur = Rc::clone(&current_xml);
            let apply = Rc::clone(&apply_xml);
            let err_cb = Rc::clone(&on_error);
            let vid = dev.vendor_id.clone();
            let pid = dev.product_id.clone();
            sw.connect_state_set(move |_, active| {
                match toggle_usb_hostdev(&cur.borrow(), &vid, &pid, active) {
                    Ok(patched) => apply(
                        patched,
                        format!(
                            "{} USB device {vid}:{pid}.",
                            if active { "Attached" } else { "Detached" }
                        ),
                        false,
                    ),
                    Err(e) => err_cb(e.to_string()),
                }
                glib::Propagation::Proceed
            });
            row.append(&lbl);
            row.append(&sw);
            usb_card.append(&row);
        }
    }
    content.append(&usb_card);

    // =========================================================================
    // 5. Shared Folders (virtiofs) card
    // =========================================================================
    let share_card = section_card("Shared Folders (virtiofs)");

    let sf_warn = Label::new(Some(&format!(
        "Guest gets root-level access inside any shared folder (virtiofsd runs as host root under \
         qemu:///system). Keep shares read-only unless needed, use a dedicated folder such as \
         ~/vm-share/{}, and consider mounting host shares with nosuid,nodev.",
        cfg.name
    )));
    sf_warn.add_css_class("warn-banner");
    sf_warn.set_halign(Align::Fill);
    sf_warn.set_xalign(0.0);
    sf_warn.set_wrap(true);
    sf_warn.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    sf_warn.set_width_chars(0);
    share_card.append(&sf_warn);

    for sf in &cfg.shared_folders {
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.add_css_class("info-banner");
        let mode_str = if sf.readonly {
            "read-only"
        } else {
            "read-write"
        };
        let lbl = Label::new(Some(&format!(
            "{}  →  tag '{}' ({}, {})",
            sf.source_dir, sf.target_tag, sf.driver, mode_str
        )));
        lbl.add_css_class("mono-sm");
        lbl.set_hexpand(true);
        lbl.set_halign(Align::Start);
        let rm = Button::with_label("Remove");
        rm.add_css_class("destructive-action");
        let cur = Rc::clone(&current_xml);
        let apply = Rc::clone(&apply_xml);
        let err_cb = Rc::clone(&on_error);
        let tag = sf.target_tag.clone();
        rm.connect_clicked(move |_| match remove_shared_folder(&cur.borrow(), &tag) {
            Ok(patched) => apply(patched, format!("Removed shared folder '{tag}'."), true),
            Err(e) => err_cb(e.to_string()),
        });
        row.append(&lbl);
        row.append(&rm);
        share_card.append(&row);
    }

    let add_sf_row = GtkBox::new(Orientation::Horizontal, 8);
    let sf_dir_entry = Entry::builder()
        .placeholder_text(format!("~/vm-share/{}", cfg.name))
        .hexpand(true)
        .build();
    let sf_browse = Button::with_label("Browse...");
    {
        let entry_w = sf_dir_entry.downgrade();
        let parent_w = parent.downgrade();
        sf_browse.connect_clicked(move |_| {
            let Some(p) = parent_w.upgrade() else { return };
            let dlg = FileDialog::builder().title("Select Shared Folder").build();
            let entry_w = entry_w.clone();
            dlg.select_folder(Some(&p), gtk4::gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                    && let Some(e) = entry_w.upgrade()
                {
                    e.set_text(&path.to_string_lossy());
                }
            });
        });
    }
    let sf_tag_entry = Entry::builder()
        .placeholder_text("mount tag (e.g. hostshare)")
        .width_chars(20)
        .build();
    let sf_ro_check = CheckButton::with_label("Read-only");
    sf_ro_check.set_active(true);
    sf_ro_check.set_tooltip_text(Some(
        "Mount shared folder read-only (<readonly/>). Recommended unless the guest must write files.",
    ));
    let sf_add_btn = Button::with_label("Add Folder");
    {
        let cur = Rc::clone(&current_xml);
        let apply = Rc::clone(&apply_xml);
        let err_cb = Rc::clone(&on_error);
        let dir_e = sf_dir_entry.clone();
        let tag_e = sf_tag_entry.clone();
        let ro_c = sf_ro_check.clone();
        let parent_w = parent.downgrade();
        let vm_name = cfg.name.clone();
        sf_add_btn.connect_clicked(move |_| {
            let dir = dir_e.text().trim().to_string();
            let tag = tag_e.text().trim().to_string();
            let readonly = ro_c.is_active();
            if dir.is_empty() || tag.is_empty() {
                err_cb("Provide both a host folder path and a guest mount tag.".into());
                return;
            }
            if let Err(e) = validate_shared_folder_path(&dir) {
                err_cb(e.to_string());
                return;
            }

            let cur_add = Rc::clone(&cur);
            let apply_add = Rc::clone(&apply);
            let err_add = Rc::clone(&err_cb);
            let dir_add = dir.clone();
            let tag_add = tag.clone();
            let do_add = move || match add_shared_folder(
                &cur_add.borrow(),
                &SharedFolder {
                    source_dir: dir_add.clone(),
                    target_tag: tag_add.clone(),
                    driver: "virtiofs".into(),
                    readonly,
                },
            ) {
                Ok(patched) => apply_add(
                    patched,
                    format!(
                        "Added {} virtiofs shared folder '{tag_add}' (with shared memfd backing).",
                        if readonly { "read-only" } else { "read-write" }
                    ),
                    true,
                ),
                Err(e) => err_add(e.to_string()),
            };

            if let Some(warning_body) = shared_folder_home_warning(&dir, &vm_name) {
                if let Some(p) = parent_w.upgrade() {
                    confirm_action(
                        &p,
                        "Share home folder with VM?",
                        &warning_body,
                        "Share Anyway",
                        true,
                        do_add,
                    );
                } else {
                    err_cb(warning_body);
                }
            } else {
                do_add();
            }
        });
    }
    add_sf_row.append(&sf_dir_entry);
    add_sf_row.append(&sf_browse);
    add_sf_row.append(&sf_tag_entry);
    add_sf_row.append(&sf_ro_check);
    add_sf_row.append(&sf_add_btn);
    share_card.append(&add_sf_row);
    content.append(&share_card);

    // =========================================================================
    // 6. Boot Order card
    // =========================================================================
    let boot_card = section_card("Boot Order");
    let boot_state = Rc::new(RefCell::new(cfg.boot_order.clone()));
    let boot_list_box = GtkBox::new(Orientation::Vertical, 4);
    render_boot_order(&boot_list_box, Rc::clone(&boot_state));
    boot_card.append(&boot_list_box);

    let save_boot_btn = Button::with_label("Save Boot Order");
    save_boot_btn.set_halign(Align::Start);
    {
        let cur = Rc::clone(&current_xml);
        let bs = Rc::clone(&boot_state);
        let apply = Rc::clone(&apply_xml);
        let err_cb = Rc::clone(&on_error);
        save_boot_btn.connect_clicked(move |_| {
            let order = bs.borrow().clone();
            match patch_boot_order(&cur.borrow(), &order) {
                Ok(patched) => apply(
                    patched,
                    format!("Saved boot order: {}", order.join(" → ")),
                    false,
                ),
                Err(e) => err_cb(e.to_string()),
            }
        });
    }
    boot_card.append(&save_boot_btn);
    content.append(&boot_card);

    // =========================================================================
    // 7. Raw XML Editor card (validates before saving)
    // =========================================================================
    let xml_card = section_card("Raw Domain XML (Validated Before Saving)");
    let xml_scroller = ScrolledWindow::builder()
        .min_content_height(260)
        .hexpand(true)
        .child(&xml_view)
        .build();
    xml_card.append(&xml_scroller);

    let xml_actions = GtkBox::new(Orientation::Horizontal, 8);
    let save_xml_btn = Button::with_label("Validate & Save XML");
    save_xml_btn.add_css_class("primary-action");
    {
        let buf = xml_view.buffer();
        let apply = Rc::clone(&apply_xml);
        save_xml_btn.connect_clicked(move |_| {
            let text = buf
                .text(&buf.start_iter(), &buf.end_iter(), false)
                .to_string();
            apply(text, "Validated and saved raw domain XML.".into(), true);
        });
    }

    let reload_xml_btn = Button::with_label("Reload from libvirt");
    {
        let host_w = host.downgrade();
        let parent_w = parent.downgrade();
        let backend_re = Arc::clone(&backend);
        let uuid_re = uuid;
        let err_cb = Rc::clone(&on_error);
        reload_xml_btn.connect_clicked(move |_| {
            if let (Some(h), Some(p)) = (host_w.upgrade(), parent_w.upgrade()) {
                populate_edit_panel(
                    &h,
                    &p,
                    Arc::clone(&backend_re),
                    uuid_re.clone(),
                    Rc::clone(&err_cb),
                );
            }
        });
    }

    xml_actions.append(&save_xml_btn);
    xml_actions.append(&reload_xml_btn);
    xml_card.append(&xml_actions);
    content.append(&xml_card);
}

fn render_boot_order(container: &GtkBox, boot_state: Rc<RefCell<Vec<String>>>) {
    while let Some(c) = container.first_child() {
        container.remove(&c);
    }
    let len = boot_state.borrow().len();
    for i in 0..len {
        let dev = boot_state.borrow()[i].clone();
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.add_css_class("info-banner");
        let lbl = Label::new(Some(&format!("{}.  {}", i + 1, dev)));
        lbl.add_css_class("mono");
        lbl.set_hexpand(true);
        lbl.set_halign(Align::Start);

        let up = Button::with_label("↑");
        up.set_sensitive(i > 0);
        {
            let bs = Rc::clone(&boot_state);
            let cont = container.downgrade();
            up.connect_clicked(move |_| {
                bs.borrow_mut().swap(i - 1, i);
                if let Some(c) = cont.upgrade() {
                    render_boot_order(&c, Rc::clone(&bs));
                }
            });
        }

        let down = Button::with_label("↓");
        down.set_sensitive(i + 1 < len);
        {
            let bs = Rc::clone(&boot_state);
            let cont = container.downgrade();
            down.connect_clicked(move |_| {
                bs.borrow_mut().swap(i, i + 1);
                if let Some(c) = cont.upgrade() {
                    render_boot_order(&c, Rc::clone(&bs));
                }
            });
        }

        row.append(&lbl);
        row.append(&up);
        row.append(&down);
        container.append(&row);
    }
}

fn section_card(title: &str) -> GtkBox {
    let card = GtkBox::new(Orientation::Vertical, 10);
    card.add_css_class("zaziki-card");
    let heading = Label::new(Some(title));
    heading.add_css_class("heading-md");
    heading.set_halign(Align::Start);
    card.append(&heading);
    card
}

fn next_target_dev(existing: &[String], prefix: &str) -> String {
    for letter in b'a'..=b'z' {
        let candidate = format!("{prefix}{}", letter as char);
        if !existing.iter().any(|d| d == &candidate) {
            return candidate;
        }
    }
    format!("{prefix}z")
}
