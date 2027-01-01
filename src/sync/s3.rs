//! S3 兼容的对象存储（AWS S3、Cloudflare R2、Backblaze B2、阿里云 OSS、腾讯云 COS、MinIO 等）。
//! 签名是 AWS Signature V4，文档：<https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-header-based-auth.html>。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use super::config::{Abilities, RemoteConfig};
use super::crypto::{amz_date, hex, hmac_sha256, md5_hex, percent_encode, sha256_hex};
use super::http::{self, Endpoint, Request, Response, Transport};
use super::remote::{Expect, Remote, RemoteError, RemoteFile, RemoteVersion, short_message};

pub struct S3 {
    transport: Arc<dyn Transport>,
    cancel: Arc<AtomicBool>,
    endpoint: Endpoint,
    /// 桶名不在域名里时，路径前面带上它
    bucket_path: String,
    region: String,
    /// 对象名的开头，不为空时以 `/` 结尾
    prefix: String,
    access_key: String,
    secret: String,
    abilities: Abilities,
}

impl S3 {
    pub fn new(config: &RemoteConfig, endpoint: Endpoint, secret: &str, transport: Arc<dyn Transport>, cancel: Arc<AtomicBool>) -> Self {
        let bucket = config.bucket.trim();
        let mut endpoint = endpoint;
        let in_host = config.bucket_in_host(&endpoint);
        if in_host && !endpoint.host.starts_with(&format!("{bucket}.")) {
            endpoint.host = format!("{bucket}.{}", endpoint.host);
        }
        let prefix = config.clean_prefix();
        Self {
            bucket_path: if in_host { endpoint.path.clone() } else { format!("{}/{bucket}", endpoint.path) },
            endpoint,
            region: config.effective_region(),
            prefix: if prefix.is_empty() { prefix } else { format!("{prefix}/") },
            access_key: config.user.trim().to_string(),
            secret: secret.trim().to_string(),
            abilities: config.abilities,
            transport,
            cancel,
        }
    }

    fn send(&self, method: &'static str, key: &str, query: &[(&str, &str)], headers: &[(&str, String)], body: &[u8]) -> Result<Response, RemoteError> {
        let path = format!("{}/{}", self.bucket_path, percent_encode(key, true));
        let request = self.signed(method, &path, query, headers, body, SystemTime::now());
        http::send(&*self.transport, &request, &self.cancel).map_err(|e| self.network(e))
    }

    fn network(&self, error: String) -> RemoteError {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) { RemoteError::Cancelled } else { RemoteError::Network(error) }
    }

    fn signed(&self, method: &'static str, path: &str, query: &[(&str, &str)], headers: &[(&str, String)], body: &[u8], now: SystemTime) -> Request {
        let date = amz_date(now);
        let day = &date[..8];
        let payload = sha256_hex(body);
        let mut query: Vec<(String, String)> =
            query.iter().map(|(k, v)| (percent_encode(k, false), percent_encode(v, false))).collect();
        query.sort();
        let query = query.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");

        let mut signed: Vec<(String, String)> = vec![
            ("host".into(), self.endpoint.host.clone()),
            ("x-amz-content-sha256".into(), payload.clone()),
            ("x-amz-date".into(), date.clone()),
        ];
        signed.extend(headers.iter().map(|(k, v)| (k.to_lowercase(), v.trim().to_string())));
        signed.sort();
        let names = signed.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
        let canonical_headers: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let canonical = format!("{method}\n{path}\n{query}\n{canonical_headers}\n{names}\n{payload}");

        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let to_sign = format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{}", sha256_hex(canonical.as_bytes()));
        let key = [day, &self.region, "s3", "aws4_request"]
            .iter()
            .fold(format!("AWS4{}", self.secret).into_bytes(), |key, part| hmac_sha256(&key, part.as_bytes()).to_vec());
        let signature = hex(&hmac_sha256(&key, to_sign.as_bytes()));

        let mut url = format!("{}{path}", self.endpoint.base());
        if !query.is_empty() {
            url = format!("{url}?{query}");
        }
        let mut request = Request::new(method, url).body(body.to_vec()).header(
            "Authorization",
            format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}", self.access_key),
        );
        // `Host` 由传输层按地址填
        request.headers.extend(signed.into_iter().filter(|(k, _)| k != "host"));
        request
    }

    fn head(&self, key: &str) -> Result<Option<RemoteVersion>, RemoteError> {
        let r = self.send("HEAD", key, &[], &[], b"")?;
        match r.status {
            200 => {
                let size = r.header("content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                Ok(Some(RemoteVersion::new(r.header("etag"), r.header("last-modified"), size)))
            }
            404 => Ok(None),
            _ => Err(error_from(&r)),
        }
    }

    fn key(&self, path: &str) -> String {
        format!("{}{path}", self.prefix)
    }

    /// 列一页，返回文件和下一页的标记
    fn page(&self, token: Option<&str>) -> Result<(Vec<RemoteFile>, Option<String>), RemoteError> {
        let mut query = vec![("list-type", "2"), ("max-keys", "1000"), ("prefix", self.prefix.as_str())];
        if let Some(token) = token {
            query.push(("continuation-token", token));
        }
        let r = self.send("GET", "", &query, &[], b"")?;
        if !r.ok() {
            return Err(error_from(&r));
        }
        parse_page(&r.body, &self.prefix).map_err(RemoteError::BadAnswer)
    }
}

fn parse_page(body: &[u8], prefix: &str) -> Result<(Vec<RemoteFile>, Option<String>), String> {
    let text = std::str::from_utf8(body).map_err(|e| e.to_string())?;
    let doc = roxmltree::Document::parse(text).map_err(|e| e.to_string())?;
    let root = doc.root_element();
    if root.tag_name().name() != "ListBucketResult" {
        return Err(format!("unexpected <{}>", root.tag_name().name()));
    }
    fn child<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
        node.children().find(|c| c.tag_name().name() == name).map(|c| c.text().unwrap_or_default())
    }
    let mut files = Vec::new();
    for item in root.children().filter(|c| c.tag_name().name() == "Contents") {
        let key = child(item, "Key").ok_or("an object without a key")?;
        let size = child(item, "Size").and_then(|s| s.trim().parse().ok()).ok_or("an object without a size")?;
        let path = key.strip_prefix(prefix).ok_or("an object outside the folder")?;
        // 网页控制台建的“文件夹”是以斜杠结尾的空对象
        if path.is_empty() || path.ends_with('/') {
            continue;
        }
        files.push(RemoteFile {
            path: path.to_string(),
            version: RemoteVersion::new(child(item, "ETag"), child(item, "LastModified"), size),
        });
    }
    let more = child(root, "IsTruncated").is_some_and(|t| t.trim() == "true");
    let next = child(root, "NextContinuationToken").filter(|t| !t.is_empty()).map(str::to_string);
    match (more, next) {
        (false, _) => Ok((files, None)),
        (true, Some(token)) => Ok((files, Some(token))),
        (true, None) => Err("the list is cut short".into()),
    }
}

fn error_from(r: &Response) -> RemoteError {
    let message = short_message(&r.body);
    let clock_is_off = String::from_utf8_lossy(&r.body).contains("RequestTimeTooSkewed");
    match r.status {
        401 | 403 if !clock_is_off => RemoteError::Denied,
        404 => RemoteError::NotFound,
        409 | 412 => RemoteError::Changed,
        507 => RemoteError::Full,
        300..=399 => RemoteError::BadAnswer(r.header("location").unwrap_or("redirect").to_string()),
        status => RemoteError::Server { status, message },
    }
}

impl Remote for S3 {
    fn probe(&self) -> Result<Abilities, RemoteError> {
        self.page(None)?;
        let key = self.key(&format!(".plume-probe-{}", std::process::id()));
        let put = |header: Option<(&str, String)>| self.send("PUT", &key, &[], header.as_slice(), b"plume");
        // 上次没删干净的先删掉，免得第一次就被当成已经存在
        let _ = self.send("DELETE", &key, &[], &[], b"");
        let only_new = || Some(("if-none-match", "*".to_string()));
        let mut abilities = Abilities::default();
        let first = put(only_new())?;
        if first.ok() {
            abilities.create_only = put(only_new())?.status == 412;
        } else {
            // 不认识条件的服务器返回 501 或 400：不带条件再写一次，能写就行
            let plain = put(None)?;
            if !plain.ok() {
                return Err(error_from(&plain));
            }
        }
        abilities.match_on_write = put(Some(("if-match", "\"0123456789abcdef0123456789abcdef\"".into())))?.status == 412;
        let removed = self.send("DELETE", &key, &[], &[], b"")?;
        if removed.ok() || removed.status == 404 { Ok(abilities) } else { Err(error_from(&removed)) }
    }

    fn list(&self) -> Result<Vec<RemoteFile>, RemoteError> {
        let mut all = Vec::new();
        let mut token = None;
        loop {
            let (files, next) = self.page(token.as_deref())?;
            all.extend(files);
            if next.is_some() && next == token {
                return Err(RemoteError::BadAnswer("the list does not advance".into()));
            }
            match next {
                Some(_) => token = next,
                None => return Ok(all),
            }
        }
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, RemoteError> {
        let r = self.send("GET", &self.key(path), &[], &[], b"")?;
        if !r.ok() {
            return Err(error_from(&r));
        }
        check_length(&r)?;
        Ok(r.body)
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Expect<'_>) -> Result<RemoteVersion, RemoteError> {
        let key = self.key(path);
        let condition = match expect {
            Expect::Absent if self.abilities.create_only => Some(("if-none-match", "*".to_string())),
            Expect::Version(v) if self.abilities.match_on_write && !v.etag.is_empty() && !v.weak => {
                Some(("if-match", format!("\"{}\"", v.etag)))
            }
            _ => None,
        };
        if condition.is_none() {
            // 服务器不支持按条件写：写之前先查一遍，中间的空隙没有办法
            let same = match (expect, self.head(&key)?) {
                (Expect::Absent, None) => true,
                (Expect::Version(v), Some(now)) => now.same_as(v),
                _ => false,
            };
            if !same {
                return Err(RemoteError::Changed);
            }
        }
        let r = self.send("PUT", &key, &[], condition.as_slice(), bytes)?;
        if !r.ok() {
            return Err(match error_from(&r) {
                // 按条件覆盖时对象已经没了，有的服务器返回 404
                RemoteError::NotFound if matches!(expect, Expect::Version(_)) => RemoteError::Changed,
                other => other,
            });
        }
        match r.header("etag") {
            Some(etag) => Ok(RemoteVersion::new(Some(etag), None, bytes.len() as u64)),
            None => self.head(&key)?.filter(|v| v.size == bytes.len() as u64).ok_or(RemoteError::Changed),
        }
    }

    fn delete(&self, path: &str, version: &RemoteVersion) -> Result<(), RemoteError> {
        let key = self.key(path);
        match self.head(&key)? {
            None => return Ok(()),
            Some(now) if !now.same_as(version) => return Err(RemoteError::Changed),
            Some(_) => {}
        }
        let r = self.send("DELETE", &key, &[], &[], b"")?;
        if r.ok() || r.status == 404 { Ok(()) } else { Err(error_from(&r)) }
    }

    fn same_content(&self, version: &RemoteVersion, bytes: &[u8]) -> Option<bool> {
        if version.size != bytes.len() as u64 {
            return Some(false);
        }
        // 分段上传或服务端加密的对象，ETag 不是内容的 MD5；不等不能说明什么
        (version.etag.len() == 32 && version.etag.eq_ignore_ascii_case(&md5_hex(bytes))).then_some(true)
    }
}

/// 中途断开时拿到的是半截内容，不能写进本机的文件
pub(super) fn check_length(r: &Response) -> Result<(), RemoteError> {
    let encoded = r.header("content-encoding").is_some_and(|e| !e.trim().is_empty() && !e.eq_ignore_ascii_case("identity"));
    match r.header("content-length").and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(n) if !encoded && n != r.body.len() => Err(RemoteError::Network("the download was cut short".into())),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::sync::test_util::NoNetwork;

    /// AWS 文档里的示例：桶 `examplebucket`，2013-05-24
    fn example() -> S3 {
        let config = RemoteConfig {
            endpoint: "https://s3.amazonaws.com".into(),
            bucket: "examplebucket".into(),
            region: "us-east-1".into(),
            user: "AKIAIOSFODNN7EXAMPLE".into(),
            ..Default::default()
        };
        let endpoint = config.check().unwrap();
        S3::new(&config, endpoint, "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", Arc::new(NoNetwork), Arc::default())
    }

    fn signature(r: &Request) -> &str {
        let (_, auth) = r.headers.iter().find(|(k, _)| k == "Authorization").unwrap();
        auth.rsplit_once("Signature=").unwrap().1
    }

    #[test]
    fn signatures_match_the_published_examples() {
        let s3 = example();
        let now = UNIX_EPOCH + Duration::from_secs(1_369_353_600);
        let r = s3.signed("GET", "/test.txt", &[], &[("Range", "bytes=0-9".into())], b"", now);
        assert_eq!(r.url, "https://examplebucket.s3.amazonaws.com/test.txt");
        assert_eq!(signature(&r), "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41");
        let r = s3.signed("GET", "/", &[("max-keys", "2"), ("prefix", "J")], &[], b"", now);
        assert_eq!(r.url, "https://examplebucket.s3.amazonaws.com/?max-keys=2&prefix=J");
        assert_eq!(signature(&r), "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7");
        let headers = [("date", "Fri, 24 May 2013 00:00:00 GMT".to_string()), ("x-amz-storage-class", "REDUCED_REDUNDANCY".into())];
        let r = s3.signed("PUT", "/test%24file.text", &[], &headers, b"Welcome to Amazon S3.", now);
        assert_eq!(signature(&r), "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd");
    }

    #[test]
    fn list_pages() {
        let page = |more: &str| {
            format!(
                "<?xml version=\"1.0\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{more}\
                 <Contents><Key>n/a &amp; 笔记.md</Key><LastModified>t</LastModified><ETag>&quot;ab&quot;</ETag><Size>3</Size></Contents>\
                 <Contents><Key>n/dir/</Key><Size>0</Size></Contents></ListBucketResult>"
            )
        };
        let (files, next) = parse_page(page("<IsTruncated>false</IsTruncated>").as_bytes(), "n/").unwrap();
        assert_eq!(next, None);
        assert_eq!(files, [RemoteFile { path: "a & 笔记.md".into(), version: RemoteVersion::new(Some("ab"), Some("t"), 3) }]);
        let more = "<IsTruncated>true</IsTruncated><NextContinuationToken>t1</NextContinuationToken>";
        assert_eq!(parse_page(page(more).as_bytes(), "n/").unwrap().1.as_deref(), Some("t1"));
        // 列不全、看不懂、不在文件夹里：都要报错
        assert!(parse_page(page("<IsTruncated>true</IsTruncated>").as_bytes(), "n/").is_err());
        assert!(parse_page(b"<html></html>", "").is_err());
        assert!(parse_page(&page("").as_bytes()[..120], "n/").is_err());
        assert!(parse_page(page("").as_bytes(), "other/").is_err());
    }

    #[test]
    fn errors() {
        let r = |status, body: &str| error_from(&Response { status, headers: Vec::new(), body: body.into() });
        assert_eq!(r(403, "<Error><Code>SignatureDoesNotMatch</Code></Error>"), RemoteError::Denied);
        let skewed = "<Error><Code>RequestTimeTooSkewed</Code><Message>clock</Message></Error>";
        assert_eq!(r(403, skewed), RemoteError::Server { status: 403, message: "clock".into() });
        assert_eq!(r(412, ""), RemoteError::Changed);
        let cut = Response { status: 200, headers: vec![("Content-Length".into(), "5".into())], body: b"abc".to_vec() };
        assert!(check_length(&cut).is_err());
    }
}
