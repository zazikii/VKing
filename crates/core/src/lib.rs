//! Core VM management logic for `vmui` (intentionally GTK-free).

pub mod auto_install;
pub mod backend;
pub mod capabilities;
pub mod error;
pub mod iso9660;
pub mod libvirt;
pub mod model;
pub mod settings;
pub mod setup_check;
pub mod storage;
pub mod updater;
pub mod vm_builder;
pub mod win_unattend;
pub mod xml_patch;

/// Application name kept in a single constant so renaming touches one place.
pub const APP_NAME: &str = "VKing";

/// Application version kept in sync with `[workspace.package].version` in `Cargo.toml`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Public repository URL displayed in Settings and About.
pub const APP_REPO_URL: &str = "https://github.com/zazikii/VKing";

/// Public GitHub Git clone/pull URL used by the updater (never modifies local `origin` URL).
pub const APP_REPO_GIT_URL: &str = "https://github.com/zazikii/VKing.git";

/// Default public branch tracked by the updater.
pub const APP_REPO_BRANCH: &str = "main";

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
pub use settings::AppSettings;
