//! 工作区连到哪里：对象存储或 WebDAV 的地址等。存在设置文件里，密码不在其中（在系统的凭据管理器里）。

use serde::{Deserialize, Serialize};

use super::http::{self, Endpoint, EndpointError};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteKind {
    #[default]
    S3,
    WebDav,
}

/// 连接时试出来的服务器能力，决定覆盖文件之前要不要自己先查一遍
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Abilities {
    /// 支持“没变过才覆盖”（`If-Match`），过期时返回 412
    pub match_on_write: bool,
    /// 支持“不存在才新建”：S3 的 `If-None-Match: *`，WebDAV 的 `MOVE` 加 `Overwrite: F`
    pub create_only: bool,
}

/// 一个工作区的云端设置
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteConfig {
    /// 本机的工作区文件夹
    pub folder: String,
    pub kind: RemoteKind,
    pub endpoint: String,
    /// S3 的桶
    pub bucket: String,
    /// S3 的区域；为空时按地址猜
    pub region: String,
    /// 放在桶或 WebDAV 目录下的哪个文件夹里；为空就是根
    pub prefix: String,
    /// S3 的 Access Key ID，WebDAV 的用户名
    pub user: String,
    pub abilities: Abilities,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Endpoint(EndpointError),
    MissingBucket,
    MissingUser,
    BadPrefix,
}

impl RemoteConfig {
    /// 检查填得对不对，返回拆开的地址
    pub fn check(&self) -> Result<Endpoint, ConfigError> {
        let endpoint = http::parse_endpoint(&self.endpoint).map_err(ConfigError::Endpoint)?;
        if self.user.trim().is_empty() {
            return Err(ConfigError::MissingUser);
        }
        if self.kind == RemoteKind::S3 {
            let bucket = self.bucket.trim();
            if bucket.is_empty() || !bucket.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')) {
                return Err(ConfigError::MissingBucket);
            }
        }
        let prefix = self.clean_prefix();
        if prefix.split('/').any(|p| p == "." || p == "..") || prefix.contains(['\\', '?', '#']) || prefix.chars().any(char::is_control) {
            return Err(ConfigError::BadPrefix);
        }
        Ok(endpoint)
    }

    /// 去掉首尾斜杠和空段的文件夹名
    pub fn clean_prefix(&self) -> String {
        self.prefix.trim().split('/').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/")
    }

    /// 指的是哪一份云端数据。换了地址、桶或文件夹就是另一份，不能沿用原来的同步记录
    pub fn identity(&self) -> String {
        let place = http::parse_endpoint(&self.endpoint).map_or_else(|_| self.endpoint.trim().to_lowercase(), |e| format!("{}{}", e.host, e.path));
        let kind = match self.kind {
            RemoteKind::S3 => "s3",
            RemoteKind::WebDav => "webdav",
        };
        [kind, &place, self.bucket.trim(), &self.clean_prefix(), self.user.trim()].join("\n")
    }

    /// 密码在凭据管理器里的名字。同一个账号的几个工作区共用一份
    pub fn credential_name(&self) -> String {
        let host = http::parse_endpoint(&self.endpoint).map_or_else(|_| self.endpoint.trim().to_string(), |e| e.host);
        format!("Plume sync: {}@{host}", self.user.trim())
    }

    /// 只够同步用的 S3 权限策略（AWS 的写法，MinIO 等自建服务也认）：列出这个文件夹，读、写、删除里面的文件
    pub fn least_privilege_policy(&self) -> String {
        let bucket = match self.bucket.trim() {
            "" => "YOUR-BUCKET",
            name => name,
        };
        let prefix = match self.clean_prefix() {
            p if p.is_empty() => p,
            p => p + "/",
        };
        let mut list = serde_json::json!({
            "Effect": "Allow",
            "Action": "s3:ListBucket",
            "Resource": format!("arn:aws:s3:::{bucket}"),
        });
        if !prefix.is_empty() {
            list["Condition"] = serde_json::json!({ "StringLike": { "s3:prefix": format!("{prefix}*") } });
        }
        let files = serde_json::json!({
            "Effect": "Allow",
            "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
            "Resource": format!("arn:aws:s3:::{bucket}/{prefix}*"),
        });
        let policy = serde_json::json!({ "Version": "2012-10-17", "Statement": [list, files] });
        serde_json::to_string_pretty(&policy).unwrap_or_default()
    }

    /// 签名用的区域：没填就从常见的地址写法里取
    pub fn effective_region(&self) -> String {
        let set = self.region.trim();
        if !set.is_empty() {
            return set.to_string();
        }
        let host = http::parse_endpoint(&self.endpoint).map(|e| e.host_name().to_string()).unwrap_or_default();
        let parts: Vec<&str> = host.split('.').collect();
        let guess = match parts.as_slice() {
            // s3.us-west-2.amazonaws.com、s3.us-west-004.backblazeb2.com、s3.eu-central-1.wasabisys.com
            ["s3", region, _, _] => *region,
            // cos.ap-guangzhou.myqcloud.com
            ["cos", region, "myqcloud", "com"] => *region,
            // oss-cn-hangzhou.aliyuncs.com
            [oss, "aliyuncs", "com"] => oss.strip_prefix("oss-").unwrap_or(oss),
            [_, "r2", "cloudflarestorage", "com"] => "auto",
            _ => "us-east-1",
        };
        guess.to_string()
    }

    /// 桶名放在域名里还是路径里。这几家只认（或推荐）放在域名里，其余用路径，自建服务都支持
    pub fn bucket_in_host(&self, endpoint: &Endpoint) -> bool {
        let host = endpoint.host_name();
        // 桶名里有点时和通配证书对不上
        !self.bucket.contains('.')
            && [".amazonaws.com", ".aliyuncs.com", ".myqcloud.com", ".volces.com", ".myhuaweicloud.com"].iter().any(|d| host.ends_with(d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s3(endpoint: &str) -> RemoteConfig {
        RemoteConfig { endpoint: endpoint.into(), bucket: "notes".into(), user: "AK".into(), ..Default::default() }
    }

    #[test]
    fn regions_and_addressing() {
        for (endpoint, region, in_host) in [
            ("https://s3.us-west-2.amazonaws.com", "us-west-2", true),
            ("s3.us-west-004.backblazeb2.com", "us-west-004", false),
            ("https://abc.r2.cloudflarestorage.com", "auto", false),
            ("oss-cn-hangzhou.aliyuncs.com", "cn-hangzhou", true),
            ("cos.ap-guangzhou.myqcloud.com", "ap-guangzhou", true),
            ("http://192.168.1.5:9000", "us-east-1", false),
        ] {
            let c = s3(endpoint);
            assert_eq!(c.effective_region(), region, "{endpoint}");
            assert_eq!(c.bucket_in_host(&c.check().unwrap()), in_host, "{endpoint}");
        }
    }

    #[test]
    fn the_policy_covers_only_this_folder() {
        let whole = RemoteConfig { bucket: "b".into(), ..Default::default() }.least_privilege_policy();
        assert!(whole.contains("arn:aws:s3:::b/*") && !whole.contains("Condition"), "{whole}");
        let folder = RemoteConfig { bucket: "b".into(), prefix: "/a/n/".into(), ..Default::default() }.least_privilege_policy();
        assert!(folder.contains("arn:aws:s3:::b/a/n/*") && folder.contains("\"s3:prefix\": \"a/n/*\""), "{folder}");
    }

    #[test]
    fn mistakes_are_caught_before_connecting() {
        assert_eq!(s3("http://example.com").check(), Err(ConfigError::Endpoint(EndpointError::Insecure)));
        assert_eq!(RemoteConfig { bucket: "a/b".into(), ..s3("x.com") }.check(), Err(ConfigError::MissingBucket));
        assert_eq!(RemoteConfig { user: " ".into(), ..s3("x.com") }.check(), Err(ConfigError::MissingUser));
        assert_eq!(RemoteConfig { prefix: "a/../b".into(), ..s3("x.com") }.check(), Err(ConfigError::BadPrefix));
        let c = RemoteConfig { prefix: "/笔记//我的/".into(), ..s3("https://X.com/") };
        assert!(c.check().is_ok());
        assert_eq!(c.clean_prefix(), "笔记/我的");
        // 写法不同、指的是同一个地方
        assert_eq!(c.identity(), RemoteConfig { prefix: "笔记/我的".into(), ..s3("x.com") }.identity());
        assert_ne!(c.identity(), s3("x.com").identity());
    }

    #[test]
    fn settings_from_other_versions_still_load() {
        let c: RemoteConfig = serde_json::from_str(r#"{"folder":"D:/n","kind":"web_dav","endpoint":"x.com","future":1}"#).unwrap();
        assert_eq!((c.kind, c.folder.as_str()), (RemoteKind::WebDav, "D:/n"));
    }
}
