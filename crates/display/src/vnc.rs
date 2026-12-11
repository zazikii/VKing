//! Native Rust RFC 6143 (RFB 3.8) VNC fallback client for VMs where DMABUF / D-Bus
//! is unavailable (such as legacy `virt-manager` VMs configured with `<graphics type='vnc'/>`).
//!
//! Supports Unix domain sockets (`virDomainOpenGraphicsFD`) and TCP, Raw & CopyRect
//! encodings, DesktopSize / ExtendedDesktopSize dynamic resize, QEMU Extended Key Event
//! (`-258`) for German hardware scancodes, and clipboard text sync.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_channel::{Receiver, Sender};
use qemu_display::MouseButton;
use tracing::{debug, info, warn};

use crate::dbus::{DisplayEvent, InputCmd};
use crate::keymap::{QNUM_DELETE, QNUM_LEFT_ALT, QNUM_LEFT_CTRL};
use crate::paintable::{CopyScanout, CopyUpdate, MAX_FRAME_DIM, MAX_FRAME_PIXELS, PIXMAN_X8R8G8B8};

const ENC_RAW: i32 = 0;
const ENC_COPYRECT: i32 = 1;
const ENC_DESKTOP_SIZE: i32 = -223;
const ENC_QEMU_EXTENDED_KEY: i32 = -258;
const ENC_EXTENDED_DESKTOP_SIZE: i32 = -308;
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
const MAX_DESKTOP_NAME_BYTES: usize = 4096;

/// Validate VNC framebuffer dimensions against `MAX_FRAME_DIM` and `MAX_FRAME_PIXELS`
/// (8192 × 8192, 256 MiB) and return `(byte_len, stride)` using checked `usize` arithmetic.
fn vnc_fb_byte_len(w: u32, h: u32) -> Result<(usize, u32), String> {
    if w == 0 || h == 0 {
        return Err(format!("invalid zero VNC framebuffer size ({w}x{h})"));
    }
    if w > MAX_FRAME_DIM || h > MAX_FRAME_DIM {
        return Err(format!(
            "VNC framebuffer size {w}x{h} exceeds maximum {MAX_FRAME_DIM}x{MAX_FRAME_DIM}"
        ));
    }
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| "VNC framebuffer pixel count overflow".to_string())?;
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "VNC framebuffer {w}x{h} ({pixels} px) exceeds pixel cap {MAX_FRAME_PIXELS} px"
        ));
    }
    let stride_usize = (w as usize)
        .checked_mul(4)
        .ok_or_else(|| "VNC stride overflow".to_string())?;
    let total = stride_usize
        .checked_mul(h as usize)
        .ok_or_else(|| "VNC framebuffer byte size overflow".to_string())?;
    let stride = u32::try_from(stride_usize).map_err(|_| "VNC stride u32 overflow".to_string())?;
    Ok((total, stride))
}

/// Validate a VNC update rectangle against the active framebuffer and return its `w * h * 4`
/// byte size using checked `usize` arithmetic.
fn vnc_rect_byte_len(
    fb_w: u32,
    fb_h: u32,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
) -> Result<usize, String> {
    let end_x = usize::from(x)
        .checked_add(usize::from(w))
        .ok_or_else(|| "VNC rect x + w overflow".to_string())?;
    let end_y = usize::from(y)
        .checked_add(usize::from(h))
        .ok_or_else(|| "VNC rect y + h overflow".to_string())?;
    if end_x > fb_w as usize || end_y > fb_h as usize {
        return Err(format!(
            "VNC rect ({x},{y} {w}x{h}) exceeds framebuffer {fb_w}x{fb_h}"
        ));
    }
    usize::from(w)
        .checked_mul(usize::from(h))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "VNC rect byte size overflow".to_string())
}

/// Read exactly `total` bytes from `reader`, keeping at most `max_keep` bytes in memory and
/// discarding any remainder in a fixed-size scratch buffer so the stream stays synchronized.
fn read_bounded_and_discard(
    reader: &mut impl Read,
    total: usize,
    max_keep: usize,
) -> std::io::Result<Vec<u8>> {
    let keep = total.min(max_keep);
    let mut kept = vec![0u8; keep];
    if keep > 0 {
        reader.read_exact(&mut kept)?;
    }
    let mut remaining = total - keep;
    let mut scratch = [0u8; 8192];
    while remaining > 0 {
        let chunk = remaining.min(scratch.len());
        reader.read_exact(&mut scratch[..chunk])?;
        remaining -= chunk;
    }
    Ok(kept)
}

pub enum VncTransport {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl VncTransport {
    fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Unix(s) => Ok(Self::Unix(s.try_clone()?)),
            Self::Tcp(s) => Ok(Self::Tcp(s.try_clone()?)),
        }
    }

    fn set_read_timeout(&self, dur: Option<Duration>) {
        match self {
            Self::Unix(s) => {
                let _ = s.set_read_timeout(dur);
            }
            Self::Tcp(s) => {
                let _ = s.set_read_timeout(dur);
            }
        }
    }
}

impl Read for VncTransport {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for VncTransport {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.write(buf),
            Self::Tcp(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.flush(),
            Self::Tcp(s) => s.flush(),
        }
    }
}

/// Spawn a blocking VNC reader + writer pair off the GTK main thread.
pub fn spawn_vnc_session(
    transport: VncTransport,
    event_tx: Sender<DisplayEvent>,
    input_rx: Receiver<InputCmd>,
    clipboard_enabled: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new()
        .name("vmui-vnc".into())
        .spawn(move || {
            if let Err(err) = run_vnc_blocking(transport, &event_tx, input_rx, clipboard_enabled) {
                warn!("VNC session ended: {err}");
                let _ = event_tx.send_blocking(DisplayEvent::Disconnected(Some(err)));
            } else {
                let _ = event_tx.send_blocking(DisplayEvent::Disconnected(None));
            }
        });
}

fn run_vnc_blocking(
    mut stream: VncTransport,
    event_tx: &Sender<DisplayEvent>,
    input_rx: Receiver<InputCmd>,
    clipboard_enabled: Arc<AtomicBool>,
) -> Result<(), String> {
    // 1. ProtocolVersion handshake
    let mut ver_buf = [0u8; 12];
    stream
        .read_exact(&mut ver_buf)
        .map_err(|e| format!("VNC version read failed: {e}"))?;
    let ver_str = String::from_utf8_lossy(&ver_buf);
    if !ver_str.starts_with("RFB ") {
        return Err(format!("not an RFB/VNC server (got {ver_str:?})"));
    }
    stream
        .write_all(b"RFB 003.008\n")
        .map_err(|e| format!("VNC version write failed: {e}"))?;

    // 2. Security negotiation (None = 1; local virDomainOpenGraphicsFD with SKIPAUTH uses None)
    let mut num_sec = [0u8; 1];
    stream
        .read_exact(&mut num_sec)
        .map_err(|e| format!("VNC security count read failed: {e}"))?;
    if num_sec[0] == 0 {
        return Err("VNC server rejected connection".into());
    }
    let mut sec_types = vec![0u8; num_sec[0] as usize];
    stream
        .read_exact(&mut sec_types)
        .map_err(|e| format!("VNC security types read failed: {e}"))?;
    if !sec_types.contains(&1) {
        return Err(format!(
            "VNC server requires unsupported authentication (types: {sec_types:?})"
        ));
    }
    stream
        .write_all(&[1u8])
        .map_err(|e| format!("VNC security select failed: {e}"))?;

    let mut sec_result = [0u8; 4];
    stream
        .read_exact(&mut sec_result)
        .map_err(|e| format!("VNC security result read failed: {e}"))?;
    if u32::from_be_bytes(sec_result) != 0 {
        return Err("VNC security handshake failed".into());
    }

    // 3. ClientInit (shared = 1)
    stream
        .write_all(&[1u8])
        .map_err(|e| format!("VNC ClientInit failed: {e}"))?;

    // 4. ServerInit
    let mut srv_init = [0u8; 24];
    stream
        .read_exact(&mut srv_init)
        .map_err(|e| format!("VNC ServerInit read failed: {e}"))?;
    let mut fb_w = u16::from_be_bytes([srv_init[0], srv_init[1]]) as u32;
    let mut fb_h = u16::from_be_bytes([srv_init[2], srv_init[3]]) as u32;
    let (fb_bytes, stride) = vnc_fb_byte_len(fb_w, fb_h)?;
    let name_len =
        u32::from_be_bytes([srv_init[20], srv_init[21], srv_init[22], srv_init[23]]) as usize;
    let name_buf = read_bounded_and_discard(&mut stream, name_len, MAX_DESKTOP_NAME_BYTES)
        .map_err(|e| format!("VNC desktop name read failed: {e}"))?;
    info!(
        "VNC connected: {} ({}x{})",
        String::from_utf8_lossy(&name_buf),
        fb_w,
        fb_h
    );

    // 5. SetPixelFormat: 32bpp BGRX little-endian -> matches GDK B8g8r8x8 directly!
    let set_pf: [u8; 20] = [
        0, 0, 0, 0, // msg type 0 + padding
        32, 24, 0, 1, // bpp=32, depth=24, big-endian=0, true-color=1
        0, 255, 0, 255, 0, 255, // max R/G/B = 255
        16, 8, 0, // R shift=16, G shift=8, B shift=0 -> bytes [B, G, R, X]
        0, 0, 0, // padding
    ];
    stream
        .write_all(&set_pf)
        .map_err(|e| format!("VNC SetPixelFormat failed: {e}"))?;

    // 6. SetEncodings
    let encodings = [
        ENC_RAW,
        ENC_COPYRECT,
        ENC_DESKTOP_SIZE,
        ENC_EXTENDED_DESKTOP_SIZE,
        ENC_QEMU_EXTENDED_KEY,
    ];
    let mut enc_msg = Vec::with_capacity(4 + encodings.len() * 4);
    enc_msg.push(2); // SetEncodings
    enc_msg.push(0);
    enc_msg.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for enc in encodings {
        enc_msg.extend_from_slice(&enc.to_be_bytes());
    }
    stream
        .write_all(&enc_msg)
        .map_err(|e| format!("VNC SetEncodings failed: {e}"))?;

    // Send initial blank scanout so paintable allocates its framebuffer.
    let _ = event_tx.send_blocking(DisplayEvent::ScanoutCopy(CopyScanout {
        width: fb_w,
        height: fb_h,
        stride,
        pixman_format: PIXMAN_X8R8G8B8,
        data: vec![0u8; fb_bytes],
        is_vnc: true,
    }));

    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("VNC clone socket failed: {e}"))?;
    let running = Arc::new(AtomicBool::new(true));
    let has_qemu_ext_key = Arc::new(AtomicBool::new(false));
    let has_ext_desktop = Arc::new(AtomicBool::new(false));

    // Request initial full frame.
    send_fb_update_request(&mut writer, false, fb_w as u16, fb_h as u16)?;

    // Dedicated input writer thread so keyboard/mouse never block on framebuffer reads.
    let mut writer_for_input = stream
        .try_clone()
        .map_err(|e| format!("VNC clone writer failed: {e}"))?;
    let running_in = Arc::clone(&running);
    let ext_key_in = Arc::clone(&has_qemu_ext_key);
    let ext_desk_in = Arc::clone(&has_ext_desktop);
    let clip_in = Arc::clone(&clipboard_enabled);
    let input_thread = std::thread::Builder::new()
        .name("vmui-vnc-input".into())
        .spawn(move || {
            let mut button_mask: u8 = 0;
            let mut last_x: u16 = 0;
            let mut last_y: u16 = 0;

            while let Ok(cmd) = input_rx.recv_blocking() {
                if !running_in.load(Ordering::Relaxed) {
                    break;
                }
                let res = match cmd {
                    InputCmd::KeyPress { qnum, keysym } => {
                        send_key(&mut writer_for_input, true, qnum, keysym, &ext_key_in)
                    }
                    InputCmd::KeyRelease { qnum, keysym } => {
                        send_key(&mut writer_for_input, false, qnum, keysym, &ext_key_in)
                    }
                    InputCmd::MouseMove { gx, gy, .. } => {
                        last_x = gx.min(u32::from(u16::MAX)) as u16;
                        last_y = gy.min(u32::from(u16::MAX)) as u16;
                        send_pointer(&mut writer_for_input, button_mask, last_x, last_y)
                    }
                    InputCmd::MousePress(btn) => {
                        button_mask |= vnc_button_bit(btn);
                        send_pointer(&mut writer_for_input, button_mask, last_x, last_y)
                    }
                    InputCmd::MouseRelease(btn) => {
                        button_mask &= !vnc_button_bit(btn);
                        send_pointer(&mut writer_for_input, button_mask, last_x, last_y)
                    }
                    InputCmd::MouseWheel(btn) => {
                        let bit = vnc_button_bit(btn);
                        let _ =
                            send_pointer(&mut writer_for_input, button_mask | bit, last_x, last_y);
                        send_pointer(&mut writer_for_input, button_mask, last_x, last_y)
                    }
                    InputCmd::ResizeGuest { width, height } => {
                        if ext_desk_in.load(Ordering::Relaxed) {
                            send_set_desktop_size(
                                &mut writer_for_input,
                                width.clamp(320, 7680) as u16,
                                height.clamp(240, 4320) as u16,
                            )
                        } else {
                            Ok(())
                        }
                    }
                    InputCmd::SetClipboardEnabled(on) => {
                        clip_in.store(on, Ordering::Relaxed);
                        Ok(())
                    }
                    InputCmd::HostClipboardChanged(text) => {
                        if clip_in.load(Ordering::Relaxed) {
                            send_client_cut_text(&mut writer_for_input, &text)
                        } else {
                            Ok(())
                        }
                    }
                    InputCmd::SendCtrlAltDel => {
                        let _ = send_key(
                            &mut writer_for_input,
                            true,
                            QNUM_LEFT_CTRL,
                            0xffe3,
                            &ext_key_in,
                        );
                        let _ = send_key(
                            &mut writer_for_input,
                            true,
                            QNUM_LEFT_ALT,
                            0xffe9,
                            &ext_key_in,
                        );
                        let _ = send_key(
                            &mut writer_for_input,
                            true,
                            QNUM_DELETE,
                            0xffff,
                            &ext_key_in,
                        );
                        let _ = send_key(
                            &mut writer_for_input,
                            false,
                            QNUM_DELETE,
                            0xffff,
                            &ext_key_in,
                        );
                        let _ = send_key(
                            &mut writer_for_input,
                            false,
                            QNUM_LEFT_ALT,
                            0xffe9,
                            &ext_key_in,
                        );
                        send_key(
                            &mut writer_for_input,
                            false,
                            QNUM_LEFT_CTRL,
                            0xffe3,
                            &ext_key_in,
                        )
                    }
                };
                if res.is_err() {
                    break;
                }
            }
            running_in.store(false, Ordering::Relaxed);
        })
        .map_err(|e| format!("spawn VNC input thread: {e}"))?;

    stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut fb_copy = vec![0u8; fb_bytes];

    while running.load(Ordering::Relaxed) {
        let mut msg_type = [0u8; 1];
        match stream.read_exact(&mut msg_type) {
            Ok(()) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => {
                running.store(false, Ordering::Relaxed);
                let _ = input_thread.join();
                return Err(format!("VNC read error: {e}"));
            }
        }

        match msg_type[0] {
            0 => {
                // FramebufferUpdate
                let mut hdr = [0u8; 3];
                stream
                    .read_exact(&mut hdr)
                    .map_err(|e| format!("VNC FBU hdr: {e}"))?;
                let n_rects = u16::from_be_bytes([hdr[1], hdr[2]]);

                for _ in 0..n_rects {
                    let mut rh = [0u8; 12];
                    stream
                        .read_exact(&mut rh)
                        .map_err(|e| format!("VNC rect hdr: {e}"))?;
                    let x = u16::from_be_bytes([rh[0], rh[1]]);
                    let y = u16::from_be_bytes([rh[2], rh[3]]);
                    let w = u16::from_be_bytes([rh[4], rh[5]]);
                    let h = u16::from_be_bytes([rh[6], rh[7]]);
                    let enc = i32::from_be_bytes([rh[8], rh[9], rh[10], rh[11]]);

                    match enc {
                        ENC_RAW => {
                            let len = vnc_rect_byte_len(fb_w, fb_h, x, y, w, h)?;
                            if len == 0 {
                                continue;
                            }
                            let mut data = vec![0u8; len];
                            stream
                                .read_exact(&mut data)
                                .map_err(|e| format!("VNC raw rect: {e}"))?;
                            blit_rect(&mut fb_copy, (fb_w, fb_h), (x, y, w, h), &data);
                            let _ = event_tx.send_blocking(DisplayEvent::UpdateCopy(CopyUpdate {
                                x: i32::from(x),
                                y: i32::from(y),
                                w: i32::from(w),
                                h: i32::from(h),
                                stride: u32::from(w) * 4,
                                data,
                            }));
                        }
                        ENC_COPYRECT => {
                            let mut src = [0u8; 4];
                            stream
                                .read_exact(&mut src)
                                .map_err(|e| format!("VNC CopyRect: {e}"))?;
                            let sx = u16::from_be_bytes([src[0], src[1]]);
                            let sy = u16::from_be_bytes([src[2], src[3]]);
                            let len = vnc_rect_byte_len(fb_w, fb_h, x, y, w, h)?;
                            let _ = vnc_rect_byte_len(fb_w, fb_h, sx, sy, w, h)?;
                            if len == 0 {
                                continue;
                            }
                            let rw = usize::from(w);
                            let rh_u = usize::from(h);
                            let sx_u = usize::from(sx);
                            let sy_u = usize::from(sy);
                            let row_bytes = rw * 4;
                            let mut rect_buf = vec![0u8; len];
                            for row in 0..rh_u {
                                let src_row = sy_u + row;
                                let src_off = (src_row * fb_w as usize + sx_u) * 4;
                                if src_off + row_bytes <= fb_copy.len() {
                                    rect_buf[row * row_bytes..(row + 1) * row_bytes]
                                        .copy_from_slice(&fb_copy[src_off..src_off + row_bytes]);
                                }
                            }
                            blit_rect(&mut fb_copy, (fb_w, fb_h), (x, y, w, h), &rect_buf);
                            let _ = event_tx.send_blocking(DisplayEvent::UpdateCopy(CopyUpdate {
                                x: i32::from(x),
                                y: i32::from(y),
                                w: i32::from(w),
                                h: i32::from(h),
                                stride: u32::from(w) * 4,
                                data: rect_buf,
                            }));
                        }
                        ENC_DESKTOP_SIZE => {
                            let new_w = u32::from(w);
                            let new_h = u32::from(h);
                            let (new_bytes, new_stride) = vnc_fb_byte_len(new_w, new_h)?;
                            fb_w = new_w;
                            fb_h = new_h;
                            fb_copy = vec![0u8; new_bytes];
                            let _ =
                                event_tx.send_blocking(DisplayEvent::ScanoutCopy(CopyScanout {
                                    width: fb_w,
                                    height: fb_h,
                                    stride: new_stride,
                                    pixman_format: PIXMAN_X8R8G8B8,
                                    data: fb_copy.clone(),
                                    is_vnc: true,
                                }));
                        }
                        ENC_EXTENDED_DESKTOP_SIZE => {
                            has_ext_desktop.store(true, Ordering::Relaxed);
                            let mut sh = [0u8; 4];
                            stream
                                .read_exact(&mut sh)
                                .map_err(|e| format!("VNC ExtDesktopSize hdr: {e}"))?;
                            let n_screens = sh[0] as usize;
                            let _ = read_bounded_and_discard(&mut stream, n_screens * 16, 0)
                                .map_err(|e| format!("VNC ExtDesktopSize screens: {e}"))?;
                            let new_w = u32::from(w);
                            let new_h = u32::from(h);
                            if new_w != fb_w || new_h != fb_h {
                                let (new_bytes, new_stride) = vnc_fb_byte_len(new_w, new_h)?;
                                fb_w = new_w;
                                fb_h = new_h;
                                fb_copy = vec![0u8; new_bytes];
                                let _ = event_tx.send_blocking(DisplayEvent::ScanoutCopy(
                                    CopyScanout {
                                        width: fb_w,
                                        height: fb_h,
                                        stride: new_stride,
                                        pixman_format: PIXMAN_X8R8G8B8,
                                        data: fb_copy.clone(),
                                        is_vnc: true,
                                    },
                                ));
                            }
                        }
                        ENC_QEMU_EXTENDED_KEY => {
                            debug!("VNC server enabled QEMU Extended Key Event (-258)");
                            has_qemu_ext_key.store(true, Ordering::Relaxed);
                        }
                        other => {
                            return Err(format!("unexpected VNC encoding {other}"));
                        }
                    }
                }

                send_fb_update_request(&mut writer, true, fb_w as u16, fb_h as u16)?;
            }
            1 => {
                // SetColourMapEntries
                let mut hdr = [0u8; 5];
                stream.read_exact(&mut hdr).map_err(|e| e.to_string())?;
                let count = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
                let _ = read_bounded_and_discard(&mut stream, count * 6, 0)
                    .map_err(|e| e.to_string())?;
            }
            2 => {
                // Bell
            }
            3 => {
                // ServerCutText: read at most MAX_CLIPBOARD_BYTES and discard any remaining bytes
                // so oversized server messages never desynchronize the RFB stream.
                let mut hdr = [0u8; 7];
                stream.read_exact(&mut hdr).map_err(|e| e.to_string())?;
                let len = u32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]) as usize;
                let buf = read_bounded_and_discard(&mut stream, len, MAX_CLIPBOARD_BYTES)
                    .map_err(|e| e.to_string())?;
                if clipboard_enabled.load(Ordering::Relaxed) {
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let _ = event_tx.send_blocking(DisplayEvent::GuestClipboardText(text));
                }
            }
            other => {
                return Err(format!("unknown VNC server message type {other}"));
            }
        }
    }

    let _ = input_thread.join();
    Ok(())
}

fn blit_rect(dst: &mut [u8], fb: (u32, u32), rect: (u16, u16, u16, u16), src: &[u8]) {
    let (fb_w, fb_h) = fb;
    let (x, y, w, h) = rect;
    let Some(row_bytes) = usize::from(w).checked_mul(4) else {
        return;
    };
    for row in 0..usize::from(h) {
        let Some(dy) = usize::from(y).checked_add(row) else {
            break;
        };
        if dy >= fb_h as usize {
            break;
        }
        let Some(dst_off) = dy
            .checked_mul(fb_w as usize)
            .and_then(|p| p.checked_add(usize::from(x)))
            .and_then(|p| p.checked_mul(4))
        else {
            break;
        };
        let Some(src_off) = row.checked_mul(row_bytes) else {
            break;
        };
        let Some(dst_end) = dst_off.checked_add(row_bytes) else {
            break;
        };
        let Some(src_end) = src_off.checked_add(row_bytes) else {
            break;
        };
        if dst_end <= dst.len() && src_end <= src.len() {
            dst[dst_off..dst_end].copy_from_slice(&src[src_off..src_end]);
        }
    }
}

fn send_fb_update_request(
    w: &mut VncTransport,
    incremental: bool,
    width: u16,
    height: u16,
) -> Result<(), String> {
    let mut msg = [0u8; 10];
    msg[0] = 3; // FramebufferUpdateRequest
    msg[1] = u8::from(incremental);
    msg[6..8].copy_from_slice(&width.to_be_bytes());
    msg[8..10].copy_from_slice(&height.to_be_bytes());
    w.write_all(&msg)
        .map_err(|e| format!("VNC FramebufferUpdateRequest failed: {e}"))
}

fn send_key(
    w: &mut VncTransport,
    down: bool,
    qnum: u32,
    keysym: u32,
    use_qemu_ext: &AtomicBool,
) -> std::io::Result<()> {
    if use_qemu_ext.load(Ordering::Relaxed) && qnum != 0 {
        let mut msg = [0u8; 12];
        msg[0] = 255; // QEMU Client Message
        msg[1] = 0; // Extended Key Event submessage
        msg[2..4].copy_from_slice(&u16::from(down).to_be_bytes());
        msg[4..8].copy_from_slice(&keysym.to_be_bytes());
        msg[8..12].copy_from_slice(&qnum.to_be_bytes());
        w.write_all(&msg)
    } else {
        let mut msg = [0u8; 8];
        msg[0] = 4; // KeyEvent
        msg[1] = u8::from(down);
        msg[4..8].copy_from_slice(&keysym.to_be_bytes());
        w.write_all(&msg)
    }
}

fn send_pointer(w: &mut VncTransport, mask: u8, x: u16, y: u16) -> std::io::Result<()> {
    let mut msg = [0u8; 6];
    msg[0] = 5; // PointerEvent
    msg[1] = mask;
    msg[2..4].copy_from_slice(&x.to_be_bytes());
    msg[4..6].copy_from_slice(&y.to_be_bytes());
    w.write_all(&msg)
}

fn send_set_desktop_size(w: &mut VncTransport, width: u16, height: u16) -> std::io::Result<()> {
    let mut msg = [0u8; 24];
    msg[0] = 251; // SetDesktopSize
    msg[2..4].copy_from_slice(&width.to_be_bytes());
    msg[4..6].copy_from_slice(&height.to_be_bytes());
    msg[6] = 1; // 1 screen
    // screen struct: id=0, x=0, y=0, w, h, flags=0
    msg[16..18].copy_from_slice(&width.to_be_bytes());
    msg[18..20].copy_from_slice(&height.to_be_bytes());
    w.write_all(&msg)
}

fn send_client_cut_text(w: &mut VncTransport, text: &str) -> std::io::Result<()> {
    let bytes = text.as_bytes();
    let mut msg = Vec::with_capacity(8 + bytes.len());
    msg.extend_from_slice(&[6, 0, 0, 0]);
    msg.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    msg.extend_from_slice(bytes);
    w.write_all(&msg)
}

fn vnc_button_bit(btn: MouseButton) -> u8 {
    match btn {
        MouseButton::Left => 1 << 0,
        MouseButton::Middle => 1 << 1,
        MouseButton::Right => 1 << 2,
        MouseButton::WheelUp => 1 << 3,
        MouseButton::WheelDown => 1 << 4,
        MouseButton::Side => 1 << 5,
        MouseButton::Extra => 1 << 6,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn vnc_framebuffer_and_rect_bounds_prevent_overflow_and_oom() {
        assert_eq!(vnc_fb_byte_len(1920, 1080), Ok((1920 * 1080 * 4, 1920 * 4)));
        assert!(vnc_fb_byte_len(7680, 4320).is_ok()); // 8K allowed
        assert!(vnc_fb_byte_len(0, 1080).is_err());
        assert!(vnc_fb_byte_len(1920, 0).is_err());
        assert!(vnc_fb_byte_len(16_384, 16_384).is_err()); // 1 GiB rejected by pixel cap
        assert!(vnc_fb_byte_len(65_535, 65_535).is_err());
        assert!(vnc_fb_byte_len(MAX_FRAME_DIM + 1, 100).is_err());

        // Rect within framebuffer succeeds; rect past framebuffer edge fails.
        assert_eq!(
            vnc_rect_byte_len(1920, 1080, 100, 100, 640, 480),
            Ok(640 * 480 * 4)
        );
        assert!(vnc_rect_byte_len(1920, 1080, 1900, 0, 100, 10).is_err());
        assert!(vnc_rect_byte_len(1920, 1080, 0, 1070, 10, 20).is_err());
    }

    #[test]
    fn read_bounded_and_discard_drains_oversized_messages_without_desync() {
        let mut payload = vec![b'A'; 12];
        payload.extend_from_slice(&[b'B'; 20_000]);
        payload.extend_from_slice(b"NEXT");

        let mut cursor = Cursor::new(payload);
        let kept = read_bounded_and_discard(&mut cursor, 20_012, 12).expect("read & drain");
        assert_eq!(kept, b"AAAAAAAAAAAA");

        let mut trailer = [0u8; 4];
        cursor.read_exact(&mut trailer).expect("read trailer");
        assert_eq!(&trailer, b"NEXT");
    }
}
