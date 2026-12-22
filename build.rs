//! 把 icon.svg 编成程序图标资源与 Windows 版本信息（VS_VERSION_INFO），
//! 资源管理器、任务管理器与「打开方式」对话框中显示的图标和应用名均来源于此。
//! 直接生成 .res 交给 MSVC 链接器，不依赖 Windows SDK 的 rc.exe；图标仍以 icon.svg 为唯一来源。

#[allow(dead_code)]
#[path = "src/ui/icon.rs"]
mod icon;

use std::path::{Path, PathBuf};
use std::{env, fs};

/// 资源管理器各种视图和高 DPI 下会用到的尺寸
const SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const GROUP_ID: u16 = 1;
const VERSION_ID: u16 = 1;
/// MOVEABLE | PURE | DISCARDABLE，rc.exe 给图标/版本资源的默认值
const MEMORY_FLAGS: u16 = 0x1030;
const LANGUAGE_NEUTRAL: u16 = 0;

fn icon_image(size: u32) -> Vec<u8> {
    let pixmap = icon::render(size).expect("icon.svg renders");
    let mut data = Vec::new();
    for value in [40u32, size, size * 2] {
        data.extend_from_slice(&value.to_le_bytes());
    }
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&32u16.to_le_bytes());
    data.extend_from_slice(&[0; 24]);
    for row in (0..size).rev() {
        for column in 0..size {
            let pixel = pixmap.pixel(column, row).unwrap().demultiply();
            data.extend_from_slice(&[pixel.blue(), pixel.green(), pixel.red(), pixel.alpha()]);
        }
    }
    let mask_row = size.div_ceil(32) * 4;
    data.resize(data.len() + (mask_row * size) as usize, 0);
    data
}

fn build_ico_file(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let count = images.len() as u16;
    let mut ico = Vec::new();
    // ICONDIR
    for value in [0u16, 1, count] {
        ico.extend_from_slice(&value.to_le_bytes());
    }
    let mut offset = 6u32 + (images.len() as u32) * 16;
    for (size, data) in images {
        let edge = if *size >= 256 { 0 } else { *size as u8 };
        ico.extend_from_slice(&[edge, edge, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in images {
        ico.extend_from_slice(data);
    }
    ico
}

fn push_utf16_nul(out: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16().chain(std::iter::once(0)) {
        out.extend_from_slice(&unit.to_le_bytes());
    }
}

fn pad4(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

fn version_node(key: &str, value_len: u16, value_type: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    buf.extend_from_slice(&value_len.to_le_bytes());
    buf.extend_from_slice(&value_type.to_le_bytes());
    push_utf16_nul(&mut buf, key);
    pad4(&mut buf);
    if !value.is_empty() {
        buf.extend_from_slice(value);
        if !children.is_empty() {
            pad4(&mut buf);
        }
    }
    for (idx, child) in children.iter().enumerate() {
        buf.extend_from_slice(child);
        if idx + 1 < children.len() {
            pad4(&mut buf);
        }
    }
    let len = buf.len() as u16;
    buf[0..2].copy_from_slice(&len.to_le_bytes());
    buf
}

fn version_string(key: &str, val: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    push_utf16_nul(&mut bytes, val);
    let words = (bytes.len() / 2) as u16;
    version_node(key, words, 1, &bytes, &[])
}

fn parse_pkg_version() -> (u16, u16, u16, u16, String) {
    let raw = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION must be set by Cargo");
    let mut parts = raw.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let build = parts.next().unwrap_or(0);
    (major, minor, patch, build, raw)
}

fn version_info_data() -> Vec<u8> {
    let (major, minor, patch, build, raw_ver) = parse_pkg_version();
    let dotted = format!("{major}.{minor}.{patch}.{build}");
    let ver_ms = (u32::from(major) << 16) | u32::from(minor);
    let ver_ls = (u32::from(patch) << 16) | u32::from(build);

    // VS_FIXEDFILEINFO (52 bytes)
    let mut fixed = Vec::with_capacity(52);
    for field in [
        0xFEEF_04BDu32, // dwSignature
        0x0001_0000,    // dwStrucVersion
        ver_ms,         // dwFileVersionMS
        ver_ls,         // dwFileVersionLS
        ver_ms,         // dwProductVersionMS
        ver_ls,         // dwProductVersionLS
        0x0000_003F,    // dwFileFlagsMask
        0x0000_0000,    // dwFileFlags
        0x0004_0004,    // dwFileOS (VOS_NT_WINDOWS32)
        0x0000_0001,    // dwFileType (VFT_APP)
        0x0000_0000,    // dwFileSubtype
        0x0000_0000,    // dwFileDateMS
        0x0000_0000,    // dwFileDateLS
    ] {
        fixed.extend_from_slice(&field.to_le_bytes());
    }

    let strings = vec![
        version_string("CompanyName", "Plume"),
        version_string("FileDescription", "Plume"),
        version_string("FileVersion", &dotted),
        version_string("InternalName", "Plume"),
        version_string("OriginalFilename", "Plume.exe"),
        version_string("ProductName", "Plume"),
        version_string("ProductVersion", &raw_ver),
        version_string("Comments", "WYSIWYG Markdown Editor"),
    ];
    let string_table = version_node("040904b0", 0, 1, &[], &strings);
    let string_file_info = version_node("StringFileInfo", 0, 1, &[], &[string_table]);

    let mut trans = Vec::with_capacity(4);
    trans.extend_from_slice(&0x0409u16.to_le_bytes());
    trans.extend_from_slice(&0x04B0u16.to_le_bytes());
    let var = version_node("Translation", 4, 0, &trans, &[]);
    let var_file_info = version_node("VarFileInfo", 0, 1, &[], &[var]);

    version_node(
        "VS_VERSION_INFO",
        fixed.len() as u16,
        0,
        &fixed,
        &[string_file_info, var_file_info],
    )
}

fn resource(output: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    for value in [data.len() as u32, 32] {
        output.extend_from_slice(&value.to_le_bytes());
    }
    for value in [0xFFFF, kind, 0xFFFF, id] {
        output.extend_from_slice(&value.to_le_bytes());
    }
    output.extend_from_slice(&0u32.to_le_bytes());
    output.extend_from_slice(&MEMORY_FLAGS.to_le_bytes());
    output.extend_from_slice(&LANGUAGE_NEUTRAL.to_le_bytes());
    output.extend_from_slice(&[0; 8]);
    output.extend_from_slice(data);
    output.resize(output.len().next_multiple_of(4), 0);
}

fn windows_resources(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut output = Vec::new();
    resource(&mut output, 0, 0, &[]);
    let mut group = Vec::new();
    for value in [0u16, 1, images.len() as u16] {
        group.extend_from_slice(&value.to_le_bytes());
    }
    for (index, (size, image)) in images.iter().enumerate() {
        let id = index as u16 + 1;
        resource(&mut output, RT_ICON, id, image);
        let edge = if *size >= 256 { 0 } else { *size as u8 };
        group.extend_from_slice(&[edge, edge, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&32u16.to_le_bytes());
        group.extend_from_slice(&(image.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    resource(&mut output, RT_GROUP_ICON, GROUP_ID, &group);
    resource(&mut output, RT_VERSION, VERSION_ID, &version_info_data());
    output
}

fn main() {
    println!("cargo:rerun-if-changed=icon.svg");
    println!("cargo:rerun-if-changed=src/ui/icon.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=PLUME_EXPORT_ICO");

    let windows = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }

    // 主线程默认只有 1 MB 栈，嵌套深一点的文档就会用光、整个程序退出。这里只是预留地址，用到才占内存
    println!("cargo:rustc-link-arg-bins=/STACK:8388608");

    let images: Vec<(u32, Vec<u8>)> = SIZES.into_iter().map(|s| (s, icon_image(s))).collect();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_path = out_dir.join("plume.res");
    fs::write(&res_path, windows_resources(&images)).expect("write plume.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());

    // 同步生成 .ico 供 Inno Setup 安装包复用（构建安装包时设置 PLUME_EXPORT_ICO=1，或文件不存在时自动生成）
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("installer").join("Plume.ico");
    let force_export = env::var_os("PLUME_EXPORT_ICO").is_some_and(|v| !v.is_empty());
    if force_export || !ico_path.exists() {
        if let Some(parent) = ico_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if Path::new(&manifest_dir).join("installer").is_dir() {
            let _ = fs::write(&ico_path, build_ico_file(&images));
        }
    }
}
