//! First-start and on-demand Setup Check dialog displaying exact copyable fix commands.

use std::path::PathBuf;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, EventControllerKey, Image, Label, Orientation, ScrolledWindow,
    Window, gdk, glib,
};
use vmui_core::setup_check::run_setup_checks;
use vmui_core::{APP_NAME, Backend, SetupSeverity};

use crate::theme::bind_reduced_motion;

fn first_start_marker_path() -> Option<PathBuf> {
    let dir_name = APP_NAME.to_ascii_lowercase();
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join(dir_name).join("setup-checked"));
    }
    let home = std::env::var("HOME").ok()?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join(dir_name)
            .join("setup-checked"),
    )
}

pub fn is_first_start() -> bool {
    first_start_marker_path()
        .map(|p| !p.exists())
        .unwrap_or(false)
}

pub fn mark_setup_checked() {
    if let Some(path) = first_start_marker_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, "checked\n");
    }
}

pub fn open_setup_check_dialog(
    parent: &impl IsA<Window>,
    backend: Option<Arc<dyn Backend>>,
    connection_error: Option<String>,
) {
    let dialog = Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(format!("{APP_NAME} — Host Setup Check"))
        .default_width(600)
        .default_height(500)
        .build();
    dialog.add_css_class("zaziki-root");
    bind_reduced_motion(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(18);
    root.set_margin_end(18);

    let heading = Label::new(Some("Host Virtualization Setup Check"));
    heading.add_css_class("heading-xl");
    heading.set_halign(Align::Start);
    root.append(&heading);

    let sub = Label::new(Some(
        "Verifies KVM, libvirt, user permissions, default network, UEFI firmware, and btrfs CoW.",
    ));
    sub.add_css_class("text-secondary");
    sub.set_halign(Align::Start);
    root.append(&sub);

    let list_box = GtkBox::new(Orientation::Vertical, 8);
    let loading = Label::new(Some("Running host checks..."));
    loading.add_css_class("text-secondary");
    list_box.append(&loading);

    let scroller = ScrolledWindow::builder()
        .vexpand(true)
        .child(&list_box)
        .build();
    root.append(&scroller);

    let footer = GtkBox::new(Orientation::Horizontal, 8);
    footer.set_halign(Align::End);
    let close_btn = Button::with_label("Close");
    close_btn.add_css_class("primary-action");
    let dlg_close = dialog.downgrade();
    close_btn.connect_clicked(move |_| {
        mark_setup_checked();
        if let Some(d) = dlg_close.upgrade() {
            d.close();
        }
    });
    footer.append(&close_btn);
    root.append(&footer);

    // Run checks off the UI thread.
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let items = run_setup_checks(backend.as_deref(), connection_error.as_deref());
        let _ = tx.send_blocking(items);
    });

    let lb_weak = list_box.downgrade();
    glib::spawn_future_local(async move {
        let Ok(items) = rx.recv().await else { return };
        let Some(lb) = lb_weak.upgrade() else { return };
        while let Some(c) = lb.first_child() {
            lb.remove(&c);
        }

        for item in items {
            let card = GtkBox::new(Orientation::Vertical, 6);
            card.add_css_class("zaziki-card");

            let top = GtkBox::new(Orientation::Horizontal, 8);
            let title = Label::new(Some(item.title));
            title.add_css_class("heading-md");
            title.set_hexpand(true);
            title.set_halign(Align::Start);

            let (icon_name, word, css) = match item.severity {
                SetupSeverity::Ok => ("object-select-symbolic", "OK", "state-running"),
                SetupSeverity::Warning => ("dialog-warning-symbolic", "Warning", "state-paused"),
                SetupSeverity::Error => ("dialog-error-symbolic", "Action Needed", "state-error"),
            };

            let badge = GtkBox::new(Orientation::Horizontal, 4);
            badge.add_css_class("status-pill");
            badge.add_css_class(css);
            let icon = Image::from_icon_name(icon_name);
            icon.set_pixel_size(12);
            let word_lbl = Label::new(Some(word));
            badge.append(&icon);
            badge.append(&word_lbl);

            top.append(&title);
            top.append(&badge);
            card.append(&top);

            let detail = Label::new(Some(&item.detail));
            detail.add_css_class("text-secondary");
            detail.set_halign(Align::Start);
            detail.set_xalign(0.0);
            detail.set_wrap(true);
            card.append(&detail);

            if let Some(cmd) = item.fix_command {
                let cmd_row = GtkBox::new(Orientation::Horizontal, 8);
                let cmd_lbl = Label::new(Some(&cmd));
                cmd_lbl.add_css_class("code-box");
                cmd_lbl.set_hexpand(true);
                cmd_lbl.set_halign(Align::Start);
                cmd_lbl.set_xalign(0.0);
                cmd_lbl.set_selectable(true);
                cmd_lbl.set_wrap(true);

                let copy_btn = Button::with_label("Copy");
                copy_btn.set_valign(Align::Center);
                let cmd_copy = cmd.clone();
                copy_btn.connect_clicked(move |btn| {
                    if let Some(disp) = gdk::Display::default() {
                        disp.clipboard().set_text(&cmd_copy);
                        btn.set_label("Copied");
                    }
                });

                cmd_row.append(&cmd_lbl);
                cmd_row.append(&copy_btn);
                card.append(&cmd_row);
            }

            lb.append(&card);
        }
    });

    let keys = EventControllerKey::new();
    let dlg_esc = dialog.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            mark_setup_checked();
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
