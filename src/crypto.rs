//! Authenticated encryption, plus secret storage in the login keychain.
use anyhow::{Result, anyhow, bail};
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload},
};

pub type Key = [u8; 32];
const NONCE: usize = 24;

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no randomness available: {e}"))?;
    Ok(b)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `context` is authenticated, so a sealed value cannot be moved elsewhere.
pub fn seal(key: &Key, context: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<NONCE>()?;
    let sealed = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(&nonce.into(), Payload { msg: data, aad: context })
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok([nonce.as_slice(), &sealed].concat())
}

pub fn open(key: &Key, context: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < NONCE {
        bail!("encrypted data is truncated");
    }
    let (nonce, sealed) = data.split_at(NONCE);
    let nonce: [u8; NONCE] = nonce.try_into()?;
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(&nonce.into(), Payload { msg: sealed, aad: context })
        .map_err(|_| anyhow!("cannot decrypt: wrong key or damaged data"))
}

/// Derives a key from a passphrase with Argon2id.
pub fn derive(passphrase: &str, salt: &[u8]) -> Result<Key> {
    let params = argon2::Params::new(64 * 1024, 3, 1, Some(32)).map_err(|e| anyhow!("{e}"))?;
    let mut key = [0u8; 32];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|e| anyhow!("{e}"))?;
    Ok(key)
}

/// Named secrets in the login keychain.
pub mod keychain {
    use super::*;
    const SERVICE: &str = "Pst clipboard manager";
    #[cfg(not(debug_assertions))]
    const NOT_FOUND: i32 = -25300;

    // Debug builds and tests never touch the real keychain.
    #[cfg(debug_assertions)]
    fn path(name: &str) -> Result<std::path::PathBuf> {
        Ok(crate::config::data_dir()?.join(format!("debug-key-{name}")))
    }

    #[cfg(debug_assertions)]
    pub fn get(name: &str) -> Result<Option<Vec<u8>>> {
        match std::fs::read(path(name)?) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    #[cfg(debug_assertions)]
    pub fn set(name: &str, value: &[u8]) -> Result<()> {
        let _ = SERVICE;
        Ok(std::fs::write(path(name)?, value)?)
    }

    #[cfg(not(debug_assertions))]
    pub fn get(name: &str) -> Result<Option<Vec<u8>>> {
        match security_framework::passwords::get_generic_password(SERVICE, name) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(anyhow!("cannot read {name} from the keychain: {e}")),
        }
    }
    #[cfg(not(debug_assertions))]
    pub fn set(name: &str, value: &[u8]) -> Result<()> {
        security_framework::passwords::set_generic_password(SERVICE, name, value)
            .map_err(|e| anyhow!("cannot write {name} to the keychain: {e}"))
    }

    pub fn key(name: &str) -> Result<Option<Key>> {
        get(name)?.map(|v| v.try_into().map_err(|_| anyhow!("{name} in the keychain is damaged"))).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper_detection() {
        let key = random::<32>().unwrap();
        let mut sealed = seal(&key, b"a", b"hello").unwrap();
        assert_eq!(open(&key, b"a", &sealed).unwrap(), b"hello");
        assert!(open(&key, b"b", &sealed).is_err());
        *sealed.last_mut().unwrap() ^= 1;
        assert!(open(&key, b"a", &sealed).is_err());
        assert!(open(&key, b"a", b"short").is_err());
    }

    #[test]
    fn derivation_depends_on_salt_and_passphrase() {
        let a = derive("one", b"0123456789abcdef").unwrap();
        assert_eq!(a, derive("one", b"0123456789abcdef").unwrap());
        assert_ne!(a, derive("two", b"0123456789abcdef").unwrap());
        assert_ne!(a, derive("one", b"fedcba9876543210").unwrap());
    }
}
