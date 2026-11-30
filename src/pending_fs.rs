use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use tracing::warn;

/// Journal operation kind for publishing staged uploads.
pub const UPLOAD_FINALIZE_KIND: &str = "upload_finalize";
/// Journal operation kind for deleting files and now-empty directories.
pub const DELETE_FILES_KIND: &str = "delete_files";
/// Journal operation kind for deleting banner asset variants.
pub const DELETE_BANNER_ASSETS_KIND: &str = "delete_banner_assets";
/// Journal operation kind for swapping a staged full restore into place.
pub const FULL_RESTORE_SWAP_KIND: &str = "full_restore_swap";
/// Journal operation kind for swapping a staged board restore into place.
pub const BOARD_RESTORE_SWAP_KIND: &str = "board_restore_swap";

#[derive(Clone, Debug)]
/// New durable filesystem-operation record to insert in a transaction.
pub struct PendingFsOpInsert {
    /// Unique operation identifier.
    pub id: String,
    /// Stable operation-kind discriminator.
    pub kind: &'static str,
    /// Serialized kind-specific payload.
    pub payload_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Files and metadata needed to publish one staged upload.
pub struct UploadFinalizePayload {
    /// Absolute path of the transaction's staging directory.
    pub stage_dir: String,
    /// Safe upload-root-relative required files to publish.
    ///
    /// Legacy payloads may also contain their thumbnail here. Replay
    /// classifies that one path conservatively from `primary_thumb_path`.
    pub relative_paths: Vec<String>,
    #[serde(default)]
    /// Safe upload-root-relative optional derived files to publish.
    pub optional_paths: Vec<String>,
    #[serde(default)]
    /// SHA-256 digests of staged artifacts keyed by their relative path.
    pub artifact_sha256: std::collections::BTreeMap<String, String>,
    /// Optional digest of the primary uploaded file.
    pub primary_hash: Option<String>,
    /// Optional persisted path of the primary file.
    pub primary_file_path: Option<String>,
    /// Optional persisted path of its thumbnail.
    pub primary_thumb_path: Option<String>,
    /// Optional detected MIME type of the primary file.
    pub primary_mime_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Files and directories to remove after a database mutation commits.
pub struct DeleteFilesPayload {
    /// Validated file paths to remove.
    pub paths: Vec<String>,
    #[serde(default)]
    /// Directories to remove when they are empty.
    pub dirs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Banner assets to remove after their records are deleted.
pub struct DeleteBannerAssetsPayload {
    /// Stored banner identities whose file variants should be removed.
    pub assets: Vec<BannerAssetCleanupPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Storage identity needed to remove one banner asset.
pub struct BannerAssetCleanupPayload {
    /// Banner storage scope.
    pub scope: crate::models::BannerScope,
    /// Board short name for a board-scoped banner.
    pub board_short: Option<String>,
    /// Canonical banner storage key.
    pub storage_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Paths involved in atomically publishing a full restore.
pub struct FullRestoreSwapPayload {
    /// Prepared upload root staged for publication.
    pub staged: String,
    /// Current live upload-root path.
    pub live: String,
    /// Temporary path that receives the previous live upload root.
    pub previous: String,
    #[serde(default)]
    /// Additional runtime directories swapped with the upload root.
    pub additional_swaps: Vec<RestorePathSwapPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// One staged/live/previous path triplet in a restore.
pub struct RestorePathSwapPayload {
    /// Prepared path staged for publication.
    pub staged: String,
    /// Current live path.
    pub live: String,
    /// Temporary path that receives the previous live value.
    pub previous: String,
    #[serde(default)]
    /// Whether the published path must receive private permissions.
    pub restrict_private_permissions: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Paths involved in atomically publishing a board restore.
pub struct BoardRestoreSwapPayload {
    /// Prepared board directory staged for publication.
    pub staged: String,
    /// Current live board directory.
    pub live: String,
    /// Temporary path that receives the previous live directory.
    pub previous: String,
}

/// Create the parent directory of `path` when it has one.
fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Create parent directory {}", parent.display()))?;
    }
    Ok(())
}

/// Validate and normalize an untrusted relative path.
fn safe_relative_path(relative_path: &str, context: &str) -> Result<PathBuf> {
    let rel = Path::new(relative_path);
    if relative_path.trim().is_empty() || rel.is_absolute() {
        anyhow::bail!("{context} path {relative_path:?} must be relative");
    }

    let mut normalized = PathBuf::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                anyhow::bail!("{context} path {relative_path:?} contains unsafe components");
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        anyhow::bail!("{context} path {relative_path:?} is empty");
    }
    Ok(normalized)
}

/// Validate the shape of a managed board upload path.
fn validate_managed_upload_path(relative_path: &str, thumbnail: bool) -> Result<PathBuf> {
    let rel = safe_relative_path(relative_path, "Upload finalize")
        .context("Upload finalize artifact path contains unsafe components")?;
    let components = rel
        .iter()
        .map(|component| component.to_str())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| anyhow::anyhow!("Upload finalize path contains non-UTF-8 components"))?;
    let valid_board = components.first().is_some_and(|board| {
        !board.is_empty()
            && board.len() <= 8
            && board.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    let valid_shape = if thumbnail {
        components.len() == 3 && components.get(1) == Some(&"thumbs")
    } else {
        components.len() == 2 && components.get(1) != Some(&".pending")
    };
    if !valid_board || !valid_shape {
        let category = if thumbnail { "thumbnail" } else { "original" };
        anyhow::bail!("Upload finalize {category} path is outside its managed board category");
    }
    Ok(rel)
}

/// Return whether two managed upload paths belong to the same board.
fn upload_paths_share_board(left: &str, right: &str) -> bool {
    Path::new(left).components().next() == Path::new(right).components().next()
}

/// Validate that every path in an upload-finalization payload stays in its allowed root.
pub(crate) fn validate_upload_finalize_payload(
    upload_dir: &Path,
    payload: &UploadFinalizePayload,
) -> Result<()> {
    let upload_root =
        validated_restore_path(upload_dir).context("Upload finalize managed root is invalid")?;
    let pending_root = upload_root.join(".pending");
    let stage_dir = validated_restore_path(Path::new(&payload.stage_dir))
        .context("Upload finalize stage path is invalid")?;
    if stage_dir == pending_root || !stage_dir.starts_with(&pending_root) {
        anyhow::bail!("Upload finalize stage is outside the managed pending root");
    }

    let mut seen = std::collections::HashSet::new();
    for relative_path in &payload.relative_paths {
        let legacy_thumbnail = payload.optional_paths.is_empty()
            && payload.primary_thumb_path.as_deref() == Some(relative_path.as_str());
        let rel = validate_managed_upload_path(relative_path, legacy_thumbnail)?;
        if !seen.insert(relative_path) {
            anyhow::bail!("Upload finalize contains a duplicate artifact path");
        }
        let target = upload_root.join(&rel);
        if !target.starts_with(&upload_root) {
            anyhow::bail!("Upload finalize target escapes its managed root");
        }
    }

    for relative_path in &payload.optional_paths {
        let rel = validate_managed_upload_path(relative_path, true)?;
        if !seen.insert(relative_path) {
            anyhow::bail!("Upload finalize contains a duplicate artifact path");
        }
        let target = upload_root.join(&rel);
        if !target.starts_with(&upload_root) {
            anyhow::bail!("Upload finalize optional target escapes its managed root");
        }
    }

    if let Some(file_path) = payload.primary_file_path.as_deref() {
        validate_managed_upload_path(file_path, false).map(|_validated_path| ())?;
    }
    if let Some(thumb_path) = payload.primary_thumb_path.as_deref() {
        validate_managed_upload_path(thumb_path, true).map(|_validated_path| ())?;
        let file_path = payload.primary_file_path.as_deref().ok_or_else(|| {
            anyhow::anyhow!("Upload finalize thumbnail metadata has no primary file")
        })?;
        if file_path == thumb_path || !upload_paths_share_board(file_path, thumb_path) {
            anyhow::bail!("Upload finalize thumbnail metadata is not paired with its primary");
        }
        let is_known_artifact = payload.optional_paths.iter().any(|path| path == thumb_path)
            || payload.relative_paths.iter().any(|path| path == thumb_path);
        if !is_known_artifact {
            anyhow::bail!("Upload finalize thumbnail metadata is not an artifact");
        }
    }

    if payload.optional_paths.len() > 1
        || payload.optional_paths.first().map(String::as_str)
            != payload
                .primary_thumb_path
                .as_deref()
                .filter(|_| !payload.optional_paths.is_empty())
    {
        anyhow::bail!("Upload finalize optional artifact metadata is inconsistent");
    }
    if let Some(file_path) = payload.primary_file_path.as_deref() {
        if !payload.relative_paths.iter().any(|path| path == file_path) {
            anyhow::bail!("Upload finalize primary is not a required artifact");
        }
    }
    let primary_metadata_count = [
        payload.primary_hash.is_some(),
        payload.primary_file_path.is_some(),
        payload.primary_mime_type.is_some(),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    if primary_metadata_count != 0 && primary_metadata_count != 3 {
        anyhow::bail!("Upload finalize primary hash metadata is incomplete");
    }

    for path in payload.artifact_sha256.keys() {
        if !seen.contains(path) {
            anyhow::bail!("Upload finalize digest names an unknown artifact");
        }
    }
    if !payload.artifact_sha256.is_empty() {
        if payload.artifact_sha256.len() != seen.len() {
            anyhow::bail!("Upload finalize artifact digest set is incomplete");
        }
        if payload.artifact_sha256.values().any(|digest| {
            digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            anyhow::bail!("Upload finalize artifact digest is invalid");
        }
    }

    Ok(())
}

/// Compute the digest of one regular upload artifact.
pub(crate) fn upload_artifact_sha256(path: &Path, category: &str) -> Result<String> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;

    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("Inspect staged {category} artifact"))?;
    if !metadata.file_type().is_file() {
        anyhow::bail!("Staged {category} artifact is not a regular file");
    }
    let mut file =
        std::fs::File::open(path).with_context(|| format!("Open staged {category} artifact"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 8 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("Read staged {category} artifact"))?;
        if read == 0 {
            break;
        }
        let bytes = buffer
            .get(..read)
            .ok_or_else(|| anyhow::anyhow!("Artifact read exceeded its hash buffer"))?;
        hasher.update(bytes);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Resolve and hash a staged artifact without following symlink components.
pub(crate) fn staged_upload_artifact_sha256(
    stage_dir: &Path,
    relative_path: &str,
    category: &str,
) -> Result<String> {
    let path = crate::utils::fs_security::existing_regular_file_child(stage_dir, relative_path)
        .with_context(|| format!("Validate staged {category} artifact"))?;
    upload_artifact_sha256(&path, category)
}

/// Verify that an existing artifact is a regular file and matches its digest.
fn artifact_is_installed(
    upload_dir: &Path,
    path: &Path,
    digest: Option<&str>,
    category: &str,
) -> Result<bool> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("Inspect {category} target")),
    };
    if !metadata.file_type().is_file() {
        anyhow::bail!("Upload finalize {category} target is not a regular file");
    }
    crate::utils::fs_security::canonical_parent_for_new_child(upload_dir, path)
        .with_context(|| format!("Validate {category} target parent"))
        .map(|_validated_path| ())?;
    crate::utils::fs_security::assert_regular_file_no_symlink(path)
        .with_context(|| format!("Validate {category} target"))?;
    digest.map_or(Ok(true), |expected| {
        Ok(upload_artifact_sha256(path, category)? == expected)
    })
}

/// Move one validated required staged file into the live upload tree.
fn move_required_stage_file(
    stage_dir: &Path,
    upload_dir: &Path,
    relative_path: &str,
    digest: Option<&str>,
) -> Result<()> {
    let source = stage_dir.join(relative_path);
    let target = upload_dir.join(relative_path);
    let source_metadata = match std::fs::symlink_metadata(&source) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("Inspect staged required upload artifact"),
    };
    if source_metadata.is_none() {
        if artifact_is_installed(upload_dir, &target, digest, "required")? {
            return Ok(());
        }
        anyhow::bail!("Required staged upload artifact and its valid target are missing");
    }
    if !source_metadata.is_some_and(|metadata| metadata.file_type().is_file()) {
        anyhow::bail!("Staged required upload artifact is not a regular file");
    }
    if let Some(expected) = digest {
        if staged_upload_artifact_sha256(stage_dir, relative_path, "required")? != expected {
            anyhow::bail!("Staged required upload artifact digest changed");
        }
    } else {
        crate::utils::fs_security::existing_regular_file_child(stage_dir, relative_path)
            .context("Validate legacy staged required upload artifact")
            .map(|_validated_path| ())?;
    }

    ensure_parent_dir(&target)?;
    crate::utils::fs_security::canonical_parent_for_new_child(upload_dir, &target)
        .context("Validate required upload target parent")
        .map(|_validated_path| ())?;
    if artifact_is_installed(upload_dir, &target, digest, "required")? {
        std::fs::remove_file(&source)
            .with_context(|| "Remove already-finalized staged required upload artifact")?;
        return Ok(());
    }
    if std::fs::symlink_metadata(&target).is_ok() {
        anyhow::bail!("Required upload target conflicts with an existing artifact");
    }

    std::fs::rename(&source, &target).context("Move staged required upload artifact into place")
}

/// Move an optional derived artifact, returning `false` if both source and
/// target disappeared after the database commit.
fn move_optional_stage_file(
    stage_dir: &Path,
    upload_dir: &Path,
    relative_path: &str,
    digest: Option<&str>,
) -> Result<bool> {
    let source = stage_dir.join(relative_path);
    let target = upload_dir.join(relative_path);
    let source_metadata = match std::fs::symlink_metadata(&source) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("Inspect staged optional upload artifact"),
    };
    if source_metadata.is_none() {
        return artifact_is_installed(upload_dir, &target, digest, "optional");
    }
    if !source_metadata.is_some_and(|metadata| metadata.file_type().is_file()) {
        anyhow::bail!("Staged optional upload artifact is not a regular file");
    }
    if let Some(expected) = digest {
        if staged_upload_artifact_sha256(stage_dir, relative_path, "optional")? != expected {
            anyhow::bail!("Staged optional upload artifact digest changed");
        }
    } else {
        crate::utils::fs_security::existing_regular_file_child(stage_dir, relative_path)
            .context("Validate legacy staged optional upload artifact")
            .map(|_validated_path| ())?;
    }

    ensure_parent_dir(&target)?;
    crate::utils::fs_security::canonical_parent_for_new_child(upload_dir, &target)
        .context("Validate optional upload target parent")
        .map(|_validated_path| ())?;
    if artifact_is_installed(upload_dir, &target, digest, "optional")? {
        std::fs::remove_file(&source)
            .context("Remove already-finalized staged optional upload artifact")?;
        return Ok(true);
    }
    if std::fs::symlink_metadata(&target).is_ok() {
        anyhow::bail!("Optional upload target conflicts with an existing artifact");
    }
    std::fs::rename(&source, &target).context("Move staged optional upload artifact into place")?;
    Ok(true)
}

/// Remove a file, symlink, or directory tree when it exists.
fn cleanup_path_if_exists(path: &Path) -> Result<()> {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };

    if metadata.is_dir() {
        match std::fs::remove_dir_all(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Remove directory {}", path.display()));
            }
        }
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Remove file {}", path.display()));
            }
        }
    }

    Ok(())
}

/// Remove the empty staging parent of `path` without removing the live root.
fn cleanup_empty_parent_dir(path: &Path, live: &Path) {
    if let Some(parent) = path.parent() {
        if parent != live
            && parent.exists()
            && parent
                .read_dir()
                .is_ok_and(|mut entries| entries.next().is_none())
        {
            drop(std::fs::remove_dir(parent));
        }
    }
}

/// Resolve `path` against the current directory and reject parent traversal.
fn absolute_path_without_parent_traversal(path: &Path) -> Result<PathBuf> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("Resolve current directory for restore path validation failed")?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                anyhow::bail!(
                    "Restore swap path {} contains parent traversal",
                    path.display()
                );
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.as_os_str().is_empty() {
        anyhow::bail!("Restore swap path is empty");
    }
    Ok(normalized)
}

/// Reject `path` when it currently names a symbolic link.
fn reject_existing_symlink(path: &Path) -> Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            anyhow::bail!("Restore swap path {} cannot be a symlink", path.display());
        }
    }
    Ok(())
}

/// Normalize a restore path whose parent must already exist.
fn validated_restore_path(path: &Path) -> Result<PathBuf> {
    let path = absolute_path_without_parent_traversal(path)?;
    reject_existing_symlink(&path)?;
    if path.exists() {
        return path
            .canonicalize()
            .with_context(|| format!("Canonicalize restore swap path {}", path.display()));
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Restore swap path {} has no parent", path.display()))?;
    reject_existing_symlink(parent)?;
    let parent = parent.canonicalize().with_context(|| {
        format!(
            "Canonicalize restore swap parent directory {}",
            parent.display()
        )
    })?;
    let file_name = path.file_name().ok_or_else(|| {
        anyhow::anyhow!(
            "Restore swap path {} has no final component",
            path.display()
        )
    })?;
    Ok(parent.join(file_name))
}

/// Normalize a restore path while allowing one or more missing parent directories.
fn validated_restore_path_allow_missing_parent(path: &Path) -> Result<PathBuf> {
    let path = absolute_path_without_parent_traversal(path)?;
    reject_existing_symlink(&path)?;
    if path.exists() {
        return path
            .canonicalize()
            .with_context(|| format!("Canonicalize restore swap path {}", path.display()));
    }
    let Some(parent) = path.parent() else {
        anyhow::bail!("Restore swap path {} has no parent", path.display());
    };
    reject_existing_symlink(parent)?;
    if parent.exists() {
        let parent = parent.canonicalize().with_context(|| {
            format!(
                "Canonicalize restore swap parent directory {}",
                parent.display()
            )
        })?;
        let file_name = path.file_name().ok_or_else(|| {
            anyhow::anyhow!(
                "Restore swap path {} has no final component",
                path.display()
            )
        })?;
        return Ok(parent.join(file_name));
    }
    let mut missing_components = Vec::new();
    let mut existing_ancestor = path.as_path();
    while !existing_ancestor.exists() {
        let Some(file_name) = existing_ancestor.file_name() else {
            anyhow::bail!(
                "Restore swap path {} has no existing ancestor",
                path.display()
            );
        };
        missing_components.push(file_name.to_os_string());
        existing_ancestor = existing_ancestor.parent().ok_or_else(|| {
            anyhow::anyhow!(
                "Restore swap path {} has no existing ancestor",
                path.display()
            )
        })?;
    }
    reject_existing_symlink(existing_ancestor)?;
    let mut normalized = existing_ancestor.canonicalize().with_context(|| {
        format!(
            "Canonicalize restore swap ancestor directory {}",
            existing_ancestor.display()
        )
    })?;
    for component in missing_components.iter().rev() {
        normalized.push(component);
    }
    Ok(normalized)
}

/// Build the required generated-name prefix for a restore staging or backup path.
fn expected_restore_path_name(live: &Path, label: &str) -> Result<String> {
    let live_name = live
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Restore live path {} has no file name", live.display()))?;
    Ok(format!(".{live_name}.{label}."))
}

/// Validate a generated restore path name and its random suffix.
fn validate_restore_generated_name(path: &Path, live: &Path, label: &str) -> Result<()> {
    let expected_prefix = expected_restore_path_name(live, label)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Restore swap path {} has no UTF-8 file name",
                path.display()
            )
        })?;
    let Some(suffix) = file_name.strip_prefix(&expected_prefix) else {
        anyhow::bail!(
            "Restore swap path {} does not match expected {label} name for {}",
            path.display(),
            live.display()
        );
    };
    if suffix.len() != 32 || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        anyhow::bail!(
            "Restore swap path {} has an invalid generated suffix",
            path.display()
        );
    }
    Ok(())
}

/// Validate one restore swap against its only permitted live target.
fn validate_restore_swap_paths(
    swap: &RestorePathSwapPayload,
    allowed_live: &Path,
    require_private_permissions: bool,
) -> Result<()> {
    if require_private_permissions && !swap.restrict_private_permissions {
        anyhow::bail!("Restore swap for private runtime material must restrict permissions");
    }

    let allowed_live = validated_restore_path(allowed_live)?;
    let live = validated_restore_path(Path::new(&swap.live))?;
    if live != allowed_live {
        anyhow::bail!(
            "Restore swap live path {} is not an allowed restore target",
            live.display()
        );
    }

    let live_parent = live
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Restore live path {} has no parent", live.display()))?;
    let staged = validated_restore_path(Path::new(&swap.staged))?;
    let previous = validated_restore_path(Path::new(&swap.previous))?;
    if staged.parent() != Some(live_parent) {
        anyhow::bail!(
            "Restore swap staged path {} is outside the expected restore staging area",
            staged.display()
        );
    }
    if previous.parent() != Some(live_parent) {
        anyhow::bail!(
            "Restore swap previous path {} is outside the expected restore backup area",
            previous.display()
        );
    }
    validate_restore_generated_name(&staged, &live, "restore-stage")?;
    validate_restore_generated_name(&previous, &live, "restore-old")?;
    Ok(())
}

/// Validate every primary and additional path in a full-restore payload.
fn validate_full_restore_payload_paths(
    payload: &FullRestoreSwapPayload,
    upload_dir: &Path,
    tor_hidden_service_keys_dir: Option<&Path>,
) -> Result<()> {
    let primary_swap = RestorePathSwapPayload {
        staged: payload.staged.clone(),
        live: payload.live.clone(),
        previous: payload.previous.clone(),
        restrict_private_permissions: false,
    };
    validate_restore_swap_paths(&primary_swap, upload_dir, false)?;

    let global_favicon_dir = crate::favicon::global_backup_source_dir();
    let global_banner_dir = crate::banner::backup_source_dir();
    for swap in &payload.additional_swaps {
        let live = validated_restore_path(Path::new(&swap.live))?;
        let favicon_live = validated_restore_path(&global_favicon_dir)?;
        let banner_live = validated_restore_path(&global_banner_dir)?;
        if live == favicon_live {
            validate_restore_swap_paths(swap, &global_favicon_dir, false)?;
        } else if live == banner_live {
            validate_restore_swap_paths(swap, &global_banner_dir, false)?;
        } else {
            let Some(tor_hidden_service_keys_dir) = tor_hidden_service_keys_dir else {
                anyhow::bail!("Full restore payload contains an unsupported additional swap");
            };
            validate_restore_swap_paths(swap, tor_hidden_service_keys_dir, true)?;
        }
    }
    Ok(())
}

/// Validate a board-directory deletion and return its path below the upload root.
fn validate_delete_dir_relative_path(upload_dir: &Path, relative_path: &str) -> Result<PathBuf> {
    let rel = safe_relative_path(relative_path, "Delete directory")?;
    if rel.components().count() != 1 {
        anyhow::bail!("Delete directory path {relative_path:?} must name one board directory");
    }
    let board_short = rel
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Delete directory path is not valid UTF-8"))?;
    if board_short.is_empty()
        || board_short.len() > 8
        || !board_short.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        anyhow::bail!("Delete directory board name {board_short:?} is invalid");
    }
    let upload_root = validated_restore_path(upload_dir)?;
    let target = upload_root.join(&rel);
    if target.parent() != Some(upload_root.as_path()) {
        anyhow::bail!(
            "Delete directory target {} escapes {}",
            target.display(),
            upload_root.display()
        );
    }
    Ok(target)
}

/// Validate an optional board short name used to derive banner paths.
fn validate_banner_board_short(board_short: Option<&str>) -> Result<Option<&str>> {
    let Some(board_short) = board_short else {
        return Ok(None);
    };
    if board_short.is_empty()
        || board_short.len() > 8
        || !board_short.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        anyhow::bail!("Banner board path {board_short:?} is invalid");
    }
    Ok(Some(board_short))
}

/// Ensure a derived banner cleanup path remains inside the scope's storage root.
fn validate_banner_cleanup_path(path: &Path, scope: crate::models::BannerScope) -> Result<()> {
    let path = absolute_path_without_parent_traversal(path)?;
    reject_existing_symlink(&path)?;
    let path = if path.exists() {
        path.canonicalize()
            .with_context(|| format!("Canonicalize banner cleanup path {}", path.display()))?
    } else {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Banner cleanup path has no parent"))?;
        reject_existing_symlink(parent)?;
        let parent = parent.canonicalize().with_context(|| {
            format!(
                "Canonicalize banner cleanup parent directory {}",
                parent.display()
            )
        })?;
        parent.join(path.file_name().ok_or_else(|| {
            anyhow::anyhow!("Banner cleanup path {} has no file name", path.display())
        })?)
    };

    let allowed_root = match scope {
        crate::models::BannerScope::Global => crate::banner::global_banner_dir(),
        crate::models::BannerScope::Home => crate::banner::home_banner_dir(),
        crate::models::BannerScope::Board => PathBuf::from(&crate::config::CONFIG.upload_dir),
    };
    let allowed_root = validated_restore_path(&allowed_root)?;
    if !path.starts_with(&allowed_root) {
        anyhow::bail!(
            "Banner cleanup path {} escapes {}",
            path.display(),
            allowed_root.display()
        );
    }
    Ok(())
}

/// Extract and validate the board short-name component of a live restore path.
fn validate_board_short_component(path: &Path) -> Result<String> {
    let short = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            anyhow::anyhow!("Board restore path {} has no board name", path.display())
        })?;
    if short.is_empty()
        || short.len() > 8
        || !short.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        anyhow::bail!("Board restore target name {short:?} is invalid");
    }
    Ok(short.to_owned())
}

/// Validate a generated board-restore name against its prefix and random suffix.
fn validate_generated_suffix(file_name: &str, expected_prefix: &str) -> Result<()> {
    let Some(suffix) = file_name.strip_prefix(expected_prefix) else {
        anyhow::bail!("Board restore swap path {file_name:?} does not match expected prefix");
    };
    if suffix.len() != 32 || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        anyhow::bail!("Board restore swap path {file_name:?} has an invalid generated suffix");
    }
    Ok(())
}

/// Validate that a board-restore payload remains within its generated staging area.
fn validate_board_restore_payload_paths(
    payload: &BoardRestoreSwapPayload,
    upload_dir: &Path,
) -> Result<()> {
    let upload_root = validated_restore_path(upload_dir)?;
    let upload_parent = upload_root
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Upload root {} has no parent", upload_root.display()))?;
    let live = validated_restore_path(Path::new(&payload.live))?;
    if live.parent() != Some(upload_root.as_path()) {
        anyhow::bail!(
            "Board restore live path {} is not an immediate child of {}",
            live.display(),
            upload_root.display()
        );
    }
    let board_short = validate_board_short_component(&live)?;

    let staged = validated_restore_path_allow_missing_parent(Path::new(&payload.staged))?;
    if staged.file_name().and_then(|name| name.to_str()) != Some(board_short.as_str()) {
        anyhow::bail!("Board restore staged path does not target /{board_short}/");
    }
    let staged_parent = staged.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "Board restore staged path {} has no parent",
            staged.display()
        )
    })?;
    if staged_parent.parent() != Some(upload_parent) {
        anyhow::bail!(
            "Board restore staged path {} is outside the expected upload staging area",
            staged.display()
        );
    }
    let staged_parent_name = staged_parent
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Board restore staged parent has no UTF-8 name"))?;
    let upload_name = upload_root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Upload root {} has no name", upload_root.display()))?;
    validate_generated_suffix(
        staged_parent_name,
        &format!(".{upload_name}.board-restore-stage."),
    )?;

    let previous = validated_restore_path(Path::new(&payload.previous))?;
    if previous.parent() != Some(upload_root.as_path()) {
        anyhow::bail!(
            "Board restore previous path {} is outside {}",
            previous.display(),
            upload_root.display()
        );
    }
    let previous_name = previous
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Board restore previous path has no UTF-8 name"))?;
    validate_generated_suffix(previous_name, &format!(".{board_short}.restore-old."))?;
    Ok(())
}

/// Finalize a delete-files pending op by removing the listed paths and, if the
/// cleanup succeeds, clearing the durable operation record.
///
/// # Errors
/// Returns an error if any file removal fails. Missing files are treated as
/// already-cleaned and do not fail the operation.
pub fn finalize_delete_files_payload(
    conn: &rusqlite::Connection,
    upload_dir: &str,
    pending_op_id: Option<&str>,
    paths: &[String],
) -> Result<()> {
    let payload_dirs = Vec::new();
    finalize_delete_files_and_dirs_payload(conn, upload_dir, pending_op_id, paths, &payload_dirs)
}

/// Finalize tracked file and board-directory cleanup.
///
/// # Errors
/// Returns an error if validation or removal fails. Missing paths are treated as
/// already-cleaned.
pub fn finalize_delete_files_and_dirs_payload(
    conn: &rusqlite::Connection,
    upload_dir: &str,
    pending_op_id: Option<&str>,
    paths: &[String],
    dirs: &[String],
) -> Result<()> {
    let mut cleanup_errors = Vec::new();

    for path in paths {
        if let Err(error) = crate::utils::files::delete_file_checked(upload_dir, path) {
            cleanup_errors.push(anyhow::anyhow!(error));
        }
    }

    for dir in dirs {
        match validate_delete_dir_relative_path(Path::new(upload_dir), dir) {
            Ok(path) => {
                if let Err(error) = cleanup_path_if_exists(&path) {
                    cleanup_errors.push(error);
                }
            }
            Err(error) => cleanup_errors.push(error),
        }
    }

    if cleanup_errors.is_empty() {
        if let Some(op_id) = pending_op_id {
            if let Err(error) = crate::db::delete_pending_fs_op(conn, op_id) {
                warn!(
                    op_id = %op_id,
                    error = %error,
                    "deleted files but could not clear pending delete op"
                );
            }
        }
        Ok(())
    } else {
        let detail = cleanup_errors
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("Delete cleanup incomplete: {detail}");
    }
}

/// Finalize banner asset cleanup after DB rows have been removed.
///
/// # Errors
/// Returns an error if any derived banner path is invalid or cannot be removed.
pub fn finalize_delete_banner_assets_payload(
    conn: &rusqlite::Connection,
    pending_op_id: Option<&str>,
    payload: &DeleteBannerAssetsPayload,
) -> Result<()> {
    let mut cleanup_errors = Vec::new();
    for asset in &payload.assets {
        let board_short = validate_banner_board_short(asset.board_short.as_deref())?;
        let draft = crate::models::BannerAsset {
            id: 0,
            scope: asset.scope,
            board_id: None,
            board_short: board_short.map(str::to_owned),
            storage_key: asset.storage_key.clone(),
            width: 0,
            height: 0,
            file_size: 0,
            enabled: false,
            sort_order: 0,
            target_type: crate::models::BannerTargetType::None,
            target_value: String::new(),
            show_on_index: false,
            show_on_catalog: false,
            created_at: 0,
        };
        let cleanup = (|| -> Result<()> {
            let webp_path = crate::banner::banner_storage_path(
                draft.scope,
                draft.board_short.as_deref(),
                &draft.storage_key,
            )?;
            validate_banner_cleanup_path(&webp_path, draft.scope)?;
            validate_banner_cleanup_path(&webp_path.with_extension("gif"), draft.scope)?;
            crate::banner::delete_banner_asset_file(&draft)
        })();
        if let Err(error) = cleanup {
            cleanup_errors.push(error);
        }
    }
    if cleanup_errors.is_empty() {
        if let Some(op_id) = pending_op_id {
            if let Err(error) = crate::db::delete_pending_fs_op(conn, op_id) {
                warn!(
                    op_id = %op_id,
                    error = %error,
                    "deleted banner assets but could not clear pending delete op"
                );
            }
        }
        Ok(())
    } else {
        let detail = cleanup_errors
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("Banner asset cleanup incomplete: {detail}");
    }
}

/// Complete or recover one staged/live/previous filesystem swap.
fn finalize_swap(staged: &Path, live: &Path, previous: &Path) -> Result<()> {
    let staged_exists = staged.exists();
    let live_exists = live.exists();
    let previous_exists = previous.exists();

    anyhow::ensure!(
        staged_exists || live_exists,
        "restore has neither a staged nor live path; preserving previous recovery data at {}",
        previous.display()
    );

    if staged_exists && live_exists {
        anyhow::ensure!(
            !previous_exists,
            "ambiguous restore paths; refusing to discard previous recovery data"
        );
        std::fs::rename(live, previous)
            .with_context(|| format!("Move live path {} aside", live.display()))?;
        #[cfg(unix)]
        sync_restore_parent(live)?;
        ensure_parent_dir(live)?;
        if let Err(error) = std::fs::rename(staged, live) {
            let move_error =
                anyhow::anyhow!("Move staged path {} into place: {error}", live.display());
            if previous.exists() && !live.exists() {
                ensure_parent_dir(live)?;
                std::fs::rename(previous, live).with_context(|| {
                    format!(
                        "{move_error}; rollback live path {} from {}",
                        live.display(),
                        previous.display()
                    )
                })?;
                #[cfg(unix)]
                sync_restore_parent(live)?;
            }
            return Err(move_error);
        }
    } else if staged_exists && !live_exists {
        ensure_parent_dir(live)?;
        std::fs::rename(staged, live)
            .with_context(|| format!("Move staged path {} into place", live.display()))?;
    }

    // Persist installation before deleting the displaced tree. Recovery may
    // repeat this branch after interruption without losing its only good copy.
    #[cfg(unix)]
    {
        sync_restore_parent(live)?;
        if staged_exists && staged.parent() != live.parent() {
            sync_restore_parent(staged)?;
        }
    }
    if previous.exists() {
        if let Err(error) = cleanup_path_if_exists(previous) {
            warn!(
                live = %live.display(),
                previous = %previous.display(),
                error = %error,
                "Restore swap completed but could not remove previous path"
            );
        }
    }

    cleanup_empty_parent_dir(staged, live);
    Ok(())
}

/// Persist restore renames and deletions on filesystems with directory fsync.
#[cfg(unix)]
fn sync_restore_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Apply private permissions recursively to a file or directory tree.
#[cfg(unix)]
fn restrict_private_path_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let metadata = std::fs::metadata(path)
        .with_context(|| format!("Inspect private path {}", path.display()))?;
    let mode = if metadata.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("Set private permissions on {}", path.display()))?;

    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)
            .with_context(|| format!("Read private path {}", path.display()))?
        {
            let entry = entry
                .with_context(|| format!("Read private path entry under {}", path.display()))?;
            restrict_private_path_permissions(&entry.path())?;
        }
    }

    Ok(())
}

/// Finalize a staged upload by moving its files into the live upload tree and
/// refreshing deduplication metadata.
///
/// # Errors
/// Returns an error if any staged file cannot be finalized or the dedup row
/// cannot be written.
pub fn finalize_upload_payload(
    conn: &rusqlite::Connection,
    upload_dir: &str,
    payload: &UploadFinalizePayload,
) -> Result<()> {
    finalize_upload_payload_for_op(conn, upload_dir, None, payload)
}

/// Commit upload hash metadata, optional-thumbnail repair, and intent removal.
fn commit_upload_finalize_metadata(
    conn: &rusqlite::Connection,
    pending_op_id: Option<&str>,
    payload: &UploadFinalizePayload,
    missing_optional: Option<&str>,
) -> Result<Vec<i64>> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .context("Begin upload finalization metadata transaction")?;
    let result = (|| -> Result<Vec<i64>> {
        let mut repaired_post_ids = Vec::new();
        if let Some(thumb_path) = missing_optional {
            let mut statement = conn
                .prepare("SELECT id FROM posts WHERE thumb_path = ?1 ORDER BY id")
                .context("Prepare stale thumbnail post lookup")?;
            repaired_post_ids = statement
                .query_map([thumb_path], |row| row.get(0))
                .context("Query stale thumbnail posts")?
                .collect::<rusqlite::Result<Vec<_>>>()
                .context("Read stale thumbnail post identifiers")?;
            drop(statement);
            conn.execute(
                "UPDATE posts SET thumb_path = NULL WHERE thumb_path = ?1",
                [thumb_path],
            )
            .context("Clear stale post thumbnail paths")
            .map(|_affected_rows| ())?;
            conn.execute(
                "UPDATE file_hashes SET thumb_path = '' WHERE thumb_path = ?1",
                [thumb_path],
            )
            .context("Clear stale deduplication thumbnail paths")
            .map(|_affected_rows| ())?;
        }

        if let (Some(hash), Some(file_path), Some(mime_type)) = (
            payload.primary_hash.as_deref(),
            payload.primary_file_path.as_deref(),
            payload.primary_mime_type.as_deref(),
        ) {
            let thumb_path = if missing_optional.is_some() {
                ""
            } else {
                payload.primary_thumb_path.as_deref().unwrap_or("")
            };
            crate::db::record_file_hash(conn, hash, file_path, thumb_path, mime_type)?;
        }
        if let Some(op_id) = pending_op_id {
            crate::db::delete_pending_fs_op(conn, op_id)?;
        }
        Ok(repaired_post_ids)
    })();
    match result {
        Ok(post_ids) => {
            crate::db::commit_transaction(conn, "Commit upload finalization metadata transaction")?;
            Ok(post_ids)
        }
        Err(error) => {
            drop(conn.execute_batch("ROLLBACK"));
            Err(error)
        }
    }
}

/// Finalize an upload and atomically complete its durable operation.
pub(crate) fn finalize_upload_payload_for_op(
    conn: &rusqlite::Connection,
    upload_dir: &str,
    pending_op_id: Option<&str>,
    payload: &UploadFinalizePayload,
) -> Result<()> {
    finalize_upload_payload_with(upload_dir, pending_op_id, payload, |missing_optional| {
        commit_upload_finalize_metadata(conn, pending_op_id, payload, missing_optional)
    })
}

/// Promote staged files while borrowing from the pool only for metadata commit.
/// The durable intent remains replayable until successful promotion and commit.
///
/// # Errors
/// Returns an error if validation, promotion, checkout or metadata commit fails.
pub fn finalize_upload_payload_with_pool(
    pool: &crate::db::DbPool,
    upload_dir: &str,
    pending_op_id: Option<&str>,
    payload: &UploadFinalizePayload,
) -> Result<()> {
    finalize_upload_payload_with(upload_dir, pending_op_id, payload, |missing_optional| {
        let conn = pool.get()?;
        commit_upload_finalize_metadata(&conn, pending_op_id, payload, missing_optional)
    })
}

/// Share promotion/recovery semantics while allowing scoped database ownership.
fn finalize_upload_payload_with(
    upload_dir: &str,
    pending_op_id: Option<&str>,
    payload: &UploadFinalizePayload,
    commit: impl FnOnce(Option<&str>) -> Result<Vec<i64>>,
) -> Result<()> {
    let upload_root = Path::new(upload_dir);
    let stage_dir = Path::new(&payload.stage_dir);
    validate_upload_finalize_payload(upload_root, payload)?;

    for relative_path in &payload.relative_paths {
        let legacy_optional_thumbnail = payload.optional_paths.is_empty()
            && payload.primary_thumb_path.as_deref() == Some(relative_path.as_str());
        if !legacy_optional_thumbnail {
            move_required_stage_file(
                stage_dir,
                upload_root,
                relative_path,
                payload
                    .artifact_sha256
                    .get(relative_path)
                    .map(String::as_str),
            )?;
        }
    }

    let optional_paths = if payload.optional_paths.is_empty() {
        payload
            .primary_thumb_path
            .as_ref()
            .filter(|thumb_path| payload.relative_paths.contains(thumb_path))
            .into_iter()
            .collect::<Vec<_>>()
    } else {
        payload.optional_paths.iter().collect::<Vec<_>>()
    };
    let mut missing_optional = None;
    for relative_path in optional_paths {
        let installed = move_optional_stage_file(
            stage_dir,
            upload_root,
            relative_path,
            payload
                .artifact_sha256
                .get(relative_path)
                .map(String::as_str),
        )?;
        if !installed {
            missing_optional = Some(relative_path.as_str());
        }
    }

    let repaired_post_ids = commit(missing_optional)?;

    if missing_optional.is_some() {
        tracing::warn!(
            target: "pending_fs",
            op_id = pending_op_id.unwrap_or("direct-finalize"),
            kind = UPLOAD_FINALIZE_KIND,
            post_ids = ?repaired_post_ids,
            source_category = "optional_thumbnail",
            destination_category = "managed_board_thumbnail",
            outcome = "repaired",
            "cleared database references for a lost optional upload thumbnail"
        );
    }
    cleanup_path_if_exists(stage_dir)?;
    Ok(())
}

/// Finalize a full-site restore upload-directory swap.
///
/// # Errors
/// Returns an error if the staged or backup directories cannot be moved or
/// cleaned up.
pub fn finalize_full_restore_payload(
    payload: &FullRestoreSwapPayload,
    upload_dir: &Path,
    tor_hidden_service_keys_dir: Option<&Path>,
) -> Result<()> {
    validate_full_restore_payload_paths(payload, upload_dir, tor_hidden_service_keys_dir)?;
    let primary_swap = RestorePathSwapPayload {
        staged: payload.staged.clone(),
        live: payload.live.clone(),
        previous: payload.previous.clone(),
        restrict_private_permissions: false,
    };
    for swap in std::iter::once(&primary_swap).chain(payload.additional_swaps.iter()) {
        finalize_swap(
            Path::new(&swap.staged),
            Path::new(&swap.live),
            Path::new(&swap.previous),
        )?;
        #[cfg(unix)]
        if swap.restrict_private_permissions {
            restrict_private_path_permissions(Path::new(&swap.live))?;
        }
    }
    Ok(())
}

/// Finalize a board-level restore directory swap.
///
/// # Errors
/// Returns an error if the staged or backup directories cannot be moved or
/// cleaned up.
pub fn finalize_board_restore_payload(
    payload: &BoardRestoreSwapPayload,
    upload_dir: &Path,
) -> Result<()> {
    validate_board_restore_payload_paths(payload, upload_dir)?;
    finalize_swap(
        Path::new(&payload.staged),
        Path::new(&payload.live),
        Path::new(&payload.previous),
    )
}

/// Return whether a file name matches a temporary-file pattern owned by `RustChan`.
fn is_known_temp_file_name(file_name: &str) -> bool {
    file_name.starts_with(".tmp_") || file_name.starts_with("chan_wav_")
}

/// Recursively remove known temporary upload files without following symlinks.
fn cleanup_known_upload_temp_paths(root: &Path) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(root).with_context(|| format!("Read {}", root.display()))? {
        let entry = entry.with_context(|| format!("Read entry under {}", root.display()))?;
        let path = entry.path();
        let metadata = entry
            .metadata()
            .with_context(|| format!("Inspect entry {}", path.display()))?;
        let symlink_metadata = entry
            .path()
            .symlink_metadata()
            .with_context(|| format!("Inspect entry link {}", path.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_known_temp_file_name(&name) {
            cleanup_path_if_exists(&path)?;
        } else if metadata.is_dir()
            && !symlink_metadata.file_type().is_symlink()
            && name != ".pending"
        {
            cleanup_known_upload_temp_paths(&path)?;
        }
    }
    Ok(())
}

/// Remove generated staging and backup directories adjacent to a live path.
fn cleanup_generated_sibling_dirs(live: &Path, labels: &[&str]) -> Result<()> {
    let live = validated_restore_path_allow_missing_parent(live)?;
    let Some(parent) = live.parent() else {
        return Ok(());
    };
    if !parent.exists() {
        return Ok(());
    }
    let Some(live_name) = live.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    for entry in std::fs::read_dir(parent).with_context(|| format!("Read {}", parent.display()))? {
        let entry = entry.with_context(|| format!("Read entry under {}", parent.display()))?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .with_context(|| format!("Inspect entry link {}", path.display()))?;
        if !metadata.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let matches_known_label = labels.iter().any(|label| {
            let prefix = format!(".{live_name}.{label}.");
            let Some(suffix) = name.strip_prefix(&prefix) else {
                return false;
            };
            suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if matches_known_label {
            cleanup_path_if_exists(&path)?;
        }
    }
    Ok(())
}

/// Load every banner file path still referenced by the database.
fn referenced_banner_paths(
    conn: &rusqlite::Connection,
) -> Result<std::collections::HashSet<PathBuf>> {
    let mut stmt = conn.prepare(
        "SELECT ba.scope_type, b.short_name, ba.storage_key
         FROM banner_assets ba
         LEFT JOIN boards b ON b.id = ba.board_id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut referenced = std::collections::HashSet::new();
    for row in rows {
        let (scope_raw, board_short, storage_key) = row?;
        let Some(scope) = crate::models::BannerScope::from_db_str(&scope_raw) else {
            continue;
        };
        let Ok(webp) =
            crate::banner::banner_storage_path(scope, board_short.as_deref(), &storage_key)
        else {
            warn!(
                scope = %scope_raw,
                storage_key = %storage_key,
                "Skipping invalid banner asset row during startup cleanup"
            );
            continue;
        };
        let _webp_inserted = referenced.insert(webp.clone());
        let _gif_inserted = referenced.insert(webp.with_extension("gif"));
    }
    Ok(referenced)
}

/// Remove canonical banner files in `dir` that are absent from `referenced`.
fn cleanup_orphan_banner_files_in_dir(
    dir: &Path,
    referenced: &std::collections::HashSet<PathBuf>,
) -> Result<()> {
    let Ok(dir_metadata) = std::fs::symlink_metadata(dir) else {
        return Ok(());
    };
    if !dir_metadata.is_dir() || dir_metadata.file_type().is_symlink() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).with_context(|| format!("Read {}", dir.display()))? {
        let entry = entry.with_context(|| format!("Read entry under {}", dir.display()))?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .with_context(|| format!("Inspect banner cleanup path {}", path.display()))?;
        if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
            continue;
        }
        let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        if !matches!(extension, "webp" | "gif") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if crate::banner::validate_banner_storage_key(stem).is_ok() && !referenced.contains(&path) {
            cleanup_path_if_exists(&path)?;
        }
    }
    Ok(())
}

/// Remove unreferenced banner files from global, home, and board storage roots.
fn cleanup_orphan_banner_files(pool: &crate::db::DbPool, upload_dir: &Path) -> Result<()> {
    let referenced = {
        let conn = pool
            .get()
            .context("Get DB connection for banner cleanup references failed")?;
        referenced_banner_paths(&conn)?
    };
    cleanup_orphan_banner_files_in_dir(&crate::banner::global_banner_dir(), &referenced)?;
    cleanup_orphan_banner_files_in_dir(&crate::banner::home_banner_dir(), &referenced)?;
    if upload_dir.exists() {
        for entry in std::fs::read_dir(upload_dir)
            .with_context(|| format!("Read {}", upload_dir.display()))?
        {
            let entry =
                entry.with_context(|| format!("Read entry under {}", upload_dir.display()))?;
            let board_dir = entry.path();
            let metadata = std::fs::symlink_metadata(&board_dir)
                .with_context(|| format!("Inspect upload entry link {}", board_dir.display()))?;
            if metadata.is_dir() {
                cleanup_orphan_banner_files_in_dir(&board_dir.join("_banner"), &referenced)?;
            }
        }
    }
    Ok(())
}

/// Create a durable per-request upload staging directory under `.pending/`.
///
/// # Errors
/// Returns an error if the pending root or request-specific stage directory
/// cannot be created.
pub fn create_stage_root(upload_dir: &str, prefix: &str) -> Result<PathBuf> {
    let pending_root = Path::new(upload_dir).join(".pending");
    std::fs::create_dir_all(&pending_root)
        .with_context(|| format!("Create pending upload root {}", pending_root.display()))?;
    let stage_root = pending_root.join(format!("{prefix}-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&stage_root)
        .with_context(|| format!("Create upload stage root {}", stage_root.display()))?;
    Ok(stage_root)
}

/// Check for a journal entry or a staging entry without changing live state.
/// A staging entry may still belong to an active upload until access is drained.
///
/// # Errors
/// Returns an error if the journal or staging directory cannot be inspected.
pub fn has_pending_fs_work(pool: &crate::db::DbPool, upload_dir: &str) -> Result<bool> {
    let conn = pool.get().context("Check out pending filesystem journal")?;
    let has_journal = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM pending_fs_ops)", [], |row| {
            row.get::<_, bool>(0)
        })
        .context("Inspect pending filesystem journal")?;
    drop(conn);
    if has_journal {
        return Ok(true);
    }

    let pending_root = Path::new(upload_dir).join(".pending");
    let metadata = match std::fs::symlink_metadata(&pending_root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("Inspect pending upload staging root"),
    };
    anyhow::ensure!(metadata.is_dir(), "Invalid pending upload staging root");
    let entry = std::fs::read_dir(pending_root)
        .context("Read pending upload staging root")?
        .next()
        .transpose()
        .context("Inspect pending upload staging entry")?;
    Ok(entry.is_some())
}

/// Reconcile any pending filesystem operations left behind by a crash.
///
/// # Errors
/// Returns an error if a pending operation cannot be decoded or completed, or
/// if orphaned upload staging directories cannot be cleaned up.
pub fn reconcile_pending_fs_ops(pool: &crate::db::DbPool, upload_dir: &str) -> Result<()> {
    let conn = pool
        .get()
        .context("Get DB connection for pending_fs_ops reconciliation failed")?;
    let pending_ops = crate::db::list_pending_fs_ops(&conn)?;
    drop(conn);
    let mut referenced_upload_stage_dirs = std::collections::HashSet::new();
    let mut reconciliation_errors = Vec::new();

    for op in pending_ops {
        let result = apply_pending_fs_op(pool, upload_dir, &op, &mut referenced_upload_stage_dirs);
        if let Err(error) = result {
            tracing::warn!(
                target: "pending_fs",
                op_id = %op.id,
                kind = %op.kind,
                error = %error,
                "pending filesystem operation quarantined for retry"
            );
            reconciliation_errors.push(format!("{} ({}): {error}", op.id, op.kind));
        }
    }

    if !reconciliation_errors.is_empty() {
        anyhow::bail!(
            "Pending filesystem reconciliation left {} quarantined operation(s): {}",
            reconciliation_errors.len(),
            reconciliation_errors.join("; ")
        );
    }

    let pending_root = Path::new(upload_dir).join(".pending");
    if pending_root.exists() {
        for entry in std::fs::read_dir(&pending_root)
            .with_context(|| format!("Read pending upload directory {}", pending_root.display()))?
        {
            let entry = entry.with_context(|| {
                format!("Read pending upload entry in {}", pending_root.display())
            })?;
            let path = entry.path();
            if referenced_upload_stage_dirs.contains(&path.display().to_string()) {
                continue;
            }
            cleanup_path_if_exists(&path)?;
        }
    }

    cleanup_known_upload_temp_paths(Path::new(upload_dir))?;
    // Global runtime cleanup belongs only to the configured live upload tree.
    // Keeping it out of reconciliation calls for isolated restore/test roots
    // also prevents one root's pass from deleting another root's active stage.
    if Path::new(upload_dir) == Path::new(&crate::config::CONFIG.upload_dir) {
        cleanup_generated_sibling_dirs(
            &crate::favicon::global_backup_source_dir(),
            &["stage", "old", "restore-stage", "restore-old"],
        )?;
        cleanup_generated_sibling_dirs(
            &crate::banner::backup_source_dir(),
            &["restore-stage", "restore-old"],
        )?;
        cleanup_orphan_banner_files(pool, Path::new(upload_dir))?;
    }

    Ok(())
}

/// Decode and apply one pending operation without affecting later queue entries.
fn apply_pending_fs_op(
    pool: &crate::db::DbPool,
    upload_dir: &str,
    op: &crate::db::PendingFsOpRow,
    referenced_upload_stage_dirs: &mut std::collections::HashSet<String>,
) -> Result<()> {
    if op.kind == UPLOAD_FINALIZE_KIND {
        let payload: UploadFinalizePayload = serde_json::from_str(&op.payload_json)
            .with_context(|| format!("Parse upload_finalize payload for {}", op.id))?;
        let _inserted = referenced_upload_stage_dirs.insert(payload.stage_dir.clone());
        return finalize_upload_payload_with_pool(pool, upload_dir, Some(&op.id), &payload);
    }
    let conn = pool
        .get()
        .context("Get DB connection for pending_fs_op application failed")?;
    match op.kind.as_str() {
        DELETE_FILES_KIND => {
            let payload: DeleteFilesPayload = serde_json::from_str(&op.payload_json)
                .with_context(|| format!("Parse delete_files payload for {}", op.id))?;
            finalize_delete_files_and_dirs_payload(
                &conn,
                upload_dir,
                Some(&op.id),
                &payload.paths,
                &payload.dirs,
            )?;
        }
        DELETE_BANNER_ASSETS_KIND => {
            let payload: DeleteBannerAssetsPayload = serde_json::from_str(&op.payload_json)
                .with_context(|| format!("Parse delete_banner_assets payload for {}", op.id))?;
            finalize_delete_banner_assets_payload(&conn, Some(&op.id), &payload)?;
        }
        FULL_RESTORE_SWAP_KIND => {
            let payload: FullRestoreSwapPayload = serde_json::from_str(&op.payload_json)
                .with_context(|| format!("Parse full_restore_swap payload for {}", op.id))?;
            let tor_hidden_service_keys_dir =
                crate::config::configured_tor_hidden_service_keys_dir();
            finalize_full_restore_payload(
                &payload,
                Path::new(upload_dir),
                tor_hidden_service_keys_dir.as_deref(),
            )?;
        }
        BOARD_RESTORE_SWAP_KIND => {
            let payload: BoardRestoreSwapPayload = serde_json::from_str(&op.payload_json)
                .with_context(|| format!("Parse board_restore_swap payload for {}", op.id))?;
            finalize_board_restore_payload(&payload, Path::new(upload_dir))?;
        }
        crate::media::prune::ORIGINAL_PRUNE_KIND => {
            let payload: crate::media::prune::OriginalPrunePayload =
                serde_json::from_str(&op.payload_json)
                    .with_context(|| format!("Parse original_prune payload for {}", op.id))?;
            crate::media::prune::finalize_original_prune_payload(
                &conn, upload_dir, &op.id, &payload,
            )
            .map(|_operation_summary| ())?;
        }
        other => anyhow::bail!("Unknown pending_fs_op kind {other:?} for {}", op.id),
    }
    crate::db::delete_pending_fs_op(&conn, &op.id)?;
    Ok(())
}
