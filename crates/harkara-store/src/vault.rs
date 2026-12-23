use crate::{Result, Store, StoreError};
use aws_lc_rs::aead::{Aad, Nonce, RandomizedNonceKey, AES_256_GCM};
use base64::{prelude::BASE64_STANDARD, Engine};
use rusqlite::{params, OptionalExtension};
use zeroize::Zeroizing;

pub type Key = Zeroizing<[u8; 32]>;

/// Where the vault key lives. It must never be in the database.
pub trait KeySource {
    /// Returns the key, creating it on first use.
    fn key(&self) -> std::result::Result<Key, String>;
}

fn random_key() -> std::result::Result<Key, String> {
    let mut key = Key::default();
    aws_lc_rs::rand::fill(&mut *key).map_err(|_| "no random numbers available")?;
    Ok(key)
}

/// The operating system's keychain.
pub struct KeychainKey;

impl KeySource for KeychainKey {
    fn key(&self) -> std::result::Result<Key, String> {
        let entry = keyring::v1::Entry::new("Harkara", "vault-key").map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(text) => {
                let text = Zeroizing::new(text);
                let bytes =
                    Zeroizing::new(BASE64_STANDARD.decode(&*text).map_err(|e| e.to_string())?);
                let key: [u8; 32] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "the stored key is damaged")?;
                Ok(Zeroizing::new(key))
            }
            // Any other error must not replace a key that may still exist.
            Err(keyring::v1::Error::NoEntry) => {
                let key = random_key()?;
                let text = Zeroizing::new(BASE64_STANDARD.encode(*key));
                entry.set_password(&text).map_err(|e| e.to_string())?;
                Ok(key)
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

/// A key that is lost when the program ends.
pub struct MemoryKey(Key);

impl Default for MemoryKey {
    fn default() -> Self {
        Self(random_key().expect("random numbers"))
    }
}

impl KeySource for MemoryKey {
    fn key(&self) -> std::result::Result<Key, String> {
        Ok(self.0.clone())
    }
}

/// Secrets, each encrypted with AES-256-GCM and bound to its name.
pub struct Vault<'a> {
    store: &'a mut Store,
    key: RandomizedNonceKey,
}

impl Store {
    /// Names of the secrets. They are readable without the key.
    pub fn secret_names(&self) -> Result<Vec<String>> {
        let mut q = self.db.prepare("SELECT name FROM vault ORDER BY name")?;
        let rows = q.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn remove_secret(&mut self, name: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM vault WHERE name = ?1", [name])?;
        Ok(())
    }
}

impl<'a> Vault<'a> {
    pub fn open(store: &'a mut Store, source: &dyn KeySource) -> Result<Self> {
        let key = source.key().map_err(StoreError::Vault)?;
        let key = RandomizedNonceKey::new(&AES_256_GCM, &*key)
            .map_err(|_| StoreError::Vault("invalid key".into()))?;
        Ok(Self { store, key })
    }

    pub fn set(&mut self, name: &str, secret: &str) -> Result<()> {
        // Encrypted in place, so the plain text does not stay in memory.
        let mut data = secret.as_bytes().to_vec();
        let nonce = self
            .key
            .seal_in_place_append_tag(Aad::from(name.as_bytes()), &mut data)
            .map_err(|_| StoreError::Vault("could not encrypt".into()))?;
        self.store.db.execute(
            "INSERT INTO vault (name, nonce, secret) VALUES (?1, ?2, ?3)
             ON CONFLICT (name) DO UPDATE SET nonce = excluded.nonce, secret = excluded.secret",
            params![name, nonce.as_ref(), data],
        )?;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>> {
        let sql = "SELECT nonce, secret FROM vault WHERE name = ?1";
        let row = self.store.db.query_row(sql, [name], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?))
        });
        let Some((nonce, data)) = row.optional()? else {
            return Ok(None);
        };
        let failed = || StoreError::Vault(format!("\"{name}\" cannot be decrypted with this key"));
        let mut data = Zeroizing::new(data);
        let nonce = Nonce::try_assume_unique_for_key(&nonce).map_err(|_| failed())?;
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(name.as_bytes()), &mut data)
            .map_err(|_| failed())?;
        let text = std::str::from_utf8(plain).map_err(|_| failed())?;
        Ok(Some(Zeroizing::new(text.to_owned())))
    }

    pub fn names(&self) -> Result<Vec<String>> {
        self.store.secret_names()
    }

    pub fn remove(&mut self, name: &str) -> Result<()> {
        self.store.remove_secret(name)
    }
}
