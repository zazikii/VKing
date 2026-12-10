//! P2P D-Bus connection to QEMU's `-display dbus,p2p=yes` via `virDomainOpenGraphicsFD`.
//!
//! Uses `qemu-display` for the `Display` / `Console` / `KeyboardProxy` / `MouseProxy`
//! D-Bus proxies, and registers all three listener interfaces atomically on the listener
//! socketpair BEFORE completing the P2P handshake to avoid the registration race in
//! `qemu-display 0.2.1` and to preserve `x`, `y`, `backing_width`, `backing_height`
//! from `ScanoutDMABUF2`.

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

use async_channel::Sender;
use qemu_display::{Console, Display};
use zbus::zvariant::Fd;

const LISTENER_PATH: &str = "/org/qemu/Display1/Listener";

#[derive(Debug)]
pub struct DmabufScanout {
    pub fds: Vec<OwnedFd>,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub backing_width: u32,
    pub backing_height: u32,
    pub offsets: Vec<u32>,
    pub strides: Vec<u32>,
    pub num_planes: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub y0_top: bool,
    pub is_v2: bool,
}

#[derive(Debug)]
pub struct ShmScanout {
    pub fd: OwnedFd,
    pub offset: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixman_format: u32,
}

#[derive(Debug)]
pub struct CopyScanout {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixman_format: u32,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub struct CopyUpdate {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub stride: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct DamageRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug)]
pub enum DisplayEvent {
    ScanoutDmabuf(DmabufScanout),
    UpdateDmabuf(DamageRect),
    ScanoutMap(ShmScanout),
    UpdateMap(DamageRect),
    ScanoutCopy(CopyScanout),
    UpdateCopy(CopyUpdate),
    Disable,
    Disconnected,
}

/// Active QEMU D-Bus P2P display session. Keeping this struct alive keeps both
/// the main P2P D-Bus connection and the listener P2P connection open.
pub struct QemuDisplaySession {
    pub _main_conn: zbus::Connection,
    pub _listener_conn: zbus::Connection,
    pub _display: Display<'static>,
    pub console: Console,
}

struct BaseListener {
    tx: Sender<DisplayEvent>,
}

impl Drop for BaseListener {
    fn drop(&mut self) {
        let _ = self.tx.try_send(DisplayEvent::Disconnected);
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

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;

    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is a valid writable `libc::ucred` and `len` matches its byte size.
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

/// Establish a P2P D-Bus display session over the socket returned by `virDomainOpenGraphicsFD`.
pub async fn connect_p2p(
    stream: UnixStream,
    tx: Sender<DisplayEvent>,
) -> Result<QemuDisplaySession, String> {
    let uid = peer_uid(&stream);
    println!("[dbus] virDomainOpenGraphicsFD peer UID via SO_PEERCRED: {uid:?}");

    let mut main_builder = zbus::connection::Builder::async_io_unix_stream(stream).p2p();
    if let Some(uid) = uid {
        main_builder = main_builder.user_id(uid);
    }

    let main_conn = main_builder
        .build()
        .await
        .map_err(|e| format!("P2P D-Bus handshake failed: {e}"))?;

    let display = Display::new(&main_conn, Option::<&str>::None)
        .await
        .map_err(|e| format!("qemu_display::Display::new failed: {e}"))?;

    let console = Console::new(&main_conn, 0)
        .await
        .map_err(|e| format!("qemu_display::Console::new(0) failed: {e}"))?;

    let label = console.label().await.unwrap_or_else(|_| "<unknown>".into());
    let w = console.width().await.unwrap_or(0);
    let h = console.height().await.unwrap_or(0);
    let is_abs = console.mouse.is_absolute().await.unwrap_or(false);
    println!("[dbus] connected to Console_0 label={label:?} size={w}x{h} mouse_abs={is_abs}");

    let (qemu_end, local_end) =
        UnixStream::pair().map_err(|e| format!("UnixStream::pair failed: {e}"))?;

    // Serve all three listener interfaces on the builder BEFORE completing the handshake
    // so QEMU sees ScanoutDMABUF2 and ScanoutMap on its very first frame.
    let listener_builder = zbus::connection::Builder::async_io_unix_stream(local_end)
        .p2p()
        .serve_at(LISTENER_PATH, BaseListener { tx: tx.clone() })
        .map_err(|e| format!("serve BaseListener failed: {e}"))?
        .serve_at(LISTENER_PATH, Dmabuf2Listener { tx: tx.clone() })
        .map_err(|e| format!("serve Dmabuf2Listener failed: {e}"))?
        .serve_at(LISTENER_PATH, MapListener { tx })
        .map_err(|e| format!("serve MapListener failed: {e}"))?;

    // Pass the peer end to QEMU first; QEMU replies to SASL auth once RegisterListener runs.
    console
        .proxy
        .register_listener(Fd::from(&qemu_end))
        .await
        .map_err(|e| format!("Console::RegisterListener failed: {e}"))?;

    let listener_conn = listener_builder
        .build()
        .await
        .map_err(|e| format!("Listener P2P D-Bus handshake failed: {e}"))?;

    println!("[dbus] listener registered (ScanoutDMABUF2 + ScanoutDMABUF + ScanoutMap + Scanout)");

    Ok(QemuDisplaySession {
        _main_conn: main_conn,
        _listener_conn: listener_conn,
        _display: display,
        console,
    })
}
