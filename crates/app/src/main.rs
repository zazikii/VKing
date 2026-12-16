//! `vmui` — fast native KVM/QEMU desktop manager.

mod account_dialog;
mod bench;
mod create_wizard;
mod dialogs;
mod edit_vm;
mod logo;
mod settings_dialog;
mod setup_dialog;
mod snapshots;
mod theme;
mod vm_list;
mod window;

use std::time::Instant;

use gtk4::Application;
use gtk4::prelude::*;
use vmui_core::{APP_ID, APP_NAME, APP_VERSION, DEFAULT_LIBVIRT_URI, validate_local_uri};

struct CliOptions {
    uri: String,
    bench_startup: bool,
    bench_idle: bool,
}

fn parse_cli() -> CliOptions {
    let mut uri = DEFAULT_LIBVIRT_URI.to_string();
    let mut bench_startup = false;
    let mut bench_idle = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--uri" => {
                if let Some(val) = args.next() {
                    uri = val;
                }
            }
            "--bench-startup" => {
                bench_startup = true;
            }
            "--bench-idle" => {
                bench_idle = true;
            }
            "-V" | "--version" => {
                println!("{APP_NAME} {APP_VERSION}");
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!(
                    "{APP_NAME} {APP_VERSION} — fast native KVM/QEMU virtual machine manager\n\n\
                     USAGE:\n  {APP_NAME} [OPTIONS]\n\n\
                     OPTIONS:\n  \
                       --uri <URI>        Local libvirt URI: qemu:///system, qemu:///session, or test:///default (default: {DEFAULT_LIBVIRT_URI})\n  \
                       --bench-startup    Measure startup-to-usable-VM-list time and RSS, then exit\n  \
                       --bench-idle       Measure idle CPU over 10 s with the window open, then exit\n  \
                       -V, --version      Print version and exit\n  \
                       -h, --help         Show help"
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    CliOptions {
        uri,
        bench_startup,
        bench_idle,
    }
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

    let opts = parse_cli();
    if let Err(err) = validate_local_uri(&opts.uri) {
        eprintln!("{err}");
        std::process::exit(1);
    }
    let app = Application::builder().application_id(APP_ID).build();

    app.connect_startup(|_| {
        theme::apply_zaziki_theme();
        // Icon installed by setup.sh/update.sh into the hicolor theme; compositors that support
        // per-window icons use it directly, the rest match the `dev.zaziki.vking.desktop` entry.
        gtk4::Window::set_default_icon_name("vking");
    });

    let uri = opts.uri;
    let bench_startup = opts.bench_startup;
    let bench_idle = opts.bench_idle;
    app.connect_activate(move |app| {
        let win =
            window::build_main_window(app, uri.clone(), startup_at, bench_startup, bench_idle);
        win.present();
    });

    app.run_with_args::<&str>(&[]);
    drop(app);
    vmui_core::libvirt::events::shutdown_event_loop();
}
