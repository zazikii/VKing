# VKing idle performance: design

Date: 2026-12-16. Status: approved by the user ("Yes, run with it").

## Intent

Make the VKing app itself use as little CPU, memory and battery as possible. The user runs it on a
laptop on battery. When VKing sits open doing nothing, it should cost close to nothing, and a VM's
screen should stay smooth without wasted copies.

## Measurements before the change

Release build, `test:///default` (1 running test VM), KDE Plasma Wayland, 120 Hz panel, GTK 4.24.2.

| What | Before |
|---|---|
| Startup to usable VM list | 103–307 ms, RSS 75 MB |
| Window open, idle, 10 s | 240–280 ms CPU (about 2.5% of one core), RSS 84 MB |
| UI-thread wakeups while idle | 122 per second (one per screen refresh) |
| Same, with the empty-state animation removed | 60 ms CPU per 10 s, 6 wakeups per second |
| Same, with only the per-second refresh removed | 190–210 ms CPU per 10 s |
| Logo decoding | starts a sandboxed `bwrap` + `glycin-image-rs` helper (about 11 MB), alive for the app's lifetime |
| VM screen, SHM and VNC paths | every update copies the whole frame and builds a new full texture |

Causes, in order of size:

1. **Infinite empty-state animation.** `.empty-state-glyph` in `zaziki-theme.css` floats forever
   (`animation: zaziki-empty-float 2.8s ease-in-out infinite`). Whenever an empty state is on
   screen, GTK redraws every frame at the display rate. With no VMs (the user's current state),
   that is permanent.
2. **Per-second full refresh.** Every `StatsUpdated` runs the whole sidebar sync and the whole
   details refresh, which also rebuilds the notes labels.
3. **Logo through gdk-pixbuf.** gdk-pixbuf hands PNGs to glycin, which spawns a sandboxed loader
   process. `gdk::Texture::from_bytes` uses GTK's built-in PNG loader and spawns nothing (checked
   with GTK 4.24.2).
4. **Per-update full-frame work on the VM screen.** `update_shm` re-reads the whole SHM frame and
   `update_copy` copies the whole framebuffer into a new `glib::Bytes` on every damage update, even
   when several updates arrive within one drawn frame.

## Goals

- Idle, window open, 1 running VM: under 0.5% of one core, measured by a repeatable benchmark.
- Idle, no VM running: the stats worker does not tick at all.
- No helper process for the logo.
- VM screen: at most one full-frame copy and one texture build per drawn frame (SHM and VNC copy
  paths), instead of one per update.
- Startup no slower than before.

## Non-goals

- Partial GPU uploads (`GdkMemoryTextureBuilder` update regions): these need GTK 4.16, and VKing
  supports GTK 4.14 (Ubuntu 24.04). Out of scope unless the GTK floor moves.
- VM performance (guest CPU, disk, virtio tuning).
- The DMABUF path: it already does no CPU copies.

## Anti-goals

- Stale numbers: a VM that stops must not keep showing its last CPU and RAM values.
- Dropping Ubuntu 24.04 / GTK 4.14 support.
- New crate dependencies.

## Approaches considered

1. **Fix the measured causes where they are (chosen).** Finite animation, stats-only refresh,
   worker pauses with no active VM, logo via GTK's loader, lazily built screen textures, plus an
   idle benchmark. Each fix is small and local; together they remove what was measured.
2. **Throttle globally**, for example redraw at most N times per second or lower the stats rate.
   Rejected: it hides the causes, makes the VM screen less smooth and makes the UI feel laggy.
3. **Move to `gtk::ListView` and a model-driven UI.** Rejected for now: a large rewrite of
   `window.rs` and `vm_list.rs` for little measured gain once causes 1 and 2 are fixed.

## Design

- **Empty-state animation:** float twice when shown, then rest (finite iteration count, final
  keyframe kept). `.reduced-motion` still disables it. *My call:* the user asked for efficiency;
  a gentle float on first view keeps the look without a permanent 120 Hz redraw.
- **Stats-only refresh:** `StatsUpdated` updates only the metric labels of the sidebar rows and of
  the details panel. Structure, pills, buttons and notes refresh only on `DomainListUpdated`,
  selection changes and filter changes, as today.
- **Worker stats schedule:** the 1 Hz bulk-stats tick runs only while the window is visible *and*
  at least one VM is active. When the last active VM stops, the worker sends one empty
  `StatsUpdated` so no stale numbers stay on screen, and resets its rate tracker.
- **Logo:** decode once with `gdk::Texture::from_bytes`, download the pixels, box-downscale on the
  CPU to the requested size (crisp on GTK 4.14, which has no mipmaps), cache the decoded pixels.
- **VM screen:** SHM and VNC copy updates only mark the frame dirty (VNC still writes the damaged
  rectangle into its pixel buffer). The texture is built once, in `snapshot`, when dirty. A failed
  build keeps the previous frame.
- **Benchmark:** `vking --bench-idle` waits until the VM list is usable plus 3 s, measures process
  CPU time over 10 s with the window open, prints
  `BENCH idle_cpu_percent=<x> rss_mb=<y> seconds=10`, and exits.
- Version bump to 0.3.1 with the change.

## Left to the builder

Exact names of private helpers, file placement inside the existing crates, and log wording.
