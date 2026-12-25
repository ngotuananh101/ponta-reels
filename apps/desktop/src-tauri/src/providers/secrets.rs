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

fn key_store_invalid() -> AppError {
    AppError::new("KEY_STORE_INVALID", "Secret key storage contains invalid material")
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

    /// Serializes key source selection and creation. Implementations backed by
    /// files should hold an OS advisory lock for the duration of `run`.
    fn with_selection_lock(
        &self,
        run: &mut dyn FnMut() -> AppResult<SecretKey>,
    ) -> AppResult<SecretKey> {
        run()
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
        .map_err(|_| key_store_invalid())?;
    let key: [u8; KEY_BYTES] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| key_store_invalid())?;
    Ok(key)
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum KeyringLookup {
    Absent,
}

/// Classifies a keyring lookup error: `NoEntry` is reported as absent,
/// existing malformed/ambiguous credentials fail closed as
/// `KEY_STORE_INVALID`, and other (transient backend) failures map to
/// `KEY_STORE_UNAVAILABLE`.
fn keyring_error_class(err: keyring::Error) -> AppResult<KeyringLookup> {
    match err {
        keyring::Error::NoEntry => Ok(KeyringLookup::Absent),
        keyring::Error::BadEncoding(_) | keyring::Error::Ambiguous(_) => Err(key_store_invalid()),
        _ => Err(key_store_unavailable()),
    }
}

/// OS keychain backed store (`keyring`: Linux Secret Service, Windows Credential Manager).
pub struct KeychainStore;

impl KeyStore for KeychainStore {
    fn load_or_create(&self) -> AppResult<[u8; 32]> {
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
            .map_err(|_| key_store_unavailable())?;
        match entry.get_password() {
            Ok(stored) => decode_key(&stored),
            Err(err) => match keyring_error_class(err) {
                Ok(KeyringLookup::Absent) => {
                    let key = random_key();
                    let encoded = Zeroizing::new(
                        base64::engine::general_purpose::STANDARD.encode(key.as_ref()),
                    );
                    entry
                        .set_password(&encoded)
                        .map_err(|_| key_store_unavailable())?;
                    Ok(*key)
                }
                Err(err) => Err(err),
            },
        }
    }

    fn load_existing(&self) -> AppResult<Option<[u8; 32]>> {
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
            .map_err(|_| key_store_unavailable())?;
        match entry.get_password() {
            Ok(stored) => decode_key(&stored).map(Some),
            Err(err) => match keyring_error_class(err) {
                Ok(KeyringLookup::Absent) => Ok(None),
                Err(err) => Err(err),
            },
        }
    }
}

/// 0600 file fallback store used only when the primary keychain is unavailable.
pub struct FileKeyStore {
    pub path: PathBuf,
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

fn selection_marker_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".source")
}

fn marker_temp_path(marker: &Path) -> PathBuf {
    sibling_with_suffix(marker, ".tmp")
}

fn lock_path(path: &Path) -> PathBuf {
    sibling_with_suffix(path, ".lock")
}

#[cfg(test)]
fn lock_path_for_test(path: &Path) -> PathBuf {
    lock_path(path)
}

#[cfg(test)]
fn fail_next_marker_write(marker: &Path) -> PathBuf {
    let tmp = marker_temp_path(marker);
    fs::create_dir(&tmp).unwrap();
    tmp
}

/// For stores using the default no-op selection lock, record and verify the
/// selected source before returning so concurrent first launches cannot both
/// observe "unselected" and write opposite markers.
fn settle_selection<F: KeyStore>(fallback: &F, selected: &SecretKey) -> AppResult<()> {
    let source = if selected.fallback {
        KeySource::File
    } else {
        KeySource::Keychain
    };
    fallback.mark_selected(source)?;
    match fallback.selected_source()? {
        Some(seen) if seen != source => Err(key_store_unavailable()),
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn tighten_regular_file_0600(file: &fs::File) -> AppResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = file.metadata().map_err(|_| key_store_unavailable())?;
    if !meta.file_type().is_file() {
        return Err(key_store_invalid());
    }
    if meta.permissions().mode() & 0o777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| key_store_unavailable())?;
        let after = file.metadata().map_err(|_| key_store_unavailable())?;
        if after.permissions().mode() & 0o777 != 0o600 {
            return Err(key_store_invalid());
        }
    }
    Ok(())
}

/// Opens an existing regular file without following symlinks. Returns `None`
/// when the path does not exist.
fn open_existing_regular(path: &Path) -> AppResult<Option<fs::File>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(key_store_unavailable()),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(key_store_invalid());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|_| key_store_unavailable())?;
    let file_type = file.metadata().map_err(|_| key_store_unavailable())?;
    if !file_type.file_type().is_file() {
        return Err(key_store_invalid());
    }
    #[cfg(unix)]
    tighten_regular_file_0600(&file)?;
    Ok(Some(file))
}

fn read_existing_marker(path: &Path) -> AppResult<Option<KeySource>> {
    let mut file = match open_existing_regular(path)? {
        Some(file) => file,
        None => return Ok(None),
    };
    let mut content = String::new();
    std::io::Read::read_to_string(&mut file, &mut content)
        .map_err(|_| key_store_unavailable())?;
    match content.trim() {
        "file" => Ok(Some(KeySource::File)),
        "keychain" => Ok(Some(KeySource::Keychain)),
        _ => Err(key_store_invalid()),
    }
}

impl FileKeyStore {
    fn load_or_create_with_completion<W>(&self, complete: W) -> AppResult<[u8; 32]>
    where
        W: FnOnce(&Path, &mut fs::File, &str) -> AppResult<()>,
    {
        if let Some(key) = Self::read_existing(&self.path)? {
            return Ok(key);
        }
        Self::ensure_parent(&self.path)?;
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
                    .ok_or_else(key_store_invalid);
            }
            Err(_) => return Err(key_store_unavailable()),
        };
        if let Err(err) = complete(&self.path, &mut file, &encoded) {
            drop(file);
            let _ = fs::remove_file(&self.path);
            return Err(err);
        }
        Ok(*key)
    }

    fn read_existing(path: &Path) -> AppResult<Option<[u8; KEY_BYTES]>> {
        let mut file = match open_existing_regular(path)? {
            Some(file) => file,
            None => return Ok(None),
        };
        let mut raw = String::new();
        std::io::Read::read_to_string(&mut file, &mut raw)
            .map_err(|_| key_store_unavailable())?;
        decode_key(&raw).map(Some)
    }

    fn ensure_parent(path: &Path) -> AppResult<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent).map_err(|_| key_store_unavailable())?;
            }
        }
        Ok(())
    }

    fn clear_stale_marker_temp(tmp: &Path) -> AppResult<()> {
        match fs::symlink_metadata(tmp) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
                Err(key_store_unavailable())
            }
            Ok(_) => fs::remove_file(tmp).map_err(|_| key_store_unavailable()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(key_store_unavailable()),
        }
    }

    fn write_marker_atomic(&self, marker: &Path, content: &str) -> AppResult<()> {
        Self::ensure_parent(marker)?;
        let tmp = marker_temp_path(marker);
        Self::clear_stale_marker_temp(&tmp)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).map_err(|_| key_store_unavailable())?;
        let write_result = (|| -> AppResult<()> {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))
                    .map_err(|_| key_store_unavailable())?;
                let mode = file
                    .metadata()
                    .map_err(|_| key_store_unavailable())?
                    .permissions()
                    .mode()
                    & 0o777;
                if mode != 0o600 {
                    return Err(key_store_unavailable());
                }
            }
            file.write_all(content.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|_| key_store_unavailable())
        })();
        if let Err(err) = write_result {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        drop(file);
        if fs::rename(&tmp, marker).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err(key_store_unavailable());
        }
        Ok(())
    }
}

struct SelectionLock(fs::File);

impl Drop for SelectionLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn acquire_selection_lock(path: &Path) -> AppResult<SelectionLock> {
    FileKeyStore::ensure_parent(path)?;
    let lock_path = lock_path(path);
    // Reject an existing symlink or non-regular lock path before opening.
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) if meta.file_type().is_dir() || meta.file_type().is_symlink() => {
            return Err(key_store_unavailable());
        }
        Ok(meta) if !meta.file_type().is_file() => return Err(key_store_unavailable()),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(key_store_unavailable()),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&lock_path).map_err(|_| key_store_unavailable())?;
    let meta = file.metadata().map_err(|_| key_store_unavailable())?;
    if !meta.file_type().is_file() {
        return Err(key_store_unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| key_store_unavailable())?;
        }
    }
    file.lock().map_err(|_| key_store_unavailable())?;
    Ok(SelectionLock(file))
}

fn complete_key_file(_path: &Path, file: &mut fs::File, encoded: &str) -> AppResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|_| key_store_unavailable())?;
        let mode = file
            .metadata()
            .map_err(|_| key_store_unavailable())?
            .permissions()
            .mode()
            & 0o777;
        if mode != 0o600 {
            return Err(key_store_unavailable());
        }
    }
    file.write_all(encoded.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.sync_all())
        .map_err(|_| key_store_unavailable())
}

impl KeyStore for FileKeyStore {
    fn load_or_create(&self) -> AppResult<[u8; 32]> {
        self.load_or_create_with_completion(complete_key_file)
    }

    fn load_existing(&self) -> AppResult<Option<[u8; 32]>> {
        Self::read_existing(&self.path)
    }

    fn has_existing_key(&self) -> AppResult<bool> {
        let meta = match fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(key_store_unavailable()),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(key_store_invalid());
        }
        Ok(true)
    }

    fn selected_source(&self) -> AppResult<Option<KeySource>> {
        read_existing_marker(&selection_marker_path(&self.path))
    }

    fn mark_selected(&self, source: KeySource) -> AppResult<()> {
        let marker = selection_marker_path(&self.path);
        if let Some(existing) = read_existing_marker(&marker)? {
            if existing == source {
                return Ok(());
            }
            return Err(key_store_invalid());
        }
        let content = match source {
            KeySource::File => "file\n",
            KeySource::Keychain => "keychain\n",
        };
        self.write_marker_atomic(&marker, content)
    }

    fn with_selection_lock(
        &self,
        run: &mut dyn FnMut() -> AppResult<SecretKey>,
    ) -> AppResult<SecretKey> {
        let _lock = acquire_selection_lock(&self.path)?;
        run()
    }
}

fn load_key_locked<K: KeyStore, F: KeyStore>(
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
    let loaded = match selected {
        Some(KeySource::File) => {
            let key = fallback
                .load_existing()?
                .ok_or_else(key_store_unavailable)?;
            SecretKey {
                key: Zeroizing::new(key),
                fallback: true,
            }
        }
        Some(KeySource::Keychain) => {
            let key = primary
                .load_existing()?
                .ok_or_else(key_store_unavailable)?;
            SecretKey {
                key: Zeroizing::new(key),
                fallback: false,
            }
        }
        None => match primary.load_or_create() {
            Ok(key) => {
                fallback.mark_selected(KeySource::Keychain)?;
                SecretKey {
                    key: Zeroizing::new(key),
                    fallback: false,
                }
            }
            // Only transient/unavailable primary storage permits fallback;
            // invalid or unreadable existing material fails closed.
            Err(err) if err.code == "KEY_STORE_UNAVAILABLE" => {
                let key = fallback.load_or_create()?;
                fallback.mark_selected(KeySource::File)?;
                SecretKey {
                    key: Zeroizing::new(key),
                    fallback: true,
                }
            }
            Err(err) => return Err(err),
        },
    };
    settle_selection(fallback, &loaded)?;
    Ok(loaded)
}

/// Loads the provider secret key: uses `primary`, falling back to `fallback`
/// only when no source has been selected yet and `primary` is unavailable.
/// Selection and creation are serialized through the fallback store's OS
/// advisory lock. The selected source is retained across restarts; a
/// previously selected source whose key is missing or unreadable fails closed
/// and never creates a new key.
pub fn load_key_with<K: KeyStore, F: KeyStore>(
    primary: &K,
    fallback: &F,
) -> AppResult<SecretKey> {
    fallback.with_selection_lock(&mut || load_key_locked(primary, fallback))
}

#[cfg(test)]
pub struct MemoryKeyStore {
    key: Option<[u8; 32]>,
    invalid: bool,
    calls: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl MemoryKeyStore {
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            key: Some(key),
            invalid: false,
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub fn failing() -> Self {
        Self {
            key: None,
            invalid: false,
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub fn invalid() -> Self {
        Self {
            key: None,
            invalid: true,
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
        if self.invalid {
            return Err(key_store_invalid());
        }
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
            assert_eq!(err.code, "KEY_STORE_INVALID");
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
        assert_eq!(err.code, "KEY_STORE_INVALID");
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
        assert_eq!(err.code, "KEY_STORE_INVALID");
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

    #[test]
    fn concurrent_first_load_creates_single_fallback_key() {
        for _ in 0..8 {
            use std::sync::{Arc, Barrier};
            let dir = tempfile::tempdir().unwrap();
            let key_path = dir.path().join("provider-secret-key");
            let threads = 8;
            let barrier = Arc::new(Barrier::new(threads));
            let results: Vec<([u8; 32], bool)> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..threads)
                    .map(|_| {
                        let barrier = Arc::clone(&barrier);
                        let key_path = key_path.clone();
                        scope.spawn(move || {
                            barrier.wait();
                            let loaded = load_key_with(
                                &MemoryKeyStore::failing(),
                                &FileKeyStore { path: key_path },
                            )
                            .unwrap();
                            (*loaded.key, loaded.fallback)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            for (loaded, fallback) in &results {
                assert!(*fallback);
                assert_eq!(loaded, &results[0].0);
            }
            assert_eq!(
                fs::read_to_string(selection_marker_path(&key_path)).unwrap(),
                "file\n"
            );
            let names: Vec<String> = fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                names.iter().filter(|n| n.ends_with(".tmp") || n.contains(".tmp-")).count(),
                0,
                "no temp files left: {names:?}"
            );
        }
    }

    #[test]
    fn concurrent_first_load_with_healthy_keychain_selects_single_source() {
        for _ in 0..8 {            use std::sync::{Arc, Barrier};
            let dir = tempfile::tempdir().unwrap();
            let key_path = dir.path().join("provider-secret-key");
            let primary = MemoryKeyStore::new(key(91));
            let threads = 8;
            let barrier = Arc::new(Barrier::new(threads));
            let results: Vec<([u8; 32], bool)> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..threads)
                    .map(|_| {
                        let barrier = Arc::clone(&barrier);
                        let key_path = key_path.clone();
                        let primary = &primary;
                        scope.spawn(move || {
                            barrier.wait();
                            let loaded =
                                load_key_with(primary, &FileKeyStore { path: key_path }).unwrap();
                            (*loaded.key, loaded.fallback)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            for (loaded, fallback) in &results {
                assert!(!*fallback);
                assert_eq!(loaded, &key(91));
            }
            assert_eq!(
                primary.calls() as u32,
                threads as u32,
                "each concurrent caller consults the primary keychain exactly once"
            );
            assert!(!key_path.exists());
            assert_eq!(
                fs::read_to_string(selection_marker_path(&key_path)).unwrap(),
                "keychain\n"
            );
        }
    }

    #[test]
    fn existing_marker_is_used_without_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let first = load_key_with(
            &MemoryKeyStore::failing(),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        let marker = selection_marker_path(&key_path);
        let marker_meta = fs::metadata(&marker).unwrap();
        let key_meta = fs::metadata(&key_path).unwrap();
        #[cfg(unix)]
        let marker_ino = {
            use std::os::unix::fs::MetadataExt;
            marker_meta.ino()
        };
        #[cfg(unix)]
        let key_ino = {
            use std::os::unix::fs::MetadataExt;
            key_meta.ino()
        };

        let again = load_key_with(
            &MemoryKeyStore::new(key(44)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert!(again.fallback);
        assert_eq!(*again.key, *first.key);
        let marker_after = fs::metadata(&marker).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            assert_eq!(marker_after.ino(), marker_ino, "marker must not be rewritten");
            assert_eq!(fs::metadata(&key_path).unwrap().ino(), key_ino);
            assert_eq!(marker_after.permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(fs::read_to_string(&marker).unwrap(), "file\n");
    }

    #[test]
    fn marker_written_atomically_with_0600_and_no_temp_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let loaded = load_key_with(
            &MemoryKeyStore::new(key(31)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert!(!loaded.fallback);
        let marker = selection_marker_path(&key_path);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "keychain\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&marker).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|n| n == "provider-secret-key.source"
                || n == "provider-secret-key.lock"),
            "unexpected files: {names:?}"
        );
    }

    #[test]
    fn marker_write_failure_retains_existing_key_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let marker = selection_marker_path(&key_path);
        let blocker = fail_next_marker_write(&marker);
        let err = load_key_with(
            &MemoryKeyStore::failing(),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(key_path.exists(), "key created before marker failure");
        assert!(!marker.exists());
        fs::remove_dir(&blocker).unwrap();
        let raw = fs::read_to_string(&key_path).unwrap();
        let created: [u8; 32] = base64::engine::general_purpose::STANDARD
            .decode(raw.trim())
            .unwrap()
            .try_into()
            .unwrap();

        let retry = load_key_with(
            &MemoryKeyStore::failing(),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert!(retry.fallback);
        assert_eq!(*retry.key, created, "existing key must be retained");
        assert_eq!(fs::read_to_string(&marker).unwrap(), "file\n");
        assert_eq!(fs::read_to_string(&key_path).unwrap(), raw);

        // Keychain-selected marker failure also recovers on retry with same key.
        let key2 = dir.path().join("keychain-key");
        let marker2 = selection_marker_path(&key2);
        let blocker2 = fail_next_marker_write(&marker2);
        let primary = MemoryKeyStore::new(key(21));
        let err = load_key_with(&primary, &FileKeyStore { path: key2.clone() }).unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(!marker2.exists());
        assert!(!key2.exists());
        fs::remove_dir(&blocker2).unwrap();
        let retry = load_key_with(&primary, &FileKeyStore { path: key2.clone() }).unwrap();
        assert!(!retry.fallback);
        assert_eq!(*retry.key, key(21));
        assert_eq!(fs::read_to_string(&marker2).unwrap(), "keychain\n");
    }

    #[test]
    fn invalid_primary_key_material_fails_closed_without_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let primary = MemoryKeyStore::invalid();
        let err = load_key_with(&primary, &FileKeyStore { path: key_path.clone() }).unwrap_err();
        assert_eq!(err.code, "KEY_STORE_INVALID");
        assert_eq!(primary.calls(), 1);
        assert!(!key_path.exists(), "fallback must not be created");
        assert!(!selection_marker_path(&key_path).exists());
    }

    #[test]
    fn lock_failure_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let lock_path = lock_path_for_test(&key_path);
        fs::create_dir(&lock_path).unwrap();
        let err = load_key_with(
            &MemoryKeyStore::new(key(51)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(!key_path.exists());
        assert!(!selection_marker_path(&key_path).exists());
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlink_key_and_marker_are_rejected() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target-key");
        let valid = base64::engine::general_purpose::STANDARD.encode([8u8; 32]);
        fs::write(&target, format!("{valid}\n")).unwrap();
        let key_path = dir.path().join("provider-secret-key");
        symlink(&target, &key_path).unwrap();
        let store = FileKeyStore { path: key_path.clone() };
        assert_eq!(store.load_or_create().unwrap_err().code, "KEY_STORE_INVALID");
        assert_eq!(store.load_existing().unwrap_err().code, "KEY_STORE_INVALID");
        assert_eq!(store.has_existing_key().unwrap_err().code, "KEY_STORE_INVALID");
        assert!(fs::symlink_metadata(&key_path).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), format!("{valid}\n"));
        assert!(!selection_marker_path(&key_path).exists());

        // Symlink marker must be rejected without following or replacing it.
        let key_path2 = dir.path().join("provider-secret-key-2");
        let marker = selection_marker_path(&key_path2);
        let marker_target = dir.path().join("marker-target");
        fs::write(&marker_target, "file\n").unwrap();
        symlink(&marker_target, &marker).unwrap();
        let err = load_key_with(
            &MemoryKeyStore::new(key(52)),
            &FileKeyStore { path: key_path2.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_INVALID");
        assert!(fs::symlink_metadata(&marker).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&marker_target).unwrap(), "file\n");
        assert!(!key_path2.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unix_non_regular_key_and_marker_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        fs::create_dir(&key_path).unwrap();
        let store = FileKeyStore { path: key_path.clone() };
        assert_eq!(store.load_or_create().unwrap_err().code, "KEY_STORE_INVALID");
        assert_eq!(store.load_existing().unwrap_err().code, "KEY_STORE_INVALID");
        assert_eq!(store.has_existing_key().unwrap_err().code, "KEY_STORE_INVALID");

        let key_path2 = dir.path().join("provider-secret-key-2");
        let marker = selection_marker_path(&key_path2);
        fs::create_dir(&marker).unwrap();
        let err = load_key_with(
            &MemoryKeyStore::failing(),
            &FileKeyStore { path: key_path2.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_INVALID");
        assert!(!key_path2.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unix_loose_existing_key_and_marker_permissions_are_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let valid = base64::engine::general_purpose::STANDARD.encode([6u8; 32]);
        fs::write(&key_path, format!("{valid}\n")).unwrap();
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).unwrap();
        let store = FileKeyStore { path: key_path.clone() };
        assert_eq!(store.load_or_create().unwrap(), [6u8; 32]);
        assert_eq!(
            fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let loaded = load_key_with(
            &MemoryKeyStore::new(key(53)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert!(loaded.fallback);
        assert_eq!(*loaded.key, [6u8; 32]);
        let marker = selection_marker_path(&key_path);
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o644)).unwrap();
        let reloaded = load_key_with(
            &MemoryKeyStore::new(key(54)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert_eq!(*reloaded.key, [6u8; 32]);
        assert_eq!(
            fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn keyring_error_classification_maps_existing_invalid_material() {
        let io = || std::io::Error::other("backend down");
        assert_eq!(
            keyring_error_class(keyring::Error::BadEncoding(vec![0xff, 0xfe])).unwrap_err().code,
            "KEY_STORE_INVALID"
        );
        assert_eq!(
            keyring_error_class(keyring::Error::Ambiguous(Vec::new()))
                .unwrap_err()
                .code,
            "KEY_STORE_INVALID"
        );
        assert_eq!(
            keyring_error_class(keyring::Error::PlatformFailure(Box::new(io())))
                .unwrap_err()
                .code,
            "KEY_STORE_UNAVAILABLE"
        );
        assert_eq!(
            keyring_error_class(keyring::Error::NoStorageAccess(Box::new(io())))
                .unwrap_err()
                .code,
            "KEY_STORE_UNAVAILABLE"
        );
        assert_eq!(
            keyring_error_class(keyring::Error::NoEntry).unwrap(),
            KeyringLookup::Absent
        );
    }

    #[test]
    fn stale_marker_temp_file_is_cleared_and_retry_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let marker = selection_marker_path(&key_path);
        let stale_tmp = marker_temp_path(&marker);
        fs::write(&stale_tmp, b"partial").unwrap();
        let loaded = load_key_with(
            &MemoryKeyStore::new(key(71)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap();
        assert!(!loaded.fallback);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "keychain\n");
        assert!(!stale_tmp.exists(), "stale temp must be cleared");

        // First attempt after a stale temp left by a failed marker write self-heals.
        let dir2 = tempfile::tempdir().unwrap();
        let key_path2 = dir2.path().join("provider-secret-key");
        let marker2 = selection_marker_path(&key_path2);
        let stale_tmp2 = marker_temp_path(&marker2);
        fs::write(&stale_tmp2, b"partial").unwrap();
        let loaded2 = load_key_with(
            &MemoryKeyStore::failing(),
            &FileKeyStore { path: key_path2.clone() },
        )
        .unwrap();
        assert!(loaded2.fallback);
        assert_eq!(fs::read_to_string(&marker2).unwrap(), "file\n");
        assert!(!stale_tmp2.exists());
        let reloaded = load_key_with(
            &MemoryKeyStore::new(key(72)),
            &FileKeyStore { path: key_path2.clone() },
        )
        .unwrap();
        assert_eq!(*reloaded.key, *loaded2.key);
        assert!(reloaded.fallback);
    }

    #[test]
    fn unsafe_stale_marker_temp_path_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let marker = selection_marker_path(&key_path);
        let tmp = marker_temp_path(&marker);
        fs::create_dir(&tmp).unwrap();
        let err = load_key_with(
            &MemoryKeyStore::new(key(73)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(!marker.exists());
        assert!(!key_path.exists());
        assert!(tmp.is_dir(), "unsafe temp path must not be removed");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_marker_temp_is_rejected_without_following() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("provider-secret-key");
        let marker = selection_marker_path(&key_path);
        let tmp = marker_temp_path(&marker);
        let victim = dir.path().join("victim");
        fs::write(&victim, "keep me\n").unwrap();
        symlink(&victim, &tmp).unwrap();
        let err = load_key_with(
            &MemoryKeyStore::new(key(74)),
            &FileKeyStore { path: key_path.clone() },
        )
        .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
        assert!(fs::symlink_metadata(&tmp).unwrap().file_type().is_symlink());
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn load_or_create_failure_after_create_removes_empty_key_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("provider-secret-key");
        let store = FileKeyStore { path: target.clone() };
        // Exercise the production create path with a completion failure injected
        // at the mode/write step: the partial file must be removed so retry works.
        let err = store
            .load_or_create_with_completion(|_path, _file, _encoded| Err(key_store_unavailable()))
            .unwrap_err();
        assert_eq!(err.code, "KEY_STORE_UNAVAILABLE");
        assert!(!target.exists(), "failed creation must not leave empty key file");

        let key = store.load_or_create().unwrap();
        assert_eq!(store.load_or_create().unwrap(), key);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
