//! 读写 Markdown 文件：记住编码、BOM 和换行符，保存时原样还原；写入先写临时文件再替换，中途出错不会留下半截文件。
//! 内存里的文本一律是 LF、不带 BOM。

use std::borrow::Cow;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use encoding_rs::GB18030;
use serde::{Deserialize, Serialize};

const BOM: &str = "\u{feff}";

/// 文件的文字编码。不是 UTF-8 的中文文件多半是 GBK（旧版记事本等的默认编码）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextEncoding {
    #[default]
    Utf8,
    Gbk,
}

/// 文件的编码、BOM 和换行符。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileFormat {
    pub bom: bool,
    pub crlf: bool,
    pub encoding: TextEncoding,
}

/// 把字节解成文字：先按 UTF-8，不是的话按 GBK（用包含 GBK 的 GB18030 解码）。
/// 只有解出来再编回去和原字节完全一样才认作 GBK，这样保存时没改过的地方一个字节都不会变。
/// 两种都不是时原样还回字节
pub fn decode_text(bytes: Vec<u8>) -> Result<(String, TextEncoding), Vec<u8>> {
    let bytes = match String::from_utf8(bytes) {
        Ok(text) => return Ok((text, TextEncoding::Utf8)),
        Err(e) => e.into_bytes(),
    };
    let Some(text) = GB18030.decode_without_bom_handling_and_without_replacement(&bytes) else {
        return Err(bytes);
    };
    let text = text.into_owned();
    if *encode_text(&text, TextEncoding::Gbk) == *bytes {
        Ok((text, TextEncoding::Gbk))
    } else {
        Err(bytes)
    }
}

/// 把文字按编码转成字节。GBK 文件按 GB18030 写：GBK 里有的字写出来和 GBK 完全一样，
/// GBK 里没有的字（如 emoji）也不会丢
pub fn encode_text(text: &str, encoding: TextEncoding) -> Cow<'_, [u8]> {
    match encoding {
        TextEncoding::Utf8 => Cow::Borrowed(text.as_bytes()),
        TextEncoding::Gbk => GB18030.encode(text).0,
    }
}

/// 把读到的字节转成内存文本。编码认不出时报错，不能当成空文档打开，否则保存会覆盖原文件。
pub fn decode(bytes: Vec<u8>) -> io::Result<(String, FileFormat)> {
    let (text, encoding) = decode_text(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "neither UTF-8 nor GBK encoded; convert it to UTF-8 first",
        )
    })?;
    let (text, bom) = match text.strip_prefix(BOM) {
        Some(rest) => (rest.to_string(), true),
        None => (text, false),
    };
    // 以 CRLF 为主的文件按 CRLF 保存；混用时统一成多数的那种
    let crlf_count = text.matches("\r\n").count();
    let lf_count = text.matches('\n').count() - crlf_count;
    let crlf = crlf_count > 0 && crlf_count >= lf_count;
    let text = text.replace("\r\n", "\n");
    Ok((text, FileFormat { bom, crlf, encoding }))
}

pub fn read(path: &Path) -> io::Result<(String, FileFormat)> {
    decode(fs::read(path)?)
}

/// 把内存文本按文件格式还原成字节。
pub fn encode(text: &str, format: FileFormat) -> Vec<u8> {
    let text = text.replace("\r\n", "\n");
    let mut out = String::with_capacity(text.len() + 8);
    if format.bom {
        out.push_str(BOM);
    }
    if format.crlf {
        out.push_str(&text.replace('\n', "\r\n"));
    } else {
        out.push_str(&text);
    }
    match format.encoding {
        TextEncoding::Utf8 => out.into_bytes(),
        TextEncoding::Gbk => encode_text(&out, TextEncoding::Gbk).into_owned(),
    }
}

#[cfg(test)]
pub fn write(path: &Path, text: &str, format: FileFormat) -> io::Result<()> {
    write_atomic(path, &encode(text, format))
}

/// 先写同目录下的临时文件并落盘，再替换目标文件。
/// 目标是符号链接时替换它指向的那个文件，链接本身保留。
/// 替换进去的其实是另一个文件，所以先把原文件的创建时间、隐藏属性和单独设过的权限搬过去。
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let linked = path.is_symlink().then(|| fs::canonicalize(path).ok()).flatten();
    let path = linked.as_deref().unwrap_or(path);
    let tmp = temp_path(path);
    let result = (|| {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        #[cfg(windows)]
        keep_attributes::copy(path, &tmp, &file);
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// 搬不过去就算了：内容能存下来更要紧。
#[cfg(windows)]
mod keep_attributes {
    use std::fs::{self, File, FileTimes};
    use std::os::windows::fs::{FileTimesExt, MetadataExt};
    use std::path::Path;

    use windows::Win32::Security::{
        ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetFileSecurityW, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, INHERITED_ACE, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, SetFileSecurityW,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW,
    };
    use windows::core::{BOOL, HSTRING};

    pub fn copy(from: &Path, to: &Path, file: &File) {
        let Ok(original) = fs::metadata(from) else {
            // 新文件，没有要保留的
            return;
        };
        if let Ok(created) = original.created() {
            let _ = file.set_times(FileTimes::new().set_created(created));
        }
        let hidden = original.file_attributes() & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0);
        if hidden != 0 {
            let _ = unsafe { SetFileAttributesW(&HSTRING::from(to), FILE_FLAGS_AND_ATTRIBUTES(hidden)) };
        }
        copy_permissions(from, to);
    }

    /// 从文件夹继承来的权限新文件自己就有，只有单独设过的才要搬。
    fn copy_permissions(from: &Path, to: &Path) {
        let mut needed = 0;
        let from = HSTRING::from(from);
        unsafe {
            let _ = GetFileSecurityW(&from, DACL_SECURITY_INFORMATION.0, None, 0, &mut needed);
            if needed == 0 {
                return;
            }
            // 安全描述符要按 8 字节对齐
            let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
            let descriptor = PSECURITY_DESCRIPTOR(buffer.as_mut_ptr().cast());
            if GetFileSecurityW(&from, DACL_SECURITY_INFORMATION.0, Some(descriptor), needed, &mut needed).as_bool()
                && customized(descriptor)
            {
                let _ = SetFileSecurityW(&HSTRING::from(to), DACL_SECURITY_INFORMATION, descriptor);
            }
        }
    }

    /// 权限是不是单独设过：不再从文件夹继承，或者有不是继承来的条目。
    unsafe fn customized(descriptor: PSECURITY_DESCRIPTOR) -> bool {
        unsafe {
            let (mut control, mut revision) = (0u16, 0u32);
            if GetSecurityDescriptorControl(descriptor, &mut control, &mut revision).is_err() {
                return false;
            }
            if control & SE_DACL_PROTECTED.0 != 0 {
                return true;
            }
            let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
            let mut list: *mut ACL = std::ptr::null_mut();
            if GetSecurityDescriptorDacl(descriptor, &mut present, &mut list, &mut defaulted).is_err() || list.is_null() {
                return false;
            }
            (0..(*list).AceCount as u32).any(|index| {
                let mut entry = std::ptr::null_mut();
                GetAce(list, index, &mut entry).is_ok()
                    && (*entry.cast::<ACE_HEADER>()).AceFlags as u32 & INHERITED_ACE.0 == 0
            })
        }
    }
}

fn temp_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_bom_and_crlf() {
        let original = "\u{feff}# 标题\r\n\r\n段落\r\n".as_bytes().to_vec();
        let (text, format) = decode(original.clone()).unwrap();
        assert_eq!(text, "# 标题\n\n段落\n");
        assert_eq!(format, FileFormat { bom: true, crlf: true, encoding: TextEncoding::Utf8 });
        assert_eq!(encode(&text, format), original);
    }

    #[test]
    fn plain_lf_file_stays_lf() {
        let (text, format) = decode(b"a\nb\n".to_vec()).unwrap();
        assert_eq!(format, FileFormat::default());
        assert_eq!(encode(&text, format), b"a\nb\n");
    }

    #[test]
    fn gbk_files_open_and_save_back_byte_for_byte() {
        // GBK 编码的“# 中文\r\n\r\n段落”
        let original = vec![b'#', b' ', 0xd6, 0xd0, 0xce, 0xc4, b'\r', b'\n', b'\r', b'\n', 0xb6, 0xce, 0xc2, 0xe4];
        let (text, format) = decode(original.clone()).unwrap();
        assert_eq!(text, "# 中文\n\n段落");
        assert_eq!(format, FileFormat { bom: false, crlf: true, encoding: TextEncoding::Gbk });
        assert_eq!(encode(&text, format), original);
        // 改了内容按 GBK 写回；GBK 里没有的字也不丢
        let edited = encode("中文 😀", format);
        assert_eq!(&edited[..4], &[0xd6, 0xd0, 0xce, 0xc4]);
        assert_eq!(decode(edited).unwrap().0, "中文 😀");
    }

    #[test]
    fn rejects_bytes_that_are_neither_utf8_nor_gbk() {
        // 0xff 在 GBK 里不能打头；0x80 解成 € 但编回去不是 0x80，认作 GBK 会改坏原文件
        assert!(decode(vec![b'a', 0xff, 0xfe]).is_err());
        assert!(decode(vec![b'a', 0x80, b'b']).is_err());
    }

    #[test]
    fn atomic_write_goes_through_symlinks() {
        let dir = std::env::temp_dir().join(format!("md-fileio-link-{}", std::process::id()));
        fs::create_dir_all(dir.join("real")).unwrap();
        let (target, link) = (dir.join("real/doc.md"), dir.join("link.md"));
        fs::write(&target, "old").unwrap();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, &link);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link);
        // Windows 上没开开发者模式的普通账户建不了符号链接，测不了就跳过
        if linked.is_ok() {
            write_atomic(&link, b"new").unwrap();
            assert!(link.is_symlink());
            assert_eq!(fs::read(&target).unwrap(), b"new");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("md-fileio-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        fs::write(&path, "old").unwrap();
        write(&path, "new\n", FileFormat { bom: false, crlf: true, ..Default::default() }).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new\r\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn saving_keeps_permissions_hidden_flag_and_creation_time() {
        use std::ffi::OsStr;
        use std::os::windows::fs::MetadataExt;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let dir = std::env::temp_dir().join(format!("md-fileio-acl-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // 测试程序没有控制台，不加这个标志每条命令都会弹出一个窗口，窗口一关命令就被中断，测试偶尔会失败
        let run = |program: &str, args: &[&OsStr]| {
            let out = std::process::Command::new(program).args(args).creation_flags(CREATE_NO_WINDOW).output().unwrap();
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let shown = |path: &Path| run("icacls", &[path.as_os_str()]);
        for (name, change) in [
            ("granted.md", &["/grant", "*S-1-1-0:(R)"][..]),
            // 断开继承，再单独给一条
            ("protected.md", &["/inheritance:d", "/grant", "*S-1-1-0:(R)"][..]),
        ] {
            let path = dir.join(name);
            fs::write(&path, "old").unwrap();
            let mut args = vec![path.as_os_str()];
            args.extend(change.iter().map(OsStr::new));
            run("icacls", &args);
            run("attrib", &[OsStr::new("+h"), path.as_os_str()]);
            let (before, metadata) = (shown(&path), fs::metadata(&path).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(30));
            write_atomic(&path, b"new").unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert_eq!(shown(&path), before, "{name}");
            let after = fs::metadata(&path).unwrap();
            assert_eq!(after.creation_time(), metadata.creation_time());
            assert_eq!(after.file_attributes() & 2, 2, "{name} is no longer hidden");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
