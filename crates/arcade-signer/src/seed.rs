//! The seed file. The phrase is encrypted with XChaCha20-Poly1305 under a random key in
//! `signer.key`. Both files, and the directory, are readable by this user only.
//!
//! An existing wallet is copied out of arcade.mdbx the first time the signer starts, and again
//! when the user switches accounts. The copy in the database is not deleted: the rest of
//! arcaded still reads it, and a failed copy must not be the only copy.
//!
//! The account's path scheme (arcade_wallet::keys::Paths) is sealed with the words (arcade_wallet::keys::stored_phrase:
//! no mark = shared, as every seed written before schemes), so the signer derives the same keys arcaded does, reads the
//! scheme once with the seed, and a signer from before the standard scheme can't open a standard seed at all.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use arcade_wallet::keys::Paths;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"ARCSIG01";

pub struct SeedStore {
    dir: PathBuf,
}

impl SeedStore {
    pub fn open(home: &Path) -> Result<SeedStore, String> {
        let dir = crate::signer_dir(home);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        arcade_app::restrict_to_owner(&dir, 0o700).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(SeedStore { dir })
    }

    pub fn has_wallet(&self) -> bool {
        self.dir.join("wallet.seed").is_file() && self.dir.join("signer.key").is_file()
    }

    pub fn account(&self) -> String {
        std::fs::read_to_string(self.dir.join("account")).unwrap_or_default().trim().to_string()
    }

    /// The path scheme of the seed held (Shared when its words carry no mark, or there is no seed).
    pub fn paths(&self) -> Paths {
        self.words().map(|(_, p)| p).unwrap_or_default()
    }

    /// The coin type the seed held derives with on chain `p`.
    pub fn coin_type(&self, p: &arcade_chain::params::ChainParams) -> u32 {
        arcade_wallet::keys::coin_type(p, self.paths())
    }

    /// Write `phrase` for `account` ("" is this arcade's own wallet), its keys on scheme `paths`. Replaces a previous copy.
    pub fn import(&self, account: &str, phrase: &str, paths: Paths) -> Result<(), String> {
        let phrase = arcade_wallet::keys::check_phrase(phrase).map_err(|e| e.to_string())?;
        self.write(account, phrase.as_bytes(), paths)
    }

    /// Take the phrase of the account in use from the arcade database, when we do not already
    /// hold that exact phrase. Returns whether the seed file was written. The database is left
    /// unchanged.
    pub fn adopt(&self, home: &Path) -> Result<bool, String> {
        let Some((account, phrase, paths)) = arcade_app::AppDb::read_active_phrase(home).map_err(|e| e.to_string())? else {
            return Ok(false);
        };
        if self.has_wallet() && self.account() == account && self.paths() == paths {
            if let Ok((have, _)) = self.words() {
                if have.as_str() == phrase {
                    return Ok(false);
                }
            }
        }
        self.import(&account, &phrase, paths)?;
        Ok(true)
    }

    /// The BIP39 seed, for the moment of an approval. The caller drops it to lock.
    pub fn unlock_seed(&self) -> Result<Zeroizing<[u8; 64]>, String> {
        self.unlock().map(|(seed, _)| seed)
    }

    /// The BIP39 seed and its path scheme, read together from the one sealed record.
    pub fn unlock(&self) -> Result<(Zeroizing<[u8; 64]>, Paths), String> {
        let (words, paths) = self.words()?;
        Ok((arcade_wallet::keys::seed_from_phrase(&words).map_err(|e| e.to_string())?, paths))
    }

    /// The words (without the scheme's mark) and their scheme. A `paths` file beside the seed (written by test builds
    /// of the standard scheme) still says Standard for words with no mark.
    fn words(&self) -> Result<(Zeroizing<String>, Paths), String> {
        let text = self.phrase()?;
        let (words, mut paths) = arcade_wallet::keys::read_stored_phrase(&text);
        if paths == Paths::Shared {
            paths = std::fs::read_to_string(self.dir.join("paths")).ok().and_then(|s| Paths::from_id(&s)).unwrap_or_default();
        }
        Ok((Zeroizing::new(words.to_string()), paths))
    }

    fn phrase(&self) -> Result<Zeroizing<String>, String> {
        let key = self.key()?;
        let blob = std::fs::read(self.dir.join("wallet.seed")).map_err(|e| format!("reading the seed file: {e}"))?;
        if blob.len() < MAGIC.len() + 24 || &blob[..MAGIC.len()] != MAGIC {
            return Err("the seed file is not one this signer wrote".into());
        }
        let nonce: [u8; 24] = blob[MAGIC.len()..MAGIC.len() + 24].try_into().unwrap();
        let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| "the signer key is not usable".to_string())?;
        let plain = cipher.decrypt(&XNonce::from(nonce), &blob[MAGIC.len() + 24..]).map_err(|_| "the seed file does not open with this signer key".to_string())?;
        let text = String::from_utf8(plain).map_err(|_| "the seed file is damaged".to_string())?;
        Ok(Zeroizing::new(text))
    }

    fn key(&self) -> Result<Zeroizing<Vec<u8>>, String> {
        let p = self.dir.join("signer.key");
        if !p.exists() {
            let k = random_key();
            arcade_app::write_private(&p, &k).map_err(|e| format!("writing the signer key: {e}"))?;
            return Ok(Zeroizing::new(k.to_vec()));
        }
        let k = std::fs::read(&p).map_err(|e| format!("reading the signer key: {e}"))?;
        if k.len() != 32 {
            return Err("the signer key is damaged".into());
        }
        Ok(Zeroizing::new(k))
    }

    fn write(&self, account: &str, phrase: &[u8], paths: Paths) -> Result<(), String> {
        let key = self.key()?;
        let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| "the signer key is not usable".to_string())?;
        let mut nonce = [0u8; 24];
        fill_random(&mut nonce);
        let sealed = Zeroizing::new(arcade_wallet::keys::stored_phrase(std::str::from_utf8(phrase).map_err(|_| "the words are not text".to_string())?, paths));
        let ct = cipher.encrypt(&XNonce::from(nonce), sealed.as_bytes()).map_err(|_| "the seed could not be sealed".to_string())?;
        let mut blob = Vec::with_capacity(MAGIC.len() + 24 + ct.len());
        blob.extend_from_slice(MAGIC);
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ct);
        let seed = self.dir.join("wallet.seed");
        let account_path = self.dir.join("account");
        let paths_path = self.dir.join("paths");
        let _ = std::fs::remove_file(&seed);
        let _ = std::fs::remove_file(&account_path);
        let _ = std::fs::remove_file(&paths_path); // the scheme is sealed with the words now
        arcade_app::write_private(&seed, &blob).map_err(|e| format!("writing the seed file: {e}"))?;
        arcade_app::write_private(&account_path, account.as_bytes()).map_err(|e| format!("writing the account file: {e}"))?;
        arcade_app::restrict_to_owner(&seed, 0o600).map_err(|e| e.to_string())?;
        arcade_app::restrict_to_owner(&self.dir.join("signer.key"), 0o600).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Put `phrase` in `home`'s signer directory for the arcade's own wallet (shared paths). Used by tests.
pub fn import_phrase(home: &Path, phrase: &str) -> Result<(), String> {
    import_account(home, "", phrase, Paths::Shared).map(|_| ())
}

/// Write `phrase` for `account` when it is not already the seed on disk. arcaded calls this
/// with the phrase it already holds, so the signer never has to open the database while
/// arcaded has it open (mdbx allows that only from another process, and not always).
/// Returns whether the file changed.
pub fn import_account(home: &Path, account: &str, phrase: &str, paths: Paths) -> Result<bool, String> {
    let store = SeedStore::open(home)?;
    if store.has_wallet() && store.account() == account && store.paths() == paths {
        if let Ok((have, _)) = store.words() {
            if have.as_str() == phrase.trim() || have.as_str() == phrase {
                return Ok(false);
            }
        }
    }
    store.import(account, phrase, paths)?;
    Ok(true)
}

fn random_key() -> [u8; 32] {
    let mut k = [0u8; 32];
    fill_random(&mut k);
    k
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn the_seed_file_is_owner_only_and_not_plaintext() {
        let d = tempfile::tempdir().unwrap();
        import_phrase(d.path(), PHRASE).unwrap();
        let dir = crate::signer_dir(d.path());
        let raw = std::fs::read(dir.join("wallet.seed")).unwrap();
        assert!(!raw.windows(8).any(|w| w == b"abandon"), "the phrase is not stored in the clear");
        assert!(raw.starts_with(b"ARCSIG01"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join("wallet.seed")), 0o600);
            assert_eq!(mode(&dir.join("signer.key")), 0o600);
        }
    }

    #[test]
    fn an_existing_wallet_is_copied_and_kept() {
        let d = tempfile::tempdir().unwrap();
        let phrase = {
            let db = arcade_app::AppDb::open(d.path()).unwrap();
            db.create_wallet(Some(PHRASE)).unwrap()
        };
        // The database is closed, as when the signer is started on its own. Copying does not delete it.
        let store = SeedStore::open(d.path()).unwrap();
        assert!(store.adopt(d.path()).unwrap(), "the phrase is copied out");
        assert!(!store.adopt(d.path()).unwrap(), "a second copy changes nothing");
        let db = arcade_app::AppDb::open(d.path()).unwrap();
        assert_eq!(db.phrase().unwrap(), phrase, "the database still has the wallet");
        let seed = store.unlock_seed().unwrap();
        let p = &arcade_wallet::PEPECOIN_TEST;
        let pk = arcade_wallet::keys::tag_key(&seed[..], store.coin_type(p), 0).unwrap().public();
        let address = arcade_wallet::keys::p2pkh_address(&pk, p.p2pkh_version);
        assert_eq!(db.tag_key(p, 0).unwrap().0.address, address, "the same words, the same address");
    }

    #[test]
    fn publishing_while_the_database_is_open_keeps_the_phrase() {
        let d = tempfile::tempdir().unwrap();
        let db = arcade_app::AppDb::open(d.path()).unwrap();
        let phrase = db.create_wallet(Some(PHRASE)).unwrap();
        assert!(import_account(d.path(), "", &phrase, db.paths().unwrap()).unwrap());
        assert!(!import_account(d.path(), "", &phrase, db.paths().unwrap()).unwrap(), "the same phrase is not rewritten");
        assert_eq!(db.phrase().unwrap(), phrase);
        let store = SeedStore::open(d.path()).unwrap();
        let seed = store.unlock_seed().unwrap();
        let p = &arcade_wallet::PEPECOIN_TEST;
        let pk = arcade_wallet::keys::tag_key(&seed[..], store.coin_type(p), 0).unwrap().public();
        assert_eq!(arcade_wallet::keys::p2pkh_address(&pk, p.p2pkh_version), db.tag_key(p, 0).unwrap().0.address);
    }

    /// A standard seed is sealed as one record, words and scheme, with no `paths` file; a signer from before the standard
    /// scheme (which reads the record as the words) can't make a seed of it.
    #[test]
    fn a_standard_seed_is_one_record_older_signers_refuse() {
        let d = tempfile::tempdir().unwrap();
        import_account(d.path(), "", PHRASE, Paths::Standard).unwrap();
        let store = SeedStore::open(d.path()).unwrap();
        assert!(!crate::signer_dir(d.path()).join("paths").exists());
        let raw = store.phrase().unwrap();
        assert!(arcade_wallet::keys::seed_from_phrase(&raw).is_err(), "{:?}", &raw[..20]);
        let (seed, paths) = store.unlock().unwrap();
        assert_eq!(paths, Paths::Standard);
        assert_eq!(&seed[..], &arcade_wallet::keys::seed_from_phrase(PHRASE).unwrap()[..]);
    }

    /// The signer derives what arcaded derives under each scheme: adopted from the database, or handed over by
    /// arcaded with the scheme, a Litecoin key matches the database's (they differ between the schemes).
    #[test]
    fn the_signer_derives_what_arcaded_derives_on_each_scheme() {
        let p = &arcade_wallet::chains::LITECOIN_MAIN;
        let mut seen = Vec::new();
        for paths in [Paths::Shared, Paths::Standard] {
            let d = tempfile::tempdir().unwrap();
            {
                let db = arcade_app::AppDb::open(d.path()).unwrap();
                db.create_wallet_with(Some(PHRASE), paths).unwrap();
            }
            let store = SeedStore::open(d.path()).unwrap();
            assert!(store.adopt(d.path()).unwrap());
            assert_eq!(store.paths(), paths);
            let seed = store.unlock_seed().unwrap();
            let pk = arcade_wallet::keys::tag_key(&seed[..], store.coin_type(p), 0).unwrap().public();
            let db = arcade_app::AppDb::open(d.path()).unwrap();
            let want = db.tag_key(p, 0).unwrap().0.address;
            assert_eq!(arcade_wallet::keys::p2pkh_address(&pk, p.p2pkh_version), want, "{paths:?}");
            // Handed over the other scheme, the file is rewritten (same words, other keys), and back again.
            assert!(import_account(d.path(), "", PHRASE, paths.other()).unwrap());
            assert_eq!(SeedStore::open(d.path()).unwrap().paths(), paths.other());
            assert!(import_account(d.path(), "", PHRASE, paths).unwrap());
            seen.push(want);
        }
        assert_ne!(seen[0], seen[1]);
    }
}

fn fill_random(buf: &mut [u8]) {
    #[cfg(not(windows))]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)).expect("system randomness");
    }
    #[cfg(windows)]
    {
        getrandom::getrandom(buf).expect("system randomness");
    }
}
