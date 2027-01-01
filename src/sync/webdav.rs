//! WebDAV（Nextcloud、群晖、Apache、Alist 等）。各家差别很大：有的不给 ETag，有的不理会 `If-Match`，
//! 所以覆盖和删除之前总是先查一遍现在的版本；新建先传成临时文件，再用不允许覆盖的改名放到位。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use super::config::{Abilities, RemoteConfig};
use super::crypto::{base64, percent_decode, percent_encode};
use super::http::{self, Endpoint, Request, Response, Transport};
use super::remote::{Expect, Remote, RemoteError, RemoteFile, RemoteVersion, short_message};
use super::s3::check_length;
use super::scan;

const TEMP_PREFIX: &str = ".plume-upload-";
/// 上传中断留下的临时文件，放这么久之后清掉
const TEMP_MAX_AGE_SECS: u64 = 24 * 3600;
const MAX_DEPTH: usize = 32;

const PROPFIND: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
    <d:propfind xmlns:d=\"DAV:\"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/><d:getetag/></d:prop></d:propfind>";

pub struct WebDav {
    transport: Arc<dyn Transport>,
    cancel: Arc<AtomicBool>,
    endpoint: Endpoint,
    /// 同步根目录，没有编码过，以 `/` 结尾
    root: String,
    /// 用户填的地址本身的路径，以 `/` 结尾。它下面的文件夹可以新建，它自己不行
    server_root: String,
    authorization: String,
    abilities: Abilities,
    /// 已经确认存在的文件夹，不用每次上传都建一遍
    made: Mutex<HashSet<String>>,
}

struct Entry {
    /// 没有编码过的完整路径，不以 `/` 结尾
    path: String,
    is_dir: bool,
    version: RemoteVersion,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl WebDav {
    pub fn new(config: &RemoteConfig, endpoint: Endpoint, password: &str, transport: Arc<dyn Transport>, cancel: Arc<AtomicBool>) -> Self {
        // 地址常是从浏览器或网盘的说明里复制来的，可能已经编码过
        let path = percent_decode(&endpoint.path).unwrap_or_else(|| endpoint.path.clone());
        let server_root = format!("{}/", path.trim_end_matches('/'));
        let prefix = config.clean_prefix();
        let root = if prefix.is_empty() { server_root.clone() } else { format!("{server_root}{prefix}/") };
        Self {
            authorization: format!("Basic {}", base64(format!("{}:{password}", config.user.trim()).as_bytes())),
            abilities: config.abilities,
            made: Mutex::default(),
            transport,
            cancel,
            endpoint,
            root,
            server_root,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.endpoint.base(), percent_encode(path, true))
    }

    fn send(&self, method: &'static str, path: &str, headers: &[(&str, String)], body: &[u8]) -> Result<Response, RemoteError> {
        let mut request = Request::new(method, self.url(path)).body(body.to_vec()).header("Authorization", self.authorization.clone());
        request.headers.extend(headers.iter().map(|(k, v)| (k.to_string(), v.clone())));
        http::send(&*self.transport, &request, &self.cancel).map_err(|e| {
            if self.cancel.load(Ordering::Relaxed) { RemoteError::Cancelled } else { RemoteError::Network(e) }
        })
    }

    /// 查一个路径；`depth` 为 1 时连同它直接包含的。不存在返回 [`RemoteError::NotFound`]
    fn propfind(&self, path: &str, depth: &str) -> Result<Vec<Entry>, RemoteError> {
        let headers = [("Depth", depth.to_string()), ("Content-Type", "application/xml; charset=utf-8".into())];
        let r = self.send("PROPFIND", path, &headers, PROPFIND.as_bytes())?;
        if r.status != 207 {
            return Err(match error_from(&r) {
                // 网页服务器没开 WebDAV 时常返回一个正常的网页
                RemoteError::Server { status, .. } if status < 300 || status == 405 => RemoteError::BadAnswer("not a WebDAV address".into()),
                other => other,
            });
        }
        parse_multistatus(&r.body).map_err(RemoteError::BadAnswer)
    }

    fn version(&self, path: &str) -> Result<Option<RemoteVersion>, RemoteError> {
        match self.propfind(path, "0") {
            Ok(list) => Ok(list.into_iter().find(|e| !e.is_dir).map(|e| e.version)),
            Err(RemoteError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn file(&self, path: &str) -> String {
        format!("{}{path}", self.root)
    }

    /// 逐层建好 `path` 所在的文件夹
    fn make_parents(&self, path: &str) -> Result<(), RemoteError> {
        let below = path.strip_prefix(&self.server_root).unwrap_or_default();
        let mut dir = self.server_root.clone();
        let Some((dirs, _)) = below.rsplit_once('/') else { return Ok(()) };
        for part in dirs.split('/').filter(|p| !p.is_empty()) {
            dir = format!("{dir}{part}/");
            if self.made.lock().is_ok_and(|m| m.contains(&dir)) {
                continue;
            }
            let r = self.send("MKCOL", &dir, &[], b"")?;
            // 已经有了：标准是 405，有的服务器返回 409 或 301
            let exists = || self.propfind(&dir, "0").is_ok_and(|l| l.iter().any(|e| e.is_dir));
            if !(r.ok() || r.status == 405 || exists()) {
                return Err(error_from(&r));
            }
            if let Ok(mut made) = self.made.lock() {
                made.insert(dir.clone());
            }
        }
        Ok(())
    }

    fn temp_path(&self, path: &str) -> String {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let dir = path.rfind('/').map_or("", |i| &path[..=i]);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        format!("{dir}{TEMP_PREFIX}{}-{}-{n}.tmp", now_secs(), std::process::id())
    }

    fn put(&self, path: &str, headers: &[(&str, String)], bytes: &[u8]) -> Result<Response, RemoteError> {
        let r = self.send("PUT", path, headers, bytes)?;
        // 文件夹刚被别的电脑删掉
        if matches!(r.status, 404 | 409) {
            if let Ok(mut made) = self.made.lock() {
                made.clear();
            }
            self.make_parents(path)?;
            return self.send("PUT", path, headers, bytes);
        }
        Ok(r)
    }

    /// 新建文件：先传成临时文件，再改名过去，不覆盖已有的。服务器做不到时返回 `None`
    fn create_by_rename(&self, path: &str, bytes: &[u8]) -> Result<Option<()>, RemoteError> {
        let temp = self.temp_path(path);
        let uploaded = self.put(&temp, &[], bytes)?;
        if !uploaded.ok() {
            return Err(write_error(&uploaded));
        }
        let moved = self.send("MOVE", &temp, &[("Destination", self.url(path)), ("Overwrite", "F".into())], b"")?;
        if moved.ok() {
            return Ok(Some(()));
        }
        let _ = self.send("DELETE", &temp, &[], b"");
        if moved.status == 412 { Err(RemoteError::Changed) } else { Ok(None) }
    }
}

/// 解析 207 的应答
fn parse_multistatus(body: &[u8]) -> Result<Vec<Entry>, String> {
    const DAV: &str = "DAV:";
    let text = std::str::from_utf8(body).map_err(|e| e.to_string())?;
    let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let root = doc.root_element();
    if !root.has_tag_name((DAV, "multistatus")) {
        return Err(format!("unexpected <{}>", root.tag_name().name()));
    }
    let mut out = Vec::new();
    for response in root.children().filter(|n| n.has_tag_name((DAV, "response"))) {
        let href = response
            .children()
            .find(|n| n.has_tag_name((DAV, "href")))
            .and_then(|n| n.text())
            .ok_or("an entry without an address")?
            .trim();
        // 有的写完整地址，有的只写路径
        let path = href.split_once("://").map_or(href, |(_, rest)| rest.find('/').map_or("/", |i| &rest[i..]));
        let path = percent_decode(path).ok_or_else(|| format!("unreadable address {href}"))?;
        let prop = |name: &str| {
            response
                .children()
                .filter(|n| n.has_tag_name((DAV, "propstat")))
                .filter(|n| {
                    let status = n.children().find(|c| c.has_tag_name((DAV, "status"))).and_then(|c| c.text()).unwrap_or(" 200");
                    status.split_whitespace().nth(1).unwrap_or("200") == "200"
                })
                .flat_map(|n| n.children().filter(|c| c.has_tag_name((DAV, "prop"))))
                .find_map(|p| p.children().find(|c| c.has_tag_name((DAV, name))))
        };
        let text = |name: &str| prop(name).and_then(|n| n.text()).map(str::trim).filter(|t| !t.is_empty());
        let is_dir = prop("resourcetype").is_some_and(|n| n.children().any(|c| c.has_tag_name((DAV, "collection")))) || path.ends_with('/');
        let size = match text("getcontentlength").map(|s| s.parse::<u64>()) {
            Some(Ok(size)) => size,
            _ if is_dir => 0,
            _ => return Err(format!("no size for {path}")),
        };
        out.push(Entry {
            path: path.trim_end_matches('/').to_string(),
            is_dir,
            version: RemoteVersion::new(text("getetag"), text("getlastmodified"), size),
        });
    }
    Ok(out)
}

fn error_from(r: &Response) -> RemoteError {
    match r.status {
        401 | 403 => RemoteError::Denied,
        404 | 410 => RemoteError::NotFound,
        412 => RemoteError::Changed,
        507 => RemoteError::Full,
        300..=399 => RemoteError::BadAnswer(r.header("location").unwrap_or("redirect").to_string()),
        status => RemoteError::Server { status, message: short_message(&r.body) },
    }
}

/// 单个文件写不进去（名字不允许、被锁住）时返回 403 的服务器很多，不能当成密码错了停下整次同步
fn write_error(r: &Response) -> RemoteError {
    match r.status {
        403 => RemoteError::Server { status: 403, message: short_message(&r.body) },
        _ => error_from(r),
    }
}

impl Remote for WebDav {
    /// 同步用的文件夹不存在时建好它
    fn probe(&self) -> Result<Abilities, RemoteError> {
        match self.propfind(&self.root, "1") {
            Ok(_) => {}
            Err(RemoteError::NotFound) if self.root != self.server_root => {
                self.propfind(&self.server_root, "0")?;
                self.make_parents(&self.root)?;
            }
            Err(e) => return Err(e),
        }
        let target = format!("{}{TEMP_PREFIX}{}-probe-{}.tmp", self.root, now_secs(), std::process::id());
        let mut abilities = Abilities::default();
        let tried = (|| {
            let first = self.put(&target, &[], b"plume")?;
            if !first.ok() {
                return Err(error_from(&first));
            }
            let stale = [("If-Match", "\"plume-no-such-version\"".to_string())];
            abilities.match_on_write = self.send("PUT", &target, &stale, b"plume")?.status == 412;
            abilities.create_only = self.create_by_rename(&target, b"plume") == Err(RemoteError::Changed);
            Ok(abilities)
        })();
        let removed = self.send("DELETE", &target, &[], b"");
        let abilities = tried?;
        let removed = removed?;
        if removed.ok() || removed.status == 404 { Ok(abilities) } else { Err(error_from(&removed)) }
    }

    fn list(&self) -> Result<Vec<RemoteFile>, RemoteError> {
        let mut files = Vec::new();
        let mut queue = vec![(self.root.trim_end_matches('/').to_string(), 0)];
        let mut seen = HashSet::new();
        while let Some((dir, depth)) = queue.pop() {
            if !seen.insert(dir.clone()) {
                continue;
            }
            if depth > MAX_DEPTH {
                return Err(RemoteError::BadAnswer(format!("folders are nested too deeply: {dir}")));
            }
            for entry in self.propfind(&format!("{dir}/"), "1")? {
                if entry.path == dir {
                    continue;
                }
                // 只收这个文件夹直接包含的；别的地址说明服务器或中间的代理改写了路径
                let Some(name) = entry.path.strip_prefix(&format!("{dir}/")).filter(|n| !n.is_empty() && !n.contains('/')) else {
                    return Err(RemoteError::BadAnswer(format!("{} is outside {dir}", entry.path)));
                };
                if entry.is_dir {
                    if !scan::is_ignored_dir(name) {
                        queue.push((entry.path, depth + 1));
                    }
                } else if let Some(rest) = name.strip_prefix(TEMP_PREFIX) {
                    let started: u64 = rest.split('-').next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    if now_secs().saturating_sub(started) > TEMP_MAX_AGE_SECS {
                        let _ = self.send("DELETE", &entry.path, &[], b"");
                    }
                } else {
                    let path = entry.path[self.root.len()..].to_string();
                    files.push(RemoteFile { path, version: entry.version });
                }
            }
        }
        Ok(files)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, RemoteError> {
        let r = self.send("GET", &self.file(path), &[], b"")?;
        if !r.ok() {
            return Err(error_from(&r));
        }
        check_length(&r)?;
        Ok(r.body)
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Expect<'_>) -> Result<RemoteVersion, RemoteError> {
        let file = self.file(path);
        let mut done = false;
        if matches!(expect, Expect::Absent) {
            self.make_parents(&file)?;
            if self.abilities.create_only {
                done = self.create_by_rename(&file, bytes)?.is_some();
            }
        }
        if !done {
            let mut headers = Vec::new();
            match (expect, self.version(&file)?) {
                (Expect::Absent, None) => headers.push(("If-None-Match", "*".to_string())),
                (Expect::Version(v), Some(now)) if now.same_as(v) => {
                    if self.abilities.match_on_write && !now.etag.is_empty() && !now.weak {
                        headers.push(("If-Match", format!("\"{}\"", now.etag)));
                    }
                }
                _ => return Err(RemoteError::Changed),
            }
            let r = self.put(&file, &headers, bytes)?;
            if !r.ok() {
                return Err(write_error(&r));
            }
        }
        // 写完查一遍版本；大小不对说明没传完，或者又被别人覆盖了
        match self.version(&file)? {
            Some(v) if v.size == bytes.len() as u64 => Ok(v),
            _ => Err(RemoteError::Changed),
        }
    }

    fn delete(&self, path: &str, version: &RemoteVersion) -> Result<(), RemoteError> {
        let file = self.file(path);
        match self.version(&file)? {
            None => return Ok(()),
            Some(now) if !now.same_as(version) => return Err(RemoteError::Changed),
            Some(_) => {}
        }
        let r = self.send("DELETE", &file, &[], b"")?;
        if r.ok() || r.status == 404 { Ok(()) } else { Err(write_error(&r)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_from_different_servers() {
        // Nextcloud 的写法：属性分成找到和没找到两组，文件夹没有大小
        let body = "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">\
            <d:response><d:href>/remote.php/dav/files/me/%E7%AC%94%E8%AE%B0/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>\
            <d:propstat><d:prop><d:getcontentlength/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>\
            <d:response><d:href>https://x.com:8443/remote.php/dav/files/me/a%20b.md</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>12</d:getcontentlength><d:getetag>\"e1\"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\
            </d:multistatus>";
        let list = parse_multistatus(body.as_bytes()).unwrap();
        assert_eq!((list[0].path.as_str(), list[0].is_dir), ("/remote.php/dav/files/me/笔记", true));
        assert_eq!((list[1].path.as_str(), list[1].is_dir, list[1].version.size), ("/remote.php/dav/files/me/a b.md", false, 12));
        assert_eq!(list[1].version.etag, "e1");
        // 前缀不同、带弱 ETag（Apache）
        let body = "<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>/n/x.md</D:href><D:propstat><D:prop><lp1:resourcetype xmlns:lp1=\"DAV:\"/><lp1:getcontentlength xmlns:lp1=\"DAV:\">1</lp1:getcontentlength><lp1:getetag xmlns:lp1=\"DAV:\">W/\"z\"</lp1:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>";
        let list = parse_multistatus(body.as_bytes()).unwrap();
        assert!(list[0].version.weak && list[0].version.etag == "z");
    }

    #[test]
    fn incomplete_answers_are_errors() {
        for bad in [
            "<html></html>",
            "<d:multistatus xmlns:d=\"DAV:\"><d:response>",
            "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:propstat/></d:response></d:multistatus>",
            "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/a.md</d:href></d:response></d:multistatus>",
            "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/%zz</d:href></d:response></d:multistatus>",
        ] {
            assert!(parse_multistatus(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
