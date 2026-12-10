//! `vmui` — fast native KVM/QEMU desktop manager.

mod create_wizard;
mod dialogs;
mod edit_vm;
mod setup_dialog;
mod snapshots;
mod theme;
mod vm_list;
mod window;

use std::time::Instant;

use gtk4::Application;
use gtk4::prelude::*;
use vmui_core::{APP_ID, APP_NAME, DEFAULT_LIBVIRT_URI};

fn parse_uri_arg() -> String {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--uri" => {
                if let Some(val) = args.next() {
                    return val;
                }
            }
            "-h" | "--help" => {
                println!(
                    "{APP_NAME} — fast native KVM/QEMU virtual machine manager\n\n\
                     USAGE:\n  {APP_NAME} [OPTIONS]\n\n\
                     OPTIONS:\n  \
                       --uri <URI>   Libvirt connection URI (default: {DEFAULT_LIBVIRT_URI})\n  \
                       -h, --help    Show help"
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    DEFAULT_LIBVIRT_URI.to_string()
}

fn main() {
    let startup_at = Instant::now();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Safety: refuse to run as root; use polkit or the `libvirt` group.
    // SAFETY: `geteuid` has no safety preconditions on POSIX systems.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "{APP_NAME} refuses to run as root. Use polkit or add your user to the 'libvirt' group:\n  \
             sudo usermod -aG libvirt \"$USER\""
        );
        std::process::exit(1);
    }

    let uri = parse_uri_arg();
    let app = Application::builder().application_id(APP_ID).build();

    app.connect_startup(|_| {
        theme::apply_zaziki_theme();
    });

    app.connect_activate(move |app| {
        let win = window::build_main_window(app, uri.clone(), startup_at);
        win.present();
    });

    app.run_with_args::<&str>(&[]);
}
