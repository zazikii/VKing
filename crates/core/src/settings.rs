//! Persistent user preferences stored in `$XDG_CONFIG_HOME/vking/settings.conf`
//! (default `~/.config/vking/settings.conf`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::capabilities::DEFAULT_STORAGE_DIR;
use crate::error::{CoreError, CoreResult};

/// User-configurable VKing settings persisted across restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSettings {
    pub default_storage_dir: PathBuf,
    pub default_vcpus: u32,
    pub default_memory_mib: u64,
    pub default_auto_resize: bool,
    pub check_updates_on_startup: bool,
    pub repo_dir: Option<PathBuf>,
    pub install_dir: PathBuf,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_storage_dir: PathBuf::from(DEFAULT_STORAGE_DIR),
            default_vcpus: 4,
            default_memory_mib: 4096,
            default_auto_resize: true,
            check_updates_on_startup: false,
            repo_dir: None,
            install_dir: default_install_dir(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("vking");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".config").join("vking");
    }
    PathBuf::from(".config/vking")
}

pub fn settings_file_path() -> PathBuf {
    config_dir().join("settings.conf")
}

pub fn repo_path_marker_file() -> PathBuf {
    config_dir().join("repo-path")
}

/// Per-VM clipboard sharing allow-list stored outside VM XML (`~/.config/vking/clipboard.conf`)
/// so imported VM definitions can never enable clipboard sharing on their own.
pub fn clipboard_prefs_file_path() -> PathBuf {
    config_dir().join("clipboard.conf")
}

pub fn load_clipboard_enabled_uuids() -> BTreeSet<String> {
    let Ok(raw) = std::fs::read_to_string(clipboard_prefs_file_path()) else {
        return BTreeSet::new();
    };
    parse_clipboard_uuids(&raw)
}

pub fn save_clipboard_enabled_uuids(uuids: &BTreeSet<String>) -> CoreResult<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let dir = config_dir();
    std::fs::create_dir_all(&dir)?;
    let path = clipboard_prefs_file_path();
    let tmp = dir.join(format!("clipboard.conf.tmp.{}", std::process::id()));

    let content = serialize_clipboard_uuids(uuids);
    let mut file = std::fs::File::create(&tmp)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&tmp, &path)
        .map_err(|e| CoreError::Other(format!("failed to save {}: {e}", path.display())))?;
    Ok(())
}

pub fn parse_clipboard_uuids(raw: &str) -> BTreeSet<String> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

pub fn serialize_clipboard_uuids(uuids: &BTreeSet<String>) -> String {
    let mut out = String::from(
        "# VKing per-VM clipboard sharing allow-list (one VM UUID per line)\n\
         # Stored outside VM XML so imported VMs cannot opt themselves in.\n",
    );
    for uuid in uuids {
        let clean = sanitize_line(uuid);
        if !clean.is_empty() {
            out.push_str(&clean);
            out.push('\n');
        }
    }
    out
}

pub fn default_install_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".local").join("bin");
    }
    PathBuf::from(".local/bin")
}

/// Managed clone location used when the in-app updater clones from GitHub (`~/.local/share/vking/src`).
pub fn default_managed_repo_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("vking").join("src");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("vking")
            .join("src");
    }
    PathBuf::from(".local/share/vking/src")
}

/// Check whether `dir` looks like a valid VKing source checkout.
pub fn is_valid_repo_dir(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file() && dir.join("update.sh").is_file()
}

/// Resolve the local VKing source checkout directory used for in-app updates.
pub fn detect_repo_dir(settings: &AppSettings) -> Option<PathBuf> {
    if let Some(ref configured) = settings.repo_dir
        && is_valid_repo_dir(configured)
    {
        return Some(configured.clone());
    }

    if let Ok(text) = std::fs::read_to_string(repo_path_marker_file()) {
        let p = PathBuf::from(text.trim());
        if is_valid_repo_dir(&p) {
            return Some(p);
        }
    }

    let managed = default_managed_repo_dir();
    if is_valid_repo_dir(&managed) {
        return Some(managed);
    }

    // Running directly from `<repo>/target/{debug,release}/vking`.
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(4) {
            if is_valid_repo_dir(ancestor) {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    // Compile-time workspace root fallback (`<repo>/crates/core` -> `<repo>`).
    if let Some(root) = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        && is_valid_repo_dir(root)
    {
        return Some(root.to_path_buf());
    }

    None
}

/// Load settings from disk, falling back to safe defaults if missing or partially specified.
pub fn load_settings() -> AppSettings {
    let Ok(raw) = std::fs::read_to_string(settings_file_path()) else {
        return AppSettings::default();
    };
    parse_settings(&raw)
}

/// Atomically persist settings to `~/.config/vking/settings.conf` with `0600` permissions.
pub fn save_settings(settings: &AppSettings) -> CoreResult<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let dir = config_dir();
    std::fs::create_dir_all(&dir)?;
    let path = settings_file_path();
    let tmp = dir.join(format!("settings.conf.tmp.{}", std::process::id()));

    let content = serialize_settings(settings);
    let mut file = std::fs::File::create(&tmp)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&tmp, &path)
        .map_err(|e| CoreError::Other(format!("failed to save {}: {e}", path.display())))?;
    Ok(())
}

fn sanitize_line(s: &str) -> String {
    s.replace(['\r', '\n'], "").trim().to_string()
}

pub fn serialize_settings(s: &AppSettings) -> String {
    let mut out = String::from("# VKing user settings\n");
    out.push_str(&format!(
        "default_storage_dir={}\n",
        sanitize_line(&s.default_storage_dir.to_string_lossy())
    ));
    out.push_str(&format!("default_vcpus={}\n", s.default_vcpus.clamp(1, 64)));
    out.push_str(&format!(
        "default_memory_mib={}\n",
        s.default_memory_mib.clamp(512, 262_144)
    ));
    out.push_str(&format!("default_auto_resize={}\n", s.default_auto_resize));
    out.push_str(&format!(
        "check_updates_on_startup={}\n",
        s.check_updates_on_startup
    ));
    if let Some(ref repo) = s.repo_dir {
        let clean = sanitize_line(&repo.to_string_lossy());
        if !clean.is_empty() {
            out.push_str(&format!("repo_dir={clean}\n"));
        }
    }
    out.push_str(&format!(
        "install_dir={}\n",
        sanitize_line(&s.install_dir.to_string_lossy())
    ));
    out
}

pub fn parse_settings(raw: &str) -> AppSettings {
    let mut s = AppSettings::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "default_storage_dir" if !val.is_empty() => {
                s.default_storage_dir = PathBuf::from(val);
            }
            "default_vcpus" => {
                if let Ok(v) = val.parse::<u32>() {
                    s.default_vcpus = v.clamp(1, 64);
                }
            }
            "default_memory_mib" => {
                if let Ok(v) = val.parse::<u64>() {
                    s.default_memory_mib = v.clamp(512, 262_144);
                }
            }
            "default_auto_resize" => {
                s.default_auto_resize = parse_bool(val, s.default_auto_resize);
            }
            "check_updates_on_startup" => {
                s.check_updates_on_startup = parse_bool(val, s.check_updates_on_startup);
            }
            "repo_dir" => {
                s.repo_dir = (!val.is_empty()).then(|| PathBuf::from(val));
            }
            "install_dir" if !val.is_empty() => {
                s.install_dir = PathBuf::from(val);
            }
            _ => {}
        }
    }
    s
}

fn parse_bool(v: &str, fallback: bool) -> bool {
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => true,
        "false" | "no" | "0" => false,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_serialize_and_parse_round_trip() {
        let original = AppSettings {
            default_storage_dir: PathBuf::from("/mnt/vms/images"),
            default_vcpus: 8,
            default_memory_mib: 16_384,
            default_auto_resize: false,
            check_updates_on_startup: true,
            repo_dir: Some(PathBuf::from("/home/alice/VKing")),
            install_dir: PathBuf::from("/home/alice/.local/bin"),
        };

        let text = serialize_settings(&original);
        let parsed = parse_settings(&text);
        assert_eq!(parsed, original);
    }

    #[test]
    fn settings_parser_clamps_out_of_range_values() {
        let raw = "default_vcpus=999\ndefault_memory_mib=10\ncheck_updates_on_startup=yes\n";
        let parsed = parse_settings(raw);
        assert_eq!(parsed.default_vcpus, 64);
        assert_eq!(parsed.default_memory_mib, 512);
        assert!(parsed.check_updates_on_startup);
        assert_eq!(
            parsed.default_storage_dir,
            PathBuf::from(DEFAULT_STORAGE_DIR)
        );
    }

    #[test]
    fn clipboard_uuid_allowlist_round_trip_ignores_comments() {
        let mut set = BTreeSet::new();
        set.insert("11111111-2222-3333-4444-555555555555".to_string());
        set.insert("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string());
        let text = serialize_clipboard_uuids(&set);
        assert_eq!(parse_clipboard_uuids(&text), set);
    }
}
