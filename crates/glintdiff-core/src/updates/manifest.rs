//! Canonical `schema: 1` release manifest model, deterministic JSON builder, parser, URL safety
//! checks, and SemVer 2.0.0 comparison.
//!
//! Wire-compatible with `rune-update`'s `StaticJsonFeed` and `packaging::manifest`.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::trust::{TargetSigningMeta, sign_target};
use super::{APP_NAME, ARTIFACT_NAME, MAX_MANIFEST_BYTES, SIGNING_DOMAIN, UpdateError};

/// Single downloadable target inside `release.targets`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestTarget {
    pub url: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// The `release` object inside a `schema: 1` manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseSpec {
    pub version: String,
    #[serde(default = "default_rollout_percent")]
    pub rollout_percent: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub targets: BTreeMap<String, ManifestTarget>,
}

fn default_rollout_percent() -> u8 {
    100
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Complete canonical `schema: 1` `latest.json` release manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub schema: u64,
    pub app: String,
    pub artifact: String,
    pub channel: String,
    pub sequence: u64,
    pub release: ReleaseSpec,
}

/// Input describing one release asset when generating `latest.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetBuildInput {
    pub target_key: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// Input used to build and Ed25519-sign a deterministic canonical `schema: 1` `latest.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestBuildInput {
    pub app: String,
    pub artifact: String,
    pub channel: String,
    pub sequence: u64,
    pub version: String,
    pub rollout_percent: u8,
    pub required: bool,
    pub notes: Option<String>,
    pub targets: Vec<TargetBuildInput>,
}

/// Builds the canonical 10-field NUL-delimited target signing payload matching `rune-update`:
/// `rune-update-v1\0target\0{app}\0{artifact}\0{channel}\0{sequence_dec}\0{version}\0{target_key}\0{size_dec}\0sha256:{lower_hex}\0`
pub fn target_signing_message(meta: TargetSigningMeta<'_>) -> Result<Vec<u8>, UpdateError> {
    let sha_hex = normalize_sha256_hex(meta.sha256)?;
    let seq = meta.sequence.to_string();
    let size = meta.size.to_string();
    let digest = format!("sha256:{sha_hex}");

    let mut out = Vec::with_capacity(
        SIGNING_DOMAIN.len()
            + 6
            + meta.app.len()
            + meta.artifact.len()
            + meta.channel.len()
            + seq.len()
            + meta.version.len()
            + meta.target_key.len()
            + size.len()
            + digest.len()
            + 10,
    );
    push_tuple_field(&mut out, "domain", SIGNING_DOMAIN)?;
    push_tuple_field(&mut out, "kind", "target")?;
    push_tuple_field(&mut out, "app", meta.app)?;
    push_tuple_field(&mut out, "artifact", meta.artifact)?;
    push_tuple_field(&mut out, "channel", meta.channel)?;
    push_tuple_field(&mut out, "sequence", &seq)?;
    push_tuple_field(&mut out, "version", meta.version)?;
    push_tuple_field(&mut out, "target_key", meta.target_key)?;
    push_tuple_field(&mut out, "size", &size)?;
    push_tuple_field(&mut out, "digest", &digest)?;
    Ok(out)
}

fn push_tuple_field(out: &mut Vec<u8>, label: &str, value: &str) -> Result<(), UpdateError> {
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(UpdateError::verification(format!(
            "signing tuple field '{label}' contains control character"
        )));
    }
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    Ok(())
}

/// Normalizes and validates a 64-character hexadecimal SHA-256 digest.
pub fn normalize_sha256_hex(raw: &str) -> Result<String, UpdateError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::format(format!(
            "SHA-256 digest must be 64 hexadecimal characters, got {}",
            trimmed.len()
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Builds and Ed25519-signs a deterministic canonical `schema: 1` `latest.json`.
pub fn build_and_sign_manifest(
    input: &ManifestBuildInput,
    signing_key: &[u8; 32],
) -> Result<String, UpdateError> {
    validate_non_empty("app", &input.app)?;
    validate_non_empty("artifact", &input.artifact)?;
    validate_non_empty("channel", &input.channel)?;
    validate_non_empty("version", &input.version)?;
    if input.rollout_percent > 100 {
        return Err(UpdateError::format(format!(
            "manifest rollout_percent {} exceeds 100",
            input.rollout_percent
        )));
    }
    if input.targets.is_empty() {
        return Err(UpdateError::format(
            "manifest must contain at least one target",
        ));
    }

    let mut targets = BTreeMap::new();
    for target in &input.targets {
        validate_non_empty("target_key", &target.target_key)?;
        validate_non_empty("target.url", &target.url)?;
        if target.size == 0 {
            return Err(UpdateError::format(format!(
                "target '{}' must have non-zero size",
                target.target_key
            )));
        }
        if targets.contains_key(&target.target_key) {
            return Err(UpdateError::format(format!(
                "duplicate target_key '{}' in manifest",
                target.target_key
            )));
        }
        let sha256 = normalize_sha256_hex(&target.sha256)?;
        let signature = sign_target(
            signing_key,
            TargetSigningMeta {
                app: &input.app,
                artifact: &input.artifact,
                channel: &input.channel,
                sequence: input.sequence,
                version: &input.version,
                target_key: &target.target_key,
                size: target.size,
                sha256: &sha256,
            },
        )?;
        targets.insert(
            target.target_key.clone(),
            ManifestTarget {
                url: target.url.clone(),
                size: target.size,
                sha256,
                signature: Some(signature),
            },
        );
    }

    let manifest = ReleaseManifest {
        schema: 1,
        app: input.app.clone(),
        artifact: input.artifact.clone(),
        channel: input.channel.clone(),
        sequence: input.sequence,
        release: ReleaseSpec {
            version: input.version.clone(),
            rollout_percent: input.rollout_percent,
            required: input.required,
            notes: input.notes.clone(),
            targets,
        },
    };
    let mut json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| UpdateError::format(format!("serializing manifest JSON: {e}")))?;
    json.push('\n');
    Ok(json)
}

/// Parses and validates the structure and identity of a `schema: 1` release manifest.
///
/// This validates schema version, identity (`app`, `artifact`), rollout range, target sizes,
/// checksums, and URL safety. Cryptographic Ed25519 signature verification and monotonic
/// `sequence` checks are enforced separately by [`super::trust::UpdateTrustPolicy`].
pub fn parse_manifest(body: &str, manifest_url: &str) -> Result<ReleaseManifest, UpdateError> {
    if body.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::format(format!(
            "release manifest exceeds maximum allowed size ({MAX_MANIFEST_BYTES} bytes)"
        )));
    }
    let mut manifest: ReleaseManifest = serde_json::from_str(body)
        .map_err(|e| UpdateError::format(format!("malformed release manifest JSON: {e}")))?;

    if manifest.schema != 1 {
        return Err(UpdateError::format(format!(
            "unsupported manifest schema version {}",
            manifest.schema
        )));
    }
    if manifest.app != APP_NAME {
        return Err(UpdateError::verification(format!(
            "wrong app in manifest: expected {APP_NAME}, got {}",
            manifest.app
        )));
    }
    if manifest.artifact != ARTIFACT_NAME {
        return Err(UpdateError::verification(format!(
            "wrong artifact in manifest: expected {ARTIFACT_NAME}, got {}",
            manifest.artifact
        )));
    }
    validate_non_empty("channel", &manifest.channel)?;
    validate_non_empty("release.version", &manifest.release.version)?;
    if parse_semver(&manifest.release.version).is_none() {
        return Err(UpdateError::format(format!(
            "manifest release.version '{}' is not valid SemVer",
            manifest.release.version
        )));
    }
    if manifest.release.rollout_percent > 100 {
        return Err(UpdateError::format(format!(
            "manifest rollout_percent {} out of range",
            manifest.release.rollout_percent
        )));
    }
    if let Some(ref notes) = manifest.release.notes
        && notes.contains("://")
        && !allowed_update_url(notes)
    {
        return Err(UpdateError::verification(format!(
            "refusing insecure release notes URL: {notes}"
        )));
    }
    for (target_key, target) in &mut manifest.release.targets {
        validate_non_empty("target_key", target_key)?;
        if target.size == 0 {
            return Err(UpdateError::format(format!(
                "target '{target_key}' has zero size"
            )));
        }
        target.sha256 = normalize_sha256_hex(&target.sha256)?;
        target.url = resolve_asset_url(manifest_url, &target.url)?;
    }
    Ok(manifest)
}

fn validate_non_empty(label: &str, value: &str) -> Result<(), UpdateError> {
    if value.trim().is_empty() {
        return Err(UpdateError::format(format!(
            "manifest field '{label}' must not be empty"
        )));
    }
    Ok(())
}

/// True for an `http://` URL whose authority targets loopback (`127.0.0.1`, `localhost`, `[::1]`)
/// with no userinfo (`@`).
pub fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after) = authority.strip_prefix('[') {
        let Some((h, tail)) = after.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        h
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// True when `url` is allowed for update manifest or asset fetches: `https://` everywhere (no
/// control characters, no backslashes, no userinfo), plus loopback `http://` in debug/test builds
/// only.
pub fn allowed_update_url(url: &str) -> bool {
    if url.is_empty() || has_control_or_backslash(url) {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        return !authority.is_empty() && !authority.contains('@');
    }
    cfg!(any(debug_assertions, test)) && is_loopback_http(url)
}

fn has_control_or_backslash(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\')
}

fn has_encoded_traversal(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' {
            let pair = [
                bytes[i + 1].to_ascii_lowercase(),
                bytes[i + 2].to_ascii_lowercase(),
            ];
            if matches!(&pair, b"2e" | b"2f" | b"5c" | b"00" | b"0a" | b"0d" | b"25") {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn validate_path_segments(path: &str) -> Result<(), UpdateError> {
    let path_only = path.split(['?', '#']).next().unwrap_or(path);
    if has_encoded_traversal(path_only) {
        return Err(UpdateError::verification(format!(
            "refusing percent-encoded path traversal in asset URL: {path}"
        )));
    }
    for seg in path_only.split('/') {
        if seg == "." || seg == ".." {
            return Err(UpdateError::verification(format!(
                "refusing path traversal segment in asset URL: {path}"
            )));
        }
    }
    Ok(())
}

/// Resolves a relative or absolute asset URL against `manifest_url`, enforcing HTTPS-only (plus
/// debug/test loopback `http://`), rejecting userinfo, backslashes, control chars, and traversal.
pub fn resolve_asset_url(manifest_url: &str, raw_asset: &str) -> Result<String, UpdateError> {
    if !allowed_update_url(manifest_url) {
        return Err(UpdateError::verification(format!(
            "refusing insecure manifest URL: {manifest_url}"
        )));
    }
    if raw_asset.is_empty() || has_control_or_backslash(raw_asset) {
        return Err(UpdateError::verification(format!(
            "refusing invalid asset URL: {raw_asset:?}"
        )));
    }
    if raw_asset.starts_with("//") {
        return Err(UpdateError::verification(format!(
            "refusing protocol-relative asset URL: {raw_asset}"
        )));
    }
    if raw_asset.contains("://") {
        if !allowed_update_url(raw_asset) {
            return Err(UpdateError::verification(format!(
                "refusing insecure or invalid asset URL: {raw_asset}"
            )));
        }
        if let Some((_, after_scheme)) = raw_asset.split_once("://")
            && let Some((_, path)) = after_scheme.split_once('/')
        {
            validate_path_segments(path)?;
        }
        return Ok(raw_asset.to_owned());
    }
    let first_seg = raw_asset.split(['/', '?', '#']).next().unwrap_or(raw_asset);
    if first_seg.contains(':') || first_seg.contains('@') {
        return Err(UpdateError::verification(format!(
            "refusing scheme or userinfo in relative asset URL: {raw_asset}"
        )));
    }
    if raw_asset.starts_with('/') {
        return Err(UpdateError::verification(format!(
            "origin-absolute asset URL is disallowed: {raw_asset}"
        )));
    }
    validate_path_segments(raw_asset)?;

    let (scheme, rest) = manifest_url
        .split_once("://")
        .ok_or_else(|| UpdateError::format(format!("invalid manifest URL: {manifest_url}")))?;
    let rest_no_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, manifest_path) = match rest_no_query.split_once('/') {
        Some((auth, path)) => (auth, path),
        None => (rest_no_query, ""),
    };
    let dir = match manifest_path.rsplit_once('/') {
        Some((prefix, _)) if !prefix.is_empty() => format!("/{prefix}/"),
        _ => "/".to_owned(),
    };
    let resolved = format!("{scheme}://{authority}{dir}{raw_asset}");
    if !allowed_update_url(&resolved) {
        return Err(UpdateError::verification(format!(
            "refusing resolved insecure asset URL: {resolved}"
        )));
    }
    Ok(resolved)
}

/// Returns `true` when `version` carries a SemVer prerelease suffix (e.g. `0.2.0-beta.1`).
pub fn is_prerelease(version: &str) -> bool {
    parse_semver(version).is_some_and(|(_, pre)| pre.is_some())
}

/// Compares two semantic version strings (`v`-prefixed allowed, numeric `major.minor.patch` plus
/// optional prerelease comparison per SemVer 2.0.0). Returns `None` if either is invalid SemVer.
pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    let pa = parse_semver(a)?;
    let pb = parse_semver(b)?;
    let core = pa.0.cmp(&pb.0);
    if core != Ordering::Equal {
        return Some(core);
    }
    Some(match (pa.1, pb.1) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pre_a), Some(pre_b)) => compare_prerelease(pre_a, pre_b),
    })
}

type ParsedSemver<'a> = ((u64, u64, u64), Option<&'a str>);

fn parse_semver(raw: &str) -> Option<ParsedSemver<'_>> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(((major, minor, patch), pre))
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Maps a release archive filename for `tag` (e.g. `v0.2.0`) to its canonical `latest.json` target
/// key. Returns `None` for non-archive files such as `SHA256SUMS.txt` or `latest.json`.
pub fn target_key_for_release_asset(tag: &str, filename: &str) -> Option<&'static str> {
    let gui_prefix = format!("glintdiff-gui-{tag}-");
    if let Some(rest) = filename.strip_prefix(&gui_prefix) {
        return match rest {
            "aarch64-apple-darwin.zip" => Some("darwin-aarch64"),
            "x86_64-apple-darwin.zip" => Some("darwin-x86_64"),
            "x86_64-unknown-linux-gnu.tar.zst" => Some("linux-x86_64-zst"),
            "aarch64-unknown-linux-gnu.tar.zst" => Some("linux-aarch64-zst"),
            "x86_64-unknown-linux-gnu.tar.gz" => Some("linux-x86_64"),
            "aarch64-unknown-linux-gnu.tar.gz" => Some("linux-aarch64"),
            "x86_64-pc-windows-msvc.zip" => Some("windows-x86_64"),
            "aarch64-pc-windows-msvc.zip" => Some("windows-aarch64"),
            _ => None,
        };
    }
    let cli_prefix = format!("glintdiff-{tag}-");
    if let Some(rest) = filename.strip_prefix(&cli_prefix) {
        return match rest {
            "aarch64-apple-darwin.tar.gz" => Some("cli-darwin-aarch64"),
            "x86_64-apple-darwin.tar.gz" => Some("cli-darwin-x86_64"),
            "x86_64-unknown-linux-gnu.tar.gz" => Some("cli-linux-x86_64"),
            "aarch64-unknown-linux-gnu.tar.gz" => Some("cli-linux-aarch64"),
            "x86_64-pc-windows-msvc.zip" => Some("cli-windows-x86_64"),
            "aarch64-pc-windows-msvc.zip" => Some("cli-windows-aarch64"),
            _ => None,
        };
    }
    None
}

/// Computes `(byte_size, lowercase_sha256_hex)` by streaming a file on disk.
pub fn hash_file_sha256(path: &Path) -> Result<(u64, String), UpdateError> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| UpdateError::io(format!("opening {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| UpdateError::io(format!("reading {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// Scans `assets_dir` for all recognized release archives matching `tag` and computes their exact
/// byte sizes, SHA-256 digests, and download URLs under `base_url`.
pub fn collect_release_targets(
    assets_dir: &Path,
    tag: &str,
    base_url: &str,
) -> Result<Vec<TargetBuildInput>, UpdateError> {
    let entries = std::fs::read_dir(assets_dir)
        .map_err(|e| UpdateError::io(format!("reading {}: {e}", assets_dir.display())))?;
    let base = base_url.trim_end_matches('/');
    let mut targets = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            UpdateError::io(format!(
                "reading dir entry in {}: {e}",
                assets_dir.display()
            ))
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(target_key) = target_key_for_release_asset(tag, name) else {
            continue;
        };
        let (size, sha256) = hash_file_sha256(&path)?;
        targets.push(TargetBuildInput {
            target_key: target_key.to_string(),
            url: format!("{base}/{name}"),
            size,
            sha256,
        });
    }
    targets.sort_by(|a, b| a.target_key.cmp(&b.target_key));
    if targets.is_empty() {
        return Err(UpdateError::format(format!(
            "no recognized release archives for tag '{tag}' found in {}",
            assets_dir.display()
        )));
    }
    Ok(targets)
}

/// Verifies that every target referenced in `manifest` exists inside `assets_dir` with matching
/// exact byte size and SHA-256 digest.
pub fn verify_manifest_assets(
    manifest: &ReleaseManifest,
    assets_dir: &Path,
) -> Result<(), UpdateError> {
    for (target_key, target) in &manifest.release.targets {
        let filename = target
            .url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                UpdateError::format(format!(
                    "target '{target_key}' URL has no filename: {}",
                    target.url
                ))
            })?;
        let asset_path = assets_dir.join(filename);
        let (actual_size, actual_sha) = hash_file_sha256(&asset_path)?;
        if actual_size != target.size {
            return Err(UpdateError::verification(format!(
                "target '{target_key}' size mismatch: manifest {}, disk {actual_size}",
                target.size
            )));
        }
        if !actual_sha.eq_ignore_ascii_case(&target.sha256) {
            return Err(UpdateError::verification(format!(
                "target '{target_key}' SHA-256 mismatch: manifest {}, disk {actual_sha}",
                target.sha256
            )));
        }
    }
    Ok(())
}
