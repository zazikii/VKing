//! Core VM management logic for `vmui` (intentionally GTK-free).

pub mod backend;
pub mod capabilities;
pub mod error;
pub mod libvirt;
pub mod model;
pub mod setup_check;
pub mod vm_builder;
pub mod xml_patch;

/// Application name kept in a single constant so renaming touches one place.
pub const APP_NAME: &str = "VKing";

/// Reverse-DNS application identifier used by GTK/Wayland desktop integration.
pub const APP_ID: &str = "dev.zaziki.vking";

/// Required prefix for any automated test VM created on real KVM (`qemu:///system`).
pub const TEST_VM_PREFIX: &str = "vking-test-";

/// Default local KVM/QEMU libvirt URI.
pub const DEFAULT_LIBVIRT_URI: &str = "qemu:///system";

pub use backend::{Backend, BackendEvent, DeleteOptions, GraphicsStream};
pub use error::{CoreError, CoreResult};
pub use libvirt::{ALLOWED_LOCAL_URIS, LibvirtBackend, validate_local_uri};
pub use model::*;
