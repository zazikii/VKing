//! QEMU P2P D-Bus display transport: zero-race `ScanoutDMABUF2` / `ScanoutDMABUF` /
//! `ScanoutMap` / `Scanout`, keyboard, mouse, dynamic resize (`SetUIInfo`),
//! bidirectional clipboard (`org.qemu.Display1.Clipboard`), and audio (`AudioOutListener`).

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_channel::{Receiver, Sender};
use qemu_display::{
    Audio, Clipboard, ClipboardHandler, ClipboardSelection, Console, Display, MouseButton,
};
use tracing::{debug, info, warn};
use zbus::zvariant::Fd;

use crate::MAX_CLIPBOARD_BYTES;
use crate::audio::AudioControl;
use crate::keymap::{QNUM_DELETE, QNUM_LEFT_ALT, QNUM_LEFT_CTRL};
use crate::paintable::{CopyScanout, CopyUpdate, DamageRect, DmabufScanout, ShmScanout};

const LISTENER_PATH: &str = "/org/qemu/Display1/Listener";

#[derive(Debug)]
pub enum DisplayEvent {
    ScanoutDmabuf(DmabufScanout),
    UpdateDmabuf(DamageRect),
    ScanoutMap(ShmScanout),
    UpdateMap(DamageRect),
    ScanoutCopy(CopyScanout),
    UpdateCopy(CopyUpdate),
    GuestClipboardText(String),
    Disable,
    Disconnected(Option<String>),
}

#[derive(Debug)]
pub enum InputCmd {
    KeyPress { qnum: u32, keysym: u32 },
    KeyRelease { qnum: u32, keysym: u32 },
    MouseMove { gx: u32, gy: u32, dx: i32, dy: i32 },
    MousePress(MouseButton),
    MouseRelease(MouseButton),
    MouseWheel(MouseButton),
    ResizeGuest { width: u32, height: u32 },
    SetClipboardEnabled(bool),
    HostClipboardChanged(String),
    SendCtrlAltDel,
}

struct BaseListener {
    tx: Sender<DisplayEvent>,
}

impl Drop for BaseListener {
    fn drop(&mut self) {
        let _ = self.tx.try_send(DisplayEvent::Disconnected(None));
    }
}

#[zbus::interface(name = "org.qemu.Display1.Listener", spawn = false)]
impl BaseListener {
    async fn scanout(
        &mut self,
        width: u32,
        height: u32,
        stride: u32,
        format: u32,
        data: serde_bytes::ByteBuf,
    ) {
        let _ = self
            .tx
            .send(DisplayEvent::ScanoutCopy(CopyScanout {
                width,
                height,
                stride,
                pixman_format: format,
                data: data.into_vec(),
                is_vnc: false,
            }))
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn update(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        stride: u32,
        _format: u32,
        data: serde_bytes::ByteBuf,
    ) {
        let _ = self
            .tx
            .send(DisplayEvent::UpdateCopy(CopyUpdate {
                x,
                y,
                w,
                h,
                stride,
                data: data.into_vec(),
            }))
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    #[zbus(name = "ScanoutDMABUF")]
    async fn scanout_dmabuf(
        &mut self,
        fd: Fd<'_>,
        width: u32,
        height: u32,
        stride: u32,
        fourcc: u32,
        modifier: u64,
        y0_top: bool,
    ) -> zbus::fdo::Result<()> {
        let owned = fd
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| zbus::fdo::Error::Failed(format!("dup dmabuf fd: {e}")))?;

        let _ = self
            .tx
            .send(DisplayEvent::ScanoutDmabuf(DmabufScanout {
                fds: vec![owned],
                x: 0,
                y: 0,
                width,
                height,
                backing_width: width,
                backing_height: height,
                offsets: vec![0],
                strides: vec![stride],
                num_planes: 1,
                fourcc,
                modifier,
                y0_top,
                is_v2: false,
            }))
            .await;
        Ok(())
    }

    #[zbus(name = "UpdateDMABUF")]
    async fn update_dmabuf(&mut self, x: i32, y: i32, w: i32, h: i32) -> zbus::fdo::Result<()> {
        let _ = self
            .tx
            .send(DisplayEvent::UpdateDmabuf(DamageRect { x, y, w, h }))
            .await;
        Ok(())
    }

    async fn disable(&mut self) {
        let _ = self.tx.send(DisplayEvent::Disable).await;
    }

    async fn mouse_set(&mut self, _x: i32, _y: i32, _on: i32) {}

    async fn cursor_define(
        &mut self,
        _width: i32,
        _height: i32,
        _hot_x: i32,
        _hot_y: i32,
        _data: Vec<u8>,
    ) {
    }

    #[zbus(property)]
    fn interfaces(&self) -> Vec<String> {
        vec![
            "org.qemu.Display1.Listener.Unix.ScanoutDMABUF2".to_string(),
            "org.qemu.Display1.Listener.Unix.Map".to_string(),
        ]
    }
}

struct Dmabuf2Listener {
    tx: Sender<DisplayEvent>,
}

#[zbus::interface(name = "org.qemu.Display1.Listener.Unix.ScanoutDMABUF2", spawn = false)]
impl Dmabuf2Listener {
    #[allow(clippy::too_many_arguments)]
    #[zbus(name = "ScanoutDMABUF2")]
    async fn scanout_dmabuf2(
        &mut self,
        fds: Vec<Fd<'_>>,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        offset: Vec<u32>,
        stride: Vec<u32>,
        num_planes: u32,
        fourcc: u32,
        backing_width: u32,
        backing_height: u32,
        modifier: u64,
        y0_top: bool,
    ) -> zbus::fdo::Result<()> {
        let mut owned_fds = Vec::with_capacity(fds.len());
        for fd in fds {
            let dup = fd
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| zbus::fdo::Error::Failed(format!("dup dmabuf2 fd: {e}")))?;
            owned_fds.push(dup);
        }

        let _ = self
            .tx
            .send(DisplayEvent::ScanoutDmabuf(DmabufScanout {
                fds: owned_fds,
                x,
                y,
                width,
                height,
                backing_width,
                backing_height,
                offsets: offset,
                strides: stride,
                num_planes,
                fourcc,
                modifier,
                y0_top,
                is_v2: true,
            }))
            .await;
        Ok(())
    }
}

struct MapListener {
    tx: Sender<DisplayEvent>,
}

#[zbus::interface(name = "org.qemu.Display1.Listener.Unix.Map", spawn = false)]
impl MapListener {
    async fn scanout_map(
        &mut self,
        fd: Fd<'_>,
        offset: u32,
        width: u32,
        height: u32,
        stride: u32,
        format: u32,
    ) -> zbus::fdo::Result<()> {
        let owned = fd
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| zbus::fdo::Error::Failed(format!("dup shm fd: {e}")))?;
        let _ = self
            .tx
            .send(DisplayEvent::ScanoutMap(ShmScanout {
                fd: owned,
                offset,
                width,
                height,
                stride,
                pixman_format: format,
            }))
            .await;
        Ok(())
    }

    async fn update_map(&mut self, x: i32, y: i32, w: i32, h: i32) -> zbus::fdo::Result<()> {
        let _ = self
            .tx
            .send(DisplayEvent::UpdateMap(DamageRect { x, y, w, h }))
            .await;
        Ok(())
    }
}

struct DbusClipboardHandler {
    proxy: qemu_display::ClipboardProxy<'static>,
    event_tx: Sender<DisplayEvent>,
    host_text: Arc<Mutex<String>>,
    enabled: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl ClipboardHandler for DbusClipboardHandler {
    async fn register(&mut self) {}
    async fn unregister(&mut self) {}

    async fn grab(&mut self, selection: ClipboardSelection, _serial: u32, mimes: Vec<String>) {
        if !self.enabled.load(Ordering::Relaxed) || selection != ClipboardSelection::Clipboard {
            return;
        }
        let wanted = if mimes.iter().any(|m| m == "text/plain;charset=utf-8") {
            "text/plain;charset=utf-8"
        } else if mimes.iter().any(|m| m == "text/plain") {
            "text/plain"
        } else {
            return;
        };
        if let Ok((_mime, bytes)) = self.proxy.request(selection, &[wanted]).await {
            if !clipboard_payload_within_limit(bytes.len()) {
                warn!(
                    bytes = bytes.len(),
                    limit = MAX_CLIPBOARD_BYTES,
                    "ignoring oversized guest clipboard payload"
                );
                return;
            }
            if self.enabled.load(Ordering::Relaxed)
                && let Ok(text) = String::from_utf8(bytes)
            {
                if let Ok(mut guard) = self.host_text.lock() {
                    *guard = text.clone();
                }
                let _ = self
                    .event_tx
                    .send(DisplayEvent::GuestClipboardText(text))
                    .await;
            }
        }
    }

    async fn release(&mut self, _selection: ClipboardSelection) {}

    async fn request(
        &mut self,
        _selection: ClipboardSelection,
        _mimes: Vec<String>,
    ) -> qemu_display::Result<(String, Vec<u8>)> {
        if !self.enabled.load(Ordering::Relaxed) {
            return Ok(("text/plain;charset=utf-8".to_string(), Vec::new()));
        }
        let text = self.host_text.lock().map(|g| g.clone()).unwrap_or_default();
        if !clipboard_payload_within_limit(text.len()) {
            return Ok(("text/plain;charset=utf-8".to_string(), Vec::new()));
        }
        Ok(("text/plain;charset=utf-8".to_string(), text.into_bytes()))
    }
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;

    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is valid writable memory of size `len`.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    (rc == 0).then_some(cred.uid)
}

#[cfg(not(target_os = "linux"))]
fn peer_uid(_stream: &UnixStream) -> Option<u32> {
    None
}

/// Run a complete QEMU D-Bus display session (P2P socket or bus address) until `input_rx` closes.
pub async fn run_dbus_session(
    main_conn: zbus::Connection,
    event_tx: Sender<DisplayEvent>,
    input_rx: Receiver<InputCmd>,
    audio_ctrl: AudioControl,
    clipboard_enabled: Arc<AtomicBool>,
) -> Result<(), String> {
    let _display = Display::new(&main_conn, Option::<&str>::None)
        .await
        .map_err(|e| format!("qemu_display::Display::new failed: {e}"))?;

    let console = Console::new(&main_conn, 0)
        .await
        .map_err(|e| format!("qemu_display::Console::new(0) failed: {e}"))?;

    let (qemu_end, local_end) =
        UnixStream::pair().map_err(|e| format!("UnixStream::pair failed: {e}"))?;

    // Serve all three listener interfaces BEFORE RegisterListener completes (zero race).
    let listener_builder = zbus::connection::Builder::async_io_unix_stream(local_end)
        .p2p()
        .serve_at(
            LISTENER_PATH,
            BaseListener {
                tx: event_tx.clone(),
            },
        )
        .map_err(|e| format!("serve BaseListener: {e}"))?
        .serve_at(
            LISTENER_PATH,
            Dmabuf2Listener {
                tx: event_tx.clone(),
            },
        )
        .map_err(|e| format!("serve Dmabuf2Listener: {e}"))?
        .serve_at(
            LISTENER_PATH,
            MapListener {
                tx: event_tx.clone(),
            },
        )
        .map_err(|e| format!("serve MapListener: {e}"))?;

    console
        .proxy
        .register_listener(Fd::from(&qemu_end))
        .await
        .map_err(|e| format!("Console::RegisterListener failed: {e}"))?;

    let _listener_conn = listener_builder
        .build()
        .await
        .map_err(|e| format!("Listener D-Bus handshake failed: {e}"))?;

    // Optional bidirectional clipboard (gated by per-VM toggle, off by default).
    let host_clipboard_text = Arc::new(Mutex::new(String::new()));
    let clipboard = match Clipboard::new(&main_conn).await {
        Ok(cb) => {
            let handler = DbusClipboardHandler {
                proxy: cb.proxy.clone(),
                event_tx: event_tx.clone(),
                host_text: Arc::clone(&host_clipboard_text),
                enabled: Arc::clone(&clipboard_enabled),
            };
            if let Err(e) = cb.register(handler).await {
                debug!("QEMU clipboard unavailable on this VM: {e}");
                None
            } else {
                info!(
                    enabled = clipboard_enabled.load(Ordering::Relaxed),
                    "QEMU D-Bus clipboard channel registered"
                );
                Some(cb)
            }
        }
        Err(_) => None,
    };

    // Optional audio output listener -> cpal playback thread.
    let mut _audio = match Audio::new(&main_conn, Option::<&str>::None).await {
        Ok(mut audio) => {
            if let Err(e) = audio.register_out_listener(audio_ctrl.make_handler()).await {
                debug!("QEMU audio output unavailable on this VM: {e}");
                None
            } else {
                info!("QEMU D-Bus audio playback active");
                Some(audio)
            }
        }
        Err(_) => None,
    };

    let mut is_abs = console.mouse.is_absolute().await.unwrap_or(true);
    let mut clipboard_serial: u32 = 1;
    let mut motion_count: u32 = 0;

    while let Ok(cmd) = input_rx.recv().await {
        match cmd {
            InputCmd::KeyPress { qnum, .. } => {
                let _ = console.keyboard.press(qnum).await;
            }
            InputCmd::KeyRelease { qnum, .. } => {
                let _ = console.keyboard.release(qnum).await;
            }
            InputCmd::MouseMove { gx, gy, dx, dy } => {
                motion_count = motion_count.wrapping_add(1);
                if motion_count.is_multiple_of(120)
                    && let Ok(val) = console.mouse.is_absolute().await
                {
                    is_abs = val;
                }
                if is_abs {
                    let _ = console.mouse.set_abs_position(gx, gy).await;
                } else if dx != 0 || dy != 0 {
                    let _ = console.mouse.rel_motion(dx, dy).await;
                }
            }
            InputCmd::MousePress(btn) => {
                let _ = console.mouse.press(btn).await;
            }
            InputCmd::MouseRelease(btn) => {
                let _ = console.mouse.release(btn).await;
            }
            InputCmd::MouseWheel(btn) => {
                let _ = console.mouse.press(btn).await;
                let _ = console.mouse.release(btn).await;
            }
            InputCmd::ResizeGuest { width, height } => {
                // Approximate physical mm at 96 DPI so guest scaling stays crisp.
                let w_mm = ((width as f64 / 96.0) * 25.4).clamp(50.0, 4000.0) as u16;
                let h_mm = ((height as f64 / 96.0) * 25.4).clamp(50.0, 4000.0) as u16;
                if let Err(e) = console
                    .proxy
                    .set_ui_info(w_mm, h_mm, 0, 0, width, height)
                    .await
                {
                    debug!("Console::SetUIInfo({width}x{height}) ignored: {e}");
                }
            }
            InputCmd::SetClipboardEnabled(on) => {
                clipboard_enabled.store(on, Ordering::Relaxed);
                if !on {
                    if let Ok(mut guard) = host_clipboard_text.lock() {
                        guard.clear();
                    }
                    if let Some(cb) = &clipboard {
                        let _ = cb.proxy.release(ClipboardSelection::Clipboard).await;
                    }
                }
            }
            InputCmd::HostClipboardChanged(text) => {
                if !clipboard_enabled.load(Ordering::Relaxed) {
                    continue;
                }
                if let Ok(mut guard) = host_clipboard_text.lock() {
                    if *guard == text {
                        continue;
                    }
                    *guard = text;
                }
                if let Some(cb) = &clipboard {
                    clipboard_serial = clipboard_serial.wrapping_add(1);
                    let _ = cb
                        .proxy
                        .grab(
                            ClipboardSelection::Clipboard,
                            clipboard_serial,
                            &["text/plain;charset=utf-8", "text/plain"],
                        )
                        .await;
                }
            }
            InputCmd::SendCtrlAltDel => {
                let _ = console.keyboard.press(QNUM_LEFT_CTRL).await;
                let _ = console.keyboard.press(QNUM_LEFT_ALT).await;
                let _ = console.keyboard.press(QNUM_DELETE).await;
                let _ = console.keyboard.release(QNUM_DELETE).await;
                let _ = console.keyboard.release(QNUM_LEFT_ALT).await;
                let _ = console.keyboard.release(QNUM_LEFT_CTRL).await;
            }
        }
    }

    let _ = main_conn.close().await;
    Ok(())
}

/// Build a P2P `zbus::Connection` from a `virDomainOpenGraphicsFD` socket.
pub async fn open_p2p_connection(stream: UnixStream) -> Result<zbus::Connection, String> {
    let uid = peer_uid(&stream);
    let mut builder = zbus::connection::Builder::async_io_unix_stream(stream).p2p();
    if let Some(uid) = uid {
        builder = builder.user_id(uid);
    }
    builder
        .build()
        .await
        .map_err(|e| format!("P2P D-Bus connection failed: {e}"))
}

/// Guest clipboard payloads larger than `MAX_CLIPBOARD_BYTES` are dropped rather than copied
/// into the host clipboard (matching the VNC `ServerCutText` limit).
fn clipboard_payload_within_limit(len: usize) -> bool {
    len <= MAX_CLIPBOARD_BYTES
}

/// Validate a QEMU D-Bus display address from a domain XML `<graphics type='dbus' address='...'>`.
///
/// Only local AF_UNIX transports are accepted. zbus also understands `unixexec:` (spawns an
/// arbitrary program when connecting), `tcp:` / `nonce-tcp:` (connects to a remote host), and
/// `autolaunch:` / `ibus:` (spawn helper programs). Domain XML is untrusted input (imported VM
/// definitions), so none of those may ever be triggered by a VM definition.
pub fn is_local_dbus_display_address(address: &str) -> bool {
    address
        .parse::<zbus::Address>()
        .map(|addr| matches!(addr.transport(), zbus::address::Transport::Unix(_)))
        .unwrap_or(false)
}

/// Build a bus `zbus::Connection` from a D-Bus address string.
pub async fn open_address_connection(address: &str) -> Result<zbus::Connection, String> {
    if !is_local_dbus_display_address(address) {
        return Err(
            "refusing QEMU D-Bus display address: only local unix: socket addresses are allowed"
                .into(),
        );
    }
    let builder = zbus::connection::Builder::address(address)
        .map_err(|e| format!("invalid D-Bus address '{address}': {e}"))?;
    builder
        .build()
        .await
        .map_err(|e| format!("D-Bus address connection failed: {e}"))
}

pub fn log_disconnect(err: &str) {
    warn!("D-Bus display disconnected: {err}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbus_display_address_accepts_only_local_unix_transports() {
        assert!(is_local_dbus_display_address(
            "unix:path=/run/user/1000/qemu/dbus"
        ));
        assert!(is_local_dbus_display_address(
            "unix:abstract=/tmp/dbus-abc123"
        ));

        // `unixexec:` executes an arbitrary command when zbus connects.
        assert!(!is_local_dbus_display_address(
            "unixexec:path=/bin/sh,argv1=-c,argv2=id"
        ));
        // Remote / non-local transports.
        assert!(!is_local_dbus_display_address(
            "tcp:host=example.com,port=12345"
        ));
        assert!(!is_local_dbus_display_address(
            "nonce-tcp:host=127.0.0.1,port=12345,noncefile=/tmp/n"
        ));
        assert!(!is_local_dbus_display_address("autolaunch:"));
        assert!(!is_local_dbus_display_address("ibus:"));
        assert!(!is_local_dbus_display_address("not a D-Bus address"));
        assert!(!is_local_dbus_display_address(""));
    }

    #[test]
    fn guest_clipboard_payloads_are_capped_at_one_mib() {
        assert!(clipboard_payload_within_limit(0));
        assert!(clipboard_payload_within_limit(MAX_CLIPBOARD_BYTES));
        assert!(!clipboard_payload_within_limit(MAX_CLIPBOARD_BYTES + 1));
    }
}
