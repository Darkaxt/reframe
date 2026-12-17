//! Windows-only boundaries for OAuth. No machine-wide key and no plaintext fallback.
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    UI::Shell::ShellExecuteW,
};

pub fn crypt(data: &mut [u8], protect: bool) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().map_err(|_| "Credential too large")?,
        pbData: data.as_mut_ptr(),
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: input lives for the synchronous call. On success DPAPI owns a LocalAlloc
    // buffer of cbData bytes. Copy once, erase the native buffer and release it here.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err("Windows could not protect or unlock this login".into());
        }
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = bytes.to_vec();
        for b in bytes {
            std::ptr::write_volatile(b, 0);
        }
        LocalFree(out.pbData.cast());
        Ok(copy)
    }
}

pub fn open_login(url: &str) -> Result<(), String> {
    if !url.starts_with("https://auth.openai.com/oauth/authorize?") || url.contains('\0') {
        return Err("Invalid sign-in URL".into());
    }
    let wide: Vec<_> = url.encode_utf16().chain([0]).collect();
    // SAFETY: only a fixed-origin, NUL-terminated HTTPS URL, no executable arguments.
    let result = unsafe { ShellExecuteW(null_mut(), null(), wide.as_ptr(), null(), null(), 1) };
    if result as isize <= 32 {
        return Err("Could not open the default browser".into());
    }
    Ok(())
}

#[test]
fn dpapi_round_trip_and_tamper_detection() {
    let mut sample = *b"synthetic login";
    let mut protected = crypt(&mut sample, true).unwrap();
    assert_ne!(protected, b"synthetic login");
    assert_eq!(crypt(&mut protected, false).unwrap(), b"synthetic login");
    let last = protected.last_mut().unwrap();
    *last ^= 1;
    assert!(crypt(&mut protected, false).is_err());
}
