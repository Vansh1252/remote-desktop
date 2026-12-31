//! Passwords the app keeps (the unattended one, the address book's) at rest: sealed with Windows
//! DPAPI, so the file they sit in is useless to another Windows account, another PC, or a backup.
//! (Malware running as this user can still unseal them; nothing on the same account stops that.)
//! Elsewhere: encrypted with a random key in a file only this account may read, so a copy of the app's saved data
//! alone is useless. shortcut: a backup of the whole home folder has both; use the desktop's keyring (Secret
//! Service) once the app can count on one being there and unlocked.

use crate::auth::{hex, unhex};

const PREFIX: &str = if cfg!(windows) { "dpapi:" } else { "sealed:" };
/// Extra input to the encryption: another program unsealing our blobs must also know this.
const ENTROPY: &[u8] = b"RemoteDesk saved secret";

/// `text` sealed: the prefix + hex.
pub fn seal(text: &str) -> Result<String, String> {
    Ok(format!("{PREFIX}{}", hex(&crypt(text.as_bytes(), true)?)))
}

/// What `seal` sealed. Anything without the prefix is returned as is: a password just typed, or one
/// an older version saved in plain text.
pub fn unseal(s: &str) -> Result<String, String> {
    let Some(h) = s.strip_prefix(PREFIX) else { return Ok(s.to_owned()) };
    let blob = unhex(h).ok_or("saved password is damaged")?;
    let fail = |_| "saved password can't be read on this account; enter it again".to_owned();
    String::from_utf8(crypt(&blob, false).map_err(fail)?).map_err(|_| "saved password is damaged".to_owned())
}

#[cfg(windows)]
fn crypt(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let blob = |d: &[u8]| CRYPT_INTEGER_BLOB { cbData: d.len() as u32, pbData: d.as_ptr().cast_mut() };
    let (input, entropy) = (blob(data), blob(ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: the input blobs point into live slices that DPAPI only reads; on success it allocates
    // `out` with LocalAlloc, which we copy and then free exactly once.
    let ok = unsafe {
        if protect {
            CryptProtectData(&input, null(), &entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), &entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: as above; `out` is cbData bytes at pbData until LocalFree.
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData.cast()) };
    Ok(v)
}

#[cfg(not(windows))]
fn crypt(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
    let damaged = |_| "can't be read".to_owned();
    let key =
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key_file().map_err(|e| e.to_string())?).map_err(damaged)?);
    // The nonce, then the encrypted text.
    if protect {
        let nonce: [u8; NONCE_LEN] = rand::random();
        let mut text = data.to_vec();
        let nonce_used = Nonce::assume_unique_for_key(nonce);
        key.seal_in_place_append_tag(nonce_used, Aad::from(ENTROPY), &mut text).map_err(damaged)?;
        Ok([&nonce[..], &text].concat())
    } else {
        let (nonce, text) = data.split_at_checked(NONCE_LEN).ok_or("too short")?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(damaged)?;
        Ok(key.open_in_place(nonce, Aad::from(ENTROPY), &mut text.to_vec()).map_err(damaged)?.to_vec())
    }
}

/// This account's key, made on first use.
#[cfg(not(windows))]
fn key_file() -> std::io::Result<[u8; 32]> {
    use std::io::{Error, ErrorKind, Write};
    use std::os::unix::fs::OpenOptionsExt;
    let dir = dirs::config_dir().ok_or(Error::new(ErrorKind::NotFound, "no config folder"))?.join("RemoteDesk");
    let path = dir.join("secret.key");
    std::fs::create_dir_all(&dir)?;
    if !path.exists() {
        // Written aside, then linked into place: whoever comes second finds a whole key, never half of one.
        let tmp = dir.join(format!("secret.key.{:016x}", rand::random::<u64>()));
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(&rand::random::<[u8; 32]>()).and_then(|()| f.sync_all())?;
        let linked = std::fs::hard_link(&tmp, &path);
        std::fs::remove_file(&tmp)?;
        linked.or_else(|e| if e.kind() == ErrorKind::AlreadyExists { Ok(()) } else { Err(e) })?;
    }
    std::fs::read(&path)?.try_into().map_err(|_| Error::new(ErrorKind::InvalidData, "secret.key is damaged"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_round_trip() {
        let s = seal("correct horse battery").unwrap();
        assert!(s.starts_with(PREFIX) && !s.contains("correct"), "{s}");
        assert_ne!(seal("correct horse battery").unwrap(), s, "salted: the same password seals differently");
        assert_eq!(unseal(&s).unwrap(), "correct horse battery");
        assert_eq!(unseal("typed just now").unwrap(), "typed just now");
        assert!(unseal(&format!("{PREFIX}zz")).is_err());
        let mut bad = s.clone();
        bad.replace_range(s.len() - 4.., "0000");
        assert!(unseal(&bad).is_err(), "tampered");
    }
}
