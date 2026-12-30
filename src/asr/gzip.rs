//! 轻量级 RFC 1952 `.gz` 解压器（复用 Plume 已有的 `miniz_oxide`，零新增依赖），
//! 用于解压按需下载的 `*.tzf.gz` / `silero_vad.onnx.gz` / `tinylid.bin.gz` / `tinypar.tpar.gz`。

#![allow(dead_code)]

use std::fs;
use std::path::Path;

use anyhow::{Context as _, bail};

/// 单个模型文件解压上限（256 MiB，防止畸形 gzip 炸弹）。
pub const MAX_MODEL_DECOMPRESSED_BYTES: usize = 256 * 1024 * 1024;

/// 解压 RFC 1952 gzip 字节流，校验头部魔数、压缩方式与尾部 `ISIZE`（模 2^32）。
pub fn gunzip_bytes(gz: &[u8], max_bytes: usize) -> anyhow::Result<Vec<u8>> {
    if gz.len() < 18 {
        bail!("gzip data truncated");
    }
    if gz[0] != 0x1f || gz[1] != 0x8b || gz[2] != 8 {
        bail!("not a valid deflate gzip stream");
    }
    let flg = gz[3];
    // 跳过 10 字节固定头
    let mut pos = 10usize;
    // FEXTRA
    if flg & 0x04 != 0 {
        if pos + 2 > gz.len() {
            bail!("gzip FEXTRA truncated");
        }
        let xlen = u16::from_le_bytes([gz[pos], gz[pos + 1]]) as usize;
        pos += 2;
        if pos + xlen > gz.len() {
            bail!("gzip FEXTRA payload truncated");
        }
        pos += xlen;
    }
    // FNAME (NUL-terminated)
    if flg & 0x08 != 0 {
        let Some(end) = gz[pos..].iter().position(|&b| b == 0) else {
            bail!("gzip FNAME unterminated");
        };
        pos += end + 1;
    }
    // FCOMMENT (NUL-terminated)
    if flg & 0x10 != 0 {
        let Some(end) = gz[pos..].iter().position(|&b| b == 0) else {
            bail!("gzip FCOMMENT unterminated");
        };
        pos += end + 1;
    }
    // FHCRC
    if flg & 0x02 != 0 {
        if pos + 2 > gz.len() {
            bail!("gzip FHCRC truncated");
        }
        pos += 2;
    }
    if pos + 8 > gz.len() {
        bail!("gzip payload/footer truncated");
    }
    let deflate_slice = &gz[pos..gz.len() - 8];
    let expected_isize = u32::from_le_bytes([
        gz[gz.len() - 4],
        gz[gz.len() - 3],
        gz[gz.len() - 2],
        gz[gz.len() - 1],
    ]);

    let out = miniz_oxide::inflate::decompress_to_vec_with_limit(deflate_slice, max_bytes)
        .map_err(|e| anyhow::anyhow!("gzip inflate failed: {e:?}"))?;

    if (out.len() as u32) != expected_isize {
        bail!(
            "gzip ISIZE mismatch: expected {expected_isize}, got {}",
            out.len() as u32
        );
    }
    Ok(out)
}

/// 将 `.gz` 文件解压到目标路径（先写 `.part` 再原子重命名）。
pub fn gunzip_file(src_gz: &Path, dst: &Path) -> anyhow::Result<u64> {
    let raw = fs::read(src_gz).with_context(|| format!("failed to read {}", src_gz.display()))?;
    let unpacked = gunzip_bytes(&raw, MAX_MODEL_DECOMPRESSED_BYTES)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dst.with_extension(format!("part.{}", std::process::id()));
    if let Err(err) = fs::write(&tmp, &unpacked) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(unpacked.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_gzip(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 0x08, 0x08, 0, 0, 0, 0, 0, 0xff];
        out.extend_from_slice(b"test.bin\0");
        out.extend_from_slice(&miniz_oxide::deflate::compress_to_vec(payload, 6));
        // CRC32 占位（本解码器校验 deflate + ISIZE；下载文件由外层 SHA-256 强校验）
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out
    }

    #[test]
    fn gunzip_roundtrip_with_fname() {
        let src = b"Plume tinyasr gzip test payload 1234567890!";
        let gz = make_gzip(src);
        let decoded = gunzip_bytes(&gz, 1024).unwrap();
        assert_eq!(decoded, src);
    }

    #[test]
    fn gunzip_rejects_bad_magic_and_oversize() {
        assert!(gunzip_bytes(b"not gzip at all 000000", 1024).is_err());
        let gz = make_gzip(&vec![b'A'; 4096]);
        assert!(gunzip_bytes(&gz, 128).is_err());
    }
}
