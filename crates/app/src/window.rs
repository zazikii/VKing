//! Main Zaziki UI window shell: VM list, live metrics, power controls,
//! visibility-gated stats, keyboard shortcuts, and tab host for Screen / Edit / Snapshots.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, EventControllerKey, Image, Label,
    ListBox, MenuButton, Orientation, Paned, Popover, ScrolledWindow, SearchEntry, SelectionMode,
    Stack, StackTransitionType, gdk, glib,
};
use tracing::{info, warn};
use vmui_core::auto_install::{
    AutoInstallAction, AutoInstallState, finish_auto_install, mark_installing,
    plan_auto_install_actions, prepare_auto_install, send_boot_keypresses,
};
use vmui_core::capabilities::{
    DEFAULT_STORAGE_DIR, GrantedAcl, check_qemu_acl_eligibility, detect_render_nodes,
    extract_permission_denied_path, grant_qemu_file_read_acl, load_persisted_acl_grants,
    revoke_qemu_acl, save_persisted_acl_grants, xml_has_readonly_media_path,
};
use vmui_core::settings::{
    AppSettings, detect_repo_dir, load_clipboard_enabled_uuids, load_settings,
    save_clipboard_enabled_uuids,
};
use vmui_core::updater::check_for_updates;
use vmui_core::xml_patch::{parse_vm_config, patch_graphics_3d_gl};
use vmui_core::{
    APP_NAME, APP_VERSION, Backend, BackendEvent, LibvirtBackend, VmState, VmStats, VmSummary,
    format_mib, format_rate,
};

use crate::dialogs::{confirm_action, confirm_delete_vm, show_shortcuts_dialog};
use crate::theme::bind_reduced_motion;
use crate::vm_list::{StatusPill, VmRowWidgets, sync_row_metrics, sync_vm_list};

#[derive(Clone)]
enum PendingBannerFix {
    GpuDisplay {
        uuid: String,
        enable_gl: bool,
        rendernode: Option<String>,
        button_label: String,
    },
    IsoReadAcl {
        uuid: String,
        file_path: PathBuf,
        button_label: String,
    },
}

impl PendingBannerFix {
    fn button_label(&self) -> &str {
        match self {
            Self::GpuDisplay { button_label, .. } | Self::IsoReadAcl { button_label, .. } => {
                button_label
            }
        }
    }
}

struct AppState {
    backend: Option<Arc<dyn Backend>>,
    vms: Vec<VmSummary>,
    stats: HashMap<String, VmStats>,
    selected_uuid: Option<String>,
    filter: String,
    active_tab: String,
    rows: HashMap<String, VmRowWidgets>,
    row_order: Vec<String>,
    active_display: Option<(String, vmui_display::VmDisplayWidget)>,
    connecting_display_uuid: Option<String>,
    loaded_edit_uuid: Option<String>,
    loaded_snap_uuid: Option<String>,
    connection_error: Option<String>,
    granted_acls: HashMap<String, Vec<GrantedAcl>>,
    clipboard_enabled_vms: BTreeSet<String>,
    /// VMs with an automatic-install transition running on a worker thread.
    auto_install_inflight: HashSet<String>,
}

impl AppState {
    fn selected_vm(&self) -> Option<&VmSummary> {
        let uuid = self.selected_uuid.as_deref()?;
        self.vms.iter().find(|v| v.uuid == uuid)
    }
}

struct DetailWidgets {
    stack: Stack,
    name_label: Label,
    pill: StatusPill,
    subtitle_label: Label,
    cpu_val: Label,
    ram_val: Label,
    disk_val: Label,
    net_val: Label,
    start_btn: Button,
    shutdown_btn: Button,
    reboot_btn: Button,
    pause_btn: Button,
    save_btn: Button,
    force_off_btn: Button,
    delete_btn: Button,
    tab_stack: Stack,
    tab_screen_btn: Button,
    tab_edit_btn: Button,
    tab_snap_btn: Button,
    screen_host: GtkBox,
    edit_host: GtkBox,
    snap_host: GtkBox,
    /// Automatic-install status line (only while an install is pending or running).
    notes_box: GtkBox,
    /// Title-row button whose popover lists the VM's fallback notes.
    notes_btn: MenuButton,
    notes_list: GtkBox,
}

pub fn build_main_window(
    app: &Application,
    uri: String,
    startup_at: Instant,
    bench_startup: bool,
    bench_idle: bool,
) -> ApplicationWindow {
    // Either benchmark keeps VKing from opening VM displays, update checks and the Setup Check.
    let bench_any = bench_startup || bench_idle;
    let window = ApplicationWindow::builder()
        .application(app)
        .title(APP_NAME)
        .default_width(1240)
        .default_height(780)
        .build();
    window.add_css_class("zaziki-root");
    bind_reduced_motion(&window);

    let settings_state: Rc<RefCell<AppSettings>> = Rc::new(RefCell::new(load_settings()));

    let state = Rc::new(RefCell::new(AppState {
        backend: None,
        vms: Vec::new(),
        stats: HashMap::new(),
        selected_uuid: None,
        filter: String::new(),
        active_tab: "screen".to_string(),
        rows: HashMap::new(),
        row_order: Vec::new(),
        active_display: None,
        connecting_display_uuid: None,
        loaded_edit_uuid: None,
        loaded_snap_uuid: None,
        connection_error: None,
        granted_acls: load_persisted_acl_grants(),
        clipboard_enabled_vms: load_clipboard_enabled_uuids(),
        auto_install_inflight: HashSet::new(),
    }));

    let outer = GtkBox::new(Orientation::Vertical, 0);

    // -------------------------------------------------------------------------
    // Top bar
    // -------------------------------------------------------------------------
    let topbar = GtkBox::new(Orientation::Horizontal, 8);
    topbar.add_css_class("zaziki-topbar");

    let sidebar_btn = Button::from_icon_name("sidebar-show-symbolic");
    sidebar_btn.add_css_class("flat-btn");
    sidebar_btn.set_tooltip_text(Some("Toggle VM list sidebar (Ctrl+B)"));
    topbar.append(&sidebar_btn);

    let brand_logo = crate::logo::logo_image(26);
    topbar.append(&brand_logo);

    let brand = Label::new(Some(APP_NAME));
    brand.add_css_class("heading-xl");
    topbar.append(&brand);

    let version_pill = Label::new(Some(&format!("v{APP_VERSION}")));
    version_pill.add_css_class("version-pill");
    version_pill.set_valign(Align::Center);
    version_pill.set_tooltip_text(Some(&format!("{APP_NAME} v{APP_VERSION}")));
    topbar.append(&version_pill);

    let conn_pill = Label::new(Some(&format!("Connecting to {uri}...")));
    conn_pill.add_css_class("mono-sm");
    conn_pill.set_hexpand(true);
    conn_pill.set_halign(Align::Start);
    conn_pill.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    conn_pill.set_width_chars(0);
    conn_pill.set_margin_start(6);
    topbar.append(&conn_pill);

    let new_vm_btn = Button::with_label("+ New VM");
    new_vm_btn.add_css_class("primary-action");
    new_vm_btn.set_tooltip_text(Some("Create a new VM (Ctrl+N)"));
    topbar.append(&new_vm_btn);

    let setup_btn = Button::with_label("Setup");
    setup_btn.set_tooltip_text(Some(
        "Verify KVM, libvirt, permissions, network, firewall, UEFI & btrfs",
    ));
    topbar.append(&setup_btn);

    let settings_btn = Button::with_label("Settings");
    settings_btn.set_tooltip_text(Some(&format!("{APP_NAME} Settings & Updates (Ctrl+,)")));
    topbar.append(&settings_btn);

    let shortcuts_btn = Button::with_label("?");
    shortcuts_btn.add_css_class("flat-btn");
    shortcuts_btn.set_tooltip_text(Some("Keyboard shortcuts (?)"));
    topbar.append(&shortcuts_btn);

    outer.append(&topbar);

    // Dismissible error / info banner
    let banner_box = GtkBox::new(Orientation::Horizontal, 8);
    banner_box.add_css_class("error-banner");
    banner_box.set_margin_top(6);
    banner_box.set_margin_start(12);
    banner_box.set_margin_end(12);
    banner_box.set_visible(false);

    let banner_label = Label::new(None);
    banner_label.set_hexpand(true);
    banner_label.set_halign(Align::Fill);
    banner_label.set_xalign(0.0);
    banner_label.set_wrap(true);
    banner_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    banner_label.set_width_chars(0);
    banner_box.append(&banner_label);

    let banner_fix_btn = Button::new();
    banner_fix_btn.add_css_class("primary-action");
    banner_fix_btn.set_valign(Align::Center);
    banner_fix_btn.set_visible(false);
    banner_box.append(&banner_fix_btn);

    let banner_close = Button::with_label("Dismiss");
    banner_close.add_css_class("flat-btn");
    let banner_ref = banner_box.downgrade();
    banner_close.connect_clicked(move |_| {
        if let Some(b) = banner_ref.upgrade() {
            b.set_visible(false);
        }
    });
    banner_box.append(&banner_close);
    outer.append(&banner_box);

    // -------------------------------------------------------------------------
    // Split body: Sidebar (VM List) | Main Pane (Selected VM)
    // -------------------------------------------------------------------------
    let paned = Paned::new(Orientation::Horizontal);
    paned.set_vexpand(true);
    paned.set_position(240);
    paned.set_shrink_start_child(true);
    paned.set_shrink_end_child(true);

    // Left sidebar
    let sidebar = GtkBox::new(Orientation::Vertical, 6);
    sidebar.add_css_class("zaziki-sidebar");
    sidebar.set_width_request(170);

    {
        let side_w = sidebar.downgrade();
        sidebar_btn.connect_clicked(move |_| {
            if let Some(s) = side_w.upgrade() {
                s.set_visible(!s.is_visible());
            }
        });
    }

    let search = SearchEntry::new();
    search.set_placeholder_text(Some("Filter VMs... (Ctrl+F)"));
    search.set_margin_top(10);
    search.set_margin_start(10);
    search.set_margin_end(10);
    sidebar.append(&search);

    let sidebar_stack = Stack::new();
    sidebar_stack.set_transition_type(StackTransitionType::Crossfade);
    sidebar_stack.set_transition_duration(120);
    sidebar_stack.set_vexpand(true);

    let list_box = ListBox::new();
    list_box.add_css_class("vm-list");
    list_box.set_selection_mode(SelectionMode::Single);

    let list_scroller = ScrolledWindow::builder()
        .vexpand(true)
        .child(&list_box)
        .build();
    sidebar_stack.add_named(&list_scroller, Some("list"));

    // Expressive empty state (respects .reduced-motion)
    let empty_box = GtkBox::new(Orientation::Vertical, 10);
    empty_box.set_valign(Align::Center);
    empty_box.set_halign(Align::Center);
    empty_box.set_margin_start(20);
    empty_box.set_margin_end(20);

    let empty_glyph = crate::logo::logo_image(56);
    empty_glyph.add_css_class("empty-state-glyph");
    empty_box.append(&empty_glyph);

    let empty_title = Label::new(Some("No VMs yet"));
    empty_title.add_css_class("heading-lg");
    empty_box.append(&empty_title);

    let empty_sub = Label::new(Some(
        "Create a Linux or Windows 11 VM, or start libvirt to see existing virt-manager VMs.",
    ));
    empty_sub.add_css_class("text-secondary");
    empty_sub.set_wrap(true);
    empty_sub.set_justify(gtk4::Justification::Center);
    empty_box.append(&empty_sub);

    let empty_cta = Button::with_label("Create your first VM");
    empty_cta.add_css_class("primary-action");
    empty_box.append(&empty_cta);
    sidebar_stack.add_named(&empty_box, Some("empty"));

    sidebar.append(&sidebar_stack);
    paned.set_start_child(Some(&sidebar));

    // Right main pane (non-homogeneous stacks so Screen tab never inherits Edit tab width)
    let detail_stack = Stack::new();
    detail_stack.add_css_class("zaziki-main");
    detail_stack.set_transition_type(StackTransitionType::Crossfade);
    detail_stack.set_transition_duration(120);
    detail_stack.set_hhomogeneous(false);
    detail_stack.set_vhomogeneous(false);
    detail_stack.set_hexpand(true);
    detail_stack.set_vexpand(true);

    let no_sel = GtkBox::new(Orientation::Vertical, 8);
    no_sel.set_valign(Align::Center);
    no_sel.set_halign(Align::Center);
    let no_sel_glyph = crate::logo::logo_image(52);
    no_sel_glyph.add_css_class("empty-state-glyph");
    no_sel.append(&no_sel_glyph);
    let no_sel_lbl = Label::new(Some("Select a virtual machine"));
    no_sel_lbl.add_css_class("heading-lg");
    no_sel.append(&no_sel_lbl);
    detail_stack.add_named(&no_sel, Some("none"));

    // Selected VM view
    let vm_view = GtkBox::new(Orientation::Vertical, 0);

    let header = GtkBox::new(Orientation::Vertical, 8);
    header.add_css_class("zaziki-panel-header");

    let header_row = GtkBox::new(Orientation::Horizontal, 8);
    let name_label = Label::new(Some(""));
    name_label.add_css_class("heading-xl");
    name_label.set_halign(Align::Start);
    name_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    name_label.set_width_chars(0);

    let pill = StatusPill::new(VmState::ShutOff);

    let subtitle_label = Label::new(Some(""));
    subtitle_label.add_css_class("mono-sm");
    subtitle_label.set_hexpand(true);
    subtitle_label.set_halign(Align::Start);
    subtitle_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    subtitle_label.set_width_chars(0);
    subtitle_label.set_margin_start(4);

    let tab_screen_btn = Button::with_label("Screen");
    tab_screen_btn.add_css_class("tab-btn");
    tab_screen_btn.add_css_class("active-tab");
    let tab_edit_btn = Button::with_label("Edit");
    tab_edit_btn.add_css_class("tab-btn");
    let tab_snap_btn = Button::with_label("Snapshots");
    tab_snap_btn.add_css_class("tab-btn");

    // Fallback notes sit behind one title-row button so they never take height from the screen.
    let notes_list = GtkBox::new(Orientation::Vertical, 8);
    notes_list.set_margin_top(10);
    notes_list.set_margin_bottom(10);
    notes_list.set_margin_start(12);
    notes_list.set_margin_end(12);
    let notes_popover = Popover::new();
    notes_popover.add_css_class("notes-popover");
    notes_popover.set_child(Some(&notes_list));
    let notes_btn = MenuButton::new();
    notes_btn.add_css_class("notes-btn");
    notes_btn.set_tooltip_text(Some("Where this VM differs from VKing's defaults, and why"));
    notes_btn.set_popover(Some(&notes_popover));
    notes_btn.set_visible(false);

    header_row.append(&name_label);
    header_row.append(&pill.container);
    header_row.append(&subtitle_label);
    header_row.append(&notes_btn);
    header_row.append(&tab_screen_btn);
    header_row.append(&tab_edit_btn);
    header_row.append(&tab_snap_btn);
    header.append(&header_row);

    // Power controls row (compact so narrow tiled windows never clip controls or VM display)
    let ctrl_row = GtkBox::new(Orientation::Horizontal, 5);
    let start_btn = Button::with_label("Start");
    start_btn.add_css_class("primary-action");
    let shutdown_btn = Button::with_label("Shut Down");
    let reboot_btn = Button::with_label("Reboot");
    let pause_btn = Button::with_label("Pause");
    let save_btn = Button::with_label("Save");
    save_btn.set_tooltip_text(Some("Save VM state to disk"));
    let force_off_btn = Button::with_label("Force Off");
    force_off_btn.add_css_class("destructive-action");
    let delete_btn = Button::with_label("Delete");
    delete_btn.add_css_class("destructive-action");

    ctrl_row.append(&start_btn);
    ctrl_row.append(&shutdown_btn);
    ctrl_row.append(&reboot_btn);
    ctrl_row.append(&pause_btn);
    ctrl_row.append(&save_btn);
    ctrl_row.append(&force_off_btn);
    ctrl_row.append(&delete_btn);
    header.append(&ctrl_row);

    // Compact live metric chips row
    let metrics_row = GtkBox::new(Orientation::Horizontal, 6);
    let (cpu_chip, cpu_val) = metric_chip("CPU");
    let (ram_chip, ram_val) = metric_chip("MEMORY");
    let (disk_chip, disk_val) = metric_chip("DISK I/O");
    let (net_chip, net_val) = metric_chip("NETWORK");
    metrics_row.append(&cpu_chip);
    metrics_row.append(&ram_chip);
    metrics_row.append(&disk_chip);
    metrics_row.append(&net_chip);
    header.append(&metrics_row);

    let notes_box = GtkBox::new(Orientation::Vertical, 4);
    notes_box.set_visible(false);
    header.append(&notes_box);

    vm_view.append(&header);

    // Tab content stack
    let tab_stack = Stack::new();
    tab_stack.set_transition_type(StackTransitionType::Crossfade);
    tab_stack.set_transition_duration(120);
    tab_stack.set_hhomogeneous(false);
    tab_stack.set_vhomogeneous(false);
    tab_stack.set_vexpand(true);
    tab_stack.set_hexpand(true);

    let screen_host = GtkBox::new(Orientation::Vertical, 0);
    screen_host.set_size_request(1, 1);
    screen_host.set_vexpand(true);
    screen_host.set_hexpand(true);
    tab_stack.add_named(&screen_host, Some("screen"));

    let edit_host = GtkBox::new(Orientation::Vertical, 8);
    edit_host.set_margin_top(14);
    edit_host.set_margin_bottom(14);
    edit_host.set_margin_start(16);
    edit_host.set_margin_end(16);
    tab_stack.add_named(&edit_host, Some("edit"));

    let snap_host = GtkBox::new(Orientation::Vertical, 8);
    snap_host.set_margin_top(14);
    snap_host.set_margin_bottom(14);
    snap_host.set_margin_start(16);
    snap_host.set_margin_end(16);
    tab_stack.add_named(&snap_host, Some("snapshots"));

    vm_view.append(&tab_stack);
    detail_stack.add_named(&vm_view, Some("detail"));

    paned.set_end_child(Some(&detail_stack));
    outer.append(&paned);
    window.set_child(Some(&outer));

    let details = Rc::new(DetailWidgets {
        stack: detail_stack,
        name_label,
        pill,
        subtitle_label,
        cpu_val,
        ram_val,
        disk_val,
        net_val,
        start_btn,
        shutdown_btn,
        reboot_btn,
        pause_btn,
        save_btn,
        force_off_btn,
        delete_btn,
        tab_stack,
        tab_screen_btn,
        tab_edit_btn,
        tab_snap_btn,
        screen_host,
        edit_host,
        snap_host,
        notes_box,
        notes_btn,
        notes_list,
    });

    // Optional one-click recovery payload when QEMU fails EGL or ISO permissions on start.
    let pending_banner_fix: Rc<RefCell<Option<PendingBannerFix>>> = Rc::new(RefCell::new(None));

    let show_error: Rc<dyn Fn(String)> = {
        let b_box = banner_box.downgrade();
        let b_lbl = banner_label.downgrade();
        let b_fix = banner_fix_btn.downgrade();
        let pending = Rc::clone(&pending_banner_fix);
        Rc::new(move |msg: String| {
            *pending.borrow_mut() = None;
            if let Some(btn) = b_fix.upgrade() {
                btn.set_visible(false);
            }
            if let (Some(b), Some(l)) = (b_box.upgrade(), b_lbl.upgrade()) {
                l.set_text(&msg);
                b.set_visible(true);
            }
        })
    };

    let show_banner_recovery: Rc<dyn Fn(String, PendingBannerFix)> = {
        let b_box = banner_box.downgrade();
        let b_lbl = banner_label.downgrade();
        let b_fix = banner_fix_btn.downgrade();
        let pending = Rc::clone(&pending_banner_fix);
        Rc::new(move |msg: String, fix: PendingBannerFix| {
            if let Some(btn) = b_fix.upgrade() {
                btn.set_label(fix.button_label());
                btn.set_sensitive(true);
                btn.set_visible(true);
            }
            *pending.borrow_mut() = Some(fix);
            if let (Some(b), Some(l)) = (b_box.upgrade(), b_lbl.upgrade()) {
                l.set_text(&msg);
                b.set_visible(true);
            }
        })
    };

    // Toggle chrome-free fullscreen for the embedded VM screen (F11 / Fullscreen button).
    let toggle_fullscreen: Rc<dyn Fn()> = {
        let win_weak = window.downgrade();
        let top_weak = topbar.downgrade();
        let side_weak = sidebar.downgrade();
        let hdr_weak = header.downgrade();
        Rc::new(move || {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let entering = !win.is_fullscreen();
            if entering {
                win.fullscreen();
            } else {
                win.unfullscreen();
            }
            if let Some(t) = top_weak.upgrade() {
                t.set_visible(!entering);
            }
            if let Some(s) = side_weak.upgrade() {
                s.set_visible(!entering);
            }
            if let Some(h) = hdr_weak.upgrade() {
                h.set_visible(!entering);
            }
        })
    };

    // Helper to refresh the detail header and screen/tab state from AppState.
    let refresh_detail: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let det = Rc::clone(&details);
        let toggle_fs = Rc::clone(&toggle_fullscreen);
        let win_weak_detail = window.downgrade();
        let err_detail = Rc::clone(&show_error);
        let settings_detail = Rc::clone(&settings_state);
        Rc::new(move || {
            let (vm_opt, backend_opt, stats_snap, need_connect_uuid, need_disconnect) = {
                let st_ref = st.borrow();
                let vm_opt = st_ref.selected_vm().cloned();
                let backend_opt = st_ref.backend.clone();
                let stats_snap = vm_opt
                    .as_ref()
                    .and_then(|v| st_ref.stats.get(&v.uuid).copied());
                let active_uuid = st_ref.active_display.as_ref().map(|(u, _)| u.as_str());
                let connecting_uuid = st_ref.connecting_display_uuid.as_deref();

                match &vm_opt {
                    Some(vm) if vm.state.is_running() && !bench_any => {
                        let disconnect =
                            active_uuid.is_some() && active_uuid != Some(vm.uuid.as_str());
                        let connect =
                            if display_connect_pending(Some(vm), active_uuid, connecting_uuid) {
                                Some(vm.uuid.clone())
                            } else {
                                None
                            };
                        (vm_opt, backend_opt, stats_snap, connect, disconnect)
                    }
                    _ => {
                        let disconnect = active_uuid.is_some() || connecting_uuid.is_some();
                        (vm_opt, backend_opt, stats_snap, None, disconnect)
                    }
                }
            };

            let Some(vm) = vm_opt else {
                if let Some((_, disp)) = st.borrow_mut().active_display.take() {
                    disp.disconnect();
                }
                st.borrow_mut().connecting_display_uuid = None;
                clear_box(&det.screen_host);
                det.stack.set_visible_child_name("none");
                return;
            };
            det.stack.set_visible_child_name("detail");
            det.name_label.set_text(&vm.name);
            det.pill.update(vm.state);

            let gfx_desc = if vm.graphics.is_empty() {
                "No graphics".to_string()
            } else {
                vm.graphics
                    .iter()
                    .map(|g| match g {
                        vmui_core::GraphicsKind::Dbus {
                            p2p: true,
                            gl: true,
                            ..
                        } => "D-Bus P2P (GL)",
                        vmui_core::GraphicsKind::Dbus {
                            p2p: true,
                            gl: false,
                            ..
                        } => "D-Bus P2P",
                        vmui_core::GraphicsKind::Dbus { .. } => "D-Bus",
                        vmui_core::GraphicsKind::Vnc { .. } => "VNC",
                        vmui_core::GraphicsKind::Spice { .. } => "SPICE",
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            det.subtitle_label.set_text(&format!(
                "{} vCPU  ·  {}  ·  {}",
                vm.vcpus,
                format_mib(vm.memory_mib),
                gfx_desc
            ));

            apply_detail_stats(&det, &vm, stats_snap);

            // Button sensitivity & labels
            match vm.state {
                VmState::Running => {
                    det.start_btn.set_label("Start");
                    det.start_btn.set_sensitive(false);
                    det.shutdown_btn.set_sensitive(true);
                    det.reboot_btn.set_sensitive(true);
                    det.pause_btn.set_label("Pause");
                    det.pause_btn.set_sensitive(true);
                    det.save_btn.set_sensitive(true);
                    det.force_off_btn.set_sensitive(true);
                }
                VmState::Paused => {
                    det.start_btn.set_label("Resume");
                    det.start_btn.set_sensitive(true);
                    det.shutdown_btn.set_sensitive(false);
                    det.reboot_btn.set_sensitive(false);
                    det.pause_btn.set_label("Resume");
                    det.pause_btn.set_sensitive(true);
                    det.save_btn.set_sensitive(true);
                    det.force_off_btn.set_sensitive(true);
                }
                VmState::ShuttingDown => {
                    det.start_btn.set_label("Start");
                    det.start_btn.set_sensitive(false);
                    det.shutdown_btn.set_sensitive(false);
                    det.reboot_btn.set_sensitive(false);
                    det.pause_btn.set_sensitive(false);
                    det.save_btn.set_sensitive(false);
                    det.force_off_btn.set_sensitive(true);
                }
                _ => {
                    det.start_btn.set_label(if vm.has_managed_save {
                        "Restore Saved"
                    } else {
                        "Start"
                    });
                    det.start_btn.set_sensitive(true);
                    det.shutdown_btn.set_sensitive(false);
                    det.reboot_btn.set_sensitive(false);
                    det.pause_btn.set_label("Pause");
                    det.pause_btn.set_sensitive(false);
                    det.save_btn.set_sensitive(false);
                    det.force_off_btn.set_sensitive(false);
                }
            }
            det.delete_btn.set_sensitive(true);

            // Automatic-install status line; fallback notes live in the title-row popover.
            clear_box(&det.notes_box);
            let auto_status = vm.auto_install.as_ref().map(|a| match a.state {
                AutoInstallState::Pending => {
                    "Automatic install: waiting for account — press Start to enter it."
                }
                AutoInstallState::Ready => {
                    "Automatic install: ready — Windows installs on next start."
                }
                AutoInstallState::Installing => {
                    "Automatic install: installing — the answer-file disc is removed when the \
                     VM shuts down."
                }
            });
            det.notes_box.set_visible(auto_status.is_some());
            if let Some(text) = auto_status {
                let lbl = Label::new(Some(text));
                lbl.add_css_class("info-banner");
                lbl.set_halign(Align::Fill);
                lbl.set_xalign(0.0);
                lbl.set_wrap(true);
                lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                lbl.set_width_chars(0);
                det.notes_box.append(&lbl);
            }
            clear_box(&det.notes_list);
            for note in &vm.fallback_notes {
                let lbl = Label::new(Some(note));
                lbl.set_xalign(0.0);
                lbl.set_wrap(true);
                lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                lbl.set_max_width_chars(60);
                det.notes_list.append(&lbl);
            }
            det.notes_btn
                .set_label(&format!("Notes ({})", vm.fallback_notes.len()));
            det.notes_btn.set_visible(!vm.fallback_notes.is_empty());

            // Screen lifecycle management
            if need_disconnect {
                if let Some((_, disp)) = st.borrow_mut().active_display.take() {
                    disp.disconnect();
                }
                st.borrow_mut().connecting_display_uuid = None;
                clear_box(&det.screen_host);
            }

            if !vm.state.is_running() {
                if det.screen_host.first_child().is_none() {
                    let offline = GtkBox::new(Orientation::Vertical, 10);
                    offline.set_valign(Align::Center);
                    offline.set_halign(Align::Center);
                    offline.set_vexpand(true);
                    let icon = Image::from_icon_name(vm.state.icon_name());
                    icon.set_pixel_size(36);
                    icon.add_css_class("text-muted");
                    let msg = Label::new(Some(&format!(
                        "'{}' is {}. Start the VM to view its screen.",
                        vm.name,
                        vm.state.label().to_lowercase()
                    )));
                    msg.add_css_class("text-secondary");
                    offline.append(&icon);
                    offline.append(&msg);
                    det.screen_host.append(&offline);
                }
            } else if let Some(connect_uuid) = need_connect_uuid
                && let Some(backend) = backend_opt.clone()
            {
                st.borrow_mut().connecting_display_uuid = Some(connect_uuid.clone());
                clear_box(&det.screen_host);
                let loading = Label::new(Some("Opening VM graphics display..."));
                loading.add_css_class("text-secondary");
                loading.set_vexpand(true);
                loading.set_valign(Align::Center);
                det.screen_host.append(&loading);

                let (tx, rx) = async_channel::bounded(1);
                let uuid_bg = connect_uuid.clone();
                let backend_open = Arc::clone(&backend);
                std::thread::spawn(move || {
                    let _ = tx.send_blocking(backend_open.open_graphics(&uuid_bg));
                });

                let st_done = Rc::clone(&st);
                let host_weak = det.screen_host.downgrade();
                let toggle_fs_cb = Rc::clone(&toggle_fs);
                let initial_clip = st.borrow().clipboard_enabled_vms.contains(&connect_uuid);
                let default_auto_resize = settings_detail.borrow().default_auto_resize;
                let err_clip = Rc::clone(&err_detail);
                glib::spawn_future_local(async move {
                    let Ok(result) = rx.recv().await else { return };
                    if st_done.borrow().selected_uuid.as_deref() != Some(connect_uuid.as_str()) {
                        return;
                    }
                    st_done.borrow_mut().connecting_display_uuid = None;
                    let Some(host) = host_weak.upgrade() else {
                        return;
                    };
                    clear_box(&host);

                    match result {
                        Ok(stream) => {
                            let toggle = Rc::clone(&toggle_fs_cb);
                            let st_clip = Rc::clone(&st_done);
                            let uuid_clip = connect_uuid.clone();
                            let err_clip = Rc::clone(&err_clip);
                            let disp = vmui_display::VmDisplayWidget::connect(
                                stream,
                                initial_clip,
                                default_auto_resize,
                                move || toggle(),
                                move |enabled| {
                                    let snapshot = {
                                        let mut s = st_clip.borrow_mut();
                                        if enabled {
                                            s.clipboard_enabled_vms.insert(uuid_clip.clone());
                                        } else {
                                            s.clipboard_enabled_vms.remove(&uuid_clip);
                                        }
                                        s.clipboard_enabled_vms.clone()
                                    };
                                    let (ptx, prx) = async_channel::bounded(1);
                                    std::thread::spawn(move || {
                                        let _ = ptx
                                            .send_blocking(save_clipboard_enabled_uuids(&snapshot));
                                    });
                                    let err_c = Rc::clone(&err_clip);
                                    glib::spawn_future_local(async move {
                                        if let Ok(Err(e)) = prx.recv().await {
                                            err_c(format!(
                                                "Failed to save clipboard sharing preference: {e}"
                                            ));
                                        }
                                    });
                                },
                            );
                            host.append(disp.widget());
                            st_done.borrow_mut().active_display = Some((connect_uuid, disp));
                        }
                        Err(err) => {
                            let box_err = GtkBox::new(Orientation::Vertical, 8);
                            box_err.set_valign(Align::Center);
                            box_err.set_halign(Align::Center);
                            box_err.set_vexpand(true);
                            let lbl = Label::new(Some(&format!("Display unavailable: {err}")));
                            lbl.add_css_class("warn-banner");
                            lbl.set_wrap(true);
                            box_err.append(&lbl);
                            host.append(&box_err);
                        }
                    }
                });
            }

            // Load Edit VM panel lazily when the Edit tab is visible or VM selection changed.
            let should_load_edit = {
                let s = st.borrow();
                s.active_tab == "edit" && s.loaded_edit_uuid.as_deref() != Some(vm.uuid.as_str())
            };
            if should_load_edit
                && let Some(backend) = backend_opt.clone()
                && let Some(win) = win_weak_detail.upgrade()
            {
                st.borrow_mut().loaded_edit_uuid = Some(vm.uuid.clone());
                crate::edit_vm::populate_edit_panel(
                    &det.edit_host,
                    win.upcast_ref::<gtk4::Window>(),
                    backend,
                    vm.uuid.clone(),
                    Rc::clone(&err_detail),
                );
            }
            let should_load_snap = {
                let s = st.borrow();
                s.active_tab == "snapshots"
                    && s.loaded_snap_uuid.as_deref() != Some(vm.uuid.as_str())
            };
            if should_load_snap
                && let Some(backend) = backend_opt
                && let Some(win) = win_weak_detail.upgrade()
            {
                st.borrow_mut().loaded_snap_uuid = Some(vm.uuid.clone());
                crate::snapshots::populate_snapshots_panel(
                    &det.snap_host,
                    win.upcast_ref::<gtk4::Window>(),
                    backend,
                    vm.uuid.clone(),
                    vm.name.clone(),
                    Rc::clone(&err_detail),
                );
            }
        })
    };

    // Helper to refresh the sidebar list & empty state.
    let refresh_sidebar: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let lb = list_box.downgrade();
        let ss = sidebar_stack.downgrade();
        let ref_det = Rc::clone(&refresh_detail);
        Rc::new(move || {
            let Some(lb) = lb.upgrade() else { return };
            let Some(ss) = ss.upgrade() else { return };
            let row_to_select = {
                let mut st_mut = st.borrow_mut();
                if st_mut.vms.is_empty() {
                    ss.set_visible_child_name("empty");
                    st_mut.selected_uuid = None;
                    None
                } else {
                    ss.set_visible_child_name("list");
                    let vms_clone = st_mut.vms.clone();
                    let stats_clone = st_mut.stats.clone();
                    let filter_clone = st_mut.filter.clone();
                    let AppState {
                        ref mut rows,
                        ref mut row_order,
                        ..
                    } = *st_mut;
                    let target = sync_vm_list(
                        &lb,
                        rows,
                        row_order,
                        &vms_clone,
                        &stats_clone,
                        &filter_clone,
                    );
                    if let Some(ref r) = target {
                        st_mut.selected_uuid = Some(r.widget_name().to_string());
                    } else if let Some(sel) = lb.selected_row() {
                        st_mut.selected_uuid = Some(sel.widget_name().to_string());
                    }
                    target
                }
            };
            if let Some(row) = row_to_select {
                lb.select_row(Some(&row));
            }
            ref_det();
        })
    };

    // Stats ticks (1 Hz while visible and a VM is active) update only the numbers. The one
    // exception is a running, selected VM whose screen is not open yet (a failed open leaves it
    // that way): the full details refresh retries the connect, as it did on every tick before.
    let refresh_stats: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let det = Rc::clone(&details);
        let ref_det = Rc::clone(&refresh_detail);
        Rc::new(move || {
            let retry_display = {
                let st_ref = st.borrow();
                sync_row_metrics(&st_ref.rows, &st_ref.vms, &st_ref.stats);
                let selected = st_ref.selected_vm();
                if let Some(vm) = selected {
                    apply_detail_stats(&det, vm, st_ref.stats.get(&vm.uuid).copied());
                }
                !bench_any
                    && display_connect_pending(
                        selected,
                        st_ref.active_display.as_ref().map(|(u, _)| u.as_str()),
                        st_ref.connecting_display_uuid.as_deref(),
                    )
            };
            if retry_display {
                ref_det();
            }
        })
    };

    // Selection change in sidebar
    {
        let st = Rc::clone(&state);
        let ref_det = Rc::clone(&refresh_detail);
        list_box.connect_row_selected(move |_, row| {
            let next_uuid = row.map(|r| r.widget_name().to_string());
            let changed = {
                let Ok(mut st_mut) = st.try_borrow_mut() else {
                    return;
                };
                if st_mut.selected_uuid != next_uuid {
                    st_mut.selected_uuid = next_uuid;
                    true
                } else {
                    false
                }
            };
            if changed {
                ref_det();
            }
        });
    }

    // Search filter
    {
        let st = Rc::clone(&state);
        let ref_sb = Rc::clone(&refresh_sidebar);
        search.connect_search_changed(move |entry| {
            st.borrow_mut().filter = entry.text().to_string();
            ref_sb();
        });
    }

    // Tab switching helper
    let switch_tab: Rc<dyn Fn(&str)> = {
        let st = Rc::clone(&state);
        let det = Rc::clone(&details);
        let ref_det = Rc::clone(&refresh_detail);
        Rc::new(move |tab: &str| {
            st.borrow_mut().active_tab = tab.to_string();
            det.tab_stack.set_visible_child_name(tab);
            for (btn, name) in [
                (&det.tab_screen_btn, "screen"),
                (&det.tab_edit_btn, "edit"),
                (&det.tab_snap_btn, "snapshots"),
            ] {
                if name == tab {
                    btn.add_css_class("active-tab");
                } else {
                    btn.remove_css_class("active-tab");
                }
            }
            ref_det();
        })
    };

    {
        let sw = Rc::clone(&switch_tab);
        details
            .tab_screen_btn
            .connect_clicked(move |_| sw("screen"));
    }
    {
        let sw = Rc::clone(&switch_tab);
        details.tab_edit_btn.connect_clicked(move |_| sw("edit"));
    }
    {
        let sw = Rc::clone(&switch_tab);
        details
            .tab_snap_btn
            .connect_clicked(move |_| sw("snapshots"));
    }

    // One-click banner recovery button (never silent — explicit user click).
    {
        let st = Rc::clone(&state);
        let pending = Rc::clone(&pending_banner_fix);
        let err_cb = Rc::clone(&show_error);
        let sw = Rc::clone(&switch_tab);
        let b_box = banner_box.downgrade();
        let b_fix = banner_fix_btn.downgrade();
        banner_fix_btn.connect_clicked(move |_| {
            let Some(fix) = pending.borrow().clone() else {
                return;
            };
            let Some(backend) = st.borrow().backend.clone() else {
                return;
            };
            if let Some(btn) = b_fix.upgrade() {
                btn.set_sensitive(false);
                btn.set_label("Applying...");
            }
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let res: vmui_core::CoreResult<Option<(String, GrantedAcl)>> = match fix {
                    PendingBannerFix::GpuDisplay {
                        uuid,
                        enable_gl,
                        rendernode,
                        ..
                    } => (|| {
                        let xml = backend
                            .get_vm_xml(&uuid, true)
                            .or_else(|_| backend.get_vm_xml(&uuid, false))?;
                        let patched = patch_graphics_3d_gl(&xml, enable_gl, rendernode.as_deref())?;
                        backend.define_vm_xml(&patched, true)?;
                        backend.start_vm(&uuid)?;
                        Ok(None)
                    })(),
                    PendingBannerFix::IsoReadAcl {
                        uuid, file_path, ..
                    } => (|| {
                        let granted = grant_qemu_file_read_acl(&file_path)?;
                        info!("{}", granted.summary);
                        backend.start_vm(&uuid)?;
                        Ok(Some((uuid, granted)))
                    })(),
                };
                let _ = tx.send_blocking(res);
            });
            let st_done = Rc::clone(&st);
            let err_cb = Rc::clone(&err_cb);
            let sw = Rc::clone(&sw);
            let b_box = b_box.clone();
            let b_fix = b_fix.clone();
            let pending = Rc::clone(&pending);
            glib::spawn_future_local(async move {
                match rx.recv().await {
                    Ok(Ok(granted_opt)) => {
                        if let Some((uuid, grant)) = granted_opt {
                            let snapshot = {
                                let mut s = st_done.borrow_mut();
                                s.granted_acls.entry(uuid).or_default().push(grant);
                                s.granted_acls.clone()
                            };
                            std::thread::spawn(move || {
                                let _ = save_persisted_acl_grants(&snapshot);
                            });
                        }
                        *pending.borrow_mut() = None;
                        if let Some(btn) = b_fix.upgrade() {
                            btn.set_visible(false);
                        }
                        if let Some(b) = b_box.upgrade() {
                            b.set_visible(false);
                        }
                        sw("screen");
                    }
                    Ok(Err(e)) => {
                        err_cb(format!("Recovery failed: {e}"));
                    }
                    Err(_) => {}
                }
            });
        });
    }

    // Spawn a backend action off the UI thread and surface any error in the banner.
    let run_vm_action = {
        let st = Rc::clone(&state);
        let err_cb = Rc::clone(&show_error);
        let rec_cb = Rc::clone(&show_banner_recovery);
        let sw_cb = Rc::clone(&switch_tab);
        let b_box = banner_box.downgrade();
        let b_fix = banner_fix_btn.downgrade();
        let pending = Rc::clone(&pending_banner_fix);
        Rc::new(
            move |op: fn(&dyn Backend, &str) -> vmui_core::CoreResult<()>, open_screen: bool| {
                let (backend, uuid) = {
                    let s = st.borrow();
                    (s.backend.clone(), s.selected_uuid.clone())
                };
                let (Some(backend), Some(uuid)) = (backend, uuid) else {
                    return;
                };
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let res = op(backend.as_ref(), &uuid);
                    let err_outcome: Option<(String, Option<PendingBannerFix>)> =
                        if let Err(ref e) = res {
                            let msg = e.to_string();
                            if msg.contains("EGL_NOT_INITIALIZED")
                                || msg.contains("render node init failed")
                            {
                                let nodes = detect_render_nodes();
                                let current_rn = backend
                                    .get_vm_xml(&uuid, true)
                                    .ok()
                                    .and_then(|x| parse_vm_config(&uuid, &x).ok())
                                    .and_then(|c| c.graphics_rendernode);
                                let mesa = nodes
                                    .iter()
                                    .filter(|n| n.supports_virgl_dmabuf())
                                    .min_by_key(|n| (!n.is_boot_vga, n.path.clone()));
                                let fix = if let Some(node) = mesa
                                    && current_rn.as_deref()
                                        != Some(node.path.to_string_lossy().as_ref())
                                {
                                    let path = node.path.to_string_lossy().to_string();
                                    PendingBannerFix::GpuDisplay {
                                        uuid: uuid.clone(),
                                        enable_gl: true,
                                        rendernode: Some(path.clone()),
                                        button_label: format!(
                                            "Use {} ({path}) & Start",
                                            node.vendor_name
                                        ),
                                    }
                                } else {
                                    PendingBannerFix::GpuDisplay {
                                        uuid: uuid.clone(),
                                        enable_gl: false,
                                        rendernode: None,
                                        button_label: "Switch to 2D D-Bus SHM & Start".to_string(),
                                    }
                                };
                                Some((msg, Some(fix)))
                            } else if extract_permission_denied_path(&msg).is_some() {
                                let xml_opt = backend
                                    .get_vm_xml(&uuid, true)
                                    .or_else(|_| backend.get_vm_xml(&uuid, false))
                                    .ok();
                                Some(classify_permission_denied_recovery(
                                    &uuid,
                                    xml_opt.as_deref(),
                                    &msg,
                                ))
                            } else {
                                Some((msg, None))
                            }
                        } else {
                            None
                        };
                    let _ = tx.send_blocking((res.is_ok(), err_outcome));
                });
                let err_cb = Rc::clone(&err_cb);
                let rec_cb = Rc::clone(&rec_cb);
                let sw_cb = Rc::clone(&sw_cb);
                let b_box = b_box.clone();
                let b_fix = b_fix.clone();
                let pending = Rc::clone(&pending);
                glib::spawn_future_local(async move {
                    match rx.recv().await {
                        Ok((true, _)) => {
                            *pending.borrow_mut() = None;
                            if let Some(btn) = b_fix.upgrade() {
                                btn.set_visible(false);
                            }
                            if let Some(b) = b_box.upgrade() {
                                b.set_visible(false);
                            }
                            if open_screen {
                                sw_cb("screen");
                            }
                        }
                        Ok((false, Some((msg, Some(fix))))) => {
                            rec_cb(msg, fix);
                        }
                        Ok((false, Some((msg, None)))) => err_cb(msg),
                        _ => {}
                    }
                });
            },
        )
    };

    // Automatic Windows install: ask for the account, build + attach the answer disc off the
    // UI thread, then start through `run_vm_action` so start-failure recovery keeps working.
    let begin_auto_install: Rc<dyn Fn(String, String)> = {
        let win_weak = window.downgrade();
        let st = Rc::clone(&state);
        let run = Rc::clone(&run_vm_action);
        let err_cb = Rc::clone(&show_error);
        Rc::new(move |uuid: String, vm_name: String| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let Some(backend) = st.borrow().backend.clone() else {
                err_cb("Not connected to libvirt yet.".into());
                return;
            };
            let st = Rc::clone(&st);
            let run = Rc::clone(&run);
            let err_cb = Rc::clone(&err_cb);
            crate::account_dialog::open_windows_account_dialog(&win, &vm_name, move |account| {
                let (tx, rx) = async_channel::bounded(1);
                let backend_bg = Arc::clone(&backend);
                let uuid_bg = uuid.clone();
                std::thread::spawn(move || {
                    let res = prepare_auto_install(backend_bg.as_ref(), &uuid_bg, account);
                    let _ = tx.send_blocking(res);
                });
                let st = Rc::clone(&st);
                let run = Rc::clone(&run);
                let err_cb = Rc::clone(&err_cb);
                let uuid = uuid.clone();
                glib::spawn_future_local(async move {
                    match rx.recv().await {
                        Ok(Ok(_media)) => {
                            st.borrow_mut().selected_uuid = Some(uuid);
                            run(|b, id| b.start_vm(id), true);
                        }
                        Ok(Err(e)) => err_cb(format!(
                            "Could not prepare the automatic Windows install: {e}"
                        )),
                        Err(_) => {}
                    }
                });
            });
        })
    };

    // Wire power controls
    {
        let st = Rc::clone(&state);
        let run = Rc::clone(&run_vm_action);
        let begin = Rc::clone(&begin_auto_install);
        details.start_btn.connect_clicked(move |_| {
            let (is_paused, awaiting_account) = {
                let s = st.borrow();
                let vm = s.selected_vm();
                (
                    vm.is_some_and(|v| v.state == VmState::Paused),
                    vm.filter(|v| {
                        !v.state.is_active()
                            && v.auto_install
                                .as_ref()
                                .is_some_and(|a| a.state == AutoInstallState::Pending)
                    })
                    .map(|v| (v.uuid.clone(), v.name.clone())),
                )
            };
            if is_paused {
                run(|b, id| b.resume_vm(id), true);
            } else if let Some((uuid, name)) = awaiting_account {
                begin(uuid, name);
            } else {
                run(|b, id| b.start_vm(id), true);
            }
        });
    }
    {
        let run = Rc::clone(&run_vm_action);
        details
            .shutdown_btn
            .connect_clicked(move |_| run(|b, id| b.shutdown_vm(id), false));
    }
    {
        let run = Rc::clone(&run_vm_action);
        details
            .reboot_btn
            .connect_clicked(move |_| run(|b, id| b.reboot_vm(id), false));
    }
    {
        let st = Rc::clone(&state);
        let run = Rc::clone(&run_vm_action);
        details.pause_btn.connect_clicked(move |_| {
            let is_paused = st
                .borrow()
                .selected_vm()
                .map(|v| v.state == VmState::Paused)
                .unwrap_or(false);
            if is_paused {
                run(|b, id| b.resume_vm(id), true);
            } else {
                run(|b, id| b.pause_vm(id), false);
            }
        });
    }
    {
        let run = Rc::clone(&run_vm_action);
        details
            .save_btn
            .connect_clicked(move |_| run(|b, id| b.save_vm_state(id), false));
    }
    {
        let win_weak = window.downgrade();
        let st = Rc::clone(&state);
        let run = Rc::clone(&run_vm_action);
        details.force_off_btn.connect_clicked(move |_| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let name = st
                .borrow()
                .selected_vm()
                .map(|v| v.name.clone())
                .unwrap_or_else(|| "this VM".into());
            let run = Rc::clone(&run);
            confirm_action(
                &win,
                &format!("Force off '{name}'?"),
                "Forcing power off cuts power immediately like unplugging a machine. Unsaved data in the guest may be lost.",
                "Force Off",
                true,
                move || run(|b, id| b.force_off_vm(id), false),
            );
        });
    }
    {
        let win_weak = window.downgrade();
        let st = Rc::clone(&state);
        let err_cb = Rc::clone(&show_error);
        details.delete_btn.connect_clicked(move |_| {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let (backend, vm) = {
                let s = st.borrow();
                (s.backend.clone(), s.selected_vm().cloned())
            };
            let (Some(backend), Some(vm)) = (backend, vm) else {
                return;
            };
            let err_cb = Rc::clone(&err_cb);
            let st_del = Rc::clone(&st);
            let vm_uuid = vm.uuid.clone();
            confirm_delete_vm(&win, &vm, move |opts| {
                let backend = Arc::clone(&backend);
                let uuid = vm_uuid.clone();
                let (grants_to_revoke, updated_acl_grants, updated_clip_prefs) = {
                    let mut s = st_del.borrow_mut();
                    let removed_clip = s.clipboard_enabled_vms.remove(&uuid);
                    let clip_snapshot = removed_clip.then(|| s.clipboard_enabled_vms.clone());
                    let removed = s.granted_acls.remove(&uuid);
                    let acl_snapshot = removed.as_ref().map(|_| s.granted_acls.clone());
                    // Keep any path still referenced by another VM's active grant.
                    let to_revoke: Vec<GrantedAcl> = removed
                        .unwrap_or_default()
                        .into_iter()
                        .map(|mut g| {
                            g.paths.retain(|p| {
                                !s.granted_acls.values().flatten().any(|other| {
                                    other.qemu_user == g.qemu_user && other.paths.contains(p)
                                })
                            });
                            g
                        })
                        .filter(|g| !g.paths.is_empty())
                        .collect();
                    (to_revoke, acl_snapshot, clip_snapshot)
                };
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let res = backend.delete_vm(&uuid, opts);
                    if res.is_ok() {
                        for grant in &grants_to_revoke {
                            revoke_qemu_acl(&grant.qemu_user, &grant.paths);
                        }
                        if let Some(acl_map) = updated_acl_grants {
                            let _ = save_persisted_acl_grants(&acl_map);
                        }
                        if let Some(clip_set) = updated_clip_prefs {
                            let _ = save_clipboard_enabled_uuids(&clip_set);
                        }
                    }
                    let _ = tx.send_blocking(res);
                });
                let err_cb = Rc::clone(&err_cb);
                glib::spawn_future_local(async move {
                    if let Ok(Err(e)) = rx.recv().await {
                        err_cb(e.to_string());
                    }
                });
            });
        });
    }

    // Open Create VM wizard helper (used by + New VM, empty state CTA, and Ctrl+N)
    let open_wizard: Rc<dyn Fn()> = {
        let win_weak = window.downgrade();
        let st = Rc::clone(&state);
        let settings_wiz = Rc::clone(&settings_state);
        let err_cb = Rc::clone(&show_error);
        let rec_cb = Rc::clone(&show_banner_recovery);
        let sw = Rc::clone(&switch_tab);
        Rc::new(move || {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let Some(backend) = st.borrow().backend.clone() else {
                err_cb("Not connected to libvirt yet.".into());
                return;
            };
            let defaults = settings_wiz.borrow().clone();
            let st_sel = Rc::clone(&st);
            let sw_sel = Rc::clone(&sw);
            let err_sel = Rc::clone(&err_cb);
            let rec_sel = Rc::clone(&rec_cb);
            let backend_after = Arc::clone(&backend);
            let begin = Rc::clone(&begin_auto_install);
            crate::create_wizard::open_create_vm_wizard(
                &win,
                backend,
                &defaults,
                move |new_uuid, start_error, account_prompt| {
                    st_sel.borrow_mut().selected_uuid = Some(new_uuid.clone());
                    if let Some(vm_name) = account_prompt {
                        begin(new_uuid, vm_name);
                        return;
                    }
                    if let Some(err) = start_error {
                        let base_msg = format!("VM created, but failed to start: {err}");
                        if extract_permission_denied_path(&err).is_some() {
                            let (tx, rx) = async_channel::bounded(1);
                            let b = Arc::clone(&backend_after);
                            let u = new_uuid.clone();
                            let msg_bg = base_msg.clone();
                            std::thread::spawn(move || {
                                let xml_opt = b
                                    .get_vm_xml(&u, true)
                                    .or_else(|_| b.get_vm_xml(&u, false))
                                    .ok();
                                let _ = tx.send_blocking(classify_permission_denied_recovery(
                                    &u,
                                    xml_opt.as_deref(),
                                    &msg_bg,
                                ));
                            });
                            let rec_bg = Rc::clone(&rec_sel);
                            let err_bg = Rc::clone(&err_sel);
                            glib::spawn_future_local(async move {
                                if let Ok((msg, fix)) = rx.recv().await {
                                    if let Some(fix) = fix {
                                        rec_bg(msg, fix);
                                    } else {
                                        err_bg(msg);
                                    }
                                }
                            });
                        } else {
                            err_sel(base_msg);
                        }
                    } else {
                        sw_sel("screen");
                    }
                },
            );
        })
    };

    // Reusable Setup Check & Settings modal helpers
    let open_setup: Rc<dyn Fn()> = {
        let win_weak = window.downgrade();
        let st = Rc::clone(&state);
        Rc::new(move || {
            if let Some(win) = win_weak.upgrade() {
                let (b, err) = {
                    let s = st.borrow();
                    (s.backend.clone(), s.connection_error.clone())
                };
                crate::setup_dialog::open_setup_check_dialog(&win, b, err);
            }
        })
    };

    let open_shortcuts: Rc<dyn Fn()> = {
        let win_weak = window.downgrade();
        Rc::new(move || {
            if let Some(win) = win_weak.upgrade() {
                show_shortcuts_dialog(&win);
            }
        })
    };

    let open_settings: Rc<dyn Fn()> = {
        let win_weak = window.downgrade();
        let settings_dlg = Rc::clone(&settings_state);
        let st_dlg = Rc::clone(&state);
        let uri_dlg = uri.clone();
        let setup_cb = Rc::clone(&open_setup);
        let keys_cb = Rc::clone(&open_shortcuts);
        let settings_btn_w = settings_btn.downgrade();
        Rc::new(move || {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let btn_clear = settings_btn_w.clone();
            crate::settings_dialog::open_settings_dialog(
                &win,
                Rc::clone(&settings_dlg),
                st_dlg.borrow().backend.clone(),
                uri_dlg.clone(),
                Rc::clone(&setup_cb),
                Rc::clone(&keys_cb),
                Rc::new(move || {
                    if let Some(b) = btn_clear.upgrade() {
                        b.set_label("Settings");
                        b.remove_css_class("update-badge-btn");
                    }
                }),
            );
        })
    };

    // Header shortcuts & wizard buttons
    {
        let cb = Rc::clone(&open_shortcuts);
        shortcuts_btn.connect_clicked(move |_| cb());
    }
    {
        let open = Rc::clone(&open_wizard);
        new_vm_btn.connect_clicked(move |_| open());
    }
    {
        let open = Rc::clone(&open_wizard);
        empty_cta.connect_clicked(move |_| open());
    }
    {
        let cb = Rc::clone(&open_setup);
        setup_btn.connect_clicked(move |_| cb());
    }
    {
        let cb = Rc::clone(&open_settings);
        settings_btn.connect_clicked(move |_| cb());
    }

    // Tear down active display and libvirt worker cleanly when window closes.
    {
        let st_close = Rc::clone(&state);
        window.connect_close_request(move |_| {
            let mut s = st_close.borrow_mut();
            if let Some((_, disp)) = s.active_display.take() {
                disp.disconnect();
            }
            if let Some(b) = s.backend.take() {
                b.set_stats_visible(false);
            }
            glib::Propagation::Proceed
        });
    }

    // Global keyboard shortcuts
    let key_ctrl = EventControllerKey::new();
    {
        let search_weak = search.downgrade();
        let side_weak = sidebar.downgrade();
        let win_weak = window.downgrade();
        let sw = Rc::clone(&switch_tab);
        let toggle_fs = Rc::clone(&toggle_fullscreen);
        let open_wiz = Rc::clone(&open_wizard);
        let open_set = Rc::clone(&open_settings);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let alt = mods.contains(gdk::ModifierType::ALT_MASK);
            if ctrl && key == gdk::Key::comma {
                open_set();
                return glib::Propagation::Stop;
            }
            if ctrl && (key == gdk::Key::b || key == gdk::Key::B) {
                if let Some(s) = side_weak.upgrade() {
                    s.set_visible(!s.is_visible());
                }
                return glib::Propagation::Stop;
            }
            if ctrl && (key == gdk::Key::n || key == gdk::Key::N) {
                open_wiz();
                return glib::Propagation::Stop;
            }
            if ctrl && (key == gdk::Key::f || key == gdk::Key::F) {
                if let Some(s) = search_weak.upgrade() {
                    let _ = s.grab_focus();
                }
                return glib::Propagation::Stop;
            }
            if alt && key == gdk::Key::_1 {
                sw("screen");
                return glib::Propagation::Stop;
            }
            if alt && key == gdk::Key::_2 {
                sw("edit");
                return glib::Propagation::Stop;
            }
            if alt && key == gdk::Key::_3 {
                sw("snapshots");
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::question && !ctrl && !alt {
                if let Some(w) = win_weak.upgrade() {
                    show_shortcuts_dialog(&w);
                }
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::F11 {
                toggle_fs();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    window.add_controller(key_ctrl);

    // Optional non-blocking background update check on startup (opt-in, off by default).
    if !bench_any && settings_state.borrow().check_updates_on_startup {
        let repo_bg = detect_repo_dir(&settings_state.borrow());
        let (utx, urx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = utx.send_blocking(check_for_updates(repo_bg.as_deref()));
        });
        let settings_btn_w = settings_btn.downgrade();
        glib::spawn_future_local(async move {
            if let Ok(Ok(st)) = urx.recv().await
                && st.update_available
                && let Some(b) = settings_btn_w.upgrade()
            {
                b.set_label("Settings · Update");
                b.add_css_class("update-badge-btn");
                let latest = st
                    .latest_version
                    .as_deref()
                    .map(|v| format!("v{v}"))
                    .unwrap_or_else(|| "new commits".into());
                b.set_tooltip_text(Some(&format!(
                    "{APP_NAME} update available ({latest}) — open Settings to install (Ctrl+,)"
                )));
            }
        });
    }

    // Connect libvirt off the UI thread
    let (conn_tx, conn_rx) = async_channel::bounded(1);
    let uri_bg = uri.clone();
    std::thread::spawn(move || {
        let _ = conn_tx.send_blocking(LibvirtBackend::connect(uri_bg));
    });

    let conn_pill_weak = conn_pill.downgrade();
    let win_weak = window.downgrade();
    let st_async = Rc::clone(&state);
    let ref_sb = Rc::clone(&refresh_sidebar);
    let ref_stats = Rc::clone(&refresh_stats);
    let err_async = Rc::clone(&show_error);
    let uri_label = uri;

    glib::spawn_future_local(async move {
        let backend: Arc<dyn Backend> = match conn_rx.recv().await {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                let msg = e.to_string();
                st_async.borrow_mut().connection_error = Some(msg.clone());
                if let Some(p) = conn_pill_weak.upgrade() {
                    p.set_text(&format!("Disconnected ({uri_label})"));
                }
                err_async(format!("Could not connect to {uri_label}: {msg}"));
                if let Some(win) = win_weak.upgrade() {
                    crate::setup_dialog::open_setup_check_dialog(&win, None, Some(msg));
                }
                return;
            }
            Err(_) => return,
        };

        st_async.borrow_mut().backend = Some(Arc::clone(&backend));
        if let Some(p) = conn_pill_weak.upgrade() {
            p.set_text(&uri_label);
        }

        // First-start Setup Check (only opens automatically on first run; skipped in benchmarks).
        if !bench_any
            && crate::setup_dialog::is_first_start()
            && let Some(win) = win_weak.upgrade()
        {
            crate::setup_dialog::open_setup_check_dialog(&win, Some(Arc::clone(&backend)), None);
        }

        // Visibility-gated stats: pause completely when hidden or minimized (~0% idle CPU).
        let is_visible_flag = Rc::new(Cell::new(true));
        backend.set_stats_visible(true);
        if let Some(win) = win_weak.upgrade() {
            let b_hide = Arc::clone(&backend);
            let f_hide = Rc::clone(&is_visible_flag);
            win.connect_hide(move |_| {
                f_hide.set(false);
                b_hide.set_stats_visible(false);
            });
            let b_show = Arc::clone(&backend);
            let f_show = Rc::clone(&is_visible_flag);
            win.connect_show(move |_| {
                f_show.set(true);
                b_show.set_stats_visible(true);
            });
            if let Some(surface) = win.surface()
                && let Ok(toplevel) = surface.downcast::<gdk::Toplevel>()
            {
                let b_min = Arc::clone(&backend);
                let f_min = Rc::clone(&is_visible_flag);
                toplevel.connect_state_notify(move |t| {
                    let minimized = t.state().contains(gdk::ToplevelState::MINIMIZED);
                    let visible = !minimized;
                    if f_min.get() != visible {
                        f_min.set(visible);
                        b_min.set_stats_visible(visible);
                    }
                });
            }
        }

        let mut logged_startup = false;
        let mut have_prev_list = false;
        let events = backend.events();
        while let Ok(ev) = events.recv().await {
            let ui_start = Instant::now();
            let scope = refresh_scope(&ev);
            match ev {
                BackendEvent::DomainListUpdated(vms) => {
                    let count = vms.len();
                    let actions = {
                        let s = st_async.borrow();
                        plan_auto_install_actions(have_prev_list.then_some(s.vms.as_slice()), &vms)
                    };
                    have_prev_list = true;
                    st_async.borrow_mut().vms = vms;
                    for action in actions {
                        run_auto_install_action(&backend, &st_async, &err_async, action);
                    }
                    ref_sb();
                    if !logged_startup {
                        logged_startup = true;
                        let elapsed_ms = startup_at.elapsed().as_secs_f64() * 1000.0;
                        let rss_mb = current_rss_mb();
                        info!(
                            "startup to usable VM list: {elapsed_ms:.1} ms ({count} VMs, RSS {rss_mb:.1} MB)"
                        );
                        if bench_startup {
                            println!(
                                "BENCH startup_ms={elapsed_ms:.1} rss_mb={rss_mb:.1} vms={count}"
                            );
                            if let Some(win) = win_weak.upgrade() {
                                glib::idle_add_local_once(move || {
                                    win.close();
                                });
                            }
                            break;
                        }
                        if bench_idle {
                            start_idle_bench(win_weak.clone());
                        }
                    }
                }
                BackendEvent::StatsUpdated(map) => {
                    st_async.borrow_mut().stats = map;
                }
                BackendEvent::DomainLifecycle { .. } => {}
                BackendEvent::BackendError(msg) => err_async(msg),
            }
            if scope == RefreshScope::StatsOnly {
                ref_stats();
            }
            let ui_ms = ui_start.elapsed().as_secs_f64() * 1000.0;
            if ui_ms > 8.0 {
                warn!("UI thread event handler took {ui_ms:.2} ms (> 8 ms target)");
            }
        }
    });

    window
}

fn classify_permission_denied_recovery(
    uuid: &str,
    vm_xml: Option<&str>,
    err_msg: &str,
) -> (String, Option<PendingBannerFix>) {
    let Some(file_path) = extract_permission_denied_path(err_msg) else {
        return (err_msg.to_string(), None);
    };
    let is_declared_readonly_media =
        vm_xml.is_some_and(|xml| xml_has_readonly_media_path(xml, &file_path));
    if !is_declared_readonly_media {
        let banner = format!(
            "{err_msg}\nVKing only offers one-click read ACL grants for read-only media \
             (<disk device='cdrom'> or <readonly/>) explicitly listed in the VM's XML.\n\
             Move the file into {DEFAULT_STORAGE_DIR}/ if QEMU should access it."
        );
        return (banner, None);
    }
    match check_qemu_acl_eligibility(&file_path) {
        Ok((qemu_user, _)) => {
            let fname = file_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| file_path.display().to_string());
            let banner = format!(
                "{err_msg}\nYou can grant dedicated QEMU account '{qemu_user}' read-only access to '{}' \
                 (or move the file into {DEFAULT_STORAGE_DIR}).",
                file_path.display()
            );
            let fix = PendingBannerFix::IsoReadAcl {
                uuid: uuid.to_string(),
                file_path,
                button_label: format!("Grant '{qemu_user}' read access to '{fname}' & Start"),
            };
            (banner, Some(fix))
        }
        Err(reason) => {
            let banner = format!(
                "{err_msg}\n{reason}\nSafe command: sudo mv '{}' {DEFAULT_STORAGE_DIR}/",
                file_path.display()
            );
            (banner, None)
        }
    }
}

/// How much of the window a backend event refreshes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefreshScope {
    /// Rebuild list structure, pills, buttons, notes and the details panel.
    Full,
    /// Update only the metric numbers in the list rows and the details panel.
    StatsOnly,
    Nothing,
}

fn refresh_scope(ev: &BackendEvent) -> RefreshScope {
    match ev {
        BackendEvent::DomainListUpdated(_) => RefreshScope::Full,
        BackendEvent::StatsUpdated(_) => RefreshScope::StatsOnly,
        BackendEvent::DomainLifecycle { .. } | BackendEvent::BackendError(_) => {
            RefreshScope::Nothing
        }
    }
}

/// True when `vm` is running but its screen is neither shown nor being opened.
fn display_connect_pending(
    vm: Option<&VmSummary>,
    active_uuid: Option<&str>,
    connecting_uuid: Option<&str>,
) -> bool {
    vm.is_some_and(|vm| {
        vm.state.is_running()
            && active_uuid != Some(vm.uuid.as_str())
            && connecting_uuid != Some(vm.uuid.as_str())
    })
}

/// Write one VM's CPU, RAM, disk and network numbers into the details panel.
fn apply_detail_stats(det: &DetailWidgets, vm: &VmSummary, stats: Option<VmStats>) {
    let s = stats.unwrap_or_default();
    if vm.state.is_running() {
        det.cpu_val.set_text(&format!("{:.1}%", s.cpu_percent));
        det.ram_val.set_text(&format!(
            "{} / {}",
            format_mib(s.ram_used_mib),
            format_mib(vm.memory_mib)
        ));
        det.disk_val.set_text(&format!(
            "R {} · W {}",
            format_rate(s.disk_read_bps),
            format_rate(s.disk_write_bps)
        ));
        det.net_val.set_text(&format!(
            "↓ {} · ↑ {}",
            format_rate(s.net_rx_bps),
            format_rate(s.net_tx_bps)
        ));
    } else {
        det.cpu_val.set_text("—");
        det.ram_val
            .set_text(&format!("0 / {}", format_mib(vm.memory_mib)));
        det.disk_val.set_text("—");
        det.net_val.set_text("—");
    }
}

/// `--bench-idle`: settle for 8 s (past the empty-state float, 2 x 2.8 s), measure process CPU
/// over 10 s with the window open, print one `BENCH` line and close the window.
fn start_idle_bench(win_weak: glib::WeakRef<ApplicationWindow>) {
    const SETTLE: Duration = Duration::from_secs(8);
    const MEASURE_SECS: u64 = 10;
    glib::timeout_add_local_once(SETTLE, move || {
        let cpu_start = crate::bench::process_cpu_time();
        let wall_start = Instant::now();
        glib::timeout_add_local_once(Duration::from_secs(MEASURE_SECS), move || {
            let cpu = crate::bench::process_cpu_time().saturating_sub(cpu_start);
            let percent = crate::bench::cpu_percent(cpu, wall_start.elapsed());
            println!(
                "BENCH idle_cpu_percent={percent:.2} rss_mb={:.1} seconds={MEASURE_SECS}",
                current_rss_mb()
            );
            if let Some(win) = win_weak.upgrade() {
                win.close();
            }
        });
    });
}

fn current_rss_mb() -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:")
                    && let Some(kib_str) = rest.split_whitespace().next()
                    && let Ok(kib) = kib_str.parse::<f64>()
                {
                    return kib / 1024.0;
                }
            }
        }
        0.0
    }
    #[cfg(target_os = "macos")]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `getrusage(RUSAGE_SELF, ...)` writes into valid `usage` memory.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } == 0 {
            // On macOS, `ru_maxrss` is reported in bytes.
            return usage.ru_maxrss as f64 / (1024.0 * 1024.0);
        }
        0.0
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0.0
    }
}

/// Run one automatic-install transition on a worker thread (deduplicated per VM). Boot key
/// presses continue after the transition is recorded, so the VM is not held in flight for them.
fn run_auto_install_action(
    backend: &Arc<dyn Backend>,
    state: &Rc<RefCell<AppState>>,
    show_error: &Rc<dyn Fn(String)>,
    action: AutoInstallAction,
) {
    let uuid = match &action {
        AutoInstallAction::MarkInstalling { uuid, .. } | AutoInstallAction::Finish { uuid } => {
            uuid.clone()
        }
    };
    if !state
        .borrow_mut()
        .auto_install_inflight
        .insert(uuid.clone())
    {
        return;
    }
    let backend_bg = Arc::clone(backend);
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || match action {
        AutoInstallAction::MarkInstalling {
            uuid,
            send_boot_keys,
        } => {
            let _ = tx.send_blocking(mark_installing(backend_bg.as_ref(), &uuid));
            if send_boot_keys {
                send_boot_keypresses(backend_bg.as_ref(), &uuid);
            }
        }
        AutoInstallAction::Finish { uuid } => {
            let _ = tx.send_blocking(finish_auto_install(backend_bg.as_ref(), &uuid));
        }
    });
    let st = Rc::clone(state);
    let err_cb = Rc::clone(show_error);
    glib::spawn_future_local(async move {
        if let Ok(res) = rx.recv().await {
            st.borrow_mut().auto_install_inflight.remove(&uuid);
            if let Err(e) = res {
                err_cb(format!("Automatic Windows install: {e}"));
            }
        }
    });
}

fn clear_box(container: &GtkBox) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn metric_chip(title: &str) -> (GtkBox, Label) {
    let chip = GtkBox::new(Orientation::Vertical, 2);
    chip.add_css_class("metric-chip");
    chip.set_hexpand(true);

    let k = Label::new(Some(title));
    k.add_css_class("mono-sm");
    k.set_halign(Align::Start);
    k.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    k.set_width_chars(0);

    let v = Label::new(Some("—"));
    v.add_css_class("mono");
    v.set_halign(Align::Start);
    v.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    v.set_width_chars(0);

    chip.append(&k);
    chip.append(&v);
    (chip, v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_ticks_refresh_only_the_numbers() {
        assert_eq!(
            refresh_scope(&BackendEvent::StatsUpdated(HashMap::new())),
            RefreshScope::StatsOnly
        );
    }

    #[test]
    fn domain_list_changes_refresh_everything() {
        assert_eq!(
            refresh_scope(&BackendEvent::DomainListUpdated(Vec::new())),
            RefreshScope::Full
        );
    }

    fn vm(state: VmState) -> VmSummary {
        VmSummary {
            uuid: "u1".into(),
            name: "vm".into(),
            state,
            vcpus: 2,
            memory_mib: 2048,
            persistent: true,
            has_managed_save: false,
            is_windows_hint: false,
            has_3d_accel: false,
            graphics: Vec::new(),
            disk_paths: Vec::new(),
            fallback_notes: Vec::new(),
            auto_install: None,
        }
    }

    #[test]
    fn running_vm_without_a_screen_still_needs_a_display_connect() {
        // A failed display open leaves neither an active nor a connecting display; stats ticks
        // must keep retrying it as the full per-second refresh used to.
        assert!(display_connect_pending(
            Some(&vm(VmState::Running)),
            None,
            None
        ));
    }

    #[test]
    fn shown_or_connecting_or_stopped_vm_needs_no_display_connect() {
        let running = vm(VmState::Running);
        assert!(!display_connect_pending(Some(&running), Some("u1"), None));
        assert!(!display_connect_pending(Some(&running), None, Some("u1")));
        assert!(!display_connect_pending(
            Some(&vm(VmState::ShutOff)),
            None,
            None
        ));
        assert!(!display_connect_pending(None, None, None));
    }

    #[test]
    fn lifecycle_and_errors_do_not_refresh() {
        assert_eq!(
            refresh_scope(&BackendEvent::BackendError("x".into())),
            RefreshScope::Nothing
        );
        assert_eq!(
            refresh_scope(&BackendEvent::DomainLifecycle {
                uuid: "u".into(),
                name: "n".into(),
                state: None,
            }),
            RefreshScope::Nothing
        );
    }
}
