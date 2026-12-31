//! Seals the AI keys with a key that is a plain file beside the database. Copy the folder to another PC and they still open.
//! Nothing here depends on the Windows account or on this machine.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, AeadCore, OsRng},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MARK: &str = "k1:";

pub struct Vault(PathBuf);

impl Vault {
    pub fn new(data: &Path) -> Self {
        Self(data.join("keys.key"))
    }

    fn cipher(&self) -> Option<Aes256Gcm> {
        Aes256Gcm::new_from_slice(&B64.decode(fs::read_to_string(&self.0).ok()?.trim()).ok()?).ok()
    }

    /// `others_sealed`: something is sealed already, so a missing key file must not be replaced by a new one.
    pub fn seal(&self, plain: &str, others_sealed: bool) -> Result<String, String> {
        if !self.0.exists() {
            if others_sealed {
                return Err(format!(
                    "The key file {} is missing. Put it back, or remove the saved API keys first.",
                    self.0.display()
                ));
            }
            fs::write(&self.0, B64.encode(Aes256Gcm::generate_key(OsRng))).map_err(|e| e.to_string())?;
        }
        let cipher = self.cipher().ok_or_else(|| format!("The key file {} is damaged.", self.0.display()))?;
        let nonce = Aes256Gcm::generate_nonce(OsRng);
        let body = cipher.encrypt(&nonce, plain.as_bytes()).map_err(|e| e.to_string())?;
        Ok(format!("{MARK}{}", B64.encode([nonce.as_slice(), &body].concat())))
    }

    pub fn open(&self, sealed: &str) -> Option<String> {
        let bytes = B64.decode(sealed.strip_prefix(MARK)?).ok()?;
        let (nonce, body) = bytes.split_at_checked(12)?;
        String::from_utf8(self.cipher()?.decrypt(Nonce::from_slice(nonce), body).ok()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_key_is_never_replaced() {
        let dir = std::env::temp_dir().join(format!("read-vault-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let vault = Vault::new(&dir);
        let sealed = vault.seal("secret", false).unwrap();
        assert_eq!(vault.open(&sealed).as_deref(), Some("secret"));
        fs::remove_file(dir.join("keys.key")).unwrap();
        assert!(vault.seal("other", true).is_err());
        assert_eq!(vault.open(&sealed), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
