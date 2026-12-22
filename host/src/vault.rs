//! Passwords the app keeps (the unattended one, the address book's) at rest: sealed with Windows
//! DPAPI, so the file they sit in is useless to another Windows account, another PC, or a backup.
//! (Malware running as this user can still unseal them; nothing on the same account stops that.)

use crate::auth::{hex, unhex};

const PREFIX: &str = "dpapi:";
/// Extra input to DPAPI: another program unsealing our blobs must also know this.
const ENTROPY: &[u8] = b"RemoteDesk saved secret";

/// `text` sealed: "dpapi:" + hex.
pub fn seal(text: &str) -> Result<String, String> {
    Ok(format!("{PREFIX}{}", hex(&crypt(text.as_bytes(), true)?)))
}

/// What `seal` sealed. Anything without the prefix is returned as is: a password just typed, or one
/// an older version saved in plain text.
pub fn unseal(s: &str) -> Result<String, String> {
    let Some(h) = s.strip_prefix(PREFIX) else { return Ok(s.to_owned()) };
    let blob = unhex(h).ok_or("saved password is damaged")?;
    let fail = |_| "saved password can't be read on this Windows account; enter it again".to_owned();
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
fn crypt(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
    Err("saving passwords needs Windows".into())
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
        assert!(unseal("dpapi:zz").is_err());
        let mut bad = s.clone();
        bad.replace_range(s.len() - 4.., "0000");
        assert!(unseal(&bad).is_err(), "tampered");
    }
}
