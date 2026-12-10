//! Custom `gdk::Paintable` rendering QEMU D-Bus frames via `GdkDmabufTexture`
//! (zero-copy, offload-friendly for `GtkGraphicsOffload`) or explicit SHM / copy
//! fallbacks. Never silently hides DMABUF import errors.

use std::cell::RefCell;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{cairo, gdk, glib, graphene};
use memmap2::Mmap;

use crate::dbus_display::{CopyScanout, CopyUpdate, DamageRect, DmabufScanout, ShmScanout};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveTransport {
    None,
    Dmabuf {
        v2: bool,
        fourcc: u32,
        modifier: u64,
        planes: u32,
        y0_top: bool,
        direct_offload_eligible: bool,
    },
    DmabufFailed {
        reason: String,
    },
    Shm {
        pixman_format: u32,
    },
    Copy {
        pixman_format: u32,
    },
}

impl ActiveTransport {
    pub fn summary(&self) -> String {
        match self {
            Self::None => "WAITING (no scanout yet)".into(),
            Self::Dmabuf {
                v2,
                fourcc,
                modifier,
                planes,
                y0_top,
                direct_offload_eligible,
            } => format!(
                "DMABUF{} (zero-copy) fourcc={} (0x{fourcc:08x}) mod=0x{modifier:016x} planes={planes} y0_top={y0_top} offload_eligible={direct_offload_eligible}",
                if *v2 { "2" } else { "" },
                fourcc_to_str(*fourcc),
            ),
            Self::DmabufFailed { reason } => format!("DMABUF_FAILED: {reason}"),
            Self::Shm { pixman_format } => {
                format!("SHM (ScanoutMap, pixman=0x{pixman_format:08x})")
            }
            Self::Copy { pixman_format } => {
                format!("CPU_COPY (Scanout, pixman=0x{pixman_format:08x})")
            }
        }
    }
}

pub fn fourcc_to_str(fourcc: u32) -> String {
    let bytes = fourcc.to_le_bytes();
    bytes
        .into_iter()
        .map(|b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

/// Map QEMU Pixman 32-bit formats to GTK4 `gdk::MemoryFormat` on little-endian hosts.
fn pixman_to_gdk_format(pixman: u32) -> Option<gdk::MemoryFormat> {
    const PIXMAN_X8R8G8B8: u32 = 0x2002_0888;
    const PIXMAN_A8R8G8B8: u32 = 0x2002_8888;
    const PIXMAN_X8B8G8R8: u32 = 0x2003_0888;
    const PIXMAN_A8B8G8R8: u32 = 0x2003_8888;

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
    total_frames: u64,
}

impl Default for PaintableState {
    fn default() -> Self {
        Self {
            display: None,
            backend: FrameBackend::Empty,
            transport: ActiveTransport::None,
            width: 0,
            height: 0,
            frames_in_window: 0,
            total_frames: 0,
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
        const NAME: &'static str = "VmuiStep0Paintable";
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
                                eprintln!(
                                    "[ERROR] GdkDmabufTextureBuilder::build FAILED (NOT falling back silently): {err}\n\
                                     [ERROR] scanout: fourcc={} (0x{:08x}) modifier=0x{:016x} planes={} size={}x{} backing={}x{} y0_top={}\n\
                                     [HINT] Re-run with GDK_DEBUG=dmabuf for full driver negotiation details.",
                                    fourcc_to_str(dmabuf.scanout.fourcc),
                                    dmabuf.scanout.fourcc,
                                    dmabuf.scanout.modifier,
                                    dmabuf.scanout.num_planes,
                                    dmabuf.scanout.width,
                                    dmabuf.scanout.height,
                                    dmabuf.scanout.backing_width,
                                    dmabuf.scanout.backing_height,
                                    dmabuf.scanout.y0_top,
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

                    // Emit a bare single TextureNode when neither flipped nor cropped so
                    // GtkGraphicsOffload can pass the DMABUF directly to Wayland.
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

    pub fn take_telemetry(&self) -> (ActiveTransport, u32, u32, u64, u64) {
        let mut st = self.imp().state.borrow_mut();
        let fps = std::mem::take(&mut st.frames_in_window);
        (
            st.transport.clone(),
            st.width,
            st.height,
            fps,
            st.total_frames,
        )
    }

    pub fn set_dmabuf_scanout(&self, scanout: DmabufScanout) {
        let size_changed = {
            let mut st = self.imp().state.borrow_mut();
            let direct_offload_eligible = !scanout.y0_top
                && scanout.x == 0
                && scanout.y == 0
                && scanout.backing_width == scanout.width
                && scanout.backing_height == scanout.height;

            let new_transport = ActiveTransport::Dmabuf {
                v2: scanout.is_v2,
                fourcc: scanout.fourcc,
                modifier: scanout.modifier,
                planes: scanout.num_planes,
                y0_top: scanout.y0_top,
                direct_offload_eligible,
            };
            if st.transport != new_transport {
                println!(
                    "[TRANSPORT] -> {} ({}x{}, backing={}x{}, crop=({},{}))",
                    new_transport.summary(),
                    scanout.width,
                    scanout.height,
                    scanout.backing_width,
                    scanout.backing_height,
                    scanout.x,
                    scanout.y,
                );
                st.transport = new_transport;
            }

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
            st.total_frames += 1;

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
            eprintln!(
                "[WARN] Unsupported SHM pixman format 0x{:08x}",
                scanout.pixman_format
            );
            return;
        };
        let byte_len = scanout.height as usize * scanout.stride as usize;
        // SAFETY: QEMU shares a read-only backing memfd/file of at least offset + height * stride bytes.
        let mmap = match unsafe {
            memmap2::MmapOptions::new()
                .len(byte_len)
                .offset(u64::from(scanout.offset))
                .map(scanout.fd.as_raw_fd())
        } {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[ERROR] mmap ScanoutMap failed: {e}");
                return;
            }
        };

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
            let new_transport = ActiveTransport::Shm {
                pixman_format: scanout.pixman_format,
            };
            if st.transport != new_transport {
                println!(
                    "[TRANSPORT] -> {} ({}x{}, stride={})",
                    new_transport.summary(),
                    scanout.width,
                    scanout.height,
                    scanout.stride
                );
                st.transport = new_transport;
            }
            let changed = st.width != scanout.width || st.height != scanout.height;
            st.width = scanout.width;
            st.height = scanout.height;
            st.frames_in_window += 1;
            st.total_frames += 1;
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
            st.total_frames += 1;
            if let FrameBackend::Shm(shm) = &mut st.backend {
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
            eprintln!(
                "[WARN] Unsupported Scanout pixman format 0x{:08x}",
                scanout.pixman_format
            );
            return;
        };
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
            let new_transport = ActiveTransport::Copy {
                pixman_format: scanout.pixman_format,
            };
            if st.transport != new_transport {
                println!(
                    "[TRANSPORT] -> {} ({}x{}, stride={})",
                    new_transport.summary(),
                    scanout.width,
                    scanout.height,
                    scanout.stride
                );
                st.transport = new_transport;
            }
            let changed = st.width != scanout.width || st.height != scanout.height;
            st.width = scanout.width;
            st.height = scanout.height;
            st.frames_in_window += 1;
            st.total_frames += 1;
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
            st.total_frames += 1;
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
                let row_bytes = uw.saturating_mul(bpp);

                for row in 0..uh {
                    let dst_y = uy + row;
                    if dst_y >= copy.height as usize {
                        break;
                    }
                    let src_start = row * src_stride;
                    let dst_start = dst_y * dst_stride + ux * bpp;
                    if src_start + row_bytes <= update.data.len()
                        && dst_start + row_bytes <= copy.pixels.len()
                    {
                        copy.pixels[dst_start..dst_start + row_bytes]
                            .copy_from_slice(&update.data[src_start..src_start + row_bytes]);
                    }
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
            st.transport = ActiveTransport::None;
        }
        self.invalidate_contents();
    }
}

fn build_dmabuf_texture(
    display: Option<&gdk::Display>,
    dmabuf: &DmabufState,
) -> Result<gdk::Texture, String> {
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
            .map_err(|e| format!("failed to dup DMABUF plane fd: {e}"))?;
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
        // SAFETY: `owned_for_texture` is moved into `build_with_release_func` below,
        // keeping every plane FD alive until GDK destroys the texture.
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

    // SAFETY: All plane FDs passed to `set_fd` remain valid until the release closure runs.
    unsafe { builder.build_with_release_func(move || drop(owned_for_texture)) }
        .map_err(|e| e.to_string())
}
