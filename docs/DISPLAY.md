# Display & Graphics Pipeline

VKing is designed to keep local VM frames on the GPU whenever the host driver supports it, while remaining completely transparent whenever a fallback transport is used.

## Transport Hierarchy

1. **QEMU P2P D-Bus + DMABUF (`ScanoutDMABUF2` / `ScanoutDMABUF`)** — primary zero-copy path on AMD, Intel, and Nouveau Mesa drivers.
2. **QEMU P2P D-Bus + Shared Memory (`ScanoutMap`)** — primary 2D path for Windows 11 guests, NVIDIA proprietary-only hosts, or VMs without `<gl enable='yes'/>`.
3. **QEMU P2P D-Bus + Raw Copy (`Scanout` / `Update`)** — fallback when QEMU emits inline pixel buffers instead of a shared mapping.
4. **Native RFB 3.8 VNC** — fallback for legacy VMs configured with `<graphics type='vnc'/>` instead of D-Bus, supporting QEMU Extended Key Event (`-258`) for accurate physical scancodes.

> [!IMPORTANT]
> VKing **never** silently downgrades from DMABUF to SHM/copy. If `GdkDmabufTextureBuilder` fails to import a DMABUF frame (unsupported fourcc/modifier or driver error), VKing logs the full fourcc/modifier/plane diagnostics and surfaces an explicit error banner directly on the display HUD.

## Why `qemu-display` + `zbus` Instead of `libmks`

VKing uses `qemu-display` (`0.2.1`, MIT) and `zbus` (`5.19`, MIT) paired with a custom GTK 4 `VmPaintable` rather than `libmks`:

- `libmks` is still pre-release (`1.0.alpha`), has no published Rust bindings on crates.io, is not packaged in Arch/CachyOS official repos, and hides DMABUF import errors behind internal fallbacks.
- Implementing the listener directly with `zbus` lets VKing register `Listener`, `ScanoutDMABUF2`, and `Map` atomically before `Console::RegisterListener` completes (eliminating the race condition in `qemu-display 0.2.1`), preserve full `ScanoutDMABUF2` crop/backing fields (`x`, `y`, `backing_width`, `backing_height`), and inspect every DMABUF failure directly.

## Connection Handshake (`qemu:///system`)

```text
1. VKing worker calls virDomainOpenGraphicsFD(dom, idx, VIR_DOMAIN_OPEN_GRAPHICS_SKIPAUTH).
2. Libvirt returns an already-connected Unix socketpair FD talking directly to QEMU's P2P D-Bus display.
3. On Linux, VKing reads the peer UID via SO_PEERCRED and passes it to zbus::connection::Builder::user_id(uid)
   so SASL EXTERNAL succeeds even when libvirtd/QEMU runs as `nobody` or `qemu`.
4. VKing creates a second local UnixStream::pair(), serves Listener + ScanoutDMABUF2 + Map on one end,
   and passes the peer FD to org.qemu.Display1.Console.RegisterListener.
5. Incoming DMABUF FDs are imported via GdkDmabufTextureBuilder inside GtkGraphicsOffload -> GtkPicture,
   using a bare TextureNode when uncropped and y0_top == false so Wayland can scan out directly.
```

## GPU Driver Matrix

VKing probes `/sys/class/drm/renderD*/device/{vendor,driver,boot_vga}`:

| GPU / Driver | `supports_virgl_dmabuf` | Automatic Behavior |
| --- | --- | --- |
| AMD (`amdgpu`, `radeon`) | Yes | Zero-copy DMABUF + 3D VirGL; prefers `boot_vga=1` primary desktop GPU |
| Intel (`xe`, `i915`) | Yes | Zero-copy DMABUF + 3D VirGL; prefers `boot_vga=1` primary desktop GPU |
| Hybrid (NVIDIA + AMD/Intel) | Mesa node picked | Skips proprietary `nvidia` and binds `<gl rendernode='...'/>` to the AMD/Intel Mesa node |
| NVIDIA Proprietary (`nvidia`) | No | Defaults to 2D D-Bus SHM (QEMU `qemu_egl_rn_init` fails with `EGL_NOT_INITIALIZED` on `nvidia`) |
| NVIDIA Open-Source (`nouveau`) | Yes | Zero-copy DMABUF + 3D VirGL |

## Input, German Keyboard Layout, Clipboard & Audio

- **German ISO / AltGr scancodes:** Hardware keycodes are translated directly to QNUM XT scancodes in [`crates/display/src/keymap.rs`](../crates/display/src/keymap.rs), preserving physical ISO keys (`< > |` keycode 94, Right Alt / AltGr, `ä`, `ö`, `ü`, `ß`, `@`, `€`) independent of host/guest XKB quirks.
- **Release key:** `Right Ctrl` unambiguously releases captured mouse and keyboard input and updates the HUD indicator.
- **Dynamic guest resize:** When **Auto-resize** is active, `Console::SetUIInfo` sends debounced widget dimensions (scaled for HiDPI) to graphical guests; fixed-framebuffer guests (like UEFI menus or text-mode installers) are scaled cleanly inside the window via `ContentFit::Contain` without cropping.
- **Clipboard & audio:** Opt-in, focus-gated UTF-8 clipboard integrates via `org.qemu.Display1.Clipboard` (off by default per VM via the **Share clipboard** HUD toggle, stored locally in `~/.config/vking/clipboard.conf` outside VM XML, with both host-to-guest and guest-to-host directions gated on VM screen focus); audio playback runs on a dedicated `cpal` thread fed by `org.qemu.Display1.AudioOutListener`.
