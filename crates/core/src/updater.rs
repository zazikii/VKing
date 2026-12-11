//! Version comparison, remote update checking, and safe in-app self-update runner.
//!
//! All subprocess calls pass explicit argument lists (never a shell command string) and
//! verify ownership and canonical path containment before running `update.sh`.

use std::cmp::Ordering;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;

use crate::capabilities::binary_exists;
use crate::{APP_REPO_URL, APP_VERSION};

const GITHUB_RAW_CARGO_TOML: &str =
    "https://raw.githubusercontent.com/zazikii/VKing/main/Cargo.toml";

/// Result of checking for a newer VKing version or commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateStatus {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub current_rev: Option<String>,
    pub remote_rev: Option<String>,
    pub commits_behind: u32,
    pub update_available: bool,
    pub local_rebuild_needed: bool,
    pub source_label: String,
    pub summary_commits: Vec<String>,
    pub repo_dir: Option<PathBuf>,
}

/// Result returned when an in-app update finishes successfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOutcome {
    pub installed_binary: PathBuf,
    pub new_version: String,
    pub new_rev: Option<String>,
    pub setup_changed: bool,
}

/// Extract `version = "X.Y.Z"` from the `[workspace.package]` section of a `Cargo.toml`.
pub fn parse_workspace_version(cargo_toml: &str) -> Option<String> {
    let mut in_workspace_pkg = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            in_workspace_pkg = trimmed == "[workspace.package]";
            continue;
        }
        if in_workspace_pkg
            && let Some(rest) = trimmed.strip_prefix("version")
            && let Some(val) = rest.trim_start().strip_prefix('=')
        {
            let ver = val.trim().trim_matches('"').trim_matches('\'');
            if !ver.is_empty() {
                return Some(ver.to_string());
            }
        }
    }
    None
}

/// Compare two `major.minor.patch` semantic version strings (ignoring optional leading `v`).
pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let parse = |s: &str| -> (u64, u64, u64) {
        let clean = s.trim().trim_start_matches('v');
        let core = clean.split(['-', '+']).next().unwrap_or(clean);
        let mut parts = core.split('.');
        let maj = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let min = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let pat = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        (maj, min, pat)
    };
    parse(a).cmp(&parse(b))
}

/// Check for available VKing updates (run on a worker thread, never on the GTK UI thread).
///
/// Prefers fetching from the configured local git checkout so both Gitea and GitHub remotes
/// work seamlessly; falls back to reading `Cargo.toml` from GitHub when no checkout is set.
pub fn check_for_updates(repo_dir: Option<&Path>) -> Result<UpdateStatus, String> {
    if let Some(repo) = repo_dir
        && repo.join(".git").exists()
        && binary_exists("git")
    {
        return check_via_git_checkout(repo);
    }
    check_via_github_raw(repo_dir)
}

fn git_output(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git {} failed with {}", args.join(" "), out.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn check_via_git_checkout(repo: &Path) -> Result<UpdateStatus, String> {
    // Fetch remote refs quietly without mutating the working tree.
    let fetch_res = git_output(repo, &["fetch", "--quiet"]);
    let current_rev = git_output(repo, &["rev-parse", "--short", "HEAD"]).ok();

    let local_version = std::fs::read_to_string(repo.join("Cargo.toml"))
        .ok()
        .and_then(|t| parse_workspace_version(&t));
    let local_rebuild_needed = local_version
        .as_deref()
        .is_some_and(|v| compare_semver(v, APP_VERSION) == Ordering::Greater);

    if let Err(fetch_err) = fetch_res {
        // If offline or remote unreachable, report local version mismatch if any, otherwise error.
        if local_rebuild_needed {
            return Ok(UpdateStatus {
                current_version: APP_VERSION.to_string(),
                latest_version: local_version,
                current_rev,
                remote_rev: None,
                commits_behind: 0,
                update_available: true,
                local_rebuild_needed: true,
                source_label: format!("Local checkout ({}; remote fetch failed)", repo.display()),
                summary_commits: Vec::new(),
                repo_dir: Some(repo.to_path_buf()),
            });
        }
        return Err(format!(
            "Could not fetch updates from git remote: {fetch_err}"
        ));
    }

    let upstream = git_output(
        repo,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .unwrap_or_else(|_| "origin/main".to_string());

    let remote_rev = git_output(repo, &["rev-parse", "--short", &upstream]).ok();
    let range = format!("HEAD..{upstream}");
    let commits_behind = git_output(repo, &["rev-list", "--count", &range])
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

    let remote_version = git_output(repo, &["show", &format!("{upstream}:Cargo.toml")])
        .ok()
        .and_then(|toml| parse_workspace_version(&toml));
    let latest_version = remote_version.or(local_version);

    let summary_commits = if commits_behind > 0 {
        git_output(repo, &["log", "--oneline", "-n", "10", &range])
            .map(|s| {
                s.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let version_newer = latest_version
        .as_deref()
        .is_some_and(|v| compare_semver(v, APP_VERSION) == Ordering::Greater);

    let update_available = commits_behind > 0 || version_newer || local_rebuild_needed;

    Ok(UpdateStatus {
        current_version: APP_VERSION.to_string(),
        latest_version,
        current_rev,
        remote_rev,
        commits_behind,
        update_available,
        local_rebuild_needed,
        source_label: format!("Git remote '{upstream}'"),
        summary_commits,
        repo_dir: Some(repo.to_path_buf()),
    })
}

fn check_via_github_raw(repo_dir: Option<&Path>) -> Result<UpdateStatus, String> {
    if !binary_exists("curl") {
        return Err(format!(
            "No local VKing git repository is configured and `curl` is not installed. \
             Set the VKing source repository path in Settings or visit {APP_REPO_URL}."
        ));
    }
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "10", "--", GITHUB_RAW_CARGO_TOML])
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "Failed to check latest version from GitHub: {stderr}"
        ));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let latest_version = parse_workspace_version(&body);
    let update_available = latest_version
        .as_deref()
        .is_some_and(|v| compare_semver(v, APP_VERSION) == Ordering::Greater);

    Ok(UpdateStatus {
        current_version: APP_VERSION.to_string(),
        latest_version,
        current_rev: None,
        remote_rev: None,
        commits_behind: 0,
        update_available,
        local_rebuild_needed: false,
        source_label: "GitHub (zazikii/VKing)".to_string(),
        summary_commits: Vec::new(),
        repo_dir: repo_dir.map(Path::to_path_buf),
    })
}

/// Validate that `<repo_dir>/update.sh` is a real, user-owned file contained inside `repo_dir`.
pub fn validate_update_script(repo_dir: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: `geteuid` has no preconditions on POSIX systems.
    let my_uid = unsafe { libc::geteuid() };
    if my_uid == 0 {
        return Err("Refusing to run in-app updater as root.".into());
    }

    let canon_repo = std::fs::canonicalize(repo_dir).map_err(|e| {
        format!(
            "Invalid VKing source directory '{}': {e}",
            repo_dir.display()
        )
    })?;
    if !canon_repo.join("Cargo.toml").is_file() {
        return Err(format!(
            "'{}' does not contain Cargo.toml (not a VKing source checkout).",
            canon_repo.display()
        ));
    }

    let script = canon_repo.join("update.sh");
    let canon_script = std::fs::canonicalize(&script)
        .map_err(|e| format!("update.sh not found in '{}': {e}", canon_repo.display()))?;
    if !canon_script.starts_with(&canon_repo) {
        return Err("Refusing to execute update.sh symlink pointing outside repository.".into());
    }

    let meta = std::fs::metadata(&canon_script)
        .map_err(|e| format!("Failed to inspect '{}': {e}", canon_script.display()))?;
    if !meta.is_file() {
        return Err("update.sh is not a regular file.".into());
    }
    if meta.uid() != my_uid {
        return Err(format!(
            "Refusing to run '{}' because it is not owned by your user account.",
            canon_script.display()
        ));
    }
    Ok(canon_script)
}

/// Run `<repo_dir>/update.sh --no-color --prefix <install_dir>` off the UI thread, streaming
/// stdout and stderr lines live to `on_line`.
pub fn run_in_app_update(
    repo_dir: &Path,
    install_dir: &Path,
    force: bool,
    mut on_line: impl FnMut(&str),
) -> Result<UpdateOutcome, String> {
    let script = validate_update_script(repo_dir)?;

    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg("--no-color")
        .arg("--prefix")
        .arg(install_dir);
    if force {
        cmd.arg("--force");
    }
    cmd.env("NO_COLOR", "1")
        .env("CARGO_TERM_COLOR", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start update.sh: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, rx) = mpsc::channel::<String>();

    let t_out = stdout.map(|s| {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        })
    });
    let t_err = stderr.map(|s| {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        })
    });
    drop(tx);

    let mut setup_changed = false;
    while let Ok(line) = rx.recv() {
        if line.contains("setup.sh changed") {
            setup_changed = true;
        }
        on_line(&line);
    }

    if let Some(h) = t_out {
        let _ = h.join();
    }
    if let Some(h) = t_err {
        let _ = h.join();
    }

    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for update.sh: {e}"))?;
    if !status.success() {
        return Err(format!("update.sh exited with {status}"));
    }

    let new_version = std::fs::read_to_string(repo_dir.join("Cargo.toml"))
        .ok()
        .and_then(|t| parse_workspace_version(&t))
        .unwrap_or_else(|| APP_VERSION.to_string());
    let new_rev = git_output(repo_dir, &["rev-parse", "--short", "HEAD"]).ok();

    Ok(UpdateOutcome {
        installed_binary: install_dir.join("vking"),
        new_version,
        new_rev,
        setup_changed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workspace_package_version_only() {
        let sample = r#"
[workspace]
members = ["crates/core"]

[workspace.package]
# comment
version = "0.2.5"
edition = "2024"

[workspace.dependencies]
version = "9.9.9"
"#;
        assert_eq!(parse_workspace_version(sample).as_deref(), Some("0.2.5"));
    }

    #[test]
    fn semver_comparison_handles_multi_digit_parts_and_v_prefix() {
        assert_eq!(compare_semver("0.2.0", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_semver("v0.10.0", "0.2.9"), Ordering::Greater);
        assert_eq!(compare_semver("1.0.0", "v1.0.0"), Ordering::Equal);
        assert_eq!(compare_semver("0.2.0", "0.2.1"), Ordering::Less);
    }

    #[test]
    fn validate_update_script_rejects_missing_or_non_repo_dirs() {
        assert!(validate_update_script(Path::new("/nonexistent/vking-dir")).is_err());
        assert!(validate_update_script(&std::env::temp_dir()).is_err());
    }
}
