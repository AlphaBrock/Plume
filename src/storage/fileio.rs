//! 读写 Markdown 文件：记住 BOM 和换行符，保存时原样还原；写入先写临时文件再替换，中途出错不会留下半截文件。
//! 内存里的文本一律是 LF、不带 BOM。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const BOM: &str = "\u{feff}";

/// 文件的 BOM 和换行符。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileFormat {
    pub bom: bool,
    pub crlf: bool,
}

/// 把读到的字节转成内存文本。不是 UTF-8 时报错，不能当成空文档打开，否则保存会覆盖原文件。
pub fn decode(bytes: Vec<u8>) -> io::Result<(String, FileFormat)> {
    let text = String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "not UTF-8 encoded; convert it to UTF-8 first",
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
    Ok((text, FileFormat { bom, crlf }))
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
    out.into_bytes()
}

pub fn write(path: &Path, text: &str, format: FileFormat) -> io::Result<()> {
    write_atomic(path, &encode(text, format))
}

/// 先写同目录下的临时文件并落盘，再替换目标文件。
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_path(path);
    let result = (|| {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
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
        assert_eq!(format, FileFormat { bom: true, crlf: true });
        assert_eq!(encode(&text, format), original);
    }

    #[test]
    fn plain_lf_file_stays_lf() {
        let (text, format) = decode(b"a\nb\n".to_vec()).unwrap();
        assert_eq!(format, FileFormat::default());
        assert_eq!(encode(&text, format), b"a\nb\n");
    }

    #[test]
    fn rejects_non_utf8() {
        // GBK 编码的“中文”
        assert!(decode(vec![0xd6, 0xd0, 0xce, 0xc4]).is_err());
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("md-fileio-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        fs::write(&path, "old").unwrap();
        write(&path, "new\n", FileFormat { bom: false, crlf: true }).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new\r\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
