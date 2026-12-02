//! Where the PSN tokens rest between runs: the Keychain on Apple platforms, or a secure
//! store the app supplies (Android's keystore) through [`Account::with_store`].
//!
//! [`Account::with_store`]: crate::Account::with_store

use crate::Error;

/// Holds one opaque blob (the serialized tokens). Implementations must keep it encrypted at
/// rest, out of backups, and must not log it. Errors are words for a person: no blob, no paths.
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<Vec<u8>>, Error>;
    fn save(&self, blob: &[u8]) -> Result<(), Error>;
    fn clear(&self) -> Result<(), Error>;
}

/// A generic-password item in the user's login keychain. macOS ties access to the app that
/// created it, so another app (or a rebuilt, unsigned `rp`) makes macOS ask the user first.
pub(crate) struct Keychain {
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    service: &'static str,
}

impl Keychain {
    pub(crate) fn new() -> Keychain {
        Keychain { service: "dev.couchjet.psn" }
    }
}

// The same calls work on iPadOS, where the item is the app's own.
#[cfg(target_vendor = "apple")]
mod imp {
    use super::*;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const ACCOUNT: &str = "tokens";
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;

    /// The Security framework's message names the failure only; it never holds item data.
    fn err(e: security_framework::base::Error) -> Error {
        Error::Store(e.to_string())
    }

    impl TokenStore for Keychain {
        fn load(&self) -> Result<Option<Vec<u8>>, Error> {
            match get_generic_password(self.service, ACCOUNT) {
                Ok(blob) => Ok(Some(blob)),
                Err(e) if e.code() == NOT_FOUND => Ok(None),
                Err(e) => Err(err(e)),
            }
        }

        fn save(&self, blob: &[u8]) -> Result<(), Error> {
            set_generic_password(self.service, ACCOUNT, blob).map_err(err)
        }

        fn clear(&self) -> Result<(), Error> {
            match delete_generic_password(self.service, ACCOUNT) {
                Err(e) if e.code() != NOT_FOUND => Err(err(e)),
                _ => Ok(()),
            }
        }
    }
}

/// No secure store is wired up off Apple platforms yet, and tokens never go to a plain file.
#[cfg(not(target_vendor = "apple"))]
impl TokenStore for Keychain {
    fn load(&self) -> Result<Option<Vec<u8>>, Error> {
        Ok(None)
    }

    fn save(&self, _: &[u8]) -> Result<(), Error> {
        Err(Error::Store("staying signed in needs the Keychain (macOS or iPadOS)".into()))
    }

    fn clear(&self) -> Result<(), Error> {
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// Writes a dummy item to the real login keychain under its own service name, then
    /// removes it: `cargo test -p rp-psn -- --ignored keychain`.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let store = Keychain { service: "dev.couchjet.psn.selftest" };
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
        store.save(b"first").unwrap();
        store.save(b"second").unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some(&b"second"[..]));
        store.clear().unwrap();
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
    }
}

#[cfg(test)]
pub(crate) mod memory {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// In-memory store for tests; clones share the blob so a test can inspect it.
    #[derive(Clone, Default)]
    pub(crate) struct MemoryStore(pub Arc<Mutex<Option<Vec<u8>>>>);

    impl TokenStore for MemoryStore {
        fn load(&self) -> Result<Option<Vec<u8>>, Error> {
            Ok(self.0.lock().unwrap().clone())
        }

        fn save(&self, blob: &[u8]) -> Result<(), Error> {
            *self.0.lock().unwrap() = Some(blob.to_vec());
            Ok(())
        }

        fn clear(&self) -> Result<(), Error> {
            *self.0.lock().unwrap() = None;
            Ok(())
        }
    }
}
