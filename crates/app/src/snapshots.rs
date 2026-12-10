//! Snapshots tab UI: list, create, restore (confirmed), and delete (confirmed).

use std::rc::Rc;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, Entry, Image, Label, Orientation, ScrolledWindow, Window, glib,
};
use vmui_core::Backend;

use crate::dialogs::confirm_action;

pub fn populate_snapshots_panel(
    host: &GtkBox,
    parent: &Window,
    backend: Arc<dyn Backend>,
    uuid: String,
    vm_name: String,
    on_error: Rc<dyn Fn(String)>,
) {
    while let Some(c) = host.first_child() {
        host.remove(&c);
    }

    // Create snapshot bar
    let create_card = GtkBox::new(Orientation::Horizontal, 8);
    create_card.add_css_class("zaziki-card");

    let name_entry = Entry::builder()
        .placeholder_text("Snapshot name (e.g. clean-install)")
        .width_chars(24)
        .build();
    let desc_entry = Entry::builder()
        .placeholder_text("Optional description...")
        .hexpand(true)
        .build();
    let create_btn = Button::with_label("+ Create Snapshot");
    create_btn.add_css_class("primary-action");

    {
        let backend_c = Arc::clone(&backend);
        let uuid_c = uuid.clone();
        let vm_name_c = vm_name.clone();
        let host_w = host.downgrade();
        let parent_w = parent.downgrade();
        let err_cb = Rc::clone(&on_error);
        let n_entry = name_entry.clone();
        let d_entry = desc_entry.clone();
        create_btn.connect_clicked(move |btn| {
            let snap_name = n_entry.text().trim().to_string();
            let snap_desc = d_entry.text().trim().to_string();
            if snap_name.is_empty() {
                err_cb("Enter a snapshot name first.".into());
                return;
            }
            btn.set_sensitive(false);
            let backend_bg = Arc::clone(&backend_c);
            let uuid_bg = uuid_c.clone();
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let _ =
                    tx.send_blocking(backend_bg.create_snapshot(&uuid_bg, &snap_name, &snap_desc));
            });

            let btn_w = btn.downgrade();
            let host_w = host_w.clone();
            let parent_w = parent_w.clone();
            let backend_re = Arc::clone(&backend_c);
            let uuid_re = uuid_c.clone();
            let vm_name_re = vm_name_c.clone();
            let err_cb = Rc::clone(&err_cb);
            glib::spawn_future_local(async move {
                if let Some(b) = btn_w.upgrade() {
                    b.set_sensitive(true);
                }
                match rx.recv().await {
                    Ok(Ok(())) => {
                        if let (Some(h), Some(p)) = (host_w.upgrade(), parent_w.upgrade()) {
                            populate_snapshots_panel(
                                &h, &p, backend_re, uuid_re, vm_name_re, err_cb,
                            );
                        }
                    }
                    Ok(Err(e)) => err_cb(format!("Create snapshot failed: {e}")),
                    Err(_) => {}
                }
            });
        });
    }

    create_card.append(&name_entry);
    create_card.append(&desc_entry);
    create_card.append(&create_btn);
    host.append(&create_card);

    // Snapshot list container
    let list_box = GtkBox::new(Orientation::Vertical, 8);
    let loading = Label::new(Some("Loading snapshots..."));
    loading.add_css_class("text-secondary");
    loading.set_halign(Align::Start);
    list_box.append(&loading);

    let scroller = ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&list_box)
        .build();
    host.append(&scroller);

    // Load snapshots off the UI thread
    let (tx, rx) = async_channel::bounded(1);
    let backend_bg = Arc::clone(&backend);
    let uuid_bg = uuid.clone();
    std::thread::spawn(move || {
        let _ = tx.send_blocking(backend_bg.list_snapshots(&uuid_bg));
    });

    let list_w = list_box.downgrade();
    let host_w = host.downgrade();
    let parent_w = parent.downgrade();
    glib::spawn_future_local(async move {
        let Ok(res) = rx.recv().await else { return };
        let Some(lb) = list_w.upgrade() else { return };
        while let Some(c) = lb.first_child() {
            lb.remove(&c);
        }

        let snaps = match res {
            Ok(s) => s,
            Err(e) => {
                on_error(format!("Failed to list snapshots: {e}"));
                return;
            }
        };

        if snaps.is_empty() {
            let empty = GtkBox::new(Orientation::Vertical, 8);
            empty.set_valign(Align::Center);
            empty.set_halign(Align::Center);
            empty.set_margin_top(48);
            let icon = Image::from_icon_name("document-save-symbolic");
            icon.set_pixel_size(36);
            icon.add_css_class("empty-state-glyph");
            let lbl = Label::new(Some("No snapshots yet"));
            lbl.add_css_class("heading-md");
            let sub = Label::new(Some(
                "Create a snapshot above before risky upgrades or experiments.",
            ));
            sub.add_css_class("text-secondary");
            empty.append(&icon);
            empty.append(&lbl);
            empty.append(&sub);
            lb.append(&empty);
            return;
        }

        for snap in snaps {
            let card = GtkBox::new(Orientation::Horizontal, 10);
            card.add_css_class("zaziki-card");

            let info = GtkBox::new(Orientation::Vertical, 4);
            info.set_hexpand(true);

            let top = GtkBox::new(Orientation::Horizontal, 8);
            let name_lbl = Label::new(Some(&snap.name));
            name_lbl.add_css_class("heading-md");
            top.append(&name_lbl);

            let state_lbl = Label::new(Some(&snap.state));
            state_lbl.add_css_class("status-pill");
            state_lbl.add_css_class("state-saved");
            top.append(&state_lbl);

            if snap.is_current {
                let cur_lbl = Label::new(Some("Current"));
                cur_lbl.add_css_class("status-pill");
                cur_lbl.add_css_class("state-running");
                top.append(&cur_lbl);
            }
            info.append(&top);

            if !snap.description.is_empty() {
                let d = Label::new(Some(&snap.description));
                d.add_css_class("text-secondary");
                d.set_halign(Align::Start);
                d.set_wrap(true);
                info.append(&d);
            }

            let ts = Label::new(Some(&format!("Created (Unix epoch): {}", snap.created_at)));
            ts.add_css_class("mono-sm");
            ts.set_halign(Align::Start);
            info.append(&ts);

            card.append(&info);

            // Restore button (with confirmation dialog!)
            let restore_btn = Button::with_label("Restore");
            restore_btn.set_valign(Align::Center);
            {
                let parent_w = parent_w.clone();
                let host_w = host_w.clone();
                let backend_r = Arc::clone(&backend);
                let uuid_r = uuid.clone();
                let vm_name_r = vm_name.clone();
                let snap_name = snap.name.clone();
                let err_cb = Rc::clone(&on_error);
                restore_btn.connect_clicked(move |_| {
                    let Some(p) = parent_w.upgrade() else { return };
                    let backend_r = Arc::clone(&backend_r);
                    let uuid_r = uuid_r.clone();
                    let vm_name_r = vm_name_r.clone();
                    let snap_name_c = snap_name.clone();
                    let host_w = host_w.clone();
                    let parent_w2 = parent_w.clone();
                    let err_cb = Rc::clone(&err_cb);
                    confirm_action(
                        &p,
                        &format!("Restore snapshot '{snap_name}'?"),
                        &format!(
                            "Restoring '{}' to snapshot '{}' will discard any unsaved state since the snapshot was taken.",
                            vm_name_r, snap_name
                        ),
                        "Restore Snapshot",
                        true,
                        move || {
                            let backend_bg = Arc::clone(&backend_r);
                            let uuid_bg = uuid_r.clone();
                            let sn_bg = snap_name_c.clone();
                            let (tx, rx) = async_channel::bounded(1);
                            std::thread::spawn(move || {
                                let _ = tx.send_blocking(backend_bg.restore_snapshot(&uuid_bg, &sn_bg));
                            });
                            let host_w = host_w.clone();
                            let parent_w2 = parent_w2.clone();
                            let backend_re = Arc::clone(&backend_r);
                            let uuid_re = uuid_r.clone();
                            let vm_name_re = vm_name_r.clone();
                            let err_cb = Rc::clone(&err_cb);
                            glib::spawn_future_local(async move {
                                match rx.recv().await {
                                    Ok(Ok(())) => {
                                        if let (Some(h), Some(p)) = (host_w.upgrade(), parent_w2.upgrade()) {
                                            populate_snapshots_panel(&h, &p, backend_re, uuid_re, vm_name_re, err_cb);
                                        }
                                    }
                                    Ok(Err(e)) => err_cb(format!("Snapshot restore failed: {e}")),
                                    Err(_) => {}
                                }
                            });
                        },
                    );
                });
            }

            // Delete button (with confirmation dialog!)
            let delete_btn = Button::with_label("Delete");
            delete_btn.add_css_class("destructive-action");
            delete_btn.set_valign(Align::Center);
            {
                let parent_w = parent_w.clone();
                let host_w = host_w.clone();
                let backend_d = Arc::clone(&backend);
                let uuid_d = uuid.clone();
                let vm_name_d = vm_name.clone();
                let snap_name = snap.name.clone();
                let err_cb = Rc::clone(&on_error);
                delete_btn.connect_clicked(move |_| {
                    let Some(p) = parent_w.upgrade() else { return };
                    let backend_d = Arc::clone(&backend_d);
                    let uuid_d = uuid_d.clone();
                    let vm_name_d = vm_name_d.clone();
                    let snap_name_c = snap_name.clone();
                    let host_w = host_w.clone();
                    let parent_w2 = parent_w.clone();
                    let err_cb = Rc::clone(&err_cb);
                    confirm_action(
                        &p,
                        &format!("Delete snapshot '{snap_name}'?"),
                        &format!("Permanently delete snapshot '{snap_name}' from '{vm_name_d}'?"),
                        "Delete Snapshot",
                        true,
                        move || {
                            let backend_bg = Arc::clone(&backend_d);
                            let uuid_bg = uuid_d.clone();
                            let sn_bg = snap_name_c.clone();
                            let (tx, rx) = async_channel::bounded(1);
                            std::thread::spawn(move || {
                                let _ =
                                    tx.send_blocking(backend_bg.delete_snapshot(&uuid_bg, &sn_bg));
                            });
                            let host_w = host_w.clone();
                            let parent_w2 = parent_w2.clone();
                            let backend_re = Arc::clone(&backend_d);
                            let uuid_re = uuid_d.clone();
                            let vm_name_re = vm_name_d.clone();
                            let err_cb = Rc::clone(&err_cb);
                            glib::spawn_future_local(async move {
                                match rx.recv().await {
                                    Ok(Ok(())) => {
                                        if let (Some(h), Some(p)) =
                                            (host_w.upgrade(), parent_w2.upgrade())
                                        {
                                            populate_snapshots_panel(
                                                &h, &p, backend_re, uuid_re, vm_name_re, err_cb,
                                            );
                                        }
                                    }
                                    Ok(Err(e)) => err_cb(format!("Snapshot delete failed: {e}")),
                                    Err(_) => {}
                                }
                            });
                        },
                    );
                });
            }

            card.append(&restore_btn);
            card.append(&delete_btn);
            lb.append(&card);
        }
    });
}
