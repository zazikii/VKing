//! High-level GTK4 `VmDisplayWidget`: embeds `GtkGraphicsOffload` + `GtkPicture`,
//! HUD telemetry bar, clear `Right Ctrl` release key, debounced dynamic guest resize,
//! clipboard sharing, audio mute toggle, and fullscreen toggle.

use std::cell::{Cell, RefCell};
use std::net::TcpStream;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_channel::Sender;
use gtk4::glib::translate::IntoGlib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, ContentFit, EventControllerKey, EventControllerMotion,
    EventControllerScroll, EventControllerScrollFlags, GestureClick, GraphicsOffload,
    GraphicsOffloadEnabled, Label, Orientation, Picture, ToggleButton, gdk, glib,
};
use qemu_display::MouseButton;
use vmui_core::GraphicsStream;

use crate::audio::AudioControl;
use crate::dbus::{
    DisplayEvent, InputCmd, log_disconnect, open_address_connection, open_p2p_connection,
    run_dbus_session,
};
use crate::keymap::{GTK_KEYCODE_RIGHT_CTRL, gtk_keycode_to_qnum};
use crate::paintable::VmPaintable;
use crate::vnc::{VncTransport, spawn_vnc_session};

/// Embeddable VM display widget combining HUD controls and zero-copy `GtkGraphicsOffload`.
pub struct VmDisplayWidget {
    root: GtkBox,
    input_tx: RefCell<Option<Sender<InputCmd>>>,
    alive: Rc<Cell<bool>>,
}

/// Pure clipboard focus policy. `WidgetExt::has_focus()` only reports the focus widget inside
/// the toplevel and stays true while that window is inactive, so the window itself must be
/// active as well before host<->guest clipboard text is exchanged.
fn clipboard_sync_allowed(window_active: bool, captured: bool, screen_focused: bool) -> bool {
    window_active && (captured || screen_focused)
}

/// True when `pic` is attached to a toplevel window that is currently the active window.
fn screen_window_active(pic: &Picture) -> bool {
    pic.root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
        .is_some_and(|w| w.is_active())
}

/// Clipboard gate for the current widget state: active VKing window AND (captured input or
/// keyboard focus on the VM screen).
fn clipboard_gate(pic: &Picture, captured: &Cell<bool>) -> bool {
    clipboard_sync_allowed(screen_window_active(pic), captured.get(), pic.has_focus())
}

impl VmDisplayWidget {
    pub fn connect(
        stream: GraphicsStream,
        clipboard_sharing: bool,
        default_auto_resize: bool,
        on_toggle_fullscreen: impl Fn() + 'static,
        on_toggle_clipboard: impl Fn(bool) + 'static,
    ) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let display = gdk::Display::default().expect("GdkDisplay must exist");
        let paintable = VmPaintable::new(display.clone());
        let audio_ctrl = AudioControl::new();
        let captured = Rc::new(Cell::new(false));
        let auto_resize = Rc::new(Cell::new(default_auto_resize));
        let clipboard_enabled = Arc::new(AtomicBool::new(clipboard_sharing));
        let alive = Rc::new(Cell::new(true));

        // ---------------------------------------------------------------------
        // Display HUD bar (ellipsized labels so HUD never widens tiled windows)
        // ---------------------------------------------------------------------
        let hud = GtkBox::new(Orientation::Horizontal, 6);
        hud.add_css_class("display-hud");
        hud.set_size_request(0, -1);

        let transport_lbl = Label::new(Some("Connecting..."));
        transport_lbl.add_css_class("mono-sm");
        transport_lbl.set_halign(Align::Start);
        transport_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        transport_lbl.set_width_chars(0);
        transport_lbl.set_max_width_chars(30);
        hud.append(&transport_lbl);

        let capture_lbl = Label::new(Some("Click to capture (Right Ctrl releases)"));
        capture_lbl.add_css_class("text-secondary");
        capture_lbl.set_hexpand(true);
        capture_lbl.set_halign(Align::Center);
        capture_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        capture_lbl.set_width_chars(0);
        capture_lbl.set_tooltip_text(Some(
            "Click inside the VM screen to send keyboard input. Press Right Ctrl to release.",
        ));
        hud.append(&capture_lbl);

        let resize_toggle = ToggleButton::with_label("Auto-resize");
        resize_toggle.set_active(default_auto_resize);
        resize_toggle.set_tooltip_text(Some("Resize guest display to fit window"));
        {
            let ar = Rc::clone(&auto_resize);
            resize_toggle.connect_toggled(move |b| ar.set(b.is_active()));
        }
        hud.append(&resize_toggle);

        let clip_toggle = ToggleButton::with_label("Share clipboard");
        clip_toggle.set_active(clipboard_sharing);
        clip_toggle.set_tooltip_text(Some(
            "Share clipboard with this VM (off by default, stored locally outside VM XML; both directions require VM screen focus)",
        ));
        hud.append(&clip_toggle);

        let mute_toggle = ToggleButton::with_label("Sound");
        mute_toggle.set_active(true);
        mute_toggle.set_tooltip_text(Some("Toggle VM audio playback"));
        {
            let ac = audio_ctrl.clone();
            mute_toggle.connect_toggled(move |b| {
                let muted = !b.is_active();
                ac.set_muted(muted);
                b.set_label(if muted { "Muted" } else { "Sound" });
            });
        }
        hud.append(&mute_toggle);

        let cad_btn = Button::with_label("Ctrl+Alt+Del");
        cad_btn.set_tooltip_text(Some("Send Ctrl+Alt+Del to guest"));
        hud.append(&cad_btn);

        let fs_btn = Button::with_label("F11");
        fs_btn.set_tooltip_text(Some("Toggle fullscreen (F11)"));
        fs_btn.connect_clicked(move |_| on_toggle_fullscreen());
        hud.append(&fs_btn);

        root.append(&hud);

        // Loud DMABUF error banner (hidden unless DMABUF build fails)
        let err_banner = Label::new(None);
        err_banner.add_css_class("error-banner");
        err_banner.set_margin_top(6);
        err_banner.set_margin_start(10);
        err_banner.set_margin_end(10);
        err_banner.set_wrap(true);
        err_banner.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        err_banner.set_halign(Align::Fill);
        err_banner.set_xalign(0.0);
        err_banner.set_visible(false);
        root.append(&err_banner);

        // ---------------------------------------------------------------------
        // Zero-copy display stage: GtkGraphicsOffload -> GtkPicture -> VmPaintable
        // ---------------------------------------------------------------------
        let picture = Picture::builder()
            .paintable(&paintable)
            .content_fit(ContentFit::Contain)
            .can_shrink(true)
            .focusable(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        picture.set_size_request(1, 1);

        let offload = GraphicsOffload::builder()
            .child(&picture)
            .enabled(GraphicsOffloadEnabled::Enabled)
            .build();
        offload.add_css_class("display-stage");
        offload.set_hexpand(true);
        offload.set_vexpand(true);
        offload.set_size_request(1, 1);
        root.append(&offload);

        let (input_tx, input_rx) = async_channel::unbounded::<InputCmd>();
        let (event_tx, event_rx) = async_channel::bounded::<DisplayEvent>(64);

        // Ctrl+Alt+Del button
        {
            let tx = input_tx.clone();
            cad_btn.connect_clicked(move |_| {
                let _ = tx.try_send(InputCmd::SendCtrlAltDel);
            });
        }

        // Capture indicator helper
        let set_captured: Rc<dyn Fn(bool)> = {
            let cap = Rc::clone(&captured);
            let lbl_weak = capture_lbl.downgrade();
            Rc::new(move |on: bool| {
                cap.set(on);
                if let Some(lbl) = lbl_weak.upgrade() {
                    if on {
                        lbl.set_text("Captured — Right Ctrl releases");
                    } else {
                        lbl.set_text("Click to capture (Right Ctrl releases)");
                    }
                }
            })
        };

        // Keyboard input: physical QNUM scancodes for German ISO / AltGr + Right Ctrl release.
        let key_ctrl = EventControllerKey::new();
        {
            let tx = input_tx.clone();
            let cap = Rc::clone(&captured);
            let set_cap = Rc::clone(&set_captured);
            let root_weak = root.downgrade();
            key_ctrl.connect_key_pressed(move |_, keyval, keycode, _| {
                if !cap.get() {
                    return glib::Propagation::Proceed;
                }
                if keyval == gdk::Key::Control_R || keycode == GTK_KEYCODE_RIGHT_CTRL {
                    set_cap(false);
                    // Move focus off the VM display back to the HUD bar so host shortcuts work.
                    if let Some(r) = root_weak.upgrade()
                        && let Some(win) = r.root().and_then(|x| x.downcast::<gtk4::Window>().ok())
                    {
                        gtk4::prelude::GtkWindowExt::set_focus(&win, gtk4::Widget::NONE);
                    }
                    return glib::Propagation::Stop;
                }

                let qnum = gtk_keycode_to_qnum(keycode).unwrap_or(0);
                let keysym = keyval.into_glib();
                if qnum != 0 || keysym != 0 {
                    let _ = tx.try_send(InputCmd::KeyPress { qnum, keysym });
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        {
            let tx = input_tx.clone();
            let cap = Rc::clone(&captured);
            key_ctrl.connect_key_released(move |_, keyval, keycode, _| {
                if !cap.get() {
                    return;
                }
                if keyval == gdk::Key::Control_R || keycode == GTK_KEYCODE_RIGHT_CTRL {
                    return;
                }
                let qnum = gtk_keycode_to_qnum(keycode).unwrap_or(0);
                let keysym = keyval.into_glib();
                if qnum != 0 || keysym != 0 {
                    let _ = tx.try_send(InputCmd::KeyRelease { qnum, keysym });
                }
            });
        }
        picture.add_controller(key_ctrl);

        // Mouse motion
        let motion_ctrl = EventControllerMotion::new();
        {
            let tx = input_tx.clone();
            let pic_weak = picture.downgrade();
            let paint_clone = paintable.clone();
            let last_pos: RefCell<Option<(f64, f64)>> = RefCell::new(None);
            motion_ctrl.connect_motion(move |_, x, y| {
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

        // Mouse clicks (button 0 = all buttons) + capture on click
        let click_ctrl = GestureClick::new();
        click_ctrl.set_button(0);
        {
            let tx = input_tx.clone();
            let pic_weak = picture.downgrade();
            let set_cap = Rc::clone(&set_captured);
            click_ctrl.connect_pressed(move |gesture, _, _, _| {
                if let Some(pic) = pic_weak.upgrade() {
                    let _ = pic.grab_focus();
                }
                set_cap(true);
                if let Some(btn) = gtk_button_to_qemu(gesture.current_button()) {
                    let _ = tx.try_send(InputCmd::MousePress(btn));
                }
            });
        }
        {
            let tx = input_tx.clone();
            click_ctrl.connect_released(move |gesture, _, _, _| {
                if let Some(btn) = gtk_button_to_qemu(gesture.current_button()) {
                    let _ = tx.try_send(InputCmd::MouseRelease(btn));
                }
            });
        }
        picture.add_controller(click_ctrl);

        // Scroll wheel
        let scroll_ctrl = EventControllerScroll::new(
            EventControllerScrollFlags::VERTICAL | EventControllerScrollFlags::DISCRETE,
        );
        {
            let tx = input_tx.clone();
            scroll_ctrl.connect_scroll(move |_, _, dy| {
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

        // Host clipboard -> guest sync (opt-in per VM, focus-gated to the VM screen)
        let host_clipboard = display.clipboard();
        let last_guest_clip = Rc::new(RefCell::new(String::new()));
        {
            let clip_flag = Arc::clone(&clipboard_enabled);
            let tx = input_tx.clone();
            let last_gc = Rc::clone(&last_guest_clip);
            clip_toggle.connect_toggled(move |b| {
                let on = b.is_active();
                clip_flag.store(on, Ordering::Relaxed);
                if !on {
                    last_gc.borrow_mut().clear();
                }
                let _ = tx.try_send(InputCmd::SetClipboardEnabled(on));
                on_toggle_clipboard(on);
            });
        }
        {
            let tx = input_tx.clone();
            let last_gc = Rc::clone(&last_guest_clip);
            let alive_cb = Rc::clone(&alive);
            let clip_flag = Arc::clone(&clipboard_enabled);
            let pic_weak = picture.downgrade();
            let cap_cb = Rc::clone(&captured);
            host_clipboard.connect_changed(move |cb| {
                if !alive_cb.get() || !clip_flag.load(Ordering::Relaxed) {
                    return;
                }
                let Some(pic) = pic_weak.upgrade() else {
                    return;
                };
                if !clipboard_gate(&pic, &cap_cb) {
                    return;
                }
                let tx = tx.clone();
                let last_gc = Rc::clone(&last_gc);
                let clip_flag_done = Arc::clone(&clip_flag);
                let pic_done = pic_weak.clone();
                let cap_done = Rc::clone(&cap_cb);
                cb.read_text_async(gtk4::gio::Cancellable::NONE, move |res| {
                    let still_focused = pic_done
                        .upgrade()
                        .is_some_and(|p| clipboard_gate(&p, &cap_done));
                    if !clip_flag_done.load(Ordering::Relaxed) || !still_focused {
                        return;
                    }
                    if let Ok(Some(text)) = res {
                        let s = text.to_string();
                        if *last_gc.borrow() != s {
                            let _ = tx.try_send(InputCmd::HostClipboardChanged(s));
                        }
                    }
                });
            });
        }

        // Telemetry + responsive debounced dynamic guest resize timer
        {
            let paint_clone = paintable.clone();
            let lbl_weak = transport_lbl.downgrade();
            let err_weak = err_banner.downgrade();
            let pic_weak = picture.downgrade();
            let tx = input_tx.clone();
            let ar = Rc::clone(&auto_resize);
            let alive_t = Rc::clone(&alive);
            let cap_t = Rc::clone(&captured);
            let set_cap_t = Rc::clone(&set_captured);
            let pic_focus_t = picture.downgrade();
            let last_sent_size = Cell::new((0u32, 0u32));
            let tick = Cell::new(0u32);

            glib::timeout_add_local(Duration::from_millis(250), move || {
                if !alive_t.get() {
                    return glib::ControlFlow::Break;
                }
                // Release input capture when the VKing window loses focus (Alt-Tab etc.);
                // clipboard sync and captured keyboard input must never outlive window focus.
                if cap_t.get()
                    && !pic_focus_t
                        .upgrade()
                        .is_some_and(|p| screen_window_active(&p))
                {
                    set_cap_t(false);
                }
                let t = tick.get().wrapping_add(1);
                tick.set(t);

                // Update FPS / telemetry label every 500 ms.
                if t.is_multiple_of(2) {
                    let (transport, gw, gh, frames_half_sec) = paint_clone.take_telemetry();
                    let fps = frames_half_sec * 2;
                    if let Some(lbl) = lbl_weak.upgrade() {
                        lbl.set_text(&format!(
                            "{}  ·  {}×{}  ·  {} FPS",
                            transport.short_label(),
                            gw,
                            gh,
                            fps
                        ));
                    }
                    if let Some(eb) = err_weak.upgrade() {
                        if transport.is_error() {
                            eb.set_text(&transport.short_label());
                            eb.set_visible(true);
                        } else {
                            eb.set_visible(false);
                        }
                    }
                }

                // Dynamic guest resize when Auto-resize is active and widget dimensions changed.
                if ar.get()
                    && let Some(pic) = pic_weak.upgrade()
                {
                    let (gw, gh) = paint_clone.guest_size();
                    let scale = pic.scale_factor().max(1) as u32;
                    let w = (pic.width().max(0) as u32) * scale;
                    let h = (pic.height().max(0) as u32) * scale;
                    if w >= 320 && h >= 240 && (w, h) != last_sent_size.get() && (w, h) != (gw, gh)
                    {
                        last_sent_size.set((w, h));
                        let _ = tx.try_send(InputCmd::ResizeGuest {
                            width: w,
                            height: h,
                        });
                    }
                }

                glib::ControlFlow::Continue
            });
        }

        // Launch transport backend (D-Bus P2P / D-Bus Address / VNC FD / VNC TCP)
        match stream {
            GraphicsStream::DbusP2p { stream } => {
                let ev_tx = event_tx.clone();
                let ac = audio_ctrl;
                let clip_bg = Arc::clone(&clipboard_enabled);
                glib::spawn_future_local(async move {
                    match open_p2p_connection(stream).await {
                        Ok(conn) => {
                            if let Err(err) =
                                run_dbus_session(conn, ev_tx.clone(), input_rx, ac, clip_bg).await
                            {
                                log_disconnect(&err);
                                let _ = ev_tx.send(DisplayEvent::Disconnected(Some(err))).await;
                            }
                        }
                        Err(err) => {
                            log_disconnect(&err);
                            let _ = ev_tx.send(DisplayEvent::Disconnected(Some(err))).await;
                        }
                    }
                });
            }
            GraphicsStream::DbusAddress { address } => {
                let ev_tx = event_tx.clone();
                let ac = audio_ctrl;
                let clip_bg = Arc::clone(&clipboard_enabled);
                glib::spawn_future_local(async move {
                    match open_address_connection(&address).await {
                        Ok(conn) => {
                            if let Err(err) =
                                run_dbus_session(conn, ev_tx.clone(), input_rx, ac, clip_bg).await
                            {
                                log_disconnect(&err);
                                let _ = ev_tx.send(DisplayEvent::Disconnected(Some(err))).await;
                            }
                        }
                        Err(err) => {
                            log_disconnect(&err);
                            let _ = ev_tx.send(DisplayEvent::Disconnected(Some(err))).await;
                        }
                    }
                });
            }
            GraphicsStream::VncFd { stream } => {
                spawn_vnc_session(
                    VncTransport::Unix(stream),
                    event_tx,
                    input_rx,
                    Arc::clone(&clipboard_enabled),
                );
            }
            GraphicsStream::VncTcp { host, port } => {
                let ev_tx = event_tx.clone();
                let clip_bg = Arc::clone(&clipboard_enabled);
                let _ = std::thread::Builder::new()
                    .name("vmui-vnc-connect".into())
                    .spawn(move || match TcpStream::connect((host.as_str(), port)) {
                        Ok(tcp) => {
                            spawn_vnc_session(VncTransport::Tcp(tcp), ev_tx, input_rx, clip_bg)
                        }
                        Err(e) => {
                            let _ = ev_tx.send_blocking(DisplayEvent::Disconnected(Some(format!(
                                "VNC TCP {host}:{port} connect failed: {e}"
                            ))));
                        }
                    });
            }
        }

        // Apply incoming frames & guest clipboard onto the GTK main thread
        {
            let paint_clone = paintable;
            let err_weak = err_banner.downgrade();
            let cb_host = display.clipboard();
            let last_gc = last_guest_clip;
            let alive_ev = Rc::clone(&alive);
            let clip_ev = Arc::clone(&clipboard_enabled);
            let cap_ev = Rc::clone(&captured);
            let pic_ev = picture.downgrade();
            glib::spawn_future_local(async move {
                while let Ok(ev) = event_rx.recv().await {
                    if !alive_ev.get() {
                        break;
                    }
                    match ev {
                        DisplayEvent::ScanoutDmabuf(s) => paint_clone.set_dmabuf_scanout(s),
                        DisplayEvent::UpdateDmabuf(d) => paint_clone.update_dmabuf(d),
                        DisplayEvent::ScanoutMap(s) => paint_clone.set_shm_scanout(s),
                        DisplayEvent::UpdateMap(d) => paint_clone.update_shm(d),
                        DisplayEvent::ScanoutCopy(s) => paint_clone.set_copy_scanout(s),
                        DisplayEvent::UpdateCopy(u) => paint_clone.update_copy(u),
                        DisplayEvent::GuestClipboardText(text) => {
                            let focused = pic_ev
                                .upgrade()
                                .is_some_and(|p| clipboard_gate(&p, &cap_ev));
                            if clip_ev.load(Ordering::Relaxed) && focused {
                                *last_gc.borrow_mut() = text.clone();
                                cb_host.set_text(&text);
                            }
                        }
                        DisplayEvent::Disable => paint_clone.disable(),
                        DisplayEvent::Disconnected(reason) => {
                            paint_clone.set_disconnected();
                            if let (Some(msg), Some(eb)) = (reason, err_weak.upgrade()) {
                                eb.set_text(&msg);
                                eb.set_visible(true);
                            }
                            break;
                        }
                    }
                }
            });
        }

        Self {
            root,
            input_tx: RefCell::new(Some(input_tx)),
            alive,
        }
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    /// Close the active display session cleanly (drops D-Bus/VNC connections and audio).
    pub fn disconnect(&self) {
        self.alive.set(false);
        self.input_tx.borrow_mut().take();
    }
}

impl Drop for VmDisplayWidget {
    fn drop(&mut self) {
        self.disconnect();
    }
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

/// Map a pointer position inside a `ContentFit::Contain` `Picture` into guest pixel coords.
pub fn widget_to_guest_coords(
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

#[cfg(test)]
mod tests {
    use super::{clipboard_sync_allowed, widget_to_guest_coords};

    #[test]
    fn clipboard_requires_active_window_and_screen_focus_or_capture() {
        // Active window + captured input or screen focus -> allowed.
        assert!(clipboard_sync_allowed(true, true, false));
        assert!(clipboard_sync_allowed(true, false, true));
        assert!(clipboard_sync_allowed(true, true, true));

        // Window inactive (e.g. Alt-Tab away) -> never allowed, even with stale capture.
        assert!(!clipboard_sync_allowed(false, true, true));
        assert!(!clipboard_sync_allowed(false, true, false));

        // Active window but neither focus nor capture -> not allowed.
        assert!(!clipboard_sync_allowed(true, false, false));
    }

    #[test]
    fn letterboxed_pointer_mapping() {
        // 1920x1080 guest inside 1920x1200 widget => vertical offset 60px each side, scale 1.0
        assert_eq!(
            widget_to_guest_coords(960.0, 600.0, 1920.0, 1200.0, 1920, 1080),
            Some((960, 540))
        );
        // Top letterbox bar clamps to y = 0
        assert_eq!(
            widget_to_guest_coords(100.0, 10.0, 1920.0, 1200.0, 1920, 1080),
            Some((100, 0))
        );
    }
}
