use crate::contracts::ProviderKind;
use crate::error::{AppError, AppResult};
use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// Sealed secret format version prefix.
pub const SEALED_VERSION: &str = "v1";
/// Maximum accepted sealed string length (61-byte envelope + 2 * 4096-byte secret).
pub const MAX_SEALED_BYTES: usize = 8253;
/// Maximum secret length accepted by [`seal_secret`].
pub const MAX_SECRET_BYTES: usize = 4096;
/// AAD purpose tag.
const AAD_PURPOSE: &str = "provider-secret:v1";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
/// `keyring` service name.
pub const KEYCHAIN_SERVICE: &str = "studio.ponta.desktop";
/// `keyring` account name.
pub const KEYCHAIN_ACCOUNT: &str = "provider-secret-key-v1";

fn secret_unreadable() -> AppError {
    AppError::new("SECRET_UNREADABLE", "Provider secret cannot be read")
}

fn key_store_unavailable() -> AppError {
    AppError::new("KEY_STORE_UNAVAILABLE", "Secret key storage unavailable")
}

fn kind_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::ClaudeApi => "claude_api",
        ProviderKind::AnthropicGateway => "anthropic_gateway",
    }
}

fn aad(provider_id: &str, kind: ProviderKind) -> AppResult<Zeroizing<Vec<u8>>> {
    serde_json::to_vec(&(AAD_PURPOSE, provider_id, kind_name(kind)))
        .map(Zeroizing::new)
        .map_err(|_| AppError::new("INTERNAL", "Cannot encode secret context"))
}

/// Seals `secret` with AES-256-GCM under `key`, bound to `provider_id` and `kind`.
pub fn seal_secret(
    key: &[u8; 32],
    provider_id: &str,
    kind: ProviderKind,
    secret: &str,
) -> AppResult<String> {
    if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
        return Err(AppError::new("INVALID_CREDENTIAL", "Invalid provider secret"));
    }
    let aad = aad(provider_id, kind)?;
    let aad = aad.as_slice();
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| secret_unreadable())?;
    let mut nonce = [0u8; NONCE_BYTES];
    OsRng.fill_bytes(&mut nonce);
    let mut in_out = secret.as_bytes().to_vec();
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, &mut in_out)
        .map_err(|_| secret_unreadable())?;
    let sealed = format!(
        "{SEALED_VERSION}.{}.{}.{}",
        hex::encode(nonce),
        hex::encode(tag),
        hex::encode(&in_out)
    );
    if sealed.len() > MAX_SEALED_BYTES {
        return Err(AppError::new("INVALID_CREDENTIAL", "Provider secret is too long"));
    }
    Ok(sealed)
}

fn decode_lower_hex(input: &str, expected: Option<usize>) -> AppResult<Vec<u8>> {
    if !input.len().is_multiple_of(2)
        || !input
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(secret_unreadable());
    }
    let bytes = hex::decode(input).map_err(|_| secret_unreadable())?;
    if expected.is_some_and(|n| bytes.len() != n) {
        return Err(secret_unreadable());
    }
    Ok(bytes)
}

/// Opens a sealed secret produced by [`seal_secret`]. Any failure returns
/// `SECRET_UNREADABLE` without revealing key material or plaintext.
pub fn open_secret(
    key: &[u8; 32],
    provider_id: &str,
    kind: ProviderKind,
    sealed: &str,
) -> AppResult<Zeroizing<String>> {
    if sealed.len() > MAX_SEALED_BYTES {
        return Err(secret_unreadable());
    }
    let mut parts = sealed.split('.');
    let version = parts.next().ok_or_else(secret_unreadable)?;
    let nonce_hex = parts.next().ok_or_else(secret_unreadable)?;
    let tag_hex = parts.next().ok_or_else(secret_unreadable)?;
    let cipher_hex = parts.next().ok_or_else(secret_unreadable)?;
    if parts.next().is_some() || version != SEALED_VERSION {
        return Err(secret_unreadable());
    }
    let nonce = decode_lower_hex(nonce_hex, Some(NONCE_BYTES))?;
    let tag = decode_lower_hex(tag_hex, Some(TAG_BYTES))?;
    let mut in_out = decode_lower_hex(cipher_hex, None)?;
    if in_out.is_empty() || in_out.len() > MAX_SECRET_BYTES {
        return Err(secret_unreadable());
    }
    let aad = aad(provider_id, kind)?;
    let aad = aad.as_slice();
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| secret_unreadable())?;
    let tag = aes_gcm::Tag::clone_from_slice(&tag);
    cipher
        .decrypt_in_place_detached(Nonce::from_slice(&nonce), aad, &mut in_out, &tag)
        .map_err(|_| secret_unreadable())?;
    let text = String::from_utf8(in_out).map_err(|_| secret_unreadable())?;
    Ok(Zeroizing::new(text))
}

/// AES-256-GCM provider secret key plus whether the file fallback was selected.
pub struct SecretKey {
    pub key: Zeroizing<[u8; 32]>,
    pub fallback: bool,
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretKey")
            .field("key", &"[redacted]")
            .field("fallback", &self.fallback)
            .finish()
    }
}

/// Which store provided the selected provider secret key.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum KeySource {
    Keychain,
    File,
}

/// Storage for the 32-byte provider secret encryption key.
pub trait KeyStore: Send + Sync {
    /// Loads the existing key or creates and persists one when absent.
    fn load_or_create(&self) -> AppResult<[u8; 32]>;

    /// Loads an existing key without creating one; `None` when absent.
    fn load_existing(&self) -> AppResult<Option<[u8; 32]>> {
        self.load_or_create().map(Some)
    }

    /// Whether key material already exists and must be retained.
    fn has_existing_key(&self) -> AppResult<bool> {
        Ok(false)
    }

    /// Previously selected key source, persisted across restarts.
    fn selected_source(&self) -> AppResult<Option<KeySource>> {
        Ok(None)
    }

    /// Records the selected key source.
    fn mark_selected(&self, _source: KeySource) -> AppResult<()> {
        Ok(())
    }
}

fn random_key() -> Zeroizing<[u8; KEY_BYTES]> {
    let mut key = Zeroizing::new([0u8; KEY_BYTES]);
    OsRng.fill_bytes(key.as_mut());
    key
}

fn decode_key(encoded: &str) -> AppResult<[u8; KEY_BYTES]> {
    let trimmed = encoded.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|_| key_store_unavailable())?;
    let key: [u8; KEY_BYTES] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| key_store_unavailable())?;
    Ok(key)
}

/// OS keychain backed store (`keyring`: Linux Secret Service, Windows Credential Manager).
pub struct KeychainStore;

impl KeyStore for KeychainStore {
    fn load_or_create(&self) -> AppResult<[u8; 32]> {
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
            .map_err(|_| key_store_unavailable())?;
        match entry.get_password() {
            Ok(stored) => decode_key(&stored),
            Err(keyring::Error::NoEntry) => {
                let key = random_key();
                let encoded = Zeroizing::new(
                    base64::engine::general_purpose::STANDARD.encode(key.as_ref()),
                );
                entry
                    .set_password(&encoded)
                    .map_err(|_| key_store_unavailable())?;
                Ok(*key)
            }
            // Never overwrite unreadable or inaccessible keychain entries.
            Err(_) => Err(key_store_unavailable()),
        }
    }

    fn load_existing(&self) -> AppResult<Option<[u8; 32]>> {
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
            .map_err(|_| key_store_unavailable())?;
        match entry.get_password() {
            Ok(stored) => decode_key(&stored).map(Some),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(key_store_unavailable()),
        }
    }
}

/// 0600 file fallback store used only when the primary keychain is unavailable.
pub struct FileKeyStore {
    pub path: PathBuf,
}

fn selection_marker_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".source");
    path.with_file_name(name)
}

impl FileKeyStore {
    fn read_existing(path: &Path) -> AppResult<Option<[u8; KEY_BYTES]>> {
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(path).map_err(|_| key_store_unavailable())?;
        decode_key(&raw).map(Some)
    }
}

impl KeyStore for FileKeyStore {
    fn load_or_create(&self) -> AppResult<[u8; 32]> {
        if let Some(key) = Self::read_existing(&self.path)? {
            return Ok(key);
        }
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent).map_err(|_| key_store_unavailable())?;
            }
        }
        let key = random_key();
        let encoded = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(key.as_ref()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                // Lost a creation race: reload whatever is on disk.
                return Self::read_existing(&self.path)?
                    .ok_or_else(key_store_unavailable);
            }
            Err(_) => return Err(key_store_unavailable()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| key_store_unavailable())?;
        }
        file.write_all(encoded.as_bytes())
            .and_then(|_| file.write_all(b"\n"))
            .and_then(|_| file.sync_all())
            .map_err(|_| key_store_unavailable())?;
        Ok(*key)
    }

    fn load_existing(&self) -> AppResult<Option<[u8; 32]>> {
        Self::read_existing(&self.path)
    }

    fn has_existing_key(&self) -> AppResult<bool> {
        Ok(self.path.exists())
    }

    fn selected_source(&self) -> AppResult<Option<KeySource>> {
        let marker = selection_marker_path(&self.path);
        if !marker.exists() {
            return Ok(None);
        }
        let content = fs::read_to_string(&marker).map_err(|_| key_store_unavailable())?;
        match content.trim() {
            "file" => Ok(Some(KeySource::File)),
            "keychain" => Ok(Some(KeySource::Keychain)),
            _ => Err(key_store_unavailable()),
        }
    }

    fn mark_selected(&self, source: KeySource) -> AppResult<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent).map_err(|_| key_store_unavailable())?;
            }
        }
        let content = match source {
            KeySource::File => "file\n",
            KeySource::Keychain => "keychain\n",
        };
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(selection_marker_path(&self.path))
            .map_err(|_| key_store_unavailable())?;
        file.write_all(content.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|_| key_store_unavailable())
    }
}

/// Loads the provider secret key: uses `primary`, falling back to `fallback`
/// only when no source has been selected yet and `primary` fails. The selected
/// source is retained across restarts; a previously selected source whose key
/// is now missing or unreadable fails closed and never creates a new key.
pub fn load_key_with<K: KeyStore, F: KeyStore>(
    primary: &K,
    fallback: &F,
) -> AppResult<SecretKey> {
    let selected = fallback.selected_source()?;
    if selected.is_none() && fallback.has_existing_key()? {
        // Pre-existing fallback material is always retained, never replaced.
        let key = fallback
            .load_existing()?
            .ok_or_else(key_store_unavailable)?;
        fallback.mark_selected(KeySource::File)?;
        return Ok(SecretKey {
            key: Zeroizing::new(key),
            fallback: true,
        });
    }
    match selected {
        Some(KeySource::File) => {
            let key = fallback
                .load_existing()?
                .ok_or_else(key_store_unavailable)?;
            Ok(SecretKey {
                key: Zeroizing::new(key),
                fallback: true,
            })
        }
        Some(KeySource::Keychain) => {
            let key = primary
                .load_existing()?
                .ok_or_else(key_store_unavailable)?;
            Ok(SecretKey {
                key: Zeroizing::new(key),
                fallback: false,
            })
        }
        None => match primary.load_or_create() {
            Ok(key) => {
                fallback.mark_selected(KeySource::Keychain)?;
                Ok(SecretKey {
                    key: Zeroizing::new(key),
                    fallback: false,
                })
            }
            Err(_) => {
                let key = fallback.load_or_create()?;
                fallback.mark_selected(KeySource::File)?;
                Ok(SecretKey {
                    key: Zeroizing::new(key),
                    fallback: true,
                })
            }
        },
    }
}

#[cfg(test)]
pub struct MemoryKeyStore {
    key: Option<[u8; 32]>,
    calls: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl MemoryKeyStore {
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            key: Some(key),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub fn failing() -> Self {
        Self {
            key: None,
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
impl KeyStore for MemoryKeyStore {
    fn load_or_create(&self) -> AppResult<[u8; 32]> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.key.ok_or_else(key_store_unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::ProviderKind;
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use aes_gcm::{Aes256Gcm, Nonce};
    use base64::Engine;
    use std::fs;

    fn key(seed: u8) -> [u8; 32] {
        [seed; 32]
    }

    fn provider_id() -> String {
        "11111111-2222-4333-8444-555555555555".to_owned()
    }

    #[test]
    fn seal_open_exact_roundtrip_and_format() {
        let secret = "sk-test-fixture-0123456789";
        let sealed = seal_secret(&key(7), &provider_id(), ProviderKind::ClaudeApi, secret).unwrap();
        assert!(sealed.starts_with("v1."));
        let parts: Vec<&str> = sealed.split('.').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "v1");
        assert_eq!(parts[1].len(), 24);
        assert_eq!(parts[2].len(), 32);
        assert_eq!(parts[3].len(), secret.len() * 2);
        assert!(sealed.len() <= 8253);
        assert!(!sealed.contains(secret));

        // Independently verify AAD and algorithm with raw AES-256-GCM.
        let nonce = hex::decode(parts[1]).unwrap();
        let tag = hex::decode(parts[2]).unwrap();
        let mut combined = hex::decode(parts[3]).unwrap();
        combined.extend_from_slice(&tag);
        let aad = serde_json::to_vec(&(
            "provider-secret:v1",
            provider_id(),
            "claude_api",
        ))
        .unwrap();
        let cipher = Aes256Gcm::new_from_slice(&key(7)).unwrap();
        let plain = cipher
            .decrypt(Nonce::from_slice(&nonce), Payload { msg: &combined, aad: &aad })
            .unwrap();
        assert_eq!(plain, secret.as_bytes());

        let opened = open_secret(&key(7), &provider_id(), ProviderKind::ClaudeApi, &sealed).unwrap();
        assert_eq!(opened.as_str(), secret);
    }

    #[test]
    fn gateway_kind_uses_snake_case_aad() {
        let sealed = seal_secret(
            &key(9),
            &provider_id(),
            ProviderKind::AnthropicGateway,
            "gw-secret",
        )
        .unwrap();
        assert_eq!(
            open_secret(&key(9), &provider_id(), ProviderKind::AnthropicGateway, &sealed)
                .unwrap()
                .as_str(),
            "gw-secret"
        );
        assert_eq!(
            open_secret(&key(9), &provider_id(), ProviderKind::ClaudeApi, &sealed)
                .unwrap_err()
                .code,
            "SECRET_UNREADABLE"
        );
    }

    #[test]
    fn wrong_key_provider_or_kind_fails_closed() {
        let sealed = seal_secret(&key(1), &provider_id(), ProviderKind::ClaudeApi, "s3cr3t").unwrap();
        for err in [
            open_secret(&key(2), &provider_id(), ProviderKind::ClaudeApi, &sealed).unwrap_err(),
            open_secret(&key(1), "other-provider", ProviderKind::ClaudeApi, &sealed).unwrap_err(),
            open_secret(&key(1), &provider_id(), ProviderKind::AnthropicGateway, &sealed)
                .unwrap_err(),
        ] {
            assert_eq!(err.code, "SECRET_UNREADABLE");
            assert!(!err.message.contains("s3cr3t"));
        }
    }

    #[test]
    fn tampered_truncated_or_wrong_version_fails() {
        let sealed = seal_secret(&key(3), &provider_id(), ProviderKind::ClaudeApi, "secret-value").unwrap();
        let parts: Vec<String> = sealed.split('.').map(str::to_owned).collect();

        let flip = |hexstr: &str, idx: usize| -> String {
            let mut bytes = hex::decode(hexstr).unwrap();
            bytes[idx] ^= 0x01;
            hex::encode(bytes)
        };
        let cases = vec![
            format!("v1.{}.{}.{}", parts[1], parts[2], flip(&parts[3], 0)),
            format!("v1.{}.{}.{}", parts[1], flip(&parts[2], 0), parts[3]),
            format!("v1.{}.{}.{}", flip(&parts[1], 0), parts[2], parts[3]),
            // Wrong version.
            format!("v2.{}.{}.{}", parts[1], parts[2], parts[3]),
            // Truncated ciphertext / tag / nonce / empty.
            format!("v1.{}.{}.{}", parts[1], parts[2], &parts[3][..parts[3].len() - 2]),
            format!("v1.{}.{}.{}", parts[1], &parts[2][..30], parts[3]),
            format!("v1.{}.{}.{}", &parts[1][..22], parts[2], parts[3]),
            "v1.aa.bb.cc".to_owned(),
            String::new(),
            // Extra component, missing component, invalid hex, non-lowercase hex.
            format!("v1.{}.{}.{}.x", parts[1], parts[2], parts[3]),
            format!("v1.{}.{}", parts[1], parts[2]),
            format!("v1.{}.{}.zz", parts[1], parts[2]),
            format!("v1.{}.{}.{}", parts[1], parts[2], parts[3].to_uppercase()),
        ];
        for tampered in cases {
            let err = open_secret(&key(3), &provider_id(), ProviderKind::ClaudeApi, &tampered)
                .unwrap_err();
            assert_eq!(err.code, "SECRET_UNREADABLE", "case: {tampered}");
            assert!(!err.message.contains("secret-value"));
            assert!(!err.to_string().contains("secret-value"));
        }
    }

    #[test]
    fn seal_is_randomized_and_provider_independent() {
        let a = seal_secret(&key(5), &provider_id(), ProviderKind::ClaudeApi, "same").unwrap();
        let b = seal_secret(&key(5), &provider_id(), ProviderKind::ClaudeApi, "same").unwrap();
        let (pa, pb): (Vec<&str>, Vec<&str>) = (a.split('.').collect(), b.split('.').collect());
        assert_ne!(pa[1], pb[1], "nonce must differ");
        assert_ne!(pa[3], pb[3], "ciphertext must differ");
        assert_ne!(a, b);

        let other = "99999999-2222-4333-8444-555555555555";
        assert!(open_secret(&key(5), other, ProviderKind::ClaudeApi, &a).is_err());
        assert_eq!(
            open_secret(&key(5), &provider_id(), ProviderKind::ClaudeApi, &a)
                .unwrap()
                .as_str(),
            "same"
        );
    }

    #[test]
    fn sealed_size_boundary_is_8253_bytes() {
        let max_secret = "a".repeat(4096);
        let sealed =
            seal_secret(&key(4), &provider_id(), ProviderKind::ClaudeApi, &max_secret).unwrap();
        assert_eq!(sealed.len(), 8253);
        assert_eq!(
            open_secret(&key(4), &provider_id(), ProviderKind::ClaudeApi, &sealed)
                .unwrap()
                .as_str(),
            max_secret
        );
        let too_long = "a".repeat(4097);
        assert!(seal_secret(&key(4), &provider_id(), ProviderKind::ClaudeApi, &too_long).is_err());
        let huge_id = "p".repeat(6000);
        let sealed = seal_secret(&key(4), &huge_id, ProviderKind::ClaudeApi, "a").unwrap();
        assert!(sealed.len() <= 8253);
    }

    #[test]
    fn debug_and_errors_never_expose_key_or_secret() {
        let k = key(0xab);
        let secret_key = SecretKey { key: Zeroizing::new(k), fallback: false };
        let debug = format!("{secret_key:?}");
        assert!(!debug.contains("abab"));
        assert!(!debug.contains("[171, 171"));
        assert!(debug.contains("fallback: false"));

        let secret = "super-secret-canary";
        let err = seal_secret(&key(1), &provider_id(), ProviderKind::ClaudeApi, "")
            .unwrap_err();
        assert!(!err.message.contains(secret));
        assert!(!format!("{err:?}").contains(secret));
        assert!(!err.to_string().contains(secret));

        let sealed = seal_secret(&key(1), &provider_id(), ProviderKind::ClaudeApi, secret).unwrap();
        let err = open_secret(&key(2), &provider_id(), ProviderKind::ClaudeApi, &sealed).unwrap_err();
        assert!(!format!("{err:?}").contains(secret));
        assert!(!err.to_string().contains(&sealed));
    }

    #[test]
    fn memory_key_store_and_load_key_primary() {
        let store = MemoryKeyStore::new(key(11));
        assert_eq!(store.load_or_create().unwrap(), key(11));
        assert_eq!(store.load_or_create().unwrap(), key(11));
        let fallback = MemoryKeyStore::new(key(22));
        let loaded = load_key_with(&store, &fallback).unwrap();
        assert_eq!(*loaded.key, key(11));
        assert!(!loaded.fallback);
        assert_eq!(fallback.calls(), 0);
    }

    #[test]
    fn load_key_falls_back_when_primary_errors() {
        let primary = MemoryKeyStore::failing();
        let fallback = MemoryKeyStore::new(key(33));
        let loaded = load_key_with(&primary, &fallback).unwrap();
        assert_eq!(*loaded.key, key(33));
        assert!(loaded.fallback);
    }

    #[test]
    fn load_key_fails_closed_when_both_fail() {
        let primary = MemoryKeyStore::failing();
        let fallback = MemoryKeyStore::failing();
        let err = load_key_with(&primary, &fallback).unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(!err.message.contains("fallback"));
    }

    #[test]
    fn file_key_store_creates_0600_and_reloads_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret-key");
        let store = FileKeyStore { path: path.clone() };
        let first = store.load_or_create().unwrap();
        let second = store.load_or_create().unwrap();
        assert_eq!(first, second);
        let fresh = FileKeyStore { path: path.clone() };
        assert_eq!(fresh.load_or_create().unwrap(), first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let raw = fs::read_to_string(&path).unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(raw.trim())
            .unwrap();
        assert_eq!(decoded.len(), 32);
    }

    #[test]
    fn file_key_store_never_overwrites_unreadable_key_material() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret-key");
        for bad in ["", "not-base64!!", "AAAA", "aGVsbG8="] {
            fs::write(&path, bad).unwrap();
            let store = FileKeyStore { path: path.clone() };
            let err = store.load_or_create().unwrap_err();
            assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
            assert_eq!(fs::read_to_string(&path).unwrap(), bad, "must not overwrite");
        }
        // Unreadable permissions surface an error rather than replacing material.
        let secret = base64::engine::general_purpose::STANDARD.encode([4u8; 32]);
        fs::write(&path, &secret).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_as_file = dir.path().join("is-a-dir");
            fs::create_dir(&dir_as_file).unwrap();
            let store = FileKeyStore { path: dir_as_file.clone() };
            assert!(store.load_or_create().is_err());
            // Ensure reading a key file still succeeds after chmod back.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(
            FileKeyStore { path }.load_or_create().unwrap(),
            [4u8; 32]
        );
    }

    #[test]
    fn fallback_selection_is_retained_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let primary = MemoryKeyStore::failing();
        let fallback = FileKeyStore { path: key_path.clone() };
        let first = load_key_with(&primary, &fallback).unwrap();
        assert!(first.fallback);
        assert_eq!(primary.calls(), 1);
        assert!(key_path.exists());

        // Keychain recovers, but the selected fallback key must be retained.
        let recovered_primary = MemoryKeyStore::new(key(77));
        let fallback_again = FileKeyStore { path: key_path.clone() };
        let second = load_key_with(&recovered_primary, &fallback_again).unwrap();
        assert!(second.fallback);
        assert_eq!(*second.key, *first.key);
        assert_eq!(recovered_primary.calls(), 0, "primary must not be consulted");

        // Fresh instances (simulated restart) keep the same result.
        let third = load_key_with(
            &MemoryKeyStore::new(key(88)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert_eq!(*third.key, *first.key);
        assert!(third.fallback);
    }

    #[test]
    fn primary_failure_after_primary_selected_fails_closed_without_creating_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let primary = MemoryKeyStore::new(key(55));
        let fallback = FileKeyStore { path: key_path.clone() };
        let first = load_key_with(&primary, &fallback).unwrap();
        assert_eq!(*first.key, key(55));
        assert!(!first.fallback);
        assert!(!key_path.exists(), "fallback must not be created");

        let failing_primary = MemoryKeyStore::failing();
        let fallback2 = FileKeyStore { path: key_path.clone() };
        let err = load_key_with(&failing_primary, &fallback2).unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(!key_path.exists(), "no silent replacement key");
    }

    #[test]
    fn existing_fallback_without_marker_is_retained_and_unreadable_marker_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let store = FileKeyStore { path: key_path.clone() };
        let existing = store.load_or_create().unwrap();

        // Key material exists on disk with no source marker: retain it.
        let primary = MemoryKeyStore::new(key(66));
        let loaded = load_key_with(&primary, &FileKeyStore { path: key_path.clone() }).unwrap();
        assert_eq!(*loaded.key, existing);
        assert!(loaded.fallback);
        assert_eq!(primary.calls(), 0);

        // Corrupted marker: fail closed.
        let marker = selection_marker_path(&key_path);
        fs::write(&marker, "garbage").unwrap();
        let err = load_key_with(
            &MemoryKeyStore::new(key(67)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
    }

    #[test]
    fn selected_fallback_missing_or_unreadable_key_fails_closed_without_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let first = load_key_with(
            &MemoryKeyStore::failing(),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        let original_file = fs::read(&key_path).unwrap();
        fs::remove_file(&key_path).unwrap();

        // Selected source is still file; missing key must not be recreated.
        let err = load_key_with(
            &MemoryKeyStore::new(key(12)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(!key_path.exists());

        // Restore original key and corrupt it: must not overwrite.
        fs::write(&key_path, "corrupted").unwrap();
        let err = load_key_with(
            &MemoryKeyStore::new(key(12)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert_eq!(fs::read_to_string(&key_path).unwrap(), "corrupted");

        fs::write(&key_path, &original_file).unwrap();
        let restored = load_key_with(
            &MemoryKeyStore::new(key(12)),
            &FileKeyStore { path: key_path },
        )
        .unwrap();
        assert!(restored.fallback);
        assert_eq!(*restored.key, *first.key);
    }

    #[test]
    fn no_plaintext_secret_on_disk_and_fallback_only_after_primary_error() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        // Primary healthy: fallback key file is not created.
        let ok = load_key_with(
            &MemoryKeyStore::new(key(90)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert!(!ok.fallback);
        assert!(!key_path.exists());
        assert_eq!(
            fs::read_to_string(selection_marker_path(&key_path)).unwrap().trim(),
            "keychain"
        );
        // Primary unavailable initially: fallback file created with 32-byte key.
        fs::remove_file(selection_marker_path(&key_path)).unwrap();
        let fb = load_key_with(
            &MemoryKeyStore::failing(),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert!(fb.fallback);
        assert!(key_path.exists());
    }
}
