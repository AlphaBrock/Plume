//! 更新包校验与解压：SHA-256、zip 里的 `Plume.exe`、CRC-32 与 PE 头。

use std::path::Path;

use super::release::is_hot_update_zip_name;

/// 纯 Rust FIPS 180-4 SHA-256（零额外依赖），返回原始 32 字节摘要。
pub(crate) fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_bytes(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// 从 `sha256sum` 文本或裸 64 位十六进制串中提取目标文件的期望 SHA-256 摘要。
pub fn parse_sha256_text(text: &str, filename: Option<&str>) -> Option<String> {
    let is_hex64 = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut bare_fallback = None;
    let mut any_named_line = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        if !is_hex64(hash) {
            continue;
        }
        let hash_lower = hash.to_ascii_lowercase();
        if let Some(rest) = parts.next() {
            any_named_line = true;
            if let Some(target) = filename {
                let clean_name = rest.trim_start_matches('*');
                let base = Path::new(clean_name)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(clean_name);
                if base.eq_ignore_ascii_case(target) {
                    return Some(hash_lower);
                }
            } else if bare_fallback.is_none() {
                bare_fallback = Some(hash_lower);
            }
        } else if bare_fallback.is_none() {
            bare_fallback = Some(hash_lower);
        }
    }
    // 若清单里列了文件名但未命中目标文件名，绝不误用其他文件的哈希
    if filename.is_some() && any_named_line {
        None
    } else {
        bare_fallback
    }
}

/// 校验下载到的 Windows PE 二进制头部（`MZ`）及可选的 SHA-256 摘要。
pub fn verify_downloaded_binary(
    bytes: &[u8],
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    if bytes.len() < 1024 || &bytes[..2] != b"MZ" {
        return Err("downloaded file is not a valid Windows executable".into());
    }
    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(bytes);
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!("SHA-256 mismatch (expected {expected}, got {actual})"));
        }
    }
    Ok(())
}

/// 热更新包解压后可执行文件的大小上限（当前 Release 版约 55 MB，留足余量）。
pub const MAX_UPDATE_EXE_BYTES: usize = 256 * 1024 * 1024;

/// 校验并展开下载到的热更新资产，返回待换壳的 `Plume.exe` 字节：
/// 1. 有校验摘要时先对下载到的原始文件（zip 或裸 exe）做 SHA-256 校验；
/// 2. zip 资产从中心目录取出 `Plume.exe` 解压并核对 CRC-32；
/// 3. 最终产物必须是合法 PE（`MZ`）。
pub fn unpack_downloaded_update(
    bytes: Vec<u8>,
    asset_name: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<Vec<u8>, String> {
    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!("SHA-256 mismatch (expected {expected}, got {actual})"));
        }
    }
    let exe = if asset_name.is_some_and(is_hot_update_zip_name) {
        extract_exe_from_zip(&bytes, MAX_UPDATE_EXE_BYTES)?
    } else {
        bytes
    };
    verify_downloaded_binary(&exe, None)?;
    Ok(exe)
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// 从 zip 中取出 `Plume.exe`（不区分大小写，允许位于子目录）。
/// 以中心目录记录的大小与偏移为准（兼容带数据描述符的归档），仅支持 STORE / DEFLATE，拒绝 zip64 与加密条目。
pub fn extract_exe_from_zip(zip: &[u8], max_len: usize) -> Result<Vec<u8>, String> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const CEN_SIG: u32 = 0x0201_4b50;
    const LOC_SIG: u32 = 0x0403_4b50;
    let bad = |what: &str| format!("invalid update package: {what}");

    // 末尾目录记录（EOCD）最短 22 字节，其后最多跟 65535 字节注释
    if zip.len() < 22 {
        return Err(bad("too small"));
    }
    let search_from = zip.len().saturating_sub(22 + 0xFFFF);
    let eocd = (search_from..=zip.len() - 22)
        .rev()
        .find(|&i| le_u32(zip, i) == Some(EOCD_SIG))
        .ok_or_else(|| bad("end of central directory not found"))?;
    let entries = le_u16(zip, eocd + 10).ok_or_else(|| bad("truncated EOCD"))?;
    let cd_size = le_u32(zip, eocd + 12).ok_or_else(|| bad("truncated EOCD"))?;
    let cd_offset = le_u32(zip, eocd + 16).ok_or_else(|| bad("truncated EOCD"))?;
    if entries == 0xFFFF || cd_size == u32::MAX || cd_offset == u32::MAX {
        return Err(bad("zip64 archives are not supported"));
    }

    let mut pos = cd_offset as usize;
    for _ in 0..entries {
        if le_u32(zip, pos) != Some(CEN_SIG) {
            return Err(bad("corrupt central directory"));
        }
        let field = |off: usize| le_u16(zip, pos + off).ok_or_else(|| bad("truncated entry"));
        let field32 = |off: usize| le_u32(zip, pos + off).ok_or_else(|| bad("truncated entry"));
        let flags = field(8)?;
        let method = field(10)?;
        let crc = field32(16)?;
        let comp_len = field32(20)?;
        let raw_len = field32(24)?;
        let name_len = field(28)? as usize;
        let extra_len = field(30)? as usize;
        let comment_len = field(32)? as usize;
        let local_offset = field32(42)?;
        let name_bytes = zip
            .get(pos + 46..pos + 46 + name_len)
            .ok_or_else(|| bad("truncated entry name"))?;
        pos += 46 + name_len + extra_len + comment_len;

        let name = String::from_utf8_lossy(name_bytes);
        let base = name.rsplit(['/', '\\']).next().unwrap_or(&name);
        if !base.eq_ignore_ascii_case("Plume.exe") {
            continue;
        }
        if flags & 1 != 0 {
            return Err(bad("encrypted entry"));
        }
        if comp_len == u32::MAX || raw_len == u32::MAX || local_offset == u32::MAX {
            return Err(bad("zip64 archives are not supported"));
        }
        if raw_len as usize > max_len {
            return Err(bad("executable is too large"));
        }

        let loc = local_offset as usize;
        if le_u32(zip, loc) != Some(LOC_SIG) {
            return Err(bad("corrupt local header"));
        }
        let loc_name = le_u16(zip, loc + 26).ok_or_else(|| bad("truncated local header"))? as usize;
        let loc_extra = le_u16(zip, loc + 28).ok_or_else(|| bad("truncated local header"))? as usize;
        let data_start = loc + 30 + loc_name + loc_extra;
        let data = zip
            .get(data_start..data_start + comp_len as usize)
            .ok_or_else(|| bad("truncated entry data"))?;

        let out = match method {
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, max_len)
                .map_err(|e| bad(&format!("inflate failed ({:?})", e.status)))?,
            m => return Err(bad(&format!("unsupported compression method {m}"))),
        };
        if out.len() != raw_len as usize {
            return Err(bad("size mismatch"));
        }
        if crate::export::docx::zip_writer::crc32(&out) != crc {
            return Err(bad("CRC-32 mismatch"));
        }
        return Ok(out);
    }
    Err(bad("Plume.exe not found in archive"))
}
