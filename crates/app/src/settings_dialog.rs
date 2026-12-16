//! Settings screen: version display, in-app update checker & live updater with restart,
//! VM defaults, display/startup preferences, and host diagnostic shortcuts.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{
    Align, ApplicationWindow, Box as GtkBox, Button, CheckButton, Entry, EventControllerKey,
    FileDialog, Label, Orientation, ScrolledWindow, SpinButton, Switch, TextView, Window, gdk,
    glib,
};
use vmui_core::settings::{
    AppSettings, default_managed_repo_dir, detect_repo_dir, save_settings, settings_file_path,
};
use vmui_core::storage::{StorageContext, check_storage_dir};
use vmui_core::updater::{UpdateOutcome, UpdateStatus, check_for_updates, run_in_app_update};
use vmui_core::{APP_NAME, APP_REPO_BRANCH, APP_REPO_URL, APP_VERSION, Backend};

use crate::theme::bind_reduced_motion;

enum UpdateStreamMsg {
    Line(String),
    Done(Result<UpdateOutcome, String>),
}

pub fn open_settings_dialog(
    parent: &ApplicationWindow,
    settings_state: Rc<RefCell<AppSettings>>,
    backend: Option<Arc<dyn Backend>>,
    uri: String,
    on_open_setup: Rc<dyn Fn()>,
    on_open_shortcuts: Rc<dyn Fn()>,
    on_update_finished: Rc<dyn Fn()>,
) {
    let dialog = Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(format!("{APP_NAME} — Settings"))
        .default_width(660)
        .default_height(640)
        .build();
    dialog.add_css_class("zaziki-root");
    bind_reduced_motion(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(18);
    root.set_margin_end(18);

    // -------------------------------------------------------------------------
    // Header: logo + app name + version pill
    // -------------------------------------------------------------------------
    let header = GtkBox::new(Orientation::Horizontal, 12);
    let logo = crate::logo::logo_image(42);
    header.append(&logo);

    let title_col = GtkBox::new(Orientation::Vertical, 2);
    title_col.set_hexpand(true);

    let title_row = GtkBox::new(Orientation::Horizontal, 8);
    let heading = Label::new(Some(&format!("{APP_NAME} Settings")));
    heading.add_css_class("heading-xl");
    heading.set_halign(Align::Start);

    let ver_pill = Label::new(Some(&format!("v{APP_VERSION}")));
    ver_pill.add_css_class("version-pill");
    ver_pill.set_valign(Align::Center);
    ver_pill.set_tooltip_text(Some(&format!("Installed {APP_NAME} version {APP_VERSION}")));

    title_row.append(&heading);
    title_row.append(&ver_pill);
    title_col.append(&title_row);

    let subtitle = Label::new(Some(&format!(
        "Native KVM/QEMU Virtual Machine Manager  ·  {APP_REPO_URL}"
    )));
    subtitle.add_css_class("text-secondary");
    subtitle.set_halign(Align::Start);
    subtitle.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    subtitle.set_width_chars(0);
    title_col.append(&subtitle);

    header.append(&title_col);
    root.append(&header);

    // Scrollable body for all settings cards
    let body = GtkBox::new(Orientation::Vertical, 12);
    let scroller = ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .child(&body)
        .build();
    root.append(&scroller);

    let current = settings_state.borrow().clone();
    let detected_repo = detect_repo_dir(&current);

    // =========================================================================
    // 1. Updates & Version card
    // =========================================================================
    let update_card = section_card("Updates & Version");

    let ver_row = GtkBox::new(Orientation::Horizontal, 8);
    let installed_lbl = Label::new(Some(&format!("Installed version: v{APP_VERSION}")));
    installed_lbl.add_css_class("mono");
    installed_lbl.set_hexpand(true);
    installed_lbl.set_halign(Align::Start);

    let status_pill = Label::new(Some("Not checked"));
    status_pill.add_css_class("status-pill");
    status_pill.add_css_class("state-stopped");
    status_pill.set_valign(Align::Center);

    ver_row.append(&installed_lbl);
    ver_row.append(&status_pill);
    update_card.append(&ver_row);

    let update_detail_lbl = Label::new(Some(if let Some(ref repo) = detected_repo {
        format!(
            "Updates pull from {APP_REPO_URL} (branch: {APP_REPO_BRANCH}) using local checkout {}.",
            repo.display()
        )
    } else {
        format!(
            "Updates pull directly from {APP_REPO_URL} (branch: {APP_REPO_BRANCH}). \
             Clicking \"Update {APP_NAME}\" will clone into {} automatically if no local checkout is set.",
            default_managed_repo_dir().display()
        )
    }
    .as_str()));
    update_detail_lbl.add_css_class("text-secondary");
    update_detail_lbl.set_halign(Align::Fill);
    update_detail_lbl.set_xalign(0.0);
    update_detail_lbl.set_wrap(true);
    update_detail_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    update_detail_lbl.set_width_chars(0);
    update_card.append(&update_detail_lbl);

    let commits_lbl = Label::new(None);
    commits_lbl.add_css_class("code-box");
    commits_lbl.set_halign(Align::Fill);
    commits_lbl.set_xalign(0.0);
    commits_lbl.set_wrap(true);
    commits_lbl.set_selectable(true);
    commits_lbl.set_visible(false);
    update_card.append(&commits_lbl);

    let update_btn_row = GtkBox::new(Orientation::Horizontal, 8);
    let check_btn = Button::with_label("Check for Updates");
    let update_now_btn = Button::with_label(&format!("Update {APP_NAME}"));
    update_now_btn.add_css_class("primary-action");
    let force_check = CheckButton::with_label("Force rebuild");
    force_check.set_tooltip_text(Some(
        "Rebuild and reinstall even if git HEAD is already up to date",
    ));
    let restart_btn = Button::with_label(&format!("Restart {APP_NAME}"));
    restart_btn.add_css_class("primary-action");
    restart_btn.set_visible(false);

    update_btn_row.append(&check_btn);
    update_btn_row.append(&update_now_btn);
    update_btn_row.append(&force_check);
    update_btn_row.append(&restart_btn);
    update_card.append(&update_btn_row);

    let update_log_view = TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk4::WrapMode::WordChar)
        .build();
    update_log_view.add_css_class("code-box");
    let update_log_scroll = ScrolledWindow::builder()
        .min_content_height(150)
        .max_content_height(220)
        .hexpand(true)
        .child(&update_log_view)
        .build();
    update_log_scroll.set_visible(false);
    update_card.append(&update_log_scroll);

    body.append(&update_card);

    // =========================================================================
    // 2. VM Defaults & Display card
    // =========================================================================
    let defaults_card = section_card("VM Defaults & Display");

    let storage_lbl = Label::new(Some("Default VM disk storage directory"));
    storage_lbl.add_css_class("heading-md");
    storage_lbl.set_halign(Align::Start);
    defaults_card.append(&storage_lbl);

    let storage_row = GtkBox::new(Orientation::Horizontal, 8);
    let storage_entry = Entry::builder()
        .text(current.default_storage_dir.to_string_lossy().as_ref())
        .hexpand(true)
        .build();
    let storage_browse = Button::with_label("Browse...");
    wire_folder_browse(
        &storage_browse,
        &storage_entry,
        &dialog,
        "Select Default VM Storage Folder",
    );
    storage_row.append(&storage_entry);
    storage_row.append(&storage_browse);
    defaults_card.append(&storage_row);
    let storage_hint = Label::new(Some(
        "New VMs put their disks here unless you pick another folder when creating one.",
    ));
    storage_hint.add_css_class("text-secondary");
    storage_hint.set_halign(Align::Start);
    storage_hint.set_wrap(true);
    storage_hint.set_xalign(0.0);
    defaults_card.append(&storage_hint);
    let storage_error = Label::new(None);
    storage_error.add_css_class("error-banner");
    storage_error.set_wrap(true);
    storage_error.set_xalign(0.0);
    storage_error.set_selectable(true);
    storage_error.set_visible(false);
    defaults_card.append(&storage_error);

    let res_row = GtkBox::new(Orientation::Horizontal, 16);
    let (vcpu_box, vcpu_spin) = labeled_spin(
        "Default vCPUs",
        1.0,
        64.0,
        1.0,
        f64::from(current.default_vcpus),
    );
    let (ram_box, ram_spin) = labeled_spin(
        "Default RAM (MiB)",
        512.0,
        262_144.0,
        512.0,
        current.default_memory_mib as f64,
    );
    res_row.append(&vcpu_box);
    res_row.append(&ram_box);
    defaults_card.append(&res_row);

    let auto_resize_switch = switch_row(
        &defaults_card,
        "Auto-resize guest screen by default",
        "Automatically match guest display resolution to the VKing window when opening a VM screen.",
        current.default_auto_resize,
    );

    let startup_check_switch = switch_row(
        &defaults_card,
        "Check for updates on startup",
        "Run a non-blocking update check in the background after the VM list loads (off by default).",
        current.check_updates_on_startup,
    );

    body.append(&defaults_card);

    // =========================================================================
    // 3. Update Source & Install Path card
    // =========================================================================
    let paths_card = section_card("Update Source & Install Path");

    let repo_lbl = Label::new(Some(&format!("{APP_NAME} source repository checkout")));
    repo_lbl.add_css_class("heading-md");
    repo_lbl.set_halign(Align::Start);
    paths_card.append(&repo_lbl);

    let repo_row = GtkBox::new(Orientation::Horizontal, 8);
    let repo_entry = Entry::builder()
        .placeholder_text("/path/to/VKing (git clone containing update.sh)")
        .hexpand(true)
        .build();
    if let Some(ref repo) = detected_repo {
        repo_entry.set_text(&repo.to_string_lossy());
    }
    let repo_browse = Button::with_label("Browse...");
    wire_folder_browse(
        &repo_browse,
        &repo_entry,
        &dialog,
        "Select VKing Source Repository",
    );
    repo_row.append(&repo_entry);
    repo_row.append(&repo_browse);
    paths_card.append(&repo_row);

    let install_lbl = Label::new(Some("Install directory (--prefix for update.sh)"));
    install_lbl.add_css_class("heading-md");
    install_lbl.set_halign(Align::Start);
    paths_card.append(&install_lbl);

    let install_row = GtkBox::new(Orientation::Horizontal, 8);
    let install_entry = Entry::builder()
        .text(current.install_dir.to_string_lossy().as_ref())
        .hexpand(true)
        .build();
    let install_browse = Button::with_label("Browse...");
    wire_folder_browse(
        &install_browse,
        &install_entry,
        &dialog,
        "Select Install Directory",
    );
    install_row.append(&install_entry);
    install_row.append(&install_browse);
    paths_card.append(&install_row);

    body.append(&paths_card);

    // =========================================================================
    // 4. System & Diagnostics card
    // =========================================================================
    let sys_card = section_card("System & Diagnostics");
    let sys_info = Label::new(Some(&format!(
        "Version:      v{APP_VERSION}\n\
         Libvirt URI:  {uri}\n\
         Settings:     {}\n\
         Repository:   {APP_REPO_URL}",
        settings_file_path().display()
    )));
    sys_info.add_css_class("code-box");
    sys_info.set_halign(Align::Fill);
    sys_info.set_xalign(0.0);
    sys_info.set_selectable(true);
    sys_card.append(&sys_info);

    let diag_btns = GtkBox::new(Orientation::Horizontal, 8);
    let open_setup_btn = Button::with_label("Open Setup Check");
    {
        let cb = Rc::clone(&on_open_setup);
        let dlg_w = dialog.downgrade();
        open_setup_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_w.upgrade() {
                d.close();
            }
            cb();
        });
    }
    let open_keys_btn = Button::with_label("Keyboard Shortcuts");
    {
        let cb = Rc::clone(&on_open_shortcuts);
        open_keys_btn.connect_clicked(move |_| cb());
    }
    diag_btns.append(&open_setup_btn);
    diag_btns.append(&open_keys_btn);
    sys_card.append(&diag_btns);

    body.append(&sys_card);

    // -------------------------------------------------------------------------
    // Bottom footer: save feedback + Save / Close buttons
    // -------------------------------------------------------------------------
    let footer = GtkBox::new(Orientation::Horizontal, 8);
    let save_status_lbl = Label::new(None);
    save_status_lbl.add_css_class("text-secondary");
    save_status_lbl.set_hexpand(true);
    save_status_lbl.set_halign(Align::Start);
    save_status_lbl.set_wrap(true);
    save_status_lbl.set_xalign(0.0);

    let save_btn = Button::with_label("Save Settings");
    save_btn.add_css_class("primary-action");
    let close_btn = Button::with_label("Close");

    footer.append(&save_status_lbl);
    footer.append(&save_btn);
    footer.append(&close_btn);
    root.append(&footer);

    // -------------------------------------------------------------------------
    // Shared state for in-app update & restart
    // -------------------------------------------------------------------------
    let update_running = Rc::new(Cell::new(false));
    let updated_binary: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));

    // Helper: read current form values into AppSettings
    let collect_settings = {
        let storage_e = storage_entry.clone();
        let vcpu_s = vcpu_spin.clone();
        let ram_s = ram_spin.clone();
        let auto_r = auto_resize_switch.clone();
        let startup_c = startup_check_switch.clone();
        let repo_e = repo_entry.clone();
        let install_e = install_entry.clone();
        Rc::new(move || -> AppSettings {
            let repo_txt = repo_e.text().trim().to_string();
            let storage_txt = storage_e.text().trim().to_string();
            let install_txt = install_e.text().trim().to_string();
            AppSettings {
                default_storage_dir: if storage_txt.is_empty() {
                    AppSettings::default().default_storage_dir
                } else {
                    PathBuf::from(storage_txt)
                },
                default_vcpus: vcpu_s.value_as_int().clamp(1, 64) as u32,
                default_memory_mib: ram_s.value_as_int().clamp(512, 262_144) as u64,
                default_auto_resize: auto_r.is_active(),
                check_updates_on_startup: startup_c.is_active(),
                repo_dir: (!repo_txt.is_empty()).then(|| PathBuf::from(repo_txt)),
                install_dir: if install_txt.is_empty() {
                    AppSettings::default().install_dir
                } else {
                    PathBuf::from(install_txt)
                },
            }
        })
    };

    // Wire Save Settings button: a changed disk folder is checked first, off the UI thread.
    {
        let collect = Rc::clone(&collect_settings);
        let st = Rc::clone(&settings_state);
        let status_w = save_status_lbl.downgrade();
        let save_w = save_btn.downgrade();
        let storage_err_w = storage_error.downgrade();
        let uri = uri.clone();
        save_btn.connect_clicked(move |_| {
            if let Some(l) = storage_err_w.upgrade() {
                l.set_visible(false);
            }
            let next = collect();
            if next.default_storage_dir == st.borrow().default_storage_dir {
                store_settings(&st, next, &status_w);
                return;
            }
            if let Some(b) = save_w.upgrade() {
                b.set_sensitive(false);
            }
            if let Some(l) = status_w.upgrade() {
                l.set_text("Checking folder...");
            }
            let dir = next.default_storage_dir.clone();
            let backend = backend.clone();
            let uri = uri.clone();
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let res = match backend {
                    Some(b) => b.check_storage_dir(&dir, 0).map_err(|e| e.to_string()),
                    None => check_storage_dir(&dir, 0, &StorageContext::for_uri(&uri, false))
                        .map_err(|e| e.to_string()),
                };
                let _ = tx.send_blocking(res);
            });
            let st = Rc::clone(&st);
            let status_w = status_w.clone();
            let save_w = save_w.clone();
            let storage_err_w = storage_err_w.clone();
            glib::spawn_future_local(async move {
                let Ok(res) = rx.recv().await else { return };
                if let Some(b) = save_w.upgrade() {
                    b.set_sensitive(true);
                }
                match res {
                    Ok(_) => store_settings(&st, next, &status_w),
                    Err(e) => {
                        if let Some(l) = storage_err_w.upgrade() {
                            l.set_text(&e);
                            l.set_visible(true);
                        }
                        if let Some(l) = status_w.upgrade() {
                            l.set_text("Not saved: the disk folder can't be used.");
                        }
                    }
                }
            });
        });
    }

    // Wire Check for Updates button
    {
        let collect = Rc::clone(&collect_settings);
        let running = Rc::clone(&update_running);
        let check_w = check_btn.downgrade();
        let pill_w = status_pill.downgrade();
        let detail_w = update_detail_lbl.downgrade();
        let commits_w = commits_lbl.downgrade();
        check_btn.connect_clicked(move |_| {
            if running.get() {
                return;
            }
            if let Some(b) = check_w.upgrade() {
                b.set_sensitive(false);
                b.set_label("Checking...");
            }
            if let Some(p) = pill_w.upgrade() {
                set_pill_state(&p, "Checking...", "state-paused");
            }
            let s = collect();
            let repo = detect_repo_dir(&s);
            let (tx, rx) = async_channel::bounded::<Result<UpdateStatus, String>>(1);
            std::thread::spawn(move || {
                let _ = tx.send_blocking(check_for_updates(repo.as_deref()));
            });

            let check_w = check_w.clone();
            let pill_w = pill_w.clone();
            let detail_w = detail_w.clone();
            let commits_w = commits_w.clone();
            glib::spawn_future_local(async move {
                let res = rx.recv().await;
                if let Some(b) = check_w.upgrade() {
                    b.set_sensitive(true);
                    b.set_label("Check for Updates");
                }
                match res {
                    Ok(Ok(st)) => {
                        let latest_str = st
                            .latest_version
                            .as_deref()
                            .map(|v| format!("v{v}"))
                            .unwrap_or_else(|| "unknown".into());
                        if st.update_available {
                            if let Some(p) = pill_w.upgrade() {
                                set_pill_state(&p, "Update available", "state-saved");
                            }
                            let msg = if st.commits_behind > 0 {
                                format!(
                                    "Update available from {}: latest {} ({} new commit{}).",
                                    st.source_label,
                                    latest_str,
                                    st.commits_behind,
                                    if st.commits_behind == 1 { "" } else { "s" }
                                )
                            } else if st.local_rebuild_needed {
                                format!(
                                    "Local source checkout is at {latest_str} (running v{}). \
                                     Click \"Update {APP_NAME}\" to rebuild and install.",
                                    st.current_version
                                )
                            } else {
                                format!(
                                    "Newer version {latest_str} is available on {} (running v{}).",
                                    st.source_label, st.current_version
                                )
                            };
                            if let Some(d) = detail_w.upgrade() {
                                d.set_text(&msg);
                            }
                            if let Some(c) = commits_w.upgrade() {
                                if st.summary_commits.is_empty() {
                                    c.set_visible(false);
                                } else {
                                    c.set_text(&st.summary_commits.join("\n"));
                                    c.set_visible(true);
                                }
                            }
                        } else {
                            if let Some(p) = pill_w.upgrade() {
                                set_pill_state(&p, "Up to date", "state-running");
                            }
                            let rev_info = st
                                .current_rev
                                .as_deref()
                                .map(|r| format!(" ({r})"))
                                .unwrap_or_default();
                            if let Some(d) = detail_w.upgrade() {
                                d.set_text(&format!(
                                    "{APP_NAME} v{}{rev_info} is up to date with {}.",
                                    st.current_version, st.source_label
                                ));
                            }
                            if let Some(c) = commits_w.upgrade() {
                                c.set_visible(false);
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        if let Some(p) = pill_w.upgrade() {
                            set_pill_state(&p, "Check failed", "state-error");
                        }
                        if let Some(d) = detail_w.upgrade() {
                            d.set_text(&err);
                        }
                    }
                    Err(_) => {}
                }
            });
        });
    }

    // Wire Update VKing button (pulls directly from public GitHub, auto-cloning if needed)
    {
        let collect = Rc::clone(&collect_settings);
        let running = Rc::clone(&update_running);
        let updated_bin = Rc::clone(&updated_binary);
        let on_done = Rc::clone(&on_update_finished);
        let st_upd = Rc::clone(&settings_state);
        let force_c = force_check.clone();
        let repo_e_w = repo_entry.downgrade();
        let update_w = update_now_btn.downgrade();
        let check_w = check_btn.downgrade();
        let restart_w = restart_btn.downgrade();
        let pill_w = status_pill.downgrade();
        let detail_w = update_detail_lbl.downgrade();
        let log_scroll_w = update_log_scroll.downgrade();
        let log_view_w = update_log_view.downgrade();
        update_now_btn.connect_clicked(move |_| {
            if running.get() {
                return;
            }
            let s = collect();
            let repo_opt = detect_repo_dir(&s).or_else(|| s.repo_dir.clone());

            running.set(true);
            let force = force_c.is_active();
            let install_dir = s.install_dir.clone();

            if let Some(b) = update_w.upgrade() {
                b.set_sensitive(false);
                b.set_label("Updating...");
            }
            if let Some(b) = check_w.upgrade() {
                b.set_sensitive(false);
            }
            if let Some(b) = restart_w.upgrade() {
                b.set_visible(false);
            }
            if let Some(p) = pill_w.upgrade() {
                set_pill_state(&p, "Updating...", "state-paused");
            }
            if let Some(d) = detail_w.upgrade() {
                d.set_text(&format!(
                    "Updating {APP_NAME} from {APP_REPO_URL} ({APP_REPO_BRANCH}) into {}...",
                    install_dir.display()
                ));
            }
            if let Some(ls) = log_scroll_w.upgrade() {
                ls.set_visible(true);
            }
            if let Some(lv) = log_view_w.upgrade() {
                lv.buffer().set_text("");
            }

            let (tx, rx) = async_channel::unbounded::<UpdateStreamMsg>();
            std::thread::spawn(move || {
                let tx_line = tx.clone();
                let outcome =
                    run_in_app_update(repo_opt.as_deref(), &install_dir, force, move |line| {
                        let _ = tx_line.send_blocking(UpdateStreamMsg::Line(line.to_string()));
                    });
                let _ = tx.send_blocking(UpdateStreamMsg::Done(outcome));
            });

            let running_done = Rc::clone(&running);
            let updated_bin_done = Rc::clone(&updated_bin);
            let on_done_cb = Rc::clone(&on_done);
            let st_done = Rc::clone(&st_upd);
            let repo_e_done = repo_e_w.clone();
            let update_w = update_w.clone();
            let check_w = check_w.clone();
            let restart_w = restart_w.clone();
            let pill_w = pill_w.clone();
            let detail_w = detail_w.clone();
            let log_view_w = log_view_w.clone();
            glib::spawn_future_local(async move {
                while let Ok(msg) = rx.recv().await {
                    match msg {
                        UpdateStreamMsg::Line(line) => {
                            if let Some(lv) = log_view_w.upgrade() {
                                let buf = lv.buffer();
                                let mut end = buf.end_iter();
                                buf.insert(&mut end, &line);
                                buf.insert(&mut end, "\n");
                                let mark = buf.create_mark(None, &buf.end_iter(), false);
                                lv.scroll_to_mark(&mark, 0.0, false, 0.0, 1.0);
                            }
                        }
                        UpdateStreamMsg::Done(res) => {
                            running_done.set(false);
                            if let Some(b) = update_w.upgrade() {
                                b.set_sensitive(true);
                                b.set_label(&format!("Update {APP_NAME}"));
                            }
                            if let Some(b) = check_w.upgrade() {
                                b.set_sensitive(true);
                            }
                            match res {
                                Ok(outcome) => {
                                    if let Some(re) = repo_e_done.upgrade()
                                        && re.text().trim().is_empty()
                                    {
                                        re.set_text(&outcome.repo_dir.to_string_lossy());
                                    }
                                    st_done.borrow_mut().repo_dir = Some(outcome.repo_dir.clone());
                                    *updated_bin_done.borrow_mut() =
                                        Some(outcome.installed_binary.clone());
                                    if let Some(p) = pill_w.upgrade() {
                                        set_pill_state(&p, "Updated", "state-running");
                                    }
                                    let rev_part = outcome
                                        .new_rev
                                        .as_deref()
                                        .map(|r| format!(" ({r})"))
                                        .unwrap_or_default();
                                    let setup_note = if outcome.setup_changed {
                                        " Note: setup.sh changed — run `./update.sh --system` in a terminal if you want to refresh host/firewall rules."
                                    } else {
                                        ""
                                    };
                                    if let Some(d) = detail_w.upgrade() {
                                        d.set_text(&format!(
                                            "Installed {APP_NAME} v{}{rev_part} to {}. Click \"Restart {APP_NAME}\" to switch to the updated version.{setup_note}",
                                            outcome.new_version,
                                            outcome.installed_binary.display()
                                        ));
                                    }
                                    if let Some(b) = restart_w.upgrade() {
                                        b.set_visible(true);
                                    }
                                    on_done_cb();
                                }
                                Err(err) => {
                                    if let Some(p) = pill_w.upgrade() {
                                        set_pill_state(&p, "Update failed", "state-error");
                                    }
                                    if let Some(d) = detail_w.upgrade() {
                                        d.set_text(&format!("Update failed: {err}"));
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
            });
        });
    }

    // Wire Restart VKing button (launches updated binary cleanly and closes current window)
    {
        let updated_bin = Rc::clone(&updated_binary);
        let parent_w = parent.downgrade();
        let dlg_w = dialog.downgrade();
        let detail_w = update_detail_lbl.downgrade();
        let restart_uri = uri;
        restart_btn.connect_clicked(move |_| {
            let bin_path = updated_bin
                .borrow()
                .clone()
                .or_else(|| std::env::current_exe().ok());
            let Some(bin) = bin_path else {
                return;
            };
            match Command::new(&bin).args(["--uri", &restart_uri]).spawn() {
                Ok(_) => {
                    if let Some(d) = dlg_w.upgrade() {
                        d.close();
                    }
                    if let Some(p) = parent_w.upgrade() {
                        p.close();
                    }
                }
                Err(e) => {
                    if let Some(d) = detail_w.upgrade() {
                        d.set_text(&format!(
                            "Could not launch {}: {e}. Please restart {APP_NAME} manually.",
                            bin.display()
                        ));
                    }
                }
            }
        });
    }

    // Close button + Escape shortcut
    {
        let dlg_w = dialog.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_w.upgrade() {
                d.close();
            }
        });
    }
    let keys = EventControllerKey::new();
    {
        let dlg_w = dialog.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(d) = dlg_w.upgrade() {
                    d.close();
                }
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
    }
    dialog.add_controller(keys);

    dialog.set_child(Some(&root));
    dialog.present();
}

fn section_card(title: &str) -> GtkBox {
    let card = GtkBox::new(Orientation::Vertical, 8);
    card.add_css_class("zaziki-card");
    let heading = Label::new(Some(title));
    heading.add_css_class("heading-lg");
    heading.set_halign(Align::Start);
    card.append(&heading);
    card
}

fn switch_row(parent: &GtkBox, title: &str, subtitle: &str, active: bool) -> Switch {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    let txt = GtkBox::new(Orientation::Vertical, 2);
    txt.set_hexpand(true);

    let t = Label::new(Some(title));
    t.add_css_class("heading-md");
    t.set_halign(Align::Start);

    let sub = Label::new(Some(subtitle));
    sub.add_css_class("text-secondary");
    sub.set_halign(Align::Start);
    sub.set_xalign(0.0);
    sub.set_wrap(true);
    sub.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    sub.set_width_chars(0);

    txt.append(&t);
    txt.append(&sub);

    let sw = Switch::new();
    sw.set_valign(Align::Center);
    sw.set_active(active);

    row.append(&txt);
    row.append(&sw);
    parent.append(&row);
    sw
}

fn labeled_spin(title: &str, min: f64, max: f64, step: f64, val: f64) -> (GtkBox, SpinButton) {
    let bx = GtkBox::new(Orientation::Vertical, 4);
    let lbl = Label::new(Some(title));
    lbl.add_css_class("heading-md");
    lbl.set_halign(Align::Start);
    let spin = SpinButton::with_range(min, max, step);
    spin.set_value(val);
    bx.append(&lbl);
    bx.append(&spin);
    (bx, spin)
}

fn store_settings(
    state: &Rc<RefCell<AppSettings>>,
    next: AppSettings,
    status: &glib::WeakRef<Label>,
) {
    match save_settings(&next) {
        Ok(()) => {
            *state.borrow_mut() = next;
            if let Some(l) = status.upgrade() {
                l.set_text("Settings saved.");
            }
        }
        Err(e) => {
            if let Some(l) = status.upgrade() {
                l.set_text(&format!("Failed to save settings: {e}"));
            }
        }
    }
}

fn wire_folder_browse(btn: &Button, entry: &Entry, parent: &Window, title: &'static str) {
    let entry_w = entry.downgrade();
    let parent_w = parent.downgrade();
    btn.connect_clicked(move |_| {
        let Some(p) = parent_w.upgrade() else { return };
        let dlg = FileDialog::builder().title(title).build();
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

fn set_pill_state(pill: &Label, text: &str, state_class: &str) {
    for cls in [
        "state-running",
        "state-paused",
        "state-saved",
        "state-stopped",
        "state-error",
    ] {
        pill.remove_css_class(cls);
    }
    pill.add_css_class(state_class);
    pill.set_text(text);
}
