use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use std::io;
use std::ops::Deref;
use std::path::Path;
use std::sync::atomic::{Ordering, compiler_fence};
use windows::Win32::Foundation::LocalFree;
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

/// Volatile-zeroed byte buffer whose contents are wiped on Drop (including early `?` returns)
/// without dead-store elimination under LTO.
#[derive(Debug, Default)]
pub struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Deref for ZeroizingBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PartialEq<[u8]> for ZeroizingBytes {
    fn eq(&self, other: &[u8]) -> bool {
        self.0.as_slice() == other
    }
}

impl PartialEq<&[u8]> for ZeroizingBytes {
    fn eq(&self, other: &&[u8]) -> bool {
        self.0.as_slice() == *other
    }
}

impl<const N: usize> PartialEq<&[u8; N]> for ZeroizingBytes {
    fn eq(&self, other: &&[u8; N]) -> bool {
        self.0.as_slice() == other.as_slice()
    }
}

impl PartialEq<Vec<u8>> for ZeroizingBytes {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.0 == *other
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        volatile_zero(&mut self.0);
    }
}

fn volatile_zero(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

unsafe fn volatile_zero_raw(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    for i in 0..len {
        unsafe { std::ptr::write_volatile(ptr.add(i), 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Encrypt plaintext with Windows DPAPI (CurrentUser scope, byte-compatible with .NET ProtectedData).
pub fn dpapi_protect(plaintext: &[u8]) -> io::Result<Vec<u8>> {
    let cb_data = u32::try_from(plaintext.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "DPAPI input too large"))?;
    let mut empty = [0u8; 1];
    let input = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: if cb_data == 0 {
            empty.as_mut_ptr()
        } else {
            plaintext.as_ptr() as *mut u8
        },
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
        .map_err(|e| io::Error::other(format!("DPAPI protect failed: {e}")))?;
        let result = if !output.pbData.is_null() && output.cbData > 0 {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        } else {
            Vec::new()
        };
        if !output.pbData.is_null() {
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(output.pbData as *mut _)));
        }
        Ok(result)
    }
}

/// Decrypt Windows DPAPI ciphertext (CurrentUser scope).
pub fn dpapi_unprotect(ciphertext: &[u8]) -> io::Result<ZeroizingBytes> {
    let cb_data = u32::try_from(ciphertext.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "DPAPI input too large"))?;
    let mut empty = [0u8; 1];
    let input = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: if cb_data == 0 {
            empty.as_mut_ptr()
        } else {
            ciphertext.as_ptr() as *mut u8
        },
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
        let result = if !output.pbData.is_null() && output.cbData > 0 {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        } else {
            Vec::new()
        };
        if !output.pbData.is_null() {
            // Zero sensitive plaintext in OS buffer without dead-store elimination before freeing.
            volatile_zero_raw(output.pbData, output.cbData as usize);
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(output.pbData as *mut _)));
        }
        Ok(ZeroizingBytes::new(result))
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
    let plaintext = ZeroizingBytes::new(cipher.decrypt(nonce, ct_bytes.as_slice()).ok()?);
    serde_json::from_slice(&plaintext).ok()
}

/// Read Cockpit's 32-byte key (supports raw base64 or DPAPI-wrapped key file).
pub fn read_cockpit_storage_key(cockpit_dir: &Path) -> Option<ZeroizingBytes> {
    let key_path = cockpit_dir.join("secure-account-storage.key");
    let raw = ZeroizingBytes::new(crate::paths::read_bytes_bounded(&key_path, 64 * 1024).ok()?);
    if raw.len() == 32 {
        return Some(raw);
    }
    if let Ok(text) = std::str::from_utf8(&raw) {
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(text.trim()) {
            let decoded = ZeroizingBytes::new(decoded);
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
                let decoded = ZeroizingBytes::new(decoded);
                if decoded.len() == 32 {
                    return Some(decoded);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrips_empty_and_non_empty_payloads() {
        let empty_ct = dpapi_protect(&[]).expect("protect empty");
        let empty_pt = dpapi_unprotect(&empty_ct).expect("unprotect empty");
        assert!(empty_pt.is_empty());

        let msg = b"secret-token-payload";
        let ct = dpapi_protect(msg).expect("protect payload");
        let pt = dpapi_unprotect(&ct).expect("unprotect payload");
        assert_eq!(pt.as_slice(), msg);
    }
}
