//! Encryption of source credentials at rest.
//!
//! A 256-bit key lives in its own file, outside the store. Each secret is
//! sealed with AES-256-GCM under a fresh random 96-bit nonce, and bound to
//! the source name through the associated data, so a ciphertext copied from
//! one source row to another fails to decrypt.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore;

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
/// Version byte written in front of every ciphertext.
const FORMAT_V1: u8 = 1;

/// A loaded encryption key. Its bytes are never printed.
pub struct Cipher {
    aead: Aes256Gcm,
}

impl std::fmt::Debug for Cipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cipher(<redacted>)")
    }
}

impl Cipher {
    /// Builds a cipher from raw key bytes.
    pub fn from_key(key: &[u8; KEY_LEN]) -> Self {
        let aead = Aes256Gcm::new_from_slice(key).expect("a 32-byte key is valid for AES-256");
        Self { aead }
    }

    /// Loads the key at `path`, creating it with mode 0600 when it does not
    /// exist yet. Returns the cipher and whether the key was created.
    pub fn load_or_create(path: &Path) -> Result<(Self, bool)> {
        if path.exists() {
            return Ok((Self::load(path)?, false));
        }
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        let mut key = [0u8; KEY_LEN];
        rand::rng().fill_bytes(&mut key);
        write_private_file(path, format!("{}\n", hex_encode(&key)).as_bytes())
            .with_context(|| format!("creating key file {}", path.display()))?;
        Ok((Self::from_key(&key), true))
    }

    /// Loads an existing key file.
    pub fn load(path: &Path) -> Result<Self> {
        warn_if_readable_by_others(path, "key file");
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading key file {}", path.display()))?;
        let bytes = hex_decode(text.trim())
            .with_context(|| format!("key file {} is not valid hex", path.display()))?;
        let key: [u8; KEY_LEN] = bytes
            .try_into()
            .map_err(|_| anyhow!("key file {} must hold 32 bytes", path.display()))?;
        Ok(Self::from_key(&key))
    }

    /// Encrypts `plaintext`, binding it to `context` (for example the source name).
    pub fn seal(&self, context: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from(nonce_bytes);
        let sealed = self
            .aead
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: aad(context).as_bytes(),
                },
            )
            .map_err(|_| anyhow!("encryption failed"))?;
        let mut out = Vec::with_capacity(1 + NONCE_LEN + sealed.len());
        out.push(FORMAT_V1);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// Decrypts a value produced by [`Cipher::seal`] with the same `context`.
    pub fn open(&self, context: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < 1 + NONCE_LEN + 16 || sealed[0] != FORMAT_V1 {
            bail!("stored secret has an unknown format");
        }
        let nonce_bytes: [u8; NONCE_LEN] = sealed[1..1 + NONCE_LEN].try_into()?;
        let nonce = Nonce::from(nonce_bytes);
        self.aead
            .decrypt(
                &nonce,
                Payload {
                    msg: &sealed[1 + NONCE_LEN..],
                    aad: aad(context).as_bytes(),
                },
            )
            .map_err(|_| anyhow!("stored secret cannot be decrypted with this key"))
    }
}

fn aad(context: &str) -> String {
    format!("schemacard/v1/source:{context}")
}

/// Creates `dir` (and parents) with mode 0700 on Unix.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    if dir.as_os_str().is_empty() || dir.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
    }
}

fn write_private_file(path: &Path, contents: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

/// Logs a warning when a file holding a secret is readable by group or others.
pub fn warn_if_readable_by_others(path: &Path, what: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path)
            && meta.permissions().mode() & 0o077 != 0
        {
            tracing::warn!(
                "{what} {} is readable by group or others; run chmod 600 on it",
                path.display()
            );
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode(text: &str) -> Result<Vec<u8>> {
    // Slicing below is by byte, so only ASCII text is safe to read.
    // from_str_radix alone would accept a sign such as "+f".
    if !text.bytes().all(|b| b.is_ascii_hexdigit()) || !text.len().is_multiple_of(2) {
        bail!("expected an even number of hex digits");
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(Into::into))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_then_open_round_trips() {
        let cipher = Cipher::from_key(&[7u8; 32]);
        let sealed = cipher
            .seal("shop", b"postgres://ro:secret@db/shop")
            .unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        let opened = cipher.open("shop", &sealed).unwrap();
        assert_eq!(opened, b"postgres://ro:secret@db/shop");
    }

    #[test]
    fn nonces_differ_between_seals() {
        let cipher = Cipher::from_key(&[1u8; 32]);
        assert_ne!(
            cipher.seal("a", b"same").unwrap(),
            cipher.seal("a", b"same").unwrap()
        );
    }

    #[test]
    fn open_fails_with_other_context_key_or_tampering() {
        let cipher = Cipher::from_key(&[2u8; 32]);
        let mut sealed = cipher.seal("shop", b"dsn").unwrap();
        assert!(cipher.open("other", &sealed).is_err());
        assert!(Cipher::from_key(&[3u8; 32]).open("shop", &sealed).is_err());
        let last = sealed.len() - 1;
        sealed[last] ^= 0xff;
        assert!(cipher.open("shop", &sealed).is_err());
        assert!(cipher.open("shop", b"short").is_err());
    }

    #[test]
    fn key_file_is_created_private_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cfg").join("key");
        let (first, created) = Cipher::load_or_create(&path).unwrap();
        assert!(created);
        let sealed = first.seal("x", b"value").unwrap();
        let (second, created_again) = Cipher::load_or_create(&path).unwrap();
        assert!(!created_again);
        assert_eq!(second.open("x", &sealed).unwrap(), b"value");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn malformed_key_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        fs::write(&path, "not-hex").unwrap();
        assert!(Cipher::load(&path).is_err());
        fs::write(&path, "abcd").unwrap();
        assert!(Cipher::load(&path).is_err());
        // Multi-byte characters must be an error, not a panic.
        fs::write(&path, "éé").unwrap();
        assert!(Cipher::load(&path).is_err());
        assert!(hex_decode("+f").is_err());
        assert_eq!(hex_decode("0aFf").unwrap(), vec![0x0a, 0xff]);
    }

    #[test]
    fn debug_output_hides_the_key() {
        let cipher = Cipher::from_key(&[9u8; 32]);
        assert_eq!(format!("{cipher:?}"), "Cipher(<redacted>)");
    }
}
