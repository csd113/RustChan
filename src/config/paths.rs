//! Data directory selection, persistent layout and private file operations.

use super::CONFIG;
use anyhow::Context as _;
use std::env;
use std::io::{Write as _, stderr};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

/// Explicit process-wide data-directory override.
static DATA_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// Whether the operator supplied an explicit data directory.
pub(super) fn has_data_dir_override() -> bool {
    DATA_DIR_OVERRIDE.get().is_some()
}

/// Absolute path to the directory the running binary lives in.
fn binary_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| {
            drop(writeln!(
                stderr().lock(),
                "Warning: could not determine binary directory; \
                 using current working directory for data storage. \
                 Pass --data-dir with an absolute path to override."
            ));
            PathBuf::from(".")
        })
}

/// Return the active settings-file path.
pub(super) fn settings_file_path() -> PathBuf {
    // Resolve settings.toml inside the configured data directory. By default
    // that remains <exe-dir>/rustchan-data/; service installations can select
    // an explicit writable directory with --data-dir.
    // The selected directory is created during CLI startup before CONFIG is
    // first accessed, so it exists by the time settings are read.
    data_dir().join("settings.toml")
}

/// Resolve and validate an operator-provided data-directory override.
fn resolve_data_dir_override(path: &Path) -> anyhow::Result<PathBuf> {
    resolve_storage_dir(path, "--data-dir")
}

/// Resolve a directory against its existing ancestor before filesystem mutation.
pub(super) fn resolve_storage_dir(path: &Path, setting: &str) -> anyhow::Result<PathBuf> {
    if !path.is_absolute() {
        anyhow::bail!("{setting} must be an absolute path");
    }
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        anyhow::bail!("{setting} must not contain '..' components");
    }

    let mut existing_ancestor = path;
    let mut missing_components = Vec::new();
    let mut resolved = loop {
        match std::fs::canonicalize(existing_ancestor) {
            Ok(resolved) => {
                if resolved.parent().is_none() && existing_ancestor.parent().is_some() {
                    anyhow::bail!(
                        "{setting} ancestor must not resolve to a filesystem root: {}",
                        existing_ancestor.display()
                    );
                }
                if !resolved.is_dir() {
                    anyhow::bail!(
                        "{setting} ancestor is not a directory: {}",
                        existing_ancestor.display()
                    );
                }
                break resolved;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(existing_ancestor) {
                    Ok(_) => {
                        return Err(error).with_context(|| {
                            format!(
                                "could not resolve {setting} path {}",
                                existing_ancestor.display()
                            )
                        });
                    }
                    Err(metadata_error)
                        if metadata_error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(metadata_error) => {
                        return Err(metadata_error).with_context(|| {
                            format!(
                                "could not inspect {setting} path {}",
                                existing_ancestor.display()
                            )
                        });
                    }
                }

                let component = existing_ancestor.file_name().ok_or_else(|| {
                    anyhow::anyhow!(
                        "could not find an existing parent for {setting} {}",
                        path.display()
                    )
                })?;
                missing_components.push(component.to_os_string());
                existing_ancestor = existing_ancestor.parent().ok_or_else(|| {
                    anyhow::anyhow!(
                        "could not find an existing parent for {setting} {}",
                        path.display()
                    )
                })?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "could not resolve {setting} path {}",
                        existing_ancestor.display()
                    )
                });
            }
        }
    };

    for component in missing_components.iter().rev() {
        resolved.push(component);
    }
    if resolved.parent().is_none() {
        anyhow::bail!("{setting} must not resolve to a filesystem root");
    }
    Ok(resolved)
}

/// Configure an explicit runtime data directory before configuration is loaded.
///
/// # Errors
/// Returns an error when the path is relative, is a filesystem root, contains
/// parent-directory traversal, cannot be resolved safely, or an override was
/// already configured.
pub fn configure_data_dir(path: Option<&Path>) -> anyhow::Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    let resolved = resolve_data_dir_override(path)?;
    DATA_DIR_OVERRIDE.set(resolved).map_err(|rejected_path| {
        anyhow::anyhow!(
            "runtime data directory {} was already configured",
            rejected_path.display()
        )
    })
}

#[must_use]
/// Return the configured root directory for mutable `RustChan` data.
pub fn data_dir() -> PathBuf {
    DATA_DIR_OVERRIDE
        .get()
        .cloned()
        .unwrap_or_else(|| binary_dir().join("rustchan-data"))
}

#[must_use]
/// Return the root for generated runtime state.
pub fn runtime_dir() -> PathBuf {
    data_dir().join("runtime")
}

#[must_use]
/// Return the directory containing application log files.
pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

#[must_use]
/// Return the root directory for all backups.
pub fn backups_dir() -> PathBuf {
    CONFIG
        .backup_directory
        .clone()
        .unwrap_or_else(default_backups_dir)
}

#[must_use]
/// Return the original backup location, independent of custom configuration.
pub fn default_backups_dir() -> PathBuf {
    data_dir().join("backups")
}

/// Legacy migration destination; never move existing backups to custom storage.
fn default_full_backups_dir() -> PathBuf {
    default_backups_dir().join("full")
}

/// Legacy board migration destination, independent of custom storage.
fn default_board_backups_dir() -> PathBuf {
    default_backups_dir().join("boards")
}

#[must_use]
/// Return the directory containing full-site backups.
pub fn full_backups_dir() -> PathBuf {
    backups_dir().join("full")
}

#[must_use]
/// Return the directory containing board-scoped backups.
pub fn board_backups_dir() -> PathBuf {
    backups_dir().join("boards")
}

#[must_use]
/// Return the directory for ephemeral runtime files.
pub fn runtime_tmp_dir() -> PathBuf {
    runtime_dir().join("tmp")
}

#[must_use]
/// Return the directory for temporary board-backup downloads.
pub fn runtime_temp_board_downloads_dir() -> PathBuf {
    runtime_tmp_dir().join("board-downloads")
}

#[must_use]
/// Return the root directory for Arti runtime state.
pub fn runtime_tor_dir() -> PathBuf {
    runtime_dir().join("tor")
}

#[must_use]
/// Return the persistent Arti state directory.
pub fn runtime_tor_state_dir() -> PathBuf {
    runtime_tor_dir().join("state")
}

#[must_use]
/// Return the keystore that holds the onion-service identity.
pub fn runtime_tor_hidden_service_keys_dir() -> PathBuf {
    runtime_tor_state_dir().join("keystore")
}

#[must_use]
/// Return the onion-service keystore when Tor support is enabled.
pub fn configured_tor_hidden_service_keys_dir() -> Option<PathBuf> {
    CONFIG
        .enable_tor_support
        .then(runtime_tor_hidden_service_keys_dir)
}

#[must_use]
/// Return the Arti directory-cache path.
pub fn runtime_tor_cache_dir() -> PathBuf {
    runtime_tor_dir().join("cache")
}

#[must_use]
/// Return the runtime directory for TLS material.
pub fn runtime_tls_dir() -> PathBuf {
    runtime_dir().join("tls")
}

#[must_use]
/// Return the directory containing the global generated favicon set.
pub fn runtime_favicon_dir() -> PathBuf {
    runtime_dir().join("favicon")
}

#[must_use]
/// Return the directory containing non-board banner assets.
pub fn runtime_banner_dir() -> PathBuf {
    runtime_dir().join("banner")
}

/// Create a private directory and repair its mode on Unix.
///
/// On non-Unix platforms this preserves the existing platform behavior.
///
/// # Errors
/// Returns an error if the directory cannot be created or its mode cannot be set.
pub fn ensure_private_dir(path: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(path)?;
    restrict_private_dir_permissions(path)
}

/// Repair a secret-bearing directory mode on Unix.
///
/// # Errors
/// Returns an error if the mode cannot be changed.
#[cfg_attr(
    not(unix),
    expect(
        clippy::missing_const_for_fn,
        reason = "shared API changes permissions on Unix"
    )
)]
pub fn restrict_private_dir_permissions(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }

    #[cfg(not(unix))]
    let _: &Path = path;

    Ok(())
}

/// Repair a secret-bearing file mode on Unix.
///
/// # Errors
/// Returns an error if the mode cannot be changed.
#[cfg_attr(
    not(unix),
    expect(
        clippy::missing_const_for_fn,
        reason = "shared API changes permissions on Unix"
    )
)]
pub fn restrict_private_file_permissions(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }

    #[cfg(not(unix))]
    let _: &Path = path;

    Ok(())
}

/// Write a secret-bearing file and repair its mode on Unix.
///
/// # Errors
/// Returns an error if the parent directory cannot be created, the file cannot
/// be written, or its mode cannot be set.
pub fn write_private_file(path: &Path, contents: impl AsRef<[u8]>) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents.as_ref())?;
        file.sync_all()?;
    }

    #[cfg(not(unix))]
    std::fs::write(path, contents)?;

    restrict_private_file_permissions(path)?;
    Ok(())
}

/// Legacy directory name and its current destination resolver.
type RuntimeDirMigration = (&'static str, fn() -> PathBuf);

/// Legacy runtime directories migrated into the grouped layout.
const RUNTIME_LAYOUT_MIGRATIONS: &[RuntimeDirMigration] = &[
    ("full-backups", default_full_backups_dir),
    ("board-backups", default_board_backups_dir),
    ("tmp-board-downloads", runtime_temp_board_downloads_dir),
    ("arti_state", runtime_tor_state_dir),
    ("arti_cache", runtime_tor_cache_dir),
    ("tls", runtime_tls_dir),
    ("favicon", runtime_favicon_dir),
    ("banner", runtime_banner_dir),
];

/// Recursively migrate one legacy runtime path when it exists.
fn migrate_dir_if_present(old_path: &Path, new_path: &Path) -> anyhow::Result<()> {
    if !old_path.exists() {
        return Ok(());
    }
    if new_path.exists() {
        if !old_path.is_dir() || !new_path.is_dir() {
            anyhow::bail!(
                "cannot migrate {} to {} because one path is not a directory",
                old_path.display(),
                new_path.display()
            );
        }
        for entry in std::fs::read_dir(old_path)? {
            let entry = entry?;
            let source = entry.path();
            let destination = new_path.join(entry.file_name());
            migrate_dir_if_present(&source, &destination)?;
        }
        std::fs::remove_dir(old_path)?;
        return Ok(());
    }
    if let Some(parent) = new_path.parent() {
        ensure_private_dir(parent)?;
    }
    std::fs::rename(old_path, new_path)?;
    Ok(())
}

/// Move legacy top-level runtime folders into the newer grouped layout.
///
/// # Errors
/// Returns an error if a filesystem move fails, if a directory cannot be
/// created or removed, or if an old and new path conflict by type.
pub fn migrate_runtime_layout_if_needed() -> anyhow::Result<()> {
    let data_dir = data_dir();
    ensure_private_dir(&data_dir)?;
    for dir in [
        runtime_dir(),
        runtime_tmp_dir(),
        runtime_temp_board_downloads_dir(),
        runtime_favicon_dir(),
        runtime_banner_dir(),
        default_backups_dir(),
        default_full_backups_dir(),
        default_board_backups_dir(),
    ] {
        ensure_private_dir(&dir)?;
    }

    for &(legacy_name, destination) in RUNTIME_LAYOUT_MIGRATIONS {
        migrate_dir_if_present(&data_dir.join(legacy_name), &destination())?;
    }

    Ok(())
}
