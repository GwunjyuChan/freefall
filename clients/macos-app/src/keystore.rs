//! API keys. On the Mac they live in the login Keychain as generic
//! passwords, service `ai.freefall.app`, account = the environment variable
//! name (`OPENAI_API_KEY`), the same items the Swift app writes, so a key
//! saved in either app works in both. The brain gets them as environment
//! variables when the app starts it; they are never written to a file.
//!
//! [`MemStore`] stands in for the Keychain in tests and off the Mac.

use std::collections::HashMap;
use std::sync::Mutex;

/// The Keychain service, as in the Swift app (`FREEFALL_KEYCHAIN_SERVICE`
/// points tests at a throwaway one).
pub const SERVICE: &str = "ai.freefall.app";

pub trait KeyStore: Send {
    fn read(&self, account: &str) -> Option<String>;
    fn save(&self, account: &str, value: &str) -> Result<(), String>;
    /// Ok when removed or not there.
    fn delete(&self, account: &str) -> Result<(), String>;
    /// Whether a key is saved, without reading it (no Keychain prompt).
    fn has(&self, account: &str) -> bool {
        self.read(account).is_some_and(|v| !v.is_empty())
    }
}

#[derive(Default)]
pub struct MemStore {
    keys: Mutex<HashMap<String, String>>,
}

impl KeyStore for MemStore {
    fn read(&self, account: &str) -> Option<String> {
        self.keys.lock().ok()?.get(account).cloned()
    }
    fn save(&self, account: &str, value: &str) -> Result<(), String> {
        let mut k = self.keys.lock().map_err(|_| "key store poisoned".to_string())?;
        k.insert(account.to_string(), value.to_string());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        let mut k = self.keys.lock().map_err(|_| "key store poisoned".to_string())?;
        k.remove(account);
        Ok(())
    }
}

/// A key as typed or pasted: trimmed; one line, no spaces inside.
pub fn check_key(value: &str) -> Result<String, crate::i18n::Text> {
    let v = value.trim();
    if v.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(crate::i18n::Text::BadKey);
    }
    Ok(v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_store_and_key_checks() {
        let s = MemStore::default();
        assert_eq!(s.read("OPENAI_API_KEY"), None);
        s.save("OPENAI_API_KEY", "sk-test-0000").unwrap();
        assert_eq!(s.read("OPENAI_API_KEY").as_deref(), Some("sk-test-0000"));
        s.delete("OPENAI_API_KEY").unwrap();
        s.delete("OPENAI_API_KEY").unwrap();
        assert_eq!(s.read("OPENAI_API_KEY"), None);
        assert_eq!(check_key("  sk-abc \n").unwrap(), "sk-abc");
        assert!(check_key("sk abc").is_err());
        assert!(!s.has("OPENAI_API_KEY"));
    }
}
