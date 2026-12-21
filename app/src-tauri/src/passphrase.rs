//! The game's telemetry passphrase, kept in the OS credential store (Windows Credential Manager,
//! macOS Keychain, Secret Service). It is never written to a settings file and never sent back
//! to the frontend: the UI only learns whether one is saved.

const SERVICE: &str = "sc-blackbox";
const USER: &str = "game-telemetry-passphrase";

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, USER)
        .map_err(|e| format!("The system credential store is unavailable: {e}"))
}

pub fn load() -> Result<Option<String>, String> {
    match entry()?.get_password() {
        Ok(passphrase) => Ok(Some(passphrase)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("Couldn't read the saved passphrase: {e}")),
    }
}

pub fn save(passphrase: &str) -> Result<(), String> {
    entry()?
        .set_password(passphrase)
        .map_err(|e| format!("Couldn't save the passphrase: {e}"))
}

pub fn forget() -> Result<(), String> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Couldn't remove the saved passphrase: {e}")),
    }
}
