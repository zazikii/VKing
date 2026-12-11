//! Custom `gdk::Paintable` supporting zero-copy Linux `GdkDmabufTexture` (offload-eligible
//! for `GtkGraphicsOffload`), explicit D-Bus SHM (`ScanoutMap`), raw pixel copy, and VNC.
//!
//! Never silently hides DMABUF import errors.

use std::cell::RefCell;
use std::os::fd::{AsRawFd, OwnedFd};

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{cairo, gdk, glib, graphene};
use memmap2::Mmap;
use tracing::{error, warn};

/// Maximum accepted framebuffer width or height from QEMU or a VNC server.
pub const MAX_FRAME_DIM: u32 = 16_384;

/// Validate frame dimensions, stride, and buffer length before constructing a `gdk::MemoryTexture`.
///
/// Prevents passing zero dimensions or under-sized buffers to `gdk_memory_texture_new`, which
/// returns NULL on mismatch (UB inside `gtk-rs`'s `NonNull::new_unchecked` in release builds).
pub fn validate_frame(
    width: u32,
    height: u32,
    stride: u32,
    bpp: usize,
    len: usize,
) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err(format!("zero frame dimension ({width}x{height})"));
    }
    if width > MAX_FRAME_DIM || height > MAX_FRAME_DIM {
        return Err(format!(
            "frame dimension {width}x{height} exceeds maximum {MAX_FRAME_DIM}x{MAX_FRAME_DIM}"
        ));
    }
    if bpp == 0 {
        return Err("bytes-per-pixel must be non-zero".into());
    }
    let w = width as usize;
    let h = height as usize;
    let s = stride as usize;
    let row_bytes = w
        .checked_mul(bpp)
        .ok_or_else(|| "frame row byte count overflow".to_string())?;
    if s < row_bytes {
        return Err(format!(
            "frame stride {s} is smaller than width * bpp ({row_bytes})"
        ));
    }
    let min_len = s
        .checked_mul(h - 1)
        .and_then(|v| v.checked_add(row_bytes))
        .ok_or_else(|| "frame byte length overflow".to_string())?;
    if len < min_len {
        return Err(format!(
            "frame buffer length {len} is smaller than required {min_len} bytes"
        ));
    }
    Ok(min_len)
}

/// Verify via `fstat(2)` that an SHM file descriptor is at least `offset + map_len` bytes
/// before `mmap(2)`, preventing `SIGBUS` when reading past EOF of a truncated memfd.
fn validate_shm_fd_size(fd: std::os::fd::RawFd, offset: u32, map_len: usize) -> Result<(), String> {
    if map_len == 0 {
        return Err("refusing zero-length SHM mapping".into());
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is valid writable memory; `fstat` only inspects `fd`.
    if unsafe { libc::fstat(fd, &raw mut st) } != 0 {
        return Err(format!(
            "fstat on QEMU SHM fd failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if st.st_size < 0 {
        return Err("QEMU SHM fd reported negative st_size".into());
    }
    let file_size = u64::try_from(st.st_size).map_err(|_| "invalid st_size".to_string())?;
    let map_len_u64 = u64::try_from(map_len).map_err(|_| "SHM map length overflow".to_string())?;
    let end = u64::from(offset)
        .checked_add(map_len_u64)
        .ok_or_else(|| "SHM offset + length overflow".to_string())?;
    if end > file_size {
        return Err(format!(
            "QEMU SHM mapping ({offset} + {map_len} = {end}) exceeds fd size {file_size}"
        ));
    }
    Ok(())
}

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
    pub is_vnc: bool,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveTransport {
    Connecting,
    Dmabuf {
        v2: bool,
        fourcc: u32,
        modifier: u64,
        planes: u32,
        y0_top: bool,
        offload_eligible: bool,
    },
    DmabufFailed {
        reason: String,
    },
    Shm,
    Copy,
    Vnc,
    Disconnected,
}

impl ActiveTransport {
    pub fn short_label(&self) -> String {
        match self {
            Self::Connecting => "Connecting...".into(),
            Self::Dmabuf { v2, fourcc, .. } => format!(
                "DMABUF{} ({}) zero-copy",
                if *v2 { "2" } else { "" },
                fourcc_to_str(*fourcc)
            ),
            Self::DmabufFailed { reason } => format!("DMABUF FAILED: {reason}"),
            Self::Shm => "D-Bus SHM".into(),
            Self::Copy => "D-Bus Copy".into(),
            Self::Vnc => "VNC Fallback".into(),
            Self::Disconnected => "Disconnected".into(),
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::DmabufFailed { .. })
    }
}

pub fn fourcc_to_str(fourcc: u32) -> String {
    fourcc
        .to_le_bytes()
        .into_iter()
        .map(|b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

pub const PIXMAN_X8R8G8B8: u32 = 0x2002_0888;
pub const PIXMAN_A8R8G8B8: u32 = 0x2002_8888;
pub const PIXMAN_X8B8G8R8: u32 = 0x2003_0888;
pub const PIXMAN_A8B8G8R8: u32 = 0x2003_8888;

fn pixman_to_gdk_format(pixman: u32) -> Option<gdk::MemoryFormat> {
    match pixman {
        PIXMAN_X8R8G8B8 => Some(gdk::MemoryFormat::B8g8r8x8),
        PIXMAN_A8R8G8B8 => Some(gdk::MemoryFormat::B8g8r8a8Premultiplied),
        PIXMAN_X8B8G8R8 => Some(gdk::MemoryFormat::R8g8b8x8),
        PIXMAN_A8B8G8R8 => Some(gdk::MemoryFormat::R8g8b8a8Premultiplied),
        _ => None,
    }
}

struct DmabufState {
    scanout: DmabufScanout,
    texture: Option<gdk::Texture>,
    pending_damage: Option<cairo::Region>,
    needs_rebuild: bool,
}

struct ShmState {
    _fd: OwnedFd,
    mmap: Mmap,
    width: u32,
    height: u32,
    stride: u32,
    format: gdk::MemoryFormat,
    texture: Option<gdk::Texture>,
}

struct CopyState {
    width: u32,
    height: u32,
    stride: u32,
    format: gdk::MemoryFormat,
    pixels: Vec<u8>,
    texture: Option<gdk::Texture>,
}

enum FrameBackend {
    Empty,
    Dmabuf(DmabufState),
    Shm(ShmState),
    Copy(CopyState),
}

struct PaintableState {
    display: Option<gdk::Display>,
    backend: FrameBackend,
    transport: ActiveTransport,
    width: u32,
    height: u32,
    frames_in_window: u64,
}

impl Default for PaintableState {
    fn default() -> Self {
        Self {
            display: None,
            backend: FrameBackend::Empty,
            transport: ActiveTransport::Connecting,
            width: 0,
            height: 0,
            frames_in_window: 0,
        }
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct VmPaintable {
        pub(super) state: RefCell<PaintableState>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for VmPaintable {
        const NAME: &'static str = "VmuiDisplayPaintable";
        type Type = super::VmPaintable;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for VmPaintable {}

    impl PaintableImpl for VmPaintable {
        fn intrinsic_width(&self) -> i32 {
            self.state.borrow().width as i32
        }

        fn intrinsic_height(&self) -> i32 {
            self.state.borrow().height as i32
        }

        fn intrinsic_aspect_ratio(&self) -> f64 {
            let st = self.state.borrow();
            if st.height == 0 {
                0.0
            } else {
                f64::from(st.width) / f64::from(st.height)
            }
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            let Some(gtk_snap) = snapshot.downcast_ref::<gtk4::Snapshot>() else {
                return;
            };
            let mut st = self.state.borrow_mut();
            let display = st.display.clone();

            match &mut st.backend {
                FrameBackend::Empty => {}
                FrameBackend::Dmabuf(dmabuf) => {
                    if dmabuf.needs_rebuild {
                        match build_dmabuf_texture(display.as_ref(), dmabuf) {
                            Ok(tex) => {
                                dmabuf.texture = Some(tex);
                                dmabuf.pending_damage = None;
                                dmabuf.needs_rebuild = false;
                            }
                            Err(err) => {
                                dmabuf.needs_rebuild = false;
                                dmabuf.texture = None;
                                error!(
                                    "GdkDmabufTextureBuilder failed (no silent fallback): {err} \
                                     fourcc={} (0x{:08x}) mod=0x{:016x} planes={} size={}x{}",
                                    fourcc_to_str(dmabuf.scanout.fourcc),
                                    dmabuf.scanout.fourcc,
                                    dmabuf.scanout.modifier,
                                    dmabuf.scanout.num_planes,
                                    dmabuf.scanout.width,
                                    dmabuf.scanout.height,
                                );
                                st.transport = ActiveTransport::DmabufFailed { reason: err };
                                return;
                            }
                        }
                    }

                    let Some(tex) = &dmabuf.texture else {
                        return;
                    };

                    let s = &dmabuf.scanout;
                    let is_cropped = s.x != 0
                        || s.y != 0
                        || s.backing_width != s.width
                        || s.backing_height != s.height;

                    // Bare single TextureNode allows GtkGraphicsOffload to hand the DMABUF directly to Wayland.
                    if !s.y0_top && !is_cropped {
                        let bounds = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
                        gtk_snap.append_texture(tex, &bounds);
                    } else {
                        let scale_x = width / f64::from(s.width.max(1));
                        let scale_y = height / f64::from(s.height.max(1));
                        let area = graphene::Rect::new(
                            -(f64::from(s.x) * scale_x) as f32,
                            -(f64::from(s.y) * scale_y) as f32,
                            (f64::from(s.backing_width) * scale_x) as f32,
                            (f64::from(s.backing_height) * scale_y) as f32,
                        );
                        let clip = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
                        gtk_snap.save();
                        if s.y0_top {
                            gtk_snap.translate(&graphene::Point::new(0.0, height as f32));
                            gtk_snap.scale(1.0, -1.0);
                        }
                        if is_cropped {
                            gtk_snap.push_clip(&clip);
                            gtk_snap.append_texture(tex, &area);
                            gtk_snap.pop();
                        } else {
                            gtk_snap.append_texture(tex, &clip);
                        }
                        gtk_snap.restore();
                    }
                }
                FrameBackend::Shm(shm) => {
                    if let Some(tex) = &shm.texture {
                        let bounds = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
                        gtk_snap.append_texture(tex, &bounds);
                    }
                }
                FrameBackend::Copy(copy) => {
                    if let Some(tex) = &copy.texture {
                        let bounds = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
                        gtk_snap.append_texture(tex, &bounds);
                    }
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct VmPaintable(ObjectSubclass<imp::VmPaintable>)
        @implements gdk::Paintable;
}

impl VmPaintable {
    pub fn new(display: gdk::Display) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().state.borrow_mut().display = Some(display);
        obj
    }

    pub fn guest_size(&self) -> (u32, u32) {
        let st = self.imp().state.borrow();
        (st.width, st.height)
    }

    pub fn take_telemetry(&self) -> (ActiveTransport, u32, u32, u64) {
        let mut st = self.imp().state.borrow_mut();
        let fps = std::mem::take(&mut st.frames_in_window);
        (st.transport.clone(), st.width, st.height, fps)
    }

    pub fn set_disconnected(&self) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.transport = ActiveTransport::Disconnected;
        }
        self.invalidate_contents();
    }

    pub fn set_dmabuf_scanout(&self, scanout: DmabufScanout) {
        if scanout.width == 0
            || scanout.height == 0
            || scanout.backing_width == 0
            || scanout.backing_height == 0
            || scanout.width > MAX_FRAME_DIM
            || scanout.height > MAX_FRAME_DIM
            || scanout.backing_width > MAX_FRAME_DIM
            || scanout.backing_height > MAX_FRAME_DIM
        {
            warn!(
                width = scanout.width,
                height = scanout.height,
                backing_width = scanout.backing_width,
                backing_height = scanout.backing_height,
                "rejecting DMABUF scanout with invalid dimensions"
            );
            return;
        }
        let size_changed = {
            let mut st = self.imp().state.borrow_mut();
            let offload_eligible = !scanout.y0_top
                && scanout.x == 0
                && scanout.y == 0
                && scanout.backing_width == scanout.width
                && scanout.backing_height == scanout.height;

            st.transport = ActiveTransport::Dmabuf {
                v2: scanout.is_v2,
                fourcc: scanout.fourcc,
                modifier: scanout.modifier,
                planes: scanout.num_planes,
                y0_top: scanout.y0_top,
                offload_eligible,
            };

            let changed = st.width != scanout.width || st.height != scanout.height;
            st.width = scanout.width;
            st.height = scanout.height;
            st.backend = FrameBackend::Dmabuf(DmabufState {
                scanout,
                texture: None,
                pending_damage: None,
                needs_rebuild: true,
            });
            changed
        };
        if size_changed {
            self.invalidate_size();
        }
        self.invalidate_contents();
    }

    pub fn update_dmabuf(&self, damage: DamageRect) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.frames_in_window += 1;
            if let FrameBackend::Dmabuf(dmabuf) = &mut st.backend {
                let s = &dmabuf.scanout;
                let y = if s.y0_top {
                    s.backing_height as i32 - (s.y as i32 + damage.y) - damage.h
                } else {
                    s.y as i32 + damage.y
                };
                let rect = cairo::RectangleInt::new(s.x as i32 + damage.x, y, damage.w, damage.h);
                match &mut dmabuf.pending_damage {
                    Some(region) => {
                        let _ = region.union_rectangle(&rect);
                    }
                    None => {
                        dmabuf.pending_damage = Some(cairo::Region::create_rectangle(&rect));
                    }
                }
                dmabuf.needs_rebuild = true;
            }
        }
        self.invalidate_contents();
    }

    pub fn set_shm_scanout(&self, scanout: ShmScanout) {
        let Some(format) = pixman_to_gdk_format(scanout.pixman_format) else {
            return;
        };
        let Some(byte_len) = (scanout.height as usize).checked_mul(scanout.stride as usize) else {
            warn!("rejecting SHM scanout: height * stride overflow");
            return;
        };
        if let Err(reason) =
            validate_frame(scanout.width, scanout.height, scanout.stride, 4, byte_len)
        {
            warn!("rejecting SHM scanout: {reason}");
            return;
        }
        if let Err(reason) = validate_shm_fd_size(scanout.fd.as_raw_fd(), scanout.offset, byte_len)
        {
            warn!("rejecting SHM scanout: {reason}");
            return;
        }
        // SAFETY: `validate_shm_fd_size` verified via `fstat` that `fd` is at least
        // `offset + byte_len` bytes before mapping.
        let Ok(mmap) = (unsafe {
            memmap2::MmapOptions::new()
                .len(byte_len)
                .offset(u64::from(scanout.offset))
                .map(scanout.fd.as_raw_fd())
        }) else {
            return;
        };
        if let Err(reason) =
            validate_frame(scanout.width, scanout.height, scanout.stride, 4, mmap.len())
        {
            warn!("rejecting SHM mmap texture: {reason}");
            return;
        }

        let bytes = glib::Bytes::from(mmap.as_ref());
        let tex = gdk::MemoryTexture::new(
            scanout.width as i32,
            scanout.height as i32,
            format,
            &bytes,
            scanout.stride as usize,
        )
        .upcast::<gdk::Texture>();

        let size_changed = {
            let mut st = self.imp().state.borrow_mut();
            st.transport = ActiveTransport::Shm;
            let changed = st.width != scanout.width || st.height != scanout.height;
            st.width = scanout.width;
            st.height = scanout.height;
            st.frames_in_window += 1;
            st.backend = FrameBackend::Shm(ShmState {
                _fd: scanout.fd,
                mmap,
                width: scanout.width,
                height: scanout.height,
                stride: scanout.stride,
                format,
                texture: Some(tex),
            });
            changed
        };
        if size_changed {
            self.invalidate_size();
        }
        self.invalidate_contents();
    }

    pub fn update_shm(&self, _damage: DamageRect) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.frames_in_window += 1;
            if let FrameBackend::Shm(shm) = &mut st.backend {
                if let Err(reason) =
                    validate_frame(shm.width, shm.height, shm.stride, 4, shm.mmap.len())
                {
                    warn!("ignoring SHM update with invalid frame geometry: {reason}");
                    return;
                }
                let bytes = glib::Bytes::from(shm.mmap.as_ref());
                shm.texture = Some(
                    gdk::MemoryTexture::new(
                        shm.width as i32,
                        shm.height as i32,
                        shm.format,
                        &bytes,
                        shm.stride as usize,
                    )
                    .upcast::<gdk::Texture>(),
                );
            }
        }
        self.invalidate_contents();
    }

    pub fn set_copy_scanout(&self, scanout: CopyScanout) {
        let Some(format) = pixman_to_gdk_format(scanout.pixman_format) else {
            return;
        };
        if let Err(reason) = validate_frame(
            scanout.width,
            scanout.height,
            scanout.stride,
            4,
            scanout.data.len(),
        ) {
            warn!("rejecting copy scanout: {reason}");
            return;
        }
        let bytes = glib::Bytes::from(&scanout.data);
        let tex = gdk::MemoryTexture::new(
            scanout.width as i32,
            scanout.height as i32,
            format,
            &bytes,
            scanout.stride as usize,
        )
        .upcast::<gdk::Texture>();

        let size_changed = {
            let mut st = self.imp().state.borrow_mut();
            st.transport = if scanout.is_vnc {
                ActiveTransport::Vnc
            } else {
                ActiveTransport::Copy
            };
            let changed = st.width != scanout.width || st.height != scanout.height;
            st.width = scanout.width;
            st.height = scanout.height;
            st.frames_in_window += 1;
            st.backend = FrameBackend::Copy(CopyState {
                width: scanout.width,
                height: scanout.height,
                stride: scanout.stride,
                format,
                pixels: scanout.data,
                texture: Some(tex),
            });
            changed
        };
        if size_changed {
            self.invalidate_size();
        }
        self.invalidate_contents();
    }

    pub fn update_copy(&self, update: CopyUpdate) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.frames_in_window += 1;
            if let FrameBackend::Copy(copy) = &mut st.backend
                && update.x >= 0
                && update.y >= 0
                && update.w > 0
                && update.h > 0
            {
                let bpp = 4usize;
                let ux = update.x as usize;
                let uy = update.y as usize;
                let uw = update.w as usize;
                let uh = update.h as usize;
                let dst_stride = copy.stride as usize;
                let src_stride = update.stride as usize;
                let Some(row_bytes) = uw.checked_mul(bpp) else {
                    return;
                };
                if ux
                    .checked_add(uw)
                    .is_none_or(|end_x| end_x > copy.width as usize)
                {
                    warn!("ignoring copy update exceeding framebuffer width");
                    return;
                }

                for row in 0..uh {
                    let Some(dst_y) = uy.checked_add(row) else {
                        break;
                    };
                    if dst_y >= copy.height as usize {
                        break;
                    }
                    let Some(src_start) = row.checked_mul(src_stride) else {
                        break;
                    };
                    let Some(dst_start) = dst_y
                        .checked_mul(dst_stride)
                        .and_then(|o| ux.checked_mul(bpp).and_then(|xoff| o.checked_add(xoff)))
                    else {
                        break;
                    };
                    let Some(src_end) = src_start.checked_add(row_bytes) else {
                        break;
                    };
                    let Some(dst_end) = dst_start.checked_add(row_bytes) else {
                        break;
                    };
                    if src_end <= update.data.len() && dst_end <= copy.pixels.len() {
                        copy.pixels[dst_start..dst_end]
                            .copy_from_slice(&update.data[src_start..src_end]);
                    }
                }

                if let Err(reason) =
                    validate_frame(copy.width, copy.height, copy.stride, bpp, copy.pixels.len())
                {
                    warn!("ignoring copy update with invalid frame geometry: {reason}");
                    return;
                }
                let bytes = glib::Bytes::from(&copy.pixels);
                copy.texture = Some(
                    gdk::MemoryTexture::new(
                        copy.width as i32,
                        copy.height as i32,
                        copy.format,
                        &bytes,
                        copy.stride as usize,
                    )
                    .upcast::<gdk::Texture>(),
                );
            }
        }
        self.invalidate_contents();
    }

    pub fn disable(&self) {
        {
            let mut st = self.imp().state.borrow_mut();
            st.backend = FrameBackend::Empty;
        }
        self.invalidate_contents();
    }
}

#[cfg(target_os = "linux")]
fn build_dmabuf_texture(
    display: Option<&gdk::Display>,
    dmabuf: &DmabufState,
) -> Result<gdk::Texture, String> {
    use std::os::fd::AsFd;

    let display = display.ok_or_else(|| "no GdkDisplay available".to_string())?;
    let s = &dmabuf.scanout;
    let n_planes = s.num_planes as usize;

    if n_planes == 0 || n_planes > 4 || s.fds.len() < n_planes {
        return Err(format!(
            "invalid plane count: num_planes={}, fds={}",
            s.num_planes,
            s.fds.len()
        ));
    }

    let mut owned_for_texture = Vec::with_capacity(n_planes);
    for fd in s.fds.iter().take(n_planes) {
        let dup = fd
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| format!("dup DMABUF fd failed: {e}"))?;
        owned_for_texture.push(dup);
    }

    let mut builder = gdk::DmabufTextureBuilder::new()
        .set_display(display)
        .set_width(s.backing_width)
        .set_height(s.backing_height)
        .set_fourcc(s.fourcc)
        .set_modifier(s.modifier)
        .set_n_planes(s.num_planes);

    for (plane, dup) in owned_for_texture.iter().enumerate() {
        let p = plane as u32;
        // SAFETY: `owned_for_texture` stays alive until `build_with_release_func` releases it.
        builder = unsafe { builder.set_fd(p, dup.as_raw_fd()) }
            .set_offset(p, *s.offsets.get(plane).unwrap_or(&0))
            .set_stride(p, *s.strides.get(plane).unwrap_or(&0));
    }

    if let Some(prev) = &dmabuf.texture {
        builder = builder.set_update_texture(Some(prev));
    }
    if let Some(region) = &dmabuf.pending_damage {
        builder = builder.set_update_region(Some(region));
    }

    // SAFETY: Plane FDs remain open until the release callback drops `owned_for_texture`.
    unsafe { builder.build_with_release_func(move || drop(owned_for_texture)) }
        .map_err(|e| e.to_string())
}

#[cfg(not(target_os = "linux"))]
fn build_dmabuf_texture(
    _display: Option<&gdk::Display>,
    _dmabuf: &DmabufState,
) -> Result<gdk::Texture, String> {
    Err("GdkDmabufTexture is only supported on Linux Wayland/EGL".to_string())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::fd::AsRawFd;

    use super::*;

    #[test]
    fn validate_frame_rejects_zero_oversized_short_stride_and_short_buffer() {
        // Valid 1920x1080 BGRA frame
        assert_eq!(
            validate_frame(1920, 1080, 1920 * 4, 4, 1920 * 1080 * 4),
            Ok(1920 * 1080 * 4)
        );
        // Valid padded stride where last row only requires width * bpp
        assert_eq!(validate_frame(10, 2, 64, 4, 64 + 40), Ok(64 + 40));
        // Zero dimensions
        assert!(validate_frame(0, 100, 400, 4, 40_000).is_err());
        assert!(validate_frame(100, 0, 400, 4, 40_000).is_err());
        // Exceeds MAX_FRAME_DIM
        assert!(
            validate_frame(MAX_FRAME_DIM + 1, 10, (MAX_FRAME_DIM + 1) * 4, 4, 1 << 30).is_err()
        );
        // Stride smaller than width * bpp
        assert!(validate_frame(100, 10, 399, 4, 100_000).is_err());
        // Buffer shorter than required
        assert!(validate_frame(10, 2, 64, 4, 64 + 39).is_err());
    }

    #[test]
    fn validate_shm_fd_size_prevents_past_eof_mapping() {
        let path = std::env::temp_dir().join(format!("vking-shm-test-{}.bin", std::process::id()));
        let mut f = std::fs::File::create(&path).expect("create temp shm file");
        f.write_all(&[0u8; 4096]).expect("write 4096 bytes");
        f.sync_all().ok();

        assert!(validate_shm_fd_size(f.as_raw_fd(), 0, 4096).is_ok());
        assert!(validate_shm_fd_size(f.as_raw_fd(), 1024, 3072).is_ok());
        assert!(validate_shm_fd_size(f.as_raw_fd(), 1024, 3073).is_err());
        assert!(validate_shm_fd_size(f.as_raw_fd(), 4096, 1).is_err());
        assert!(validate_shm_fd_size(f.as_raw_fd(), 0, 0).is_err());

        drop(f);
        let _ = std::fs::remove_file(&path);
    }
}
