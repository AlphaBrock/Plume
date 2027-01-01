//! 系统的凭据管理器：同步用的密码存在这里，设置文件里不留。控制面板的“凭据管理器”里能看到、能删。

use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{HSTRING, PWSTR};

/// 存一份密码，已有同名的就换掉
pub fn save(name: &str, user: &str, secret: &str) -> windows::core::Result<()> {
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let (mut target, mut user) = (wide(name), wide(user));
    let mut blob = secret.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        Comment: PWSTR::null(),
        LastWritten: FILETIME::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        // 只留在这台电脑上，不跟着域账号漫游
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: PWSTR::null(),
        UserName: PWSTR(user.as_mut_ptr()),
    };
    unsafe { CredWriteW(&credential, 0) }
}

pub fn load(name: &str) -> Option<String> {
    let mut found: *mut CREDENTIALW = std::ptr::null_mut();
    unsafe { CredReadW(&HSTRING::from(name), CRED_TYPE_GENERIC, None, &mut found) }.ok()?;
    if found.is_null() {
        return None;
    }
    let secret = unsafe {
        let c = &*found;
        let bytes = if c.CredentialBlob.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
        };
        CredFree(found.cast());
        bytes
    };
    String::from_utf8(secret).ok()
}

/// 本来就没有也算成功
pub fn delete(name: &str) -> windows::core::Result<()> {
    match unsafe { CredDeleteW(&HSTRING::from(name), CRED_TYPE_GENERIC, None) } {
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_saved_secret_can_be_read_replaced_and_deleted() {
        let name = format!("Plume test {}", std::process::id());
        super::save(&name, "me", "密码 1").unwrap();
        super::save(&name, "me", "密码 2").unwrap();
        assert_eq!(super::load(&name).as_deref(), Some("密码 2"));
        super::delete(&name).unwrap();
        assert_eq!(super::load(&name), None);
        super::delete(&name).unwrap();
    }
}
