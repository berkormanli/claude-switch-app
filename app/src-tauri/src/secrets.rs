//! Secret storage for saved account tokens.
//! macOS: login Keychain via /usr/bin/security (same tool Claude Code uses, so no access prompts).
//! Windows: files encrypted with DPAPI (current-user scope).

use anyhow::Result;

#[cfg(target_os = "macos")]
const SERVICE: &str = "ClaudeSwitch";

pub fn get(key: &str) -> Result<Option<String>> {
    imp::get(key)
}

pub fn set(key: &str, value: &str) -> Result<()> {
    imp::set(key, value)
}

pub fn delete(key: &str) -> Result<()> {
    imp::delete(key)
}

#[cfg(target_os = "macos")]
pub mod keychain {
    use crate::util::command;
    use anyhow::{bail, Result};
    use std::io::Write;
    use std::process::Stdio;

    const SECURITY: &str = "/usr/bin/security";

    pub fn read(service: &str, account: &str) -> Result<Option<String>> {
        let out = command(SECURITY)
            .args(["find-generic-password", "-s", service, "-a", account, "-w"])
            .output()?;
        if out.status.success() {
            let s = String::from_utf8(out.stdout)?;
            return Ok(Some(s.strip_suffix('\n').unwrap_or(&s).to_string()));
        }
        // 44 = errSecItemNotFound
        if out.status.code() == Some(44) {
            return Ok(None);
        }
        bail!(
            "keychain read failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }

    fn quote(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub fn write(service: &str, account: &str, value: &str) -> Result<()> {
        let hex = hex::encode(value.as_bytes());
        let line = format!(
            "add-generic-password -U -a {} -s {} -X {}\n",
            quote(account),
            quote(service),
            quote(&hex)
        );
        // `security -i` reads lines of at most ~4 KB; keep the secret off argv when it fits.
        if line.len() < 4000 {
            let mut child = command(SECURITY)
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            child.stdin.take().unwrap().write_all(line.as_bytes())?;
            let out = child.wait_with_output()?;
            if out.status.success() && read(service, account)?.as_deref() == Some(value) {
                return Ok(());
            }
        }
        let out = command(SECURITY)
            .args(["add-generic-password", "-U", "-a", account, "-s", service, "-w", value])
            .output()?;
        if !out.status.success() {
            bail!("keychain write failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    pub fn delete(service: &str, account: &str) -> Result<()> {
        let _ = command(SECURITY)
            .args(["delete-generic-password", "-s", service, "-a", account])
            .output()?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{keychain, SERVICE};
    use anyhow::Result;
    pub fn get(key: &str) -> Result<Option<String>> {
        keychain::read(SERVICE, key)
    }
    pub fn set(key: &str, value: &str) -> Result<()> {
        keychain::write(SERVICE, key, value)
    }
    pub fn delete(key: &str) -> Result<()> {
        keychain::delete(SERVICE, key)
    }
}

#[cfg(windows)]
mod imp {
    use crate::util::{store_dir, write_atomic};
    use anyhow::{bail, Result};
    use std::path::PathBuf;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    };

    fn path(key: &str) -> PathBuf {
        let safe: String = key
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        store_dir().join("secrets").join(format!("{safe}.dpapi"))
    }

    fn protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
            let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
            let ok = if encrypt {
                CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            };
            if ok == 0 {
                bail!("DPAPI {} failed", if encrypt { "encrypt" } else { "decrypt" });
            }
            let v = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData as _);
            Ok(v)
        }
    }

    pub fn get(key: &str) -> Result<Option<String>> {
        match std::fs::read(path(key)) {
            Ok(bytes) => Ok(Some(String::from_utf8(protect(&bytes, false)?)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub fn set(key: &str, value: &str) -> Result<()> {
        write_atomic(&path(key), &protect(value.as_bytes(), true)?)
    }
    pub fn delete(key: &str) -> Result<()> {
        let _ = std::fs::remove_file(path(key));
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use crate::util::{store_dir, write_atomic};
    use anyhow::Result;
    fn path(key: &str) -> std::path::PathBuf {
        store_dir().join("secrets").join(key.replace([':', '/'], "_"))
    }
    pub fn get(key: &str) -> Result<Option<String>> {
        Ok(std::fs::read_to_string(path(key)).ok())
    }
    pub fn set(key: &str, value: &str) -> Result<()> {
        write_atomic(&path(key), value.as_bytes())
    }
    pub fn delete(key: &str) -> Result<()> {
        let _ = std::fs::remove_file(path(key));
        Ok(())
    }
}
