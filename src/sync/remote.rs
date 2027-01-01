//! 云端存储的统一接口：列出、读、写、删。S3 和 WebDAV 各实现一份，同步引擎只认这里。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use super::config::{Abilities, ConfigError, RemoteConfig, RemoteKind};
use super::http::Transport;
use super::s3::S3;
use super::webdav::WebDav;

/// 云端文件的版本。内容变了它就会变，用来判断上次同步之后别的电脑有没有改过
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteVersion {
    /// 服务器给的 ETag，去掉引号和表示“弱”的 `W/`；有的服务器不给
    pub etag: String,
    /// 服务器写的修改时间，原样保存
    pub modified: String,
    pub size: u64,
    /// ETag 是弱的：不能拿去做 `If-Match`（Apache 对刚写入的文件会先给弱的，过几秒变强）
    #[serde(skip)]
    pub weak: bool,
}

impl RemoteVersion {
    pub fn new(etag: Option<&str>, modified: Option<&str>, size: u64) -> Self {
        let raw = etag.unwrap_or_default().trim();
        let (weak, tag) = raw.strip_prefix("W/").map_or((false, raw), |t| (true, t));
        Self { etag: tag.trim_matches('"').to_string(), modified: modified.unwrap_or_default().trim().to_string(), size, weak }
    }

    /// 是不是同一个版本。有 ETag 就只看 ETag：有的服务器时间会自己变
    pub fn same_as(&self, other: &Self) -> bool {
        if self.size != other.size {
            return false;
        }
        if !self.etag.is_empty() && !other.etag.is_empty() {
            return self.etag == other.etag;
        }
        self.modified == other.modified
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    /// 相对同步根目录，`/` 分隔
    pub path: String,
    pub version: RemoteVersion,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteError {
    /// 写之前发现云端已经被别的电脑改了
    Changed,
    NotFound,
    /// 账号、密码或权限不对
    Denied,
    /// 连不上，或者中途断开；写操作这时不知道有没有成功
    Network(String),
    /// 服务器的应答看不懂，或者列表不完整
    BadAnswer(String),
    /// 空间满了
    Full,
    Server { status: u16, message: String },
    Cancelled,
}

impl RemoteError {
    /// 这个错误意味着后面的文件也不会成功，不用接着试
    pub fn is_fatal(&self) -> bool {
        matches!(self, Self::Denied | Self::Network(_) | Self::Full | Self::Cancelled)
    }
}

/// 写文件的条件
#[derive(Clone, Copy, Debug)]
pub enum Expect<'a> {
    /// 云端还没有这个文件
    Absent,
    /// 云端还是这个版本
    Version(&'a RemoteVersion),
}

pub trait Remote: Send + Sync {
    /// 连上试一遍：能不能列、能不能写，支持哪些写入条件。会写一个很小的临时文件再删掉
    fn probe(&self) -> Result<Abilities, RemoteError>;
    /// 列出全部文件。列不全必须报错，不能返回一部分：少列的会被当成别的电脑删掉了
    fn list(&self) -> Result<Vec<RemoteFile>, RemoteError>;
    fn read(&self, path: &str) -> Result<Vec<u8>, RemoteError>;
    /// 条件不符时返回 [`RemoteError::Changed`]，不覆盖。成功时返回写入后的版本
    fn write(&self, path: &str, bytes: &[u8], expect: Expect<'_>) -> Result<RemoteVersion, RemoteError>;
    /// 云端还是 `version` 才删。已经没有了也算成功
    fn delete(&self, path: &str, version: &RemoteVersion) -> Result<(), RemoteError>;
    /// 内容的 MD5 和这个版本对不对得上；看不出来时为 `None`
    fn same_content(&self, _version: &RemoteVersion, _bytes: &[u8]) -> Option<bool> {
        None
    }
}

/// 按设置连到云端。这里不发请求
pub fn open(config: &RemoteConfig, secret: &str, transport: Arc<dyn Transport>, cancel: Arc<AtomicBool>) -> Result<Box<dyn Remote>, ConfigError> {
    let endpoint = config.check()?;
    Ok(match config.kind {
        RemoteKind::S3 => Box::new(S3::new(config, endpoint, secret, transport, cancel)),
        RemoteKind::WebDav => Box::new(WebDav::new(config, endpoint, secret, transport, cancel)),
    })
}

/// 服务器返回的错误说明，截短了给用户看
pub(super) fn short_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(&body[..body.len().min(4096)]);
    // S3 和 SabreDAV 的错误是 XML，里面的 message 才是给人看的
    for tag in ["Message", "s:message", "message"] {
        if let Some(rest) = text.split_once(&format!("<{tag}>")).or_else(|| text.split_once(&format!("<{tag} ")))
            && let Some((message, _)) = rest.1.split_once('<')
        {
            return message.trim().chars().take(200).collect();
        }
    }
    if text.trim_start().starts_with('<') { String::new() } else { text.trim().chars().take(200).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_etag_when_both_have_one() {
        let v = |e: Option<&str>, m: &str, s| RemoteVersion::new(e, Some(m), s);
        assert!(v(Some("\"a\""), "1", 3).same_as(&v(Some("W/\"a\""), "2", 3)), "弱的和强的是同一个");
        assert!(!v(Some("\"a\""), "1", 3).same_as(&v(Some("\"b\""), "1", 3)));
        assert!(!v(None, "1", 3).same_as(&v(None, "2", 3)));
        assert!(v(None, "1", 3).same_as(&v(Some("\"a\""), "1", 3)));
        assert!(!v(Some("\"a\""), "1", 3).same_as(&v(Some("\"a\""), "1", 4)));
    }

    #[test]
    fn messages_from_xml_answers() {
        assert_eq!(short_message(b"<?xml?><Error><Code>X</Code><Message>No bucket</Message></Error>"), "No bucket");
        assert_eq!(short_message(b"<html><body>502</body></html>"), "");
        assert_eq!(short_message(b" plain "), "plain");
    }
}
