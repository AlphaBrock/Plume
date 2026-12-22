//! Windows 资源管理器右键菜单与 Markdown 文件关联（.md / .markdown / .mdown / .mkd）。
//!
//! 全部注册在 `HKCU\Software\Classes` 与 `HKCU\Software\RegisteredApplications` 下：
//! - 无需管理员权限（UAC）即可即时生效、随时开关
//! - 注册 `SystemFileAssociations\<ext>\shell\OpenWithPlume`：在 `.md` 等文件右键菜单直接显示「使用 Plume 打开」
//! - 注册 `Plume.Markdown` ProgID、`Applications\Plume.exe`、`OpenWithProgids` 与 `RegisteredApplications`：
//!   让 Windows「打开方式」与「默认应用」原生识别 Plume 及其图标，并在尚未被其他应用占用时直接设为默认打开方式
//! - 每次变更后广播 `SHChangeNotify(SHCNE_ASSOCCHANGED)`，资源管理器立即刷新图标与菜单

use std::io;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE,
    KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW,
    RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use crate::ui::i18n::Locale;

pub const APP_NAME: &str = "Plume";
pub const PROG_ID: &str = "Plume.Markdown";
pub const CONTEXT_MENU_VERB: &str = "OpenWithPlume";
pub const CAPABILITIES_PATH: &str = r"Software\Plume\Capabilities";
pub const MARKDOWN_EXTS: &[&str] = &[".md", ".markdown", ".mdown", ".mkd"];

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn win32_err(code: WIN32_ERROR, ctx: &str) -> io::Error {
    io::Error::other(format!("{ctx} (win32 error {})", code.0))
}

fn create_key(root: HKEY, subkey: &str) -> io::Result<RegKey> {
    let subkey_h = HSTRING::from(subkey);
    let mut handle = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            root,
            &subkey_h,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE | KEY_READ,
            None,
            &mut handle,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(win32_err(status, &format!("RegCreateKeyExW({subkey})")));
    }
    Ok(RegKey(handle))
}

fn open_key(root: HKEY, subkey: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<RegKey> {
    let subkey_h = HSTRING::from(subkey);
    let mut handle = HKEY::default();
    let status = unsafe { RegOpenKeyExW(root, &subkey_h, None, access, &mut handle) };
    (status == ERROR_SUCCESS).then_some(RegKey(handle))
}

fn set_sz(key: &RegKey, name: Option<&str>, value: &str) -> io::Result<()> {
    let name_h = name.map(HSTRING::from);
    let name_ptr = name_h
        .as_ref()
        .map_or(PCWSTR::null(), |h| PCWSTR(h.as_ptr()));
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * size_of::<u16>())
    };
    let status = unsafe { RegSetValueExW(key.0, name_ptr, None, REG_SZ, Some(bytes)) };
    if status != ERROR_SUCCESS {
        return Err(win32_err(status, "RegSetValueExW"));
    }
    Ok(())
}

fn read_sz(key: &RegKey, name: Option<&str>) -> Option<String> {
    let name_h = name.map(HSTRING::from);
    let name_ptr = name_h
        .as_ref()
        .map_or(PCWSTR::null(), |h| PCWSTR(h.as_ptr()));
    let mut len: u32 = 0;
    let status = unsafe { RegQueryValueExW(key.0, name_ptr, None, None, None, Some(&mut len)) };
    if status != ERROR_SUCCESS {
        return None;
    }
    // 兼容 Windows / 安装器写入的 0 字节 REG_NONE / 空 REG_SZ 值（如 LegacyDisable、OpenWithProgids）
    if len == 0 {
        return Some(String::new());
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2)];
    let mut actual_len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            name_ptr,
            None,
            None,
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut actual_len),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let units = (actual_len as usize) / 2;
    let slice = &buf[..units.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

fn delete_value_if_exists(root: HKEY, subkey: &str, name: Option<&str>) {
    let Some(key) = open_key(root, subkey, KEY_SET_VALUE) else {
        return;
    };
    let name_h = name.map(HSTRING::from);
    let name_ptr = name_h
        .as_ref()
        .map_or(PCWSTR::null(), |h| PCWSTR(h.as_ptr()));
    let _ = unsafe { RegDeleteValueW(key.0, name_ptr) };
}

fn delete_tree_if_exists(root: HKEY, subkey: &str) -> io::Result<()> {
    let subkey_h = HSTRING::from(subkey);
    let status = unsafe { RegDeleteTreeW(root, &subkey_h) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(win32_err(status, &format!("RegDeleteTreeW({subkey})")))
    }
}

pub fn format_open_command(exe: &Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

pub fn format_icon_location(exe: &Path) -> String {
    format!("\"{}\",0", exe.display())
}

pub fn current_exe_path() -> io::Result<PathBuf> {
    std::env::current_exe()
}

pub fn notify_shell_associations_changed() {
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

fn context_menu_label(locale: Locale) -> &'static str {
    match locale {
        Locale::Chinese => "使用 Plume 打开",
        Locale::English => "Open with Plume",
    }
}

fn file_type_description(locale: Locale) -> &'static str {
    match locale {
        Locale::Chinese => "Markdown 文档",
        Locale::English => "Markdown Document",
    }
}

/// 注册 Markdown 文件的右键菜单「使用 Plume 打开」（HKCU，免管理员权限）。
pub fn register_context_menu(exe: &Path, locale: Locale) -> io::Result<()> {
    let label = context_menu_label(locale);
    let icon = format_icon_location(exe);
    let command = format_open_command(exe);

    for ext in MARKDOWN_EXTS {
        let base = format!(r"Software\Classes\SystemFileAssociations\{ext}\shell\{CONTEXT_MENU_VERB}");
        let key = create_key(HKEY_CURRENT_USER, &base)?;
        set_sz(&key, None, label)?;
        set_sz(&key, Some("Icon"), &icon)?;
        // 移除可能残留的 LegacyDisable 标记
        delete_value_if_exists(HKEY_CURRENT_USER, &base, Some("LegacyDisable"));

        let cmd_key = create_key(HKEY_CURRENT_USER, &format!(r"{base}\command"))?;
        set_sz(&cmd_key, None, &command)?;
    }

    // 同步确保 Applications\Plume.exe 登记完整，方便在「打开方式」中显示图标和名称
    register_application_entry(exe, locale)?;
    notify_shell_associations_changed();
    Ok(())
}

/// 取消注册 Markdown 文件右键菜单。
pub fn unregister_context_menu() -> io::Result<()> {
    for ext in MARKDOWN_EXTS {
        let base = format!(r"Software\Classes\SystemFileAssociations\{ext}\shell\{CONTEXT_MENU_VERB}");
        // 若系统级安装写入了 HKLM，非管理员先尝试删除 HKLM，无权限时在 HKCU 写 LegacyDisable 隐藏该右键项
        if open_key(HKEY_LOCAL_MACHINE, &base, KEY_QUERY_VALUE).is_some()
            && delete_tree_if_exists(HKEY_LOCAL_MACHINE, &base).is_err()
        {
            let hkcu = create_key(HKEY_CURRENT_USER, &base)?;
            set_sz(&hkcu, Some("LegacyDisable"), "")?;
            continue;
        }
        delete_tree_if_exists(HKEY_CURRENT_USER, &base)?;
    }
    notify_shell_associations_changed();
    Ok(())
}

/// 判断 Markdown 右键菜单当前是否已启用（兼容每用户 HKCU 与系统级 HKLM 安装）。
pub fn is_context_menu_registered() -> bool {
    let base = format!(r"Software\Classes\SystemFileAssociations\.md\shell\{CONTEXT_MENU_VERB}");
    if let Some(hkcu) = open_key(HKEY_CURRENT_USER, &base, KEY_QUERY_VALUE) {
        if read_sz(&hkcu, Some("LegacyDisable")).is_some() {
            return false;
        }
        if open_key(HKEY_CURRENT_USER, &format!(r"{base}\command"), KEY_QUERY_VALUE).is_some() {
            return true;
        }
    }
    open_key(HKEY_LOCAL_MACHINE, &format!(r"{base}\command"), KEY_QUERY_VALUE).is_some()
}

fn register_application_entry(exe: &Path, locale: Locale) -> io::Result<()> {
    let icon = format_icon_location(exe);
    let command = format_open_command(exe);
    let label = context_menu_label(locale);

    let app_base = r"Software\Classes\Applications\Plume.exe";
    let app_key = create_key(HKEY_CURRENT_USER, app_base)?;
    set_sz(&app_key, Some("FriendlyAppName"), APP_NAME)?;

    let app_icon = create_key(HKEY_CURRENT_USER, &format!(r"{app_base}\DefaultIcon"))?;
    set_sz(&app_icon, None, &icon)?;

    let open_key_h = create_key(HKEY_CURRENT_USER, &format!(r"{app_base}\shell\open"))?;
    set_sz(&open_key_h, None, label)?;
    set_sz(&open_key_h, Some("Icon"), &icon)?;

    let cmd_key = create_key(HKEY_CURRENT_USER, &format!(r"{app_base}\shell\open\command"))?;
    set_sz(&cmd_key, None, &command)?;

    let supported = create_key(HKEY_CURRENT_USER, &format!(r"{app_base}\SupportedTypes"))?;
    for ext in MARKDOWN_EXTS {
        set_sz(&supported, Some(ext), "")?;
    }
    Ok(())
}

/// 要不要把扩展名的默认程序写成 Plume：没人占用、本来就是我们、或者占着的那个已经卸载了才写；
/// 用户在用别的程序打开时不抢，Plume 照样出现在「打开方式」和「默认应用」里由用户选。
fn should_claim_default(current: Option<&str>, installed: impl Fn(&str) -> bool) -> bool {
    match current {
        None | Some("") => true,
        Some(current) => current == PROG_ID || !installed(current),
    }
}

/// 扩展名现在的默认程序：每用户的设置优先于整机的，和 Windows 合并两处的规则一样。
fn default_prog_id(ext: &str) -> Option<String> {
    let path = format!(r"Software\Classes\{ext}");
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .filter_map(|root| read_sz(&open_key(root, &path, KEY_QUERY_VALUE)?, None))
        .find(|value| !value.is_empty())
}

fn prog_id_exists(prog_id: &str) -> bool {
    let path = format!(r"Software\Classes\{prog_id}");
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().any(|root| open_key(root, &path, KEY_QUERY_VALUE).is_some())
}

/// 注册 `.md` / `.markdown` / `.mdown` / `.mkd` 文件关联、`Plume.Markdown` ProgID 与「默认应用」能力。
pub fn register_file_association(exe: &Path, locale: Locale) -> io::Result<()> {
    let icon = format_icon_location(exe);
    let command = format_open_command(exe);
    let desc = file_type_description(locale);

    // 1. ProgID: Plume.Markdown
    let prog_base = format!(r"Software\Classes\{PROG_ID}");
    let prog_key = create_key(HKEY_CURRENT_USER, &prog_base)?;
    set_sz(&prog_key, None, desc)?;
    set_sz(&prog_key, Some("FriendlyTypeName"), desc)?;

    let prog_icon = create_key(HKEY_CURRENT_USER, &format!(r"{prog_base}\DefaultIcon"))?;
    set_sz(&prog_icon, None, &icon)?;

    let prog_cmd = create_key(HKEY_CURRENT_USER, &format!(r"{prog_base}\shell\open\command"))?;
    set_sz(&prog_cmd, None, &command)?;

    // 2. Applications\Plume.exe
    register_application_entry(exe, locale)?;

    // 3. 扩展名关联与 OpenWithProgids
    for ext in MARKDOWN_EXTS {
        let ext_base = format!(r"Software\Classes\{ext}");
        if should_claim_default(default_prog_id(ext).as_deref(), prog_id_exists) {
            set_sz(&create_key(HKEY_CURRENT_USER, &ext_base)?, None, PROG_ID)?;
        }

        let owp = create_key(HKEY_CURRENT_USER, &format!(r"{ext_base}\OpenWithProgids"))?;
        set_sz(&owp, Some(PROG_ID), "")?;
    }

    // 4. Windows「默认应用 / Default Apps」能力声明
    let caps = create_key(HKEY_CURRENT_USER, CAPABILITIES_PATH)?;
    set_sz(&caps, Some("ApplicationName"), APP_NAME)?;
    set_sz(
        &caps,
        Some("ApplicationDescription"),
        match locale {
            Locale::Chinese => "Plume 所见即所得 Markdown 编辑器",
            Locale::English => "Plume WYSIWYG Markdown Editor",
        },
    )?;
    let assoc = create_key(HKEY_CURRENT_USER, &format!(r"{CAPABILITIES_PATH}\FileAssociations"))?;
    for ext in MARKDOWN_EXTS {
        set_sz(&assoc, Some(ext), PROG_ID)?;
    }

    let reg_apps = create_key(HKEY_CURRENT_USER, r"Software\RegisteredApplications")?;
    set_sz(&reg_apps, Some(APP_NAME), CAPABILITIES_PATH)?;

    notify_shell_associations_changed();
    Ok(())
}

/// 取消注册 `.md` 文件关联与能力声明（不破坏其他软件已设置的默认关联）。
pub fn unregister_file_association() -> io::Result<()> {
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        delete_value_if_exists(root, r"Software\RegisteredApplications", Some(APP_NAME));
        let _ = delete_tree_if_exists(root, CAPABILITIES_PATH);
        let plume_key = HSTRING::from(r"Software\Plume");
        let _ = unsafe { RegDeleteKeyW(root, &plume_key) };
        for ext in MARKDOWN_EXTS {
            let ext_base = format!(r"Software\Classes\{ext}");
            delete_value_if_exists(root, &format!(r"{ext_base}\OpenWithProgids"), Some(PROG_ID));
            if let Some(key) = open_key(root, &ext_base, KEY_QUERY_VALUE)
                && read_sz(&key, None).as_deref() == Some(PROG_ID)
            {
                drop(key);
                delete_value_if_exists(root, &ext_base, None);
            }
        }
        let _ = delete_tree_if_exists(root, r"Software\Classes\Applications\Plume.exe");
        let _ = delete_tree_if_exists(root, &format!(r"Software\Classes\{PROG_ID}"));
    }
    notify_shell_associations_changed();
    Ok(())
}

/// 判断 `.md` 文件关联当前是否已注册。
pub fn is_file_association_registered() -> bool {
    let prog_cmd = format!(r"Software\Classes\{PROG_ID}\shell\open\command");
    let has_prog = open_key(HKEY_CURRENT_USER, &prog_cmd, KEY_QUERY_VALUE).is_some()
        || open_key(HKEY_LOCAL_MACHINE, &prog_cmd, KEY_QUERY_VALUE).is_some();
    if !has_prog {
        return false;
    }
    let owp = r"Software\Classes\.md\OpenWithProgids";
    let has_hkcu = open_key(HKEY_CURRENT_USER, owp, KEY_QUERY_VALUE)
        .is_some_and(|k| read_sz(&k, Some(PROG_ID)).is_some());
    let has_hklm = open_key(HKEY_LOCAL_MACHINE, owp, KEY_QUERY_VALUE)
        .is_some_and(|k| read_sz(&k, Some(PROG_ID)).is_some());
    has_hkcu || has_hklm
}

/// 一键注册右键菜单与 `.md` 文件关联（供安装器/命令行调用）。
pub fn register_all(exe: &Path, locale: Locale) -> io::Result<()> {
    register_file_association(exe, locale)?;
    register_context_menu(exe, locale)?;
    Ok(())
}

/// 一键清理所有右键菜单与 `.md` 文件关联（供卸载器/命令行调用）。
pub fn unregister_all() -> io::Result<()> {
    let _ = unregister_context_menu();
    let _ = unregister_file_association();
    Ok(())
}

/// 打开 Windows「默认应用」设置页面，方便用户在 Win10/11 上将 `.md` 默认打开方式锁定为 Plume。
pub fn open_default_apps_settings() {
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("ms-settings:defaultapps"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_icon_strings_quote_spaces() {
        let exe = Path::new(r"C:\Program Files\Plume\Plume.exe");
        assert_eq!(
            format_open_command(exe),
            r#""C:\Program Files\Plume\Plume.exe" "%1""#
        );
        assert_eq!(
            format_icon_location(exe),
            r#""C:\Program Files\Plume\Plume.exe",0"#
        );
    }

    #[test]
    fn an_existing_default_program_is_left_alone() {
        let installed = |prog_id: &str| prog_id == "VSCode.md";
        assert!(should_claim_default(None, installed));
        assert!(should_claim_default(Some(""), installed));
        assert!(should_claim_default(Some(PROG_ID), installed));
        assert!(!should_claim_default(Some("VSCode.md"), installed));
        // 占着的程序已经卸载，留着也打不开
        assert!(should_claim_default(Some("Typora.md"), installed));
    }

    #[test]
    fn markdown_extensions_include_md_and_markdown() {
        assert!(MARKDOWN_EXTS.contains(&".md"));
        assert!(MARKDOWN_EXTS.contains(&".markdown"));
    }
}
