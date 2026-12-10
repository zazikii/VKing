//! Step 0 throwaway probe for `vmui`.
//!
//! Proves the core display pipeline before building the full workspace:
//! 1. Connects to `qemu:///system` on a worker thread and starts a transient
//!    `vmui-test-step0` VM with `<graphics type='dbus' p2p='yes'>`, GL on,
//!    and virtio-gpu (`accel3d='yes'`, `blob='on'`).
//! 2. Acquires the P2P D-Bus socket via `virDomainOpenGraphicsFD`.
//! 3. Displays frames in a GTK4 window (`GdkDmabufTexture` + `GtkGraphicsOffload`)
//!    with working mouse and German-layout-safe QNUM keyboard input.
//! 4. Logs transport (DMABUF vs SHM vs copy), FPS, and process CPU usage every second.
//!    Never silently hides DMABUF import failures.

mod dbus_display;
mod keymap;
mod paintable;

use std::cell::{Cell, RefCell};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, ContentFit, EventControllerKey, EventControllerMotion,
    EventControllerScroll, EventControllerScrollFlags, GestureClick, GraphicsOffload,
    GraphicsOffloadEnabled, Picture, gdk, glib,
};
use qemu_display::MouseButton;
use virt::connect::Connect;
use virt::sys::VIR_DOMAIN_OPEN_GRAPHICS_SKIPAUTH;

use crate::dbus_display::DisplayEvent;
use crate::paintable::VmPaintable;

/// Working application name kept in one constant.
pub const APP_NAME: &str = "vmui";

const DEFAULT_TEST_VM_NAME: &str = "vmui-test-step0";
const TEST_VM_PREFIX: &str = "vmui-test-";

#[derive(Debug, Clone)]
struct CliArgs {
    iso: Option<PathBuf>,
    rendernode: Option<String>,
    existing_domain: Option<String>,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut iso = None;
    let mut rendernode = None;
    let mut existing_domain = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--iso" => {
                let path = args
                    .next()
                    .ok_or_else(|| "--iso requires a path to an ISO image".to_string())?;
                iso = Some(PathBuf::from(path));
            }
            "--rendernode" => {
                let node = args
                    .next()
                    .ok_or_else(|| "--rendernode requires e.g. /dev/dri/renderD128".to_string())?;
                rendernode = Some(node);
            }
            "--domain" => {
                let name = args
                    .next()
                    .ok_or_else(|| "--domain requires a VM name starting with vmui-test-".into())?;
                if !name.starts_with(TEST_VM_PREFIX) {
                    return Err(format!(
                        "safety check: --domain must start with '{TEST_VM_PREFIX}', got '{name}'"
                    ));
                }
                existing_domain = Some(name);
            }
            "-h" | "--help" => {
                println!(
                    "{APP_NAME} Step 0 Display Probe\n\n\
                     USAGE:\n  \
                       cargo run --release -- [OPTIONS]\n\n\
                     OPTIONS:\n  \
                       --iso <PATH>          Boot a Linux live ISO (recommended to exercise 3D VirGL + blob DMABUF)\n  \
                       --rendernode <PATH>   DRI render node for QEMU GL (e.g. /dev/dri/renderD128)\n  \
                       --domain <NAME>       Attach to an existing running 'vmui-test-*' VM instead of creating one\n  \
                       -h, --help            Show this help"
                );
                std::process::exit(0);
            }
            other => {
                return Err(format!("unknown argument '{other}' (try --help)"));
            }
        }
    }

    Ok(CliArgs {
        iso,
        rendernode,
        existing_domain,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

fn build_test_domain_xml(iso: Option<&PathBuf>, rendernode: Option<&str>) -> String {
    let cdrom_xml = match iso {
        Some(path) => {
            let escaped = xml_escape(&path.to_string_lossy());
            format!(
                "    <disk type='file' device='cdrom'>\n\
                     <driver name='qemu' type='raw'/>\n\
                     <source file='{escaped}'/>\n\
                     <target dev='sda' bus='sata'/>\n\
                     <readonly/>\n\
                     <boot order='1'/>\n\
                   </disk>\n"
            )
        }
        None => String::new(),
    };

    let rendernode_attr = match rendernode {
        Some(node) => format!(" rendernode='{}'", xml_escape(node)),
        None => String::new(),
    };

    format!(
        "<domain type='kvm'>\n\
           <name>{DEFAULT_TEST_VM_NAME}</name>\n\
           <memory unit='MiB'>2048</memory>\n\
           <memoryBacking>\n\
             <source type='memfd'/>\n\
             <access mode='shared'/>\n\
           </memoryBacking>\n\
           <vcpu placement='static'>2</vcpu>\n\
           <os firmware='efi'>\n\
             <type arch='x86_64' machine='q35'>hvm</type>\n\
           </os>\n\
           <features>\n\
             <acpi/>\n\
             <apic/>\n\
           </features>\n\
           <cpu mode='host-passthrough'/>\n\
           <devices>\n\
        {cdrom_xml}\
             <graphics type='dbus' p2p='yes'>\n\
               <gl enable='yes'{rendernode_attr}/>\n\
             </graphics>\n\
             <video>\n\
               <model type='virtio' heads='1' primary='yes' blob='on'>\n\
                 <acceleration accel3d='yes'/>\n\
               </model>\n\
             </video>\n\
             <input type='tablet' bus='virtio'/>\n\
             <input type='keyboard' bus='virtio'/>\n\
           </devices>\n\
         </domain>\n"
    )
}

#[derive(Debug)]
enum InputCmd {
    KeyPress(u32),
    KeyRelease(u32),
    MouseMove { gx: u32, gy: u32, dx: i32, dy: i32 },
    MousePress(MouseButton),
    MouseRelease(MouseButton),
    MouseWheel(MouseButton),
}

fn gtk_button_to_qemu(button: u32) -> Option<MouseButton> {
    match button {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Right),
        8 => Some(MouseButton::Side),
        9 => Some(MouseButton::Extra),
        _ => None,
    }
}

/// Map a point inside a `ContentFit::Contain` `Picture` into guest framebuffer pixels.
fn widget_to_guest_coords(
    wx: f64,
    wy: f64,
    widget_w: f64,
    widget_h: f64,
    guest_w: u32,
    guest_h: u32,
) -> Option<(u32, u32)> {
    if widget_w <= 0.0 || widget_h <= 0.0 || guest_w == 0 || guest_h == 0 {
        return None;
    }
    let gw = f64::from(guest_w);
    let gh = f64::from(guest_h);
    let scale = (widget_w / gw).min(widget_h / gh);
    let rendered_w = gw * scale;
    let rendered_h = gh * scale;
    let offset_x = (widget_w - rendered_w) * 0.5;
    let offset_y = (widget_h - rendered_h) * 0.5;

    let gx = ((wx - offset_x) / scale).clamp(0.0, gw - 1.0) as u32;
    let gy = ((wy - offset_y) / scale).clamp(0.0, gh - 1.0) as u32;
    Some((gx, gy))
}

struct CpuSampler {
    ticks_per_sec: f64,
    last_ticks: u64,
    last_wall: Instant,
}

impl CpuSampler {
    fn new() -> Self {
        // SAFETY: `sysconf(_SC_CLK_TCK)` is a standard POSIX query with no preconditions.
        let tps = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let ticks_per_sec = if tps > 0 { tps as f64 } else { 100.0 };
        Self {
            ticks_per_sec,
            last_ticks: read_proc_self_cpu_ticks().unwrap_or(0),
            last_wall: Instant::now(),
        }
    }

    /// Returns process CPU usage percentage (100% = 1 full core) since the previous sample.
    fn sample_percent(&mut self) -> f64 {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_wall).as_secs_f64();
        let cur_ticks = read_proc_self_cpu_ticks().unwrap_or(self.last_ticks);
        let delta_ticks = cur_ticks.saturating_sub(self.last_ticks);
        self.last_ticks = cur_ticks;
        self.last_wall = now;

        if elapsed <= 0.0 {
            return 0.0;
        }
        let cpu_secs = delta_ticks as f64 / self.ticks_per_sec;
        (cpu_secs / elapsed) * 100.0
    }
}

fn read_proc_self_cpu_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // Field 2 (comm) is enclosed in parentheses and may contain spaces; skip past the last ')'.
    let after_comm = stat.rsplit_once(')')?.1;
    let mut fields = after_comm.split_whitespace();
    // After ')': field 3 is index 0; utime is field 14 (index 11), stime is field 15 (index 12).
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime.saturating_add(stime))
}

fn spawn_libvirt_worker(
    args: CliArgs,
    stream_tx: async_channel::Sender<Result<UnixStream, String>>,
    shutdown_rx: mpsc::Receiver<()>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut created_transient = false;
        let conn = match Connect::open(Some("qemu:///system")) {
            Ok(c) => c,
            Err(e) => {
                let _ = stream_tx.send_blocking(Err(format!(
                    "Connect::open(\"qemu:///system\") failed: {e}\n\
                     Check that libvirtd/virtqemud is running and your user is in the 'libvirt' group."
                )));
                return;
            }
        };

        let domain = if let Some(existing) = &args.existing_domain {
            println!("[libvirt] attaching to existing domain '{existing}'");
            match conn.lookup_domain_by_name(existing) {
                Ok(d) => d,
                Err(e) => {
                    let _ = stream_tx
                        .send_blocking(Err(format!("lookup_domain_by_name('{existing}'): {e}")));
                    return;
                }
            }
        } else {
            // Clean up any leftover transient test VM from an earlier interrupted run.
            if let Ok(stale) = conn.lookup_domain_by_name(DEFAULT_TEST_VM_NAME) {
                println!("[libvirt] destroying stale '{DEFAULT_TEST_VM_NAME}'");
                let _ = stale.destroy();
            }

            let xml = build_test_domain_xml(args.iso.as_ref(), args.rendernode.as_deref());
            println!("[libvirt] starting transient VM '{DEFAULT_TEST_VM_NAME}' on qemu:///system");
            if args.iso.is_none() {
                println!(
                    "[libvirt] note: no --iso provided; booting OVMF UEFI only. \
                     Pass --iso /path/to/linux-live.iso to exercise full 3D VirGL + blob='on' DMABUF."
                );
            }

            match conn.create_domain_xml(&xml, 0) {
                Ok(d) => {
                    created_transient = true;
                    d
                }
                Err(e) => {
                    let _ = stream_tx.send_blocking(Err(format!(
                        "create_domain_xml failed: {e}\n\
                         Verify KVM (/dev/kvm), OVMF firmware, and virtio-gpu accel3d/blob support."
                    )));
                    return;
                }
            }
        };

        println!("[libvirt] calling virDomainOpenGraphicsFD(idx=0, SKIPAUTH)");
        let raw_fd = match domain.open_graphics_fd(0, VIR_DOMAIN_OPEN_GRAPHICS_SKIPAUTH) {
            Ok(fd) => fd,
            Err(e) => {
                if created_transient {
                    let _ = domain.destroy();
                }
                let _ =
                    stream_tx.send_blocking(Err(format!("virDomainOpenGraphicsFD failed: {e}")));
                return;
            }
        };

        // SAFETY: `virDomainOpenGraphicsFD` succeeded and transferred ownership of this valid Unix socket FD.
        let stream = unsafe { UnixStream::from_raw_fd(raw_fd as RawFd) };
        let _ = stream_tx.send_blocking(Ok(stream));

        // Keep the libvirt connection alive until the GTK window closes, then clean up.
        let _ = shutdown_rx.recv();
        if created_transient {
            println!("[libvirt] destroying transient VM '{DEFAULT_TEST_VM_NAME}'");
            if let Err(e) = domain.destroy() {
                eprintln!("[libvirt] warning: failed to destroy '{DEFAULT_TEST_VM_NAME}': {e}");
            }
        }
    })
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(2);
        }
    };

    let (stream_tx, stream_rx) = async_channel::bounded::<Result<UnixStream, String>>(1);
    let (shutdown_tx, shutdown_rx) = mpsc::channel::<()>();
    let worker_handle = spawn_libvirt_worker(args, stream_tx, shutdown_rx);

    let shutdown_tx = Rc::new(Mutex::new(Some(shutdown_tx)));
    let stream_rx = RefCell::new(Some(stream_rx));

    let app = Application::builder()
        .application_id("dev.zaziki.vmui.step0")
        .build();

    let shutdown_for_activate = Rc::clone(&shutdown_tx);
    app.connect_activate(move |app| {
        let Some(stream_rx) = stream_rx.borrow_mut().take() else {
            return;
        };

        let display = gdk::Display::default().expect("no default GdkDisplay (Wayland/X11)");
        println!("[gtk] GdkDisplay backend: {}", display.type_().name());

        let paintable = VmPaintable::new(display);

        let picture = Picture::builder()
            .paintable(&paintable)
            .content_fit(ContentFit::Contain)
            .can_shrink(true)
            .focusable(true)
            .hexpand(true)
            .vexpand(true)
            .build();

        let offload = GraphicsOffload::builder()
            .child(&picture)
            .enabled(GraphicsOffloadEnabled::Enabled)
            .build();

        let window = ApplicationWindow::builder()
            .application(app)
            .title(format!("{APP_NAME} Step 0 Probe — connecting..."))
            .default_width(1280)
            .default_height(800)
            .child(&offload)
            .build();

        let (input_tx, input_rx) = async_channel::unbounded::<InputCmd>();

        // Keyboard controller: pass physical keycodes (QNUM) so German layout / AltGr work natively.
        let key_ctrl = EventControllerKey::new();
        {
            let tx = input_tx.clone();
            key_ctrl.connect_key_pressed(move |_ctrl, _keyval, keycode, _state| {
                if let Some(qnum) = keymap::gtk_keycode_to_qnum(keycode) {
                    let _ = tx.try_send(InputCmd::KeyPress(qnum));
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
        }
        {
            let tx = input_tx.clone();
            key_ctrl.connect_key_released(move |_ctrl, _keyval, keycode, _state| {
                if let Some(qnum) = keymap::gtk_keycode_to_qnum(keycode) {
                    let _ = tx.try_send(InputCmd::KeyRelease(qnum));
                }
            });
        }
        picture.add_controller(key_ctrl);

        // Mouse motion controller (tracks both absolute guest position and relative delta).
        let motion_ctrl = EventControllerMotion::new();
        {
            let tx = input_tx.clone();
            let pic_weak = picture.downgrade();
            let paint_clone = paintable.clone();
            let last_pos: RefCell<Option<(f64, f64)>> = RefCell::new(None);
            motion_ctrl.connect_motion(move |_ctrl, x, y| {
                let (dx, dy) = match *last_pos.borrow() {
                    Some((lx, ly)) => ((x - lx).round() as i32, (y - ly).round() as i32),
                    None => (0, 0),
                };
                *last_pos.borrow_mut() = Some((x, y));

                let Some(pic) = pic_weak.upgrade() else {
                    return;
                };
                let (gw, gh) = paint_clone.guest_size();
                if let Some((gx, gy)) = widget_to_guest_coords(
                    x,
                    y,
                    f64::from(pic.width()),
                    f64::from(pic.height()),
                    gw,
                    gh,
                ) {
                    let _ = tx.try_send(InputCmd::MouseMove { gx, gy, dx, dy });
                }
            });
        }
        picture.add_controller(motion_ctrl);

        // Mouse click controller (button 0 = listen to all mouse buttons).
        let click_ctrl = GestureClick::new();
        click_ctrl.set_button(0);
        {
            let tx = input_tx.clone();
            let pic_weak = picture.downgrade();
            click_ctrl.connect_pressed(move |gesture, _n_press, _x, _y| {
                if let Some(pic) = pic_weak.upgrade() {
                    let _ = pic.grab_focus();
                }
                if let Some(btn) = gtk_button_to_qemu(gesture.current_button()) {
                    let _ = tx.try_send(InputCmd::MousePress(btn));
                }
            });
        }
        {
            let tx = input_tx.clone();
            click_ctrl.connect_released(move |gesture, _n_press, _x, _y| {
                if let Some(btn) = gtk_button_to_qemu(gesture.current_button()) {
                    let _ = tx.try_send(InputCmd::MouseRelease(btn));
                }
            });
        }
        picture.add_controller(click_ctrl);

        // Scroll wheel controller.
        let scroll_ctrl = EventControllerScroll::new(
            EventControllerScrollFlags::VERTICAL | EventControllerScrollFlags::DISCRETE,
        );
        {
            let tx = input_tx.clone();
            scroll_ctrl.connect_scroll(move |_ctrl, _dx, dy| {
                if dy < 0.0 {
                    let _ = tx.try_send(InputCmd::MouseWheel(MouseButton::WheelUp));
                    glib::Propagation::Stop
                } else if dy > 0.0 {
                    let _ = tx.try_send(InputCmd::MouseWheel(MouseButton::WheelDown));
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
        }
        picture.add_controller(scroll_ctrl);

        // Telemetry timer: log transport, FPS, and process CPU % once per second.
        {
            let paint_clone = paintable.clone();
            let win_weak = window.downgrade();
            let mut cpu = CpuSampler::new();
            glib::timeout_add_local(Duration::from_secs(1), move || {
                let (transport, gw, gh, fps, total) = paint_clone.take_telemetry();
                let cpu_pct = cpu.sample_percent();
                let summary = transport.summary();
                println!(
                    "[1s] transport={summary} | guest={gw}x{gh} | fps={fps} | total_frames={total} | cpu={cpu_pct:.1}%"
                );
                if let Some(win) = win_weak.upgrade() {
                    win.set_title(Some(&format!(
                        "{APP_NAME} Step 0 | {summary} | {gw}x{gh} | {fps} FPS | CPU {cpu_pct:.1}%"
                    )));
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            });
        }

        // Shutdown transient VM cleanly when the window closes.
        {
            let shutdown_tx = Rc::clone(&shutdown_for_activate);
            window.connect_close_request(move |_win| {
                if let Some(tx) = shutdown_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                glib::Propagation::Proceed
            });
        }

        // Main async task: wait for virDomainOpenGraphicsFD socket, connect P2P D-Bus,
        // forward input events, and apply incoming frames to `VmPaintable`.
        let paint_for_task = paintable.clone();
        let win_weak = window.downgrade();
        glib::spawn_future_local(async move {
            let stream = match stream_rx.recv().await {
                Ok(Ok(s)) => s,
                Ok(Err(err)) => {
                    eprintln!("[ERROR] {err}");
                    if let Some(win) = win_weak.upgrade() {
                        win.close();
                    }
                    return;
                }
                Err(e) => {
                    eprintln!("[ERROR] libvirt worker channel closed unexpectedly: {e}");
                    return;
                }
            };

            let (display_tx, display_rx) = async_channel::bounded::<DisplayEvent>(64);
            let session = match dbus_display::connect_p2p(stream, display_tx).await {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("[ERROR] {err}");
                    if let Some(win) = win_weak.upgrade() {
                        win.close();
                    }
                    return;
                }
            };

            // Forward keyboard and mouse events asynchronously to QEMU D-Bus.
            let kbd = session.console.keyboard.clone();
            let mouse = session.console.mouse.clone();
            let mouse_is_abs = Rc::new(Cell::new(mouse.is_absolute().await.unwrap_or(true)));
            {
                let mouse_poll = mouse.clone();
                let abs_flag = Rc::clone(&mouse_is_abs);
                glib::spawn_future_local(async move {
                    loop {
                        glib::timeout_future_seconds(1).await;
                        match mouse_poll.is_absolute().await {
                            Ok(val) => abs_flag.set(val),
                            Err(_) => break,
                        }
                    }
                });
            }
            glib::spawn_future_local(async move {
                while let Ok(cmd) = input_rx.recv().await {
                    match cmd {
                        InputCmd::KeyPress(qnum) => {
                            let _ = kbd.press(qnum).await;
                        }
                        InputCmd::KeyRelease(qnum) => {
                            let _ = kbd.release(qnum).await;
                        }
                        InputCmd::MouseMove { gx, gy, dx, dy } => {
                            if mouse_is_abs.get() {
                                let _ = mouse.set_abs_position(gx, gy).await;
                            } else if dx != 0 || dy != 0 {
                                let _ = mouse.rel_motion(dx, dy).await;
                            }
                        }
                        InputCmd::MousePress(btn) => {
                            let _ = mouse.press(btn).await;
                        }
                        InputCmd::MouseRelease(btn) => {
                            let _ = mouse.release(btn).await;
                        }
                        InputCmd::MouseWheel(btn) => {
                            let _ = mouse.press(btn).await;
                            let _ = mouse.release(btn).await;
                        }
                    }
                }
            });

            // Keep `_session` alive for the lifetime of the receive loop.
            let _session = session;
            while let Ok(ev) = display_rx.recv().await {
                match ev {
                    DisplayEvent::ScanoutDmabuf(s) => paint_for_task.set_dmabuf_scanout(s),
                    DisplayEvent::UpdateDmabuf(d) => paint_for_task.update_dmabuf(d),
                    DisplayEvent::ScanoutMap(s) => paint_for_task.set_shm_scanout(s),
                    DisplayEvent::UpdateMap(d) => paint_for_task.update_shm(d),
                    DisplayEvent::ScanoutCopy(s) => paint_for_task.set_copy_scanout(s),
                    DisplayEvent::UpdateCopy(u) => paint_for_task.update_copy(u),
                    DisplayEvent::Disable => {
                        println!("[TRANSPORT] display disabled by guest");
                        paint_for_task.disable();
                    }
                    DisplayEvent::Disconnected => {
                        println!("[dbus] QEMU display listener disconnected");
                        break;
                    }
                }
            }
        });

        window.present();
        let _ = picture.grab_focus();
    });

    app.run_with_args::<&str>(&[]);

    // Ensure the libvirt worker thread tears down the transient VM before exiting.
    if let Some(tx) = shutdown_tx.lock().unwrap().take() {
        let _ = tx.send(());
    }
    let _ = worker_handle.join();
}
