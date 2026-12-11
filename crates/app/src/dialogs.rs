//! Safety confirmation dialogs and keyboard shortcut reference.

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CheckButton, EventControllerKey, Label, Orientation,
    ScrolledWindow, Window, gdk, glib,
};
use vmui_core::{APP_NAME, DeleteOptions, VmSummary};

use crate::theme::bind_reduced_motion;

/// Generic modal confirmation dialog used for Force Off, Snapshot Restore, and Snapshot Delete.
pub fn confirm_action(
    parent: &impl IsA<Window>,
    title: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
    on_confirm: impl Fn() + 'static,
) {
    let dialog = Window::builder()
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .title(title)
        .default_width(420)
        .build();
    dialog.add_css_class("zaziki-root");
    bind_reduced_motion(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 14);
    root.set_margin_top(18);
    root.set_margin_bottom(18);
    root.set_margin_start(18);
    root.set_margin_end(18);

    let heading = Label::new(Some(title));
    heading.add_css_class("heading-lg");
    heading.set_halign(Align::Start);
    root.append(&heading);

    let msg = Label::new(Some(body));
    msg.add_css_class("text-secondary");
    msg.set_halign(Align::Start);
    msg.set_wrap(true);
    msg.set_xalign(0.0);
    root.append(&msg);

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.set_halign(Align::End);
    actions.set_margin_top(6);

    let cancel_btn = Button::with_label("Cancel");
    let confirm_btn = Button::with_label(confirm_label);
    confirm_btn.add_css_class(if destructive {
        "destructive-action"
    } else {
        "primary-action"
    });

    let dlg_cancel = dialog.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(d) = dlg_cancel.upgrade() {
            d.close();
        }
    });

    let dlg_ok = dialog.downgrade();
    confirm_btn.connect_clicked(move |_| {
        on_confirm();
        if let Some(d) = dlg_ok.upgrade() {
            d.close();
        }
    });

    actions.append(&cancel_btn);
    actions.append(&confirm_btn);
    root.append(&actions);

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
    let _ = cancel_btn.grab_focus();
}

/// Delete VM confirmation dialog. Keeps disks by default unless the user ticks the checkbox
/// that explicitly lists every disk file path.
pub fn confirm_delete_vm(
    parent: &impl IsA<Window>,
    vm: &VmSummary,
    on_confirm: impl Fn(DeleteOptions) + 'static,
) {
    let dialog = Window::builder()
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .title(format!("Delete '{}'", vm.name))
        .default_width(480)
        .build();
    dialog.add_css_class("zaziki-root");
    bind_reduced_motion(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_margin_top(18);
    root.set_margin_bottom(18);
    root.set_margin_start(18);
    root.set_margin_end(18);

    let heading = Label::new(Some(&format!("Delete VM '{}'?", vm.name)));
    heading.add_css_class("heading-lg");
    heading.set_halign(Align::Start);
    root.append(&heading);

    let body = Label::new(Some(
        "The VM definition will be removed from libvirt. Disk files are kept on disk unless you tick the box below.",
    ));
    body.add_css_class("text-secondary");
    body.set_wrap(true);
    body.set_xalign(0.0);
    root.append(&body);

    let disk_paths = vm.disk_paths.clone();
    let delete_disks_check = if !disk_paths.is_empty() {
        let list_box = GtkBox::new(Orientation::Vertical, 4);
        list_box.add_css_class("code-box");
        for path in &disk_paths {
            let lbl = Label::new(Some(&path.to_string_lossy()));
            lbl.add_css_class("mono-sm");
            lbl.set_halign(Align::Start);
            lbl.set_selectable(true);
            lbl.set_wrap(true);
            list_box.append(&lbl);
        }
        root.append(&list_box);

        let check = CheckButton::with_label(&format!(
            "Also permanently delete the {} disk file(s) listed above",
            disk_paths.len()
        ));
        check.set_active(false);
        root.append(&check);
        Some(check)
    } else {
        None
    };

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.set_halign(Align::End);
    actions.set_margin_top(6);

    let cancel_btn = Button::with_label("Cancel");
    let delete_btn = Button::with_label("Delete VM");
    delete_btn.add_css_class("destructive-action");

    let dlg_cancel = dialog.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(d) = dlg_cancel.upgrade() {
            d.close();
        }
    });

    let dlg_ok = dialog.downgrade();
    delete_btn.connect_clicked(move |_| {
        let should_delete = delete_disks_check
            .as_ref()
            .map(|c| c.is_active())
            .unwrap_or(false);
        let opts = DeleteOptions {
            delete_disks: should_delete,
            disk_paths: if should_delete {
                disk_paths.clone()
            } else {
                Vec::new()
            },
        };
        on_confirm(opts);
        if let Some(d) = dlg_ok.upgrade() {
            d.close();
        }
    });

    actions.append(&cancel_btn);
    actions.append(&delete_btn);
    root.append(&actions);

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
    let _ = cancel_btn.grab_focus();
}

/// Keyboard shortcuts modal (`?`).
pub fn show_shortcuts_dialog(parent: &impl IsA<Window>) {
    let dialog = Window::builder()
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .title(format!("{APP_NAME} — Keyboard Shortcuts"))
        .default_width(460)
        .default_height(380)
        .build();
    dialog.add_css_class("zaziki-root");
    bind_reduced_motion(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 10);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(18);
    root.set_margin_end(18);

    let heading = Label::new(Some("Keyboard Shortcuts"));
    heading.add_css_class("heading-lg");
    heading.set_halign(Align::Start);
    root.append(&heading);

    let shortcuts = [
        ("Ctrl + N", "Create new VM"),
        ("Ctrl + B", "Toggle VM list sidebar"),
        ("Ctrl + F", "Focus VM search filter"),
        ("Ctrl + ,", "Open Settings & Updates"),
        ("Up / Down", "Navigate VM list"),
        ("Alt + 1 / 2 / 3", "Switch Screen / Edit / Snapshots tab"),
        ("F11", "Toggle fullscreen VM screen"),
        ("Right Ctrl", "Release captured mouse & keyboard from VM"),
        ("?", "Show this keyboard shortcut reference"),
        ("Escape", "Close dialog or clear search"),
    ];

    let list_box = GtkBox::new(Orientation::Vertical, 6);
    for (keys, desc) in shortcuts {
        let row = GtkBox::new(Orientation::Horizontal, 12);
        row.add_css_class("info-banner");
        let k = Label::new(Some(keys));
        k.add_css_class("mono");
        k.set_width_chars(16);
        k.set_xalign(0.0);
        let d = Label::new(Some(desc));
        d.add_css_class("text-secondary");
        d.set_hexpand(true);
        d.set_xalign(0.0);
        row.append(&k);
        row.append(&d);
        list_box.append(&row);
    }

    let scroller = ScrolledWindow::builder()
        .vexpand(true)
        .child(&list_box)
        .build();
    root.append(&scroller);

    let close_btn = Button::with_label("Close");
    close_btn.set_halign(Align::End);
    let dlg_close = dialog.downgrade();
    close_btn.connect_clicked(move |_| {
        if let Some(d) = dlg_close.upgrade() {
            d.close();
        }
    });
    root.append(&close_btn);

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
