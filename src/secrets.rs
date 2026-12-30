//! Encryption of the secrets in `connections.json`: the connection URLs, which carry passwords.
//!
//! - Windows: DPAPI (`CryptProtectData`), bound to the Windows user account. Stored as `dpapi:<base64>`.
//! - macOS and Linux: AES-256-GCM. The 256-bit key is random and lives in the Keychain (macOS) or in
//!   the Secret Service (GNOME Keyring, KWallet) on Linux. Stored as `aesgcm:<base64 of nonce + data>`.
//!   Where no Secret Service runs (a server, a Docker container), the key lives in `secret.key` in the
//!   data directory, readable by its owner only. That file only keeps the key apart from the data.
//!
//! A value without one of these prefixes is plain text from an older version. It is read as is and is
//! encrypted at the next save.

use anyhow::Result;
use std::path::Path;

const DPAPI: &str = "dpapi:";
const AES_GCM: &str = "aesgcm:";

/// True when the value is encrypted (by this or another platform's scheme).
pub fn is_sealed(value: &str) -> bool {
    value.starts_with(DPAPI) || value.starts_with(AES_GCM)
}

/// Encrypts a secret for storage in `data_dir`. An empty or already encrypted value stays as is.
pub fn seal(data_dir: &Path, plain: &str) -> Result<String> {
    if plain.is_empty() || is_sealed(plain) {
        return Ok(plain.to_string());
    }
    os::seal(data_dir, plain)
}

/// Decrypts a stored secret. A plain-text value (from an older version) is returned as is.
pub fn open(data_dir: &Path, stored: &str) -> Result<String> {
    if !is_sealed(stored) {
        return Ok(stored.to_string());
    }
    os::open(data_dir, stored)
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

#[cfg(windows)]
mod os {
    use super::{b64, DPAPI};
    use anyhow::{anyhow, bail, Context, Result};
    use base64::Engine;
    use std::path::Path;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    /// Extra input to DPAPI: another program of the same user must know it to decrypt the values.
    const ENTROPY: &[u8] = b"rowveil/connections/v1";

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
    }

    fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: the input blobs point to live slices; DPAPI allocates `out` with LocalAlloc,
        // and it is copied, then freed below.
        let ok = unsafe {
            if protect {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            }
        };
        if ok == 0 {
            bail!(std::io::Error::last_os_error());
        }
        let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { LocalFree(out.pbData as _) };
        Ok(bytes)
    }

    pub fn seal(_data_dir: &Path, plain: &str) -> Result<String> {
        let data = dpapi(plain.as_bytes(), true).context("DPAPI cannot encrypt the connection URL")?;
        Ok(format!("{DPAPI}{}", b64().encode(data)))
    }

    pub fn open(_data_dir: &Path, stored: &str) -> Result<String> {
        let Some(body) = stored.strip_prefix(DPAPI) else {
            bail!("This value was encrypted on macOS or Linux; Windows cannot decrypt it")
        };
        let data = b64().decode(body).context("Damaged encrypted value")?;
        let plain = dpapi(&data, false)
            .context("DPAPI cannot decrypt the value: it was saved by another Windows user or on another computer")?;
        String::from_utf8(plain).map_err(|_| anyhow!("The decrypted value is not text"))
    }
}

#[cfg(not(windows))]
mod os {
    use super::{b64, AES_GCM};
    use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
    use aes_gcm::{Aes256Gcm, Key, Nonce};
    use anyhow::{anyhow, bail, Context, Result};
    use base64::Engine;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    type KeyBytes = [u8; 32];

    /// The key, per data directory: the OS store is asked once per process.
    static CACHE: Mutex<Vec<(PathBuf, KeyBytes)>> = Mutex::new(Vec::new());

    const KEY_FILE: &str = "secret.key";

    pub fn seal(data_dir: &Path, plain: &str) -> Result<String> {
        let key = key(data_dir, true)?.expect("created");
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let data = cipher.encrypt(&nonce, plain.as_bytes()).map_err(|_| anyhow!("Cannot encrypt the connection URL"))?;
        let mut out = nonce.to_vec();
        out.extend(data);
        Ok(format!("{AES_GCM}{}", b64().encode(out)))
    }

    pub fn open(data_dir: &Path, stored: &str) -> Result<String> {
        let Some(body) = stored.strip_prefix(AES_GCM) else {
            bail!("This value was encrypted with Windows DPAPI; it can be decrypted only on that Windows account")
        };
        let data = b64().decode(body).context("Damaged encrypted value")?;
        if data.len() < 12 {
            bail!("Damaged encrypted value");
        }
        let Some(key) = key(data_dir, false)? else {
            bail!("The encryption key is missing (the Keychain / Secret Service entry or {KEY_FILE} was removed)")
        };
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
        let plain = cipher
            .decrypt(Nonce::from_slice(&data[..12]), &data[12..])
            .map_err(|_| anyhow!("Cannot decrypt the value: the encryption key has changed"))?;
        String::from_utf8(plain).map_err(|_| anyhow!("The decrypted value is not text"))
    }

    /// The key for `data_dir`: from the cache, the key file, or the OS store. `create`: make one if none.
    fn key(data_dir: &Path, create: bool) -> Result<Option<KeyBytes>> {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, k)) = cache.iter().find(|(d, _)| d == data_dir) {
            return Ok(Some(*k));
        }
        let found = load_or_create(data_dir, create)?;
        if let Some(k) = found {
            cache.push((data_dir.to_path_buf(), k));
        }
        Ok(found)
    }

    fn decode(text: &str) -> Result<KeyBytes> {
        let v = b64().decode(text.trim()).context("Damaged encryption key")?;
        v.try_into().map_err(|_| anyhow!("Damaged encryption key"))
    }

    fn random_key() -> KeyBytes {
        Aes256Gcm::generate_key(&mut OsRng).into()
    }

    fn load_or_create(data_dir: &Path, create: bool) -> Result<Option<KeyBytes>> {
        let file = data_dir.join(KEY_FILE);
        // A key file made earlier (no OS store then) stays in use: the values depend on it.
        if file.is_file() {
            let text = std::fs::read_to_string(&file).with_context(|| format!("Cannot read {}", file.display()))?;
            return decode(&text).map(Some);
        }
        if !cfg!(test) {
            match store::get(data_dir) {
                Ok(Some(text)) => return decode(&text).map(Some),
                Ok(None) if !create => return Ok(None),
                Ok(None) => {
                    let k = random_key();
                    store::set(data_dir, &b64().encode(k))?;
                    return Ok(Some(k));
                }
                Err(e) if store::FALLBACK_TO_FILE => {
                    tracing::warn!("no OS secret store ({e:#}); the encryption key is kept in {}", file.display());
                }
                Err(e) => return Err(e),
            }
        }
        if !create {
            return Ok(None);
        }
        let k = random_key();
        write_key_file(&file, &b64().encode(k))?;
        Ok(Some(k))
    }

    fn write_key_file(file: &Path, text: &str) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(file)
            .with_context(|| format!("Cannot create {}", file.display()))?;
        f.write_all(text.as_bytes())?;
        Ok(())
    }

    /// The OS secret store: the Keychain on macOS, the Secret Service on Linux and the BSDs.
    mod store {
        use anyhow::{Context, Result};
        use std::path::Path;

        /// macOS: a Keychain error (for example, access denied) stops the save. Linux: no Secret
        /// Service is usual on servers, so the key goes to a file instead.
        pub const FALLBACK_TO_FILE: bool = !cfg!(target_os = "macos");

        fn entry(data_dir: &Path) -> Result<keyring::Entry> {
            keyring::Entry::new("Rowveil", &format!("connections key: {}", data_dir.display()))
                .context("Cannot open the OS secret store")
        }

        pub fn get(data_dir: &Path) -> Result<Option<String>> {
            match entry(data_dir)?.get_password() {
                Ok(s) => Ok(Some(s)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(e).context("Cannot read the encryption key from the OS secret store"),
            }
        }

        pub fn set(data_dir: &Path, text: &str) -> Result<()> {
            entry(data_dir)?.set_password(text).context("Cannot save the encryption key in the OS secret store")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("rowveil-secrets-{}", std::process::id()));
        let url = "postgres://u:p%40ss@h:5432/db";
        let sealed = seal(&dir, url).unwrap();
        assert!(is_sealed(&sealed));
        assert!(!sealed.contains("p%40ss"));
        assert_ne!(sealed, seal(&dir, url).unwrap(), "each value gets its own random part");
        assert_eq!(open(&dir, &sealed).unwrap(), url);
        // Plain text from older versions, empty values and sealed values pass through.
        assert_eq!(open(&dir, url).unwrap(), url);
        assert_eq!(seal(&dir, "").unwrap(), "");
        assert_eq!(seal(&dir, &sealed).unwrap(), sealed);
        // A damaged value is an error, not garbage.
        let mut bad = sealed.clone();
        bad.truncate(bad.len() - 4);
        bad.push_str("AAAA");
        assert!(open(&dir, &bad).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
