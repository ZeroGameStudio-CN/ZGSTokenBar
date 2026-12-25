use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use std::io;
use std::path::Path;
use windows::Win32::Foundation::LocalFree;
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

/// Encrypt plaintext with Windows DPAPI (CurrentUser scope, byte-compatible with .NET ProtectedData).
pub fn dpapi_protect(plaintext: &[u8]) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("DPAPI protect failed: {e}")))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(output.pbData as *mut _)));
        Ok(result)
    }
}

/// Decrypt Windows DPAPI ciphertext (CurrentUser scope).
pub fn dpapi_unprotect(ciphertext: &[u8]) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: ciphertext.len() as u32,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("DPAPI unprotect failed: {e}")))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let result = slice.to_vec();
        // Zero sensitive plaintext in OS buffer before freeing.
        std::ptr::write_bytes(output.pbData, 0, output.cbData as usize);
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(output.pbData as *mut _)));
        Ok(result)
    }
}

/// Decrypt a Cockpit Tools AES-256-GCM account envelope using `secure-account-storage.key`.
pub fn decrypt_cockpit_envelope(key_bytes: &[u8], envelope: &serde_json::Value) -> Option<serde_json::Value> {
    if key_bytes.len() != 32 {
        return None;
    }
    let alg = envelope.get("algorithm").and_then(|v| v.as_str())?;
    if !alg.eq_ignore_ascii_case("AES-256-GCM") {
        return None;
    }
    let nonce_b64 = envelope.get("nonce").and_then(|v| v.as_str())?;
    let ct_b64 = envelope.get("ciphertext").and_then(|v| v.as_str())?;
    let nonce_bytes = base64::engine::general_purpose::STANDARD.decode(nonce_b64.trim()).ok()?;
    let ct_bytes = base64::engine::general_purpose::STANDARD.decode(ct_b64.trim()).ok()?;
    if nonce_bytes.len() != 12 || ct_bytes.len() < 16 {
        return None;
    }
    let key = Key::<Aes256Gcm>::from_slice(key_bytes);
    let cipher = Aes256Gcm::new(key);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let plaintext = cipher.decrypt(nonce, ct_bytes.as_slice()).ok()?;
    serde_json::from_slice(&plaintext).ok()
}

/// Read Cockpit's 32-byte key (supports raw base64 or DPAPI-wrapped key file).
pub fn read_cockpit_storage_key(cockpit_dir: &Path) -> Option<Vec<u8>> {
    let key_path = cockpit_dir.join("secure-account-storage.key");
    let raw = std::fs::read(&key_path).ok()?;
    if raw.len() == 32 {
        return Some(raw);
    }
    if let Ok(text) = std::str::from_utf8(&raw) {
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(text.trim()) {
            if decoded.len() == 32 {
                return Some(decoded);
            }
        }
    }
    if let Ok(unprotected) = dpapi_unprotect(&raw) {
        if unprotected.len() == 32 {
            return Some(unprotected);
        }
        if let Ok(text) = std::str::from_utf8(&unprotected) {
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(text.trim()) {
                if decoded.len() == 32 {
                    return Some(decoded);
                }
            }
        }
    }
    None
}
