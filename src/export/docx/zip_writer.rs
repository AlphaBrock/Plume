//! 零外部依赖的标准 PKZIP 2.0 写入器（复用 `miniz_oxide` raw DEFLATE 压缩），
//! 专为生成符合 OPC / OOXML（`.docx`）规范的归档设计。

/// 标准 IEEE 802.3 CRC-32 校验和。
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

struct ZipEntryMeta {
    name: Vec<u8>,
    method: u16,
    crc: u32,
    compressed_len: u32,
    uncompressed_len: u32,
    local_header_offset: u32,
}

pub struct ZipWriter {
    buf: Vec<u8>,
    entries: Vec<ZipEntryMeta>,
}

/// 合法的非零 MS-DOS 日期/时间（2026-01-01 00:00:00），避免严格解压器报时间戳异常。
const DOS_TIME: u16 = 0x0000;
const DOS_DATE: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;
/// 标记文件名为 UTF-8（PKZIP Bit 11）。
const UTF8_FLAG: u16 = 0x0800;

impl ZipWriter {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            entries: Vec::with_capacity(24),
        }
    }

    /// 写入文本/XML 条目（使用 DEFLATE 压缩，压缩后更大时自动回退 STORE）。
    pub fn add_deflated(&mut self, path: &str, data: &[u8]) {
        let compressed = miniz_oxide::deflate::compress_to_vec(data, 6);
        if compressed.len() < data.len() {
            self.write_entry(path, data, &compressed, 8);
        } else {
            self.write_entry(path, data, data, 0);
        }
    }

    /// 写入已压缩二进制条目（如 PNG / JPEG / GIF，使用 STORE 避免白费 CPU）。
    pub fn add_stored(&mut self, path: &str, data: &[u8]) {
        self.write_entry(path, data, data, 0);
    }

    fn write_entry(&mut self, path: &str, raw: &[u8], payload: &[u8], method: u16) {
        let normalized = path.replace('\\', "/");
        let name = normalized.into_bytes();
        let crc = crc32(raw);
        let offset = self.buf.len() as u32;
        let compressed_len = payload.len() as u32;
        let uncompressed_len = raw.len() as u32;

        // Local File Header (30 bytes + name)
        self.buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        self.buf.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        self.buf.extend_from_slice(&UTF8_FLAG.to_le_bytes());
        self.buf.extend_from_slice(&method.to_le_bytes());
        self.buf.extend_from_slice(&DOS_TIME.to_le_bytes());
        self.buf.extend_from_slice(&DOS_DATE.to_le_bytes());
        self.buf.extend_from_slice(&crc.to_le_bytes());
        self.buf.extend_from_slice(&compressed_len.to_le_bytes());
        self.buf.extend_from_slice(&uncompressed_len.to_le_bytes());
        self.buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        self.buf.extend_from_slice(&name);
        self.buf.extend_from_slice(payload);

        self.entries.push(ZipEntryMeta {
            name,
            method,
            crc,
            compressed_len,
            uncompressed_len,
            local_header_offset: offset,
        });
    }

    pub fn finish(mut self) -> Vec<u8> {
        let cd_offset = self.buf.len() as u32;
        for e in &self.entries {
            // Central Directory File Header (46 bytes + name)
            self.buf.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            self.buf.extend_from_slice(&20u16.to_le_bytes()); // version made by
            self.buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
            self.buf.extend_from_slice(&UTF8_FLAG.to_le_bytes());
            self.buf.extend_from_slice(&e.method.to_le_bytes());
            self.buf.extend_from_slice(&DOS_TIME.to_le_bytes());
            self.buf.extend_from_slice(&DOS_DATE.to_le_bytes());
            self.buf.extend_from_slice(&e.crc.to_le_bytes());
            self.buf.extend_from_slice(&e.compressed_len.to_le_bytes());
            self.buf.extend_from_slice(&e.uncompressed_len.to_le_bytes());
            self.buf.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // disk number
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            self.buf.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            self.buf.extend_from_slice(&e.local_header_offset.to_le_bytes());
            self.buf.extend_from_slice(&e.name);
        }
        let cd_size = (self.buf.len() as u32) - cd_offset;
        let count = self.entries.len() as u16;

        // End of Central Directory Record (22 bytes)
        self.buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // disk number
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        self.buf.extend_from_slice(&count.to_le_bytes());
        self.buf.extend_from_slice(&count.to_le_bytes());
        self.buf.extend_from_slice(&cd_size.to_le_bytes());
        self.buf.extend_from_slice(&cd_offset.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
        self.buf
    }
}
