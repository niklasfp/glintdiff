//! Canonical Ed25519 signature verification, key rotation, and monotonic `sequence`
//! anti-rollback / anti-equivocation enforcement.
//!
//! Wire-compatible with `rune-update::trust`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use super::UpdateError;
use super::manifest::{ReleaseManifest, normalize_sha256_hex, target_signing_message};

/// Domain separator prefix for all canonical `rune-update` signing tuples.
pub const SIGNING_DOMAIN: &str = "rune-update-v1";

/// Compile-time environment variable supplying comma-separated base64 32-byte Ed25519 public
/// verifying keys (used by release builds and key rotation).
pub const PUBLIC_KEYS_ENV: &str = "GLINTDIFF_UPDATE_PUBLIC_KEYS";

/// Built-in trusted Ed25519 public keys (standard base64, 32 bytes each).
///
/// Supports multiple keys simultaneously for zero-downtime key rotation: add the new public key
/// alongside the retiring key for at least one release cycle before removing the old key.
/// Additional keys may also be injected at build time via `GLINTDIFF_UPDATE_PUBLIC_KEYS`.
pub const TRUSTED_PUBLIC_KEYS_BASE64: &[&str] = &[];

/// Persisted high-water mark for monotonic release `sequence` anti-rollback and anti-equivocation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceState {
    pub last_sequence: u64,
    pub last_digest: String,
}

/// Inputs identifying a release target for canonical 10-field Ed25519 signing/verification.
#[derive(Clone, Copy, Debug)]
pub struct TargetSigningMeta<'a> {
    pub app: &'a str,
    pub artifact: &'a str,
    pub channel: &'a str,
    pub sequence: u64,
    pub version: &'a str,
    pub target_key: &'a str,
    pub size: u64,
    pub sha256: &'a str,
}

/// Cryptographic trust policy for verifying release manifests.
///
/// Verification is always fail-closed: signatures are mandatory (`verify_strict`), an empty key
/// set always fails, and monotonic `sequence` rollback protection is checked only after signature
/// verification succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateTrustPolicy {
    pub public_keys: Vec<[u8; 32]>,
    pub enforce_monotonic_sequence: bool,
}

impl UpdateTrustPolicy {
    /// Default production trust policy using the binary's embedded trusted public keys and
    /// monotonic `sequence` rollback protection.
    pub fn embedded() -> Self {
        Self {
            public_keys: trusted_public_keys(),
            enforce_monotonic_sequence: true,
        }
    }

    /// Builds a trust policy with explicit verifying keys (for tests and manifest verification).
    pub fn with_keys(public_keys: Vec<[u8; 32]>) -> Self {
        Self {
            public_keys,
            enforce_monotonic_sequence: true,
        }
    }

    /// Verifies a target's Ed25519 signature strictly and enforces monotonic `sequence` rules
    /// against `previous_sequence`. Returns the new [`SequenceState`] to persist when
    /// `enforce_monotonic_sequence` is enabled.
    pub fn verify_target(
        &self,
        meta: TargetSigningMeta<'_>,
        signature_b64: Option<&str>,
        previous_sequence: Option<&SequenceState>,
    ) -> Result<Option<SequenceState>, UpdateError> {
        if self.public_keys.is_empty() {
            return Err(UpdateError::unsupported(
                "No release signing public keys are embedded in this build.",
            ));
        }
        let sig = signature_b64
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                UpdateError::verification("release manifest is missing required Ed25519 signature")
            })?;
        let message = target_signing_message(meta)?;
        verify_signature_strict(&self.public_keys, &message, sig)?;

        if self.enforce_monotonic_sequence {
            let digest = format!("sha256:{}", normalize_sha256_hex(meta.sha256)?);
            let next = check_monotonic_sequence(previous_sequence, meta.sequence, &digest)?;
            Ok(Some(next))
        } else {
            Ok(None)
        }
    }
}

// One damaged key would otherwise leave the build without any, and it would refuse every release.
const _: () = assert!(
    match option_env!("GLINTDIFF_UPDATE_PUBLIC_KEYS") {
        Some(raw) => public_keys_well_formed(raw),
        None => true,
    },
    "GLINTDIFF_UPDATE_PUBLIC_KEYS must hold standard-base64 32-byte Ed25519 public keys, separated by commas or whitespace"
);

/// Whether [`parse_public_keys`] reads every entry of `raw`, answered while compiling: an entry of
/// 32 bytes is 43 base64 characters, the last one with its two low bits clear, and one `=`.
pub(super) const fn public_keys_well_formed(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if matches!(bytes[at], b',' | b'\n' | b'\r' | b' ' | b'\t') {
            at += 1;
            continue;
        }
        if at + 44 > bytes.len() || bytes[at + 43] != b'=' {
            return false;
        }
        let mut digit = 0;
        while digit < 43 {
            let value = match bytes[at + digit] {
                c @ b'A'..=b'Z' => c - b'A',
                c @ b'a'..=b'z' => c - b'a' + 26,
                c @ b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return false,
            };
            if digit == 42 && value % 4 != 0 {
                return false;
            }
            digit += 1;
        }
        at += 44;
        if at < bytes.len() && !matches!(bytes[at], b',' | b'\n' | b'\r' | b' ' | b'\t') {
            return false;
        }
    }
    true
}

/// Returns every valid 32-byte Ed25519 public key embedded in this build (combining
/// [`TRUSTED_PUBLIC_KEYS_BASE64`] and compile-time `GLINTDIFF_UPDATE_PUBLIC_KEYS`, deduplicated).
pub fn trusted_public_keys() -> Vec<[u8; 32]> {
    let mut keys = Vec::new();
    for encoded in TRUSTED_PUBLIC_KEYS_BASE64 {
        if let Ok(key) = decode_key_base64(encoded)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    if let Some(env_keys) = option_env!("GLINTDIFF_UPDATE_PUBLIC_KEYS")
        && let Ok(parsed) = parse_public_keys(env_keys)
    {
        for key in parsed {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

/// Checks that this build embeds every key of `expected`, the list the release build was given
/// (`GLINTDIFF_UPDATE_PUBLIC_KEYS`). Returns how many keys the build trusts. The release workflow
/// asks each shipped binary this before anything is published, because a build step that runs
/// without the variable produces a binary that refuses every update.
pub fn check_embedded_keys(expected: &str) -> Result<usize, UpdateError> {
    check_keys_present(&trusted_public_keys(), expected)
}

pub(crate) fn check_keys_present(
    embedded: &[[u8; 32]],
    expected: &str,
) -> Result<usize, UpdateError> {
    if embedded.is_empty() {
        return Err(UpdateError::unsupported(
            "No release signing public keys are embedded in this build.",
        ));
    }
    let expected = parse_public_keys(expected)?;
    if expected.is_empty() {
        return Err(UpdateError::format("No expected public key was given."));
    }
    let missing: Vec<String> = expected
        .iter()
        .filter(|key| !embedded.contains(key))
        .map(|key| encode_base64(key))
        .collect();
    if !missing.is_empty() {
        return Err(UpdateError::unsupported(format!(
            "This build does not embed the release signing public key(s): {}",
            missing.join(", ")
        )));
    }
    Ok(embedded.len())
}

/// Parses a comma- or whitespace-separated list of standard-base64 32-byte Ed25519 public keys.
pub fn parse_public_keys(raw: &str) -> Result<Vec<[u8; 32]>, UpdateError> {
    let mut keys = Vec::new();
    for token in raw.split([',', '\n', '\r', ' ', '\t']) {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = decode_key_base64(trimmed)?;
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// Decodes a standard-base64 32-byte Ed25519 key (public verifying key or secret seed).
pub fn decode_key_base64(encoded: &str) -> Result<[u8; 32], UpdateError> {
    let bytes = STANDARD
        .decode(encoded.trim())
        .map_err(|_| UpdateError::format("Ed25519 key is not valid base64"))?;
    bytes.try_into().map_err(|v: Vec<u8>| {
        UpdateError::format(format!("Ed25519 key must be 32 bytes, got {}", v.len()))
    })
}

/// Encodes raw bytes as standard base64.
pub fn encode_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Verifies a standard-base64 Ed25519 signature over `message` against any key in `public_keys`
/// using strict canonical signature verification (`VerifyingKey::verify_strict`).
pub fn verify_signature_strict(
    public_keys: &[[u8; 32]],
    message: &[u8],
    signature_b64: &str,
) -> Result<(), UpdateError> {
    if public_keys.is_empty() {
        return Err(UpdateError::unsupported(
            "No release signing public keys are embedded in this build.",
        ));
    }
    let sig_bytes = STANDARD
        .decode(signature_b64.trim())
        .map_err(|_| UpdateError::verification("Ed25519 signature is not valid base64"))?;
    let sig_arr: [u8; 64] = sig_bytes.try_into().map_err(|v: Vec<u8>| {
        UpdateError::verification(format!(
            "Ed25519 signature must be 64 bytes, got {}",
            v.len()
        ))
    })?;
    let sig = Signature::from_bytes(&sig_arr);
    for key_bytes in public_keys {
        let Ok(vk) = VerifyingKey::from_bytes(key_bytes) else {
            continue;
        };
        if vk.verify_strict(message, &sig).is_ok() {
            return Ok(());
        }
    }
    Err(UpdateError::verification(
        "Ed25519 signature verification failed against all trusted public keys",
    ))
}

/// Enforces monotonic `sequence` rules against `previous`, returning the new [`SequenceState`] on
/// success. Must only be called *after* cryptographic signature verification succeeds.
pub fn check_monotonic_sequence(
    previous: Option<&SequenceState>,
    offered_sequence: u64,
    offered_digest: &str,
) -> Result<SequenceState, UpdateError> {
    if let Some(prev) = previous {
        if offered_sequence < prev.last_sequence {
            return Err(UpdateError::downgrade(prev.last_sequence, offered_sequence));
        }
        if offered_sequence == prev.last_sequence
            && !prev.last_digest.eq_ignore_ascii_case(offered_digest)
        {
            return Err(UpdateError::equivocation(offered_sequence));
        }
    }
    Ok(SequenceState {
        last_sequence: offered_sequence,
        last_digest: offered_digest.to_ascii_lowercase(),
    })
}

/// Derives the 32-byte Ed25519 public verifying key from a 32-byte secret signing seed.
pub fn public_key_from_secret(secret_key: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(secret_key)
        .verifying_key()
        .to_bytes()
}

/// Signs a canonical 10-field target tuple and returns its standard-base64 Ed25519 signature.
pub fn sign_target(
    secret_key: &[u8; 32],
    meta: TargetSigningMeta<'_>,
) -> Result<String, UpdateError> {
    let message = target_signing_message(meta)?;
    let signing = SigningKey::from_bytes(secret_key);
    let sig = signing.sign(&message);
    Ok(STANDARD.encode(sig.to_bytes()))
}

/// Verifies every target entry in `manifest` strictly against `public_keys`.
pub fn verify_manifest_all_targets(
    manifest: &ReleaseManifest,
    public_keys: &[[u8; 32]],
) -> Result<(), UpdateError> {
    if manifest.release.targets.is_empty() {
        return Err(UpdateError::format("manifest contains no targets"));
    }
    let policy = UpdateTrustPolicy {
        public_keys: public_keys.to_vec(),
        enforce_monotonic_sequence: false,
    };
    for (target_key, target) in &manifest.release.targets {
        policy.verify_target(
            TargetSigningMeta {
                app: &manifest.app,
                artifact: &manifest.artifact,
                channel: &manifest.channel,
                sequence: manifest.sequence,
                version: &manifest.release.version,
                target_key,
                size: target.size,
                sha256: &target.sha256,
            },
            target.signature.as_deref(),
            None,
        )?;
    }
    Ok(())
}

/// Reads 32 random bytes from the OS CSPRNG (`getrandom`) for ephemeral dry-run keys and
/// maintainer `keygen`.
pub fn generate_keypair_seed() -> Result<[u8; 32], UpdateError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)
        .map_err(|e| UpdateError::io(format!("reading OS CSPRNG for Ed25519 keygen: {e}")))?;
    Ok(seed)
}
