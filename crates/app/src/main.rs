//! Milestone 1 runnable `vmui` GTK4 shell backed by `vmui-core`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, Label, ListBox, ListBoxRow, Orientation,
    ScrolledWindow, glib,
};
use tracing::info;
use vmui_core::{
    APP_ID, APP_NAME, Backend, BackendEvent, DEFAULT_LIBVIRT_URI, LibvirtBackend, VmStats,
    VmSummary, format_mib, format_rate,
};

fn parse_uri_arg() -> String {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--uri"
            && let Some(val) = args.next()
        {
            return val;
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

    // SAFETY: `geteuid` is always safe to call on POSIX systems.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "{APP_NAME} refuses to run as root. Add your user to the 'libvirt' group or use polkit."
        );
        std::process::exit(1);
    }

    let uri = parse_uri_arg();
    let app = Application::builder().application_id(APP_ID).build();

    app.connect_activate(move |app| {
        let root = GtkBox::new(Orientation::Vertical, 8);
        root.set_margin_top(12);
        root.set_margin_bottom(12);
        root.set_margin_start(12);
        root.set_margin_end(12);

        let status_label = Label::new(Some(&format!("Connecting to {uri}...")));
        status_label.set_halign(gtk4::Align::Start);
        root.append(&status_label);

        let list = ListBox::new();
        let scroller = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&list)
            .build();
        root.append(&scroller);

        let window = ApplicationWindow::builder()
            .application(app)
            .title(APP_NAME)
            .default_width(960)
            .default_height(600)
            .child(&root)
            .build();

        let (conn_tx, conn_rx) = async_channel::bounded(1);
        let uri_bg = uri.clone();
        std::thread::spawn(move || {
            let _ = conn_tx.send_blocking(LibvirtBackend::connect(uri_bg));
        });

        let list_weak = list.downgrade();
        let status_weak = status_label.downgrade();
        let win_weak = window.downgrade();
        let uri_disp = uri.clone();

        glib::spawn_future_local(async move {
            let backend: Arc<dyn Backend> = match conn_rx.recv().await {
                Ok(Ok(b)) => b,
                Ok(Err(err)) => {
                    if let Some(lbl) = status_weak.upgrade() {
                        lbl.set_text(&format!("Failed to connect to {uri_disp}: {err}"));
                    }
                    return;
                }
                Err(_) => return,
            };

            backend.set_stats_visible(true);
            let backend_vis = Arc::clone(&backend);
            if let Some(win) = win_weak.upgrade() {
                win.connect_is_active_notify(move |w| {
                    backend_vis.set_stats_visible(w.is_visible());
                });
                let backend_hide = Arc::clone(&backend);
                win.connect_hide(move |_| backend_hide.set_stats_visible(false));
                let backend_show = Arc::clone(&backend);
                win.connect_show(move |_| backend_show.set_stats_visible(true));
            }

            let vms: Rc<RefCell<Vec<VmSummary>>> = Rc::new(RefCell::new(Vec::new()));
            let stats: Rc<RefCell<HashMap<String, VmStats>>> =
                Rc::new(RefCell::new(HashMap::new()));
            let mut logged_startup = false;

            let events = backend.events();
            while let Ok(ev) = events.recv().await {
                match ev {
                    BackendEvent::DomainListUpdated(updated) => {
                        *vms.borrow_mut() = updated;
                        if !logged_startup {
                            logged_startup = true;
                            info!(
                                "usable VM list ready in {} ms",
                                startup_at.elapsed().as_millis()
                            );
                        }
                    }
                    BackendEvent::StatsUpdated(map) => {
                        *stats.borrow_mut() = map;
                    }
                    BackendEvent::DomainLifecycle { .. } => {}
                    BackendEvent::BackendError(msg) => {
                        if let Some(lbl) = status_weak.upgrade() {
                            lbl.set_text(&format!("Backend error: {msg}"));
                        }
                    }
                }

                if let (Some(list), Some(lbl)) = (list_weak.upgrade(), status_weak.upgrade()) {
                    let vm_slice = vms.borrow();
                    let stat_map = stats.borrow();
                    lbl.set_text(&format!(
                        "Connected to {uri_disp} — {} VM(s)",
                        vm_slice.len()
                    ));
                    rebuild_list(&list, &vm_slice, &stat_map, &backend);
                }
            }
        });

        window.present();
    });

    app.run_with_args::<&str>(&[]);
}

fn rebuild_list(
    list: &ListBox,
    vms: &[VmSummary],
    stats: &HashMap<String, VmStats>,
    backend: &Arc<dyn Backend>,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    for vm in vms {
        let row_box = GtkBox::new(Orientation::Horizontal, 12);
        row_box.set_margin_top(6);
        row_box.set_margin_bottom(6);
        row_box.set_margin_start(8);
        row_box.set_margin_end(8);

        let st = stats.get(&vm.uuid).copied().unwrap_or_default();
        let info_text = format!(
            "{}  [{}]  CPU {:.1}%  RAM {}/{}  Disk {}/{}  Net {}/{}",
            vm.name,
            vm.state.label(),
            st.cpu_percent,
            format_mib(st.ram_used_mib),
            format_mib(vm.memory_mib),
            format_rate(st.disk_read_bps),
            format_rate(st.disk_write_bps),
            format_rate(st.net_rx_bps),
            format_rate(st.net_tx_bps),
        );
        let label = Label::new(Some(&info_text));
        label.set_halign(gtk4::Align::Start);
        label.set_hexpand(true);
        row_box.append(&label);

        let uuid = vm.uuid.clone();
        let backend_btn = Arc::clone(backend);
        let action_btn = if vm.state.is_running() {
            let b = Button::with_label("Shut Down");
            b.connect_clicked(move |_| {
                let backend = Arc::clone(&backend_btn);
                let uuid = uuid.clone();
                std::thread::spawn(move || {
                    let _ = backend.shutdown_vm(&uuid);
                });
            });
            b
        } else {
            let b = Button::with_label("Start");
            b.connect_clicked(move |_| {
                let backend = Arc::clone(&backend_btn);
                let uuid = uuid.clone();
                std::thread::spawn(move || {
                    let _ = backend.start_vm(&uuid);
                });
            });
            b
        };
        row_box.append(&action_btn);

        let row = ListBoxRow::new();
        row.set_child(Some(&row_box));
        list.append(&row);
    }
}
