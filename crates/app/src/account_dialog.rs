//! First-start popup asking for the local Windows account of an automatic install.
//!
//! The password only lives in GTK entries and the `WindowsAccount` handed to `on_ok`; it is
//! never logged or stored by VKing.

use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, Entry, EventControllerKey, Label, Orientation, PasswordEntry,
    Window, gdk, glib,
};
use vmui_core::win_unattend::{WindowsAccount, validate_account};

use crate::theme::bind_reduced_motion;

/// Show the modal "Windows account" dialog for `vm_name`; `on_ok` gets a validated account.
pub fn open_windows_account_dialog(
    parent: &impl IsA<Window>,
    vm_name: &str,
    on_ok: impl Fn(WindowsAccount) + 'static,
) {
    let dialog = Window::builder()
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .title("Windows account")
        .default_width(440)
        .build();
    dialog.add_css_class("zaziki-root");
    bind_reduced_motion(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 10);
    root.set_margin_top(18);
    root.set_margin_bottom(18);
    root.set_margin_start(18);
    root.set_margin_end(18);

    let heading = Label::new(Some(&format!("Set up the Windows account for '{vm_name}'")));
    heading.add_css_class("heading-lg");
    heading.set_halign(Align::Start);
    heading.set_wrap(true);
    heading.set_xalign(0.0);
    root.append(&heading);

    let hint = Label::new(Some(
        "Local administrator account. No Microsoft account needed.",
    ));
    hint.add_css_class("text-secondary");
    hint.set_halign(Align::Start);
    hint.set_wrap(true);
    hint.set_xalign(0.0);
    root.append(&hint);

    let err_lbl = Label::new(None);
    err_lbl.add_css_class("error-banner");
    err_lbl.set_halign(Align::Fill);
    err_lbl.set_xalign(0.0);
    err_lbl.set_wrap(true);
    err_lbl.set_visible(false);
    root.append(&err_lbl);

    let username = Entry::builder().hexpand(true).build();
    let password = PasswordEntry::builder()
        .show_peek_icon(true)
        .hexpand(true)
        .build();
    let confirm = PasswordEntry::builder()
        .show_peek_icon(true)
        .hexpand(true)
        .build();
    for (title, widget) in [
        ("Username", username.upcast_ref::<gtk4::Widget>()),
        ("Password", password.upcast_ref()),
        ("Confirm password", confirm.upcast_ref()),
    ] {
        let lbl = Label::new(Some(title));
        lbl.add_css_class("heading-md");
        lbl.set_halign(Align::Start);
        lbl.set_margin_top(4);
        root.append(&lbl);
        root.append(widget);
    }

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.set_halign(Align::End);
    actions.set_margin_top(8);
    let cancel_btn = Button::with_label("Cancel");
    let install_btn = Button::with_label("Install Windows");
    install_btn.add_css_class("primary-action");
    actions.append(&cancel_btn);
    actions.append(&install_btn);
    root.append(&actions);

    {
        let dlg_w = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_w.upgrade() {
                d.close();
            }
        });
    }

    let submit: Rc<dyn Fn()> = {
        let dlg_w = dialog.downgrade();
        let err_w = err_lbl.downgrade();
        let user = username.clone();
        let pw = password.clone();
        let pw2 = confirm.clone();
        let on_ok = Rc::new(on_ok);
        Rc::new(
            move || match validate_account(&user.text(), &pw.text(), &pw2.text()) {
                Ok(account) => {
                    if let Some(d) = dlg_w.upgrade() {
                        d.close();
                    }
                    on_ok(account);
                }
                Err(msg) => {
                    if let Some(e) = err_w.upgrade() {
                        e.set_text(&msg);
                        e.set_visible(true);
                    }
                }
            },
        )
    };
    {
        let submit = Rc::clone(&submit);
        install_btn.connect_clicked(move |_| submit());
    }
    {
        // Enter in the last field submits; Enter in earlier fields moves on.
        let submit = Rc::clone(&submit);
        confirm.connect_activate(move |_| submit());
        let pw_w = password.downgrade();
        username.connect_activate(move |_| {
            if let Some(p) = pw_w.upgrade() {
                p.grab_focus();
            }
        });
        let confirm_w = confirm.downgrade();
        password.connect_activate(move |_| {
            if let Some(c) = confirm_w.upgrade() {
                c.grab_focus();
            }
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
    username.grab_focus();
}
