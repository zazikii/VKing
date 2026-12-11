# Architecture

VKing is structured as a three-crate Rust workspace so core virtualization logic, display transport, and desktop UI stay cleanly decoupled.

## Workspace Crates

| Crate | Path | Dependencies | Responsibility |
| --- | --- | --- | --- |
| `vmui-core` | `crates/core` | `virt`, `virt-sys`, `roxmltree`, `async-channel`, `libc` | `Backend` trait, `LibvirtBackend`, isolated `poll(2)` event loop, 1 Hz bulk stats, surgical XML patcher, GPU/host capability prober, VM XML builder, Setup Check. **Zero GTK dependencies.** |
| `vmui-display` | `crates/display` | `gtk4`, `qemu-display`, `zbus`, `memmap2`, `cpal`, `vmui-core` | Embeddable `VmDisplayWidget`, custom `VmPaintable` (`GdkDmabufTexture` / SHM / copy / VNC), QEMU P2P D-Bus session, native RFB 3.8 VNC client, German QNUM keymap, off-thread audio. |
| `vking` (`vmui-app`) | `crates/app` | `gtk4`, `vmui-core`, `vmui-display` | Zaziki UI GTK 4 shell, VM list, power controls, 4-step Create VM wizard, Edit VM hardware + raw XML panels, Snapshots manager, Setup Check dialog. |

## Threading Model

```text
+-------------------------------+      async-channel      +---------------------------------+
| GTK 4 Main Thread (UI)        | <=====================> | Libvirt Worker Thread           |
| - Renders Zaziki UI & screen  |   commands / results    | - Owns virt::connect::Connect   |
| - Never calls libvirt FFI     |                         | - Runs 1 Hz bulk domain stats   |
| - > 8 ms callback watchdog    |                         | - Auto-pools, networks & ACLs   |
+-------------------------------+                         +----------------+----------------+
              ^                                                            ^
              | DisplayEvent                                               | RawLifecycleEvent
              |                                                            |
+-------------+-----------------+                         +----------------+----------------+
| Display Transport & Audio     |                         | Isolated Event Loop Thread      |
| - zbus P2P async task / VNC   |                         | - virEventRegisterImpl + poll() |
| - Dedicated cpal audio thread |                         | - Wakeup pipe, clean join       |
+-------------------------------+                         +---------------------------------+
```

### Why an isolated `poll(2)` libvirt event loop?

Calling `virEventRegisterDefaultImpl()` / `virEventRunDefaultImpl()` from a background thread causes libvirt to poll GLib's default `GMainContext` (`NULL`), which races with GTK 4 on the main thread and leads to intermittent shutdown crashes.

VKing avoids this completely in [`crates/core/src/libvirt/events.rs`](../crates/core/src/libvirt/events.rs) by registering its own `virEventRegisterImpl` backed by a self-contained `poll(2)` loop and wakeup pipe on a dedicated `vking-libvirt-events` thread, cleanly signaled and joined on shutdown.

## Visibility-Gated Bulk Metrics

- All VM metrics (CPU %, RSS/usable RAM, disk read/write bytes, network RX/TX bytes) are collected in a single `virConnectGetAllDomainStats` call once per second, computing per-VM rates from deltas against the previous sample.
- The GTK window tracks visibility (`is_visible()` / mapped state) and notifies the worker via `set_stats_visible(bool)`.
- When the window is hidden or minimized, the worker thread stops ticking and sleeps in a blocking channel `recv()` — producing ~0% idle CPU while still receiving instant lifecycle events.

## Surgical XML Editing

[`crates/core/src/xml_patch.rs`](../crates/core/src/xml_patch.rs) parses existing domain XML with `roxmltree`, locates the exact byte spans (`Range<usize>`) of only the elements being edited, and splices replacements in reverse byte-offset order.

This guarantees:
- Untouched `virt-manager` `<metadata>` (such as `libosinfo`), XML comments, custom namespaces, PCI `<address>` assignments, and `<qemu:override>` blocks survive byte-for-byte intact.
- Raw XML edits are syntax-checked and validated by libvirt via `VIR_DOMAIN_DEFINE_VALIDATE` before committing.
- Libvirt 12 attributes coupled to 3D state (`device='virtio-vga-gl'`, `blob='on'`, Venus `<qemu:override>`) are reconciled cleanly when toggling 3D acceleration.

## Extending to Other Hypervisors (`Backend` Trait)

All UI and core workflows speak exclusively through the `Backend` trait in [`crates/core/src/backend.rs`](../crates/core/src/backend.rs). Adding another hypervisor (such as Proxmox VE or remote `qemu+ssh://` hosts) requires only implementing `Backend` and returning `BackendEvent` updates — no GTK or display widget changes are required.
