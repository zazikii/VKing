//! VM display widget crate (`vmui-display`).
//!
//! Primary path: QEMU P2P D-Bus display via `virDomainOpenGraphicsFD` -> Linux
//! `GdkDmabufTexture` + `GtkGraphicsOffload` (zero-copy).
//! Fallbacks: D-Bus shared memory (`ScanoutMap`), raw pixel copy, and native RFB 3.8 VNC.

pub mod audio;
pub mod dbus;
pub mod keymap;
pub mod paintable;
pub mod vnc;
pub mod widget;

pub use paintable::ActiveTransport;
pub use widget::VmDisplayWidget;
