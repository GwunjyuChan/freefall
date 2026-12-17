//! [`KeyStore`] on the login Keychain: generic passwords, service
//! `ai.freefall.app` (or `FREEFALL_KEYCHAIN_SERVICE`), account = the env var
//! name. The same items the Swift app's `KeychainStore` reads and writes.

use std::ptr::NonNull;

use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_security::{
    SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate, errSecItemNotFound, errSecSuccess, kSecAttrAccount,
    kSecAttrService, kSecClass, kSecClassGenericPassword, kSecMatchLimit, kSecMatchLimitOne, kSecReturnAttributes,
    kSecReturnData, kSecValueData,
};

use crate::keystore::{KeyStore, SERVICE};

pub struct Keychain {
    service: String,
}

impl Keychain {
    pub fn new() -> Keychain {
        Keychain {
            service: std::env::var("FREEFALL_KEYCHAIN_SERVICE").unwrap_or_else(|_| SERVICE.to_string()),
        }
    }

    /// class + service + account, then `extra`.
    fn query(&self, account: &str, extra: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
        let service = CFString::from_str(&self.service);
        let account = CFString::from_str(account);
        // SAFETY: reading immutable framework constants.
        let (k_class, k_generic, k_service, k_account) =
            unsafe { (kSecClass, kSecClassGenericPassword, kSecAttrService, kSecAttrAccount) };
        let mut keys: Vec<&CFString> = vec![k_class, k_service, k_account];
        let mut values: Vec<&CFType> = vec![k_generic, &service, &account];
        for (k, v) in extra {
            keys.push(k);
            values.push(v);
        }
        CFDictionary::from_slices(&keys, &values)
    }
}

impl Default for Keychain {
    fn default() -> Self {
        Keychain::new()
    }
}

fn status_text(what: &str, status: i32) -> String {
    format!("{what} failed (OSStatus {status})")
}

impl KeyStore for Keychain {
    fn read(&self, account: &str) -> Option<String> {
        let yes = CFBoolean::new(true);
        // SAFETY: framework constants.
        let (k_data, k_limit, k_one) = unsafe { (kSecReturnData, kSecMatchLimit, kSecMatchLimitOne) };
        let q = self.query(account, &[(k_data, yes), (k_limit, k_one)]);
        let mut out: *const CFType = std::ptr::null();
        // SAFETY: a well-formed query; `out` receives a +1 reference or stays null.
        let status = unsafe { SecItemCopyMatching(q.as_opaque(), &mut out) };
        if status != errSecSuccess {
            return None;
        }
        let ptr = NonNull::new(out.cast_mut())?;
        // SAFETY: SecItemCopyMatching returns a retained object (the Create rule).
        let obj: CFRetained<CFType> = unsafe { CFRetained::from_raw(ptr) };
        let data = obj.downcast::<CFData>().ok()?;
        String::from_utf8(data.to_vec()).ok()
    }

    fn has(&self, account: &str) -> bool {
        let yes = CFBoolean::new(true);
        // SAFETY: framework constant.
        let k_attrs = unsafe { kSecReturnAttributes };
        let q = self.query(account, &[(k_attrs, yes)]);
        let mut out: *const CFType = std::ptr::null();
        // SAFETY: as in `read`; attributes only, so macOS shows no prompt.
        let status = unsafe { SecItemCopyMatching(q.as_opaque(), &mut out) };
        if let Some(p) = NonNull::new(out.cast_mut()) {
            // SAFETY: release the returned reference.
            drop(unsafe { CFRetained::<CFType>::from_raw(p) });
        }
        status == errSecSuccess
    }

    fn save(&self, account: &str, value: &str) -> Result<(), String> {
        let data = CFData::from_bytes(value.as_bytes());
        // SAFETY: framework constant.
        let k_value = unsafe { kSecValueData };
        let find = self.query(account, &[]);
        let change = CFDictionary::<CFString, CFType>::from_slices(&[k_value], &[&*data]);
        // SAFETY: well-formed dictionaries.
        let status = unsafe { SecItemUpdate(find.as_opaque(), change.as_opaque()) };
        if status == errSecSuccess {
            return Ok(());
        }
        if status != errSecItemNotFound {
            return Err(status_text("Keychain update", status));
        }
        let add = self.query(account, &[(k_value, &data)]);
        // SAFETY: a well-formed item; no result wanted.
        let status = unsafe { SecItemAdd(add.as_opaque(), std::ptr::null_mut()) };
        if status == errSecSuccess {
            Ok(())
        } else {
            Err(status_text("Keychain add", status))
        }
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let q = self.query(account, &[]);
        // SAFETY: a well-formed query.
        let status = unsafe { SecItemDelete(q.as_opaque()) };
        if status == errSecSuccess || status == errSecItemNotFound {
            Ok(())
        } else {
            Err(status_text("Keychain delete", status))
        }
    }
}
