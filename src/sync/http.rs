//! 同步用的 HTTP 请求。真正收发由平台层做（Windows 上是 WinHTTP），这里只有数据类型、地址检查和重试。
//!
//! 和加载网图用的那条路分开：写操作不能自动重发（第一次可能已经写进去了），带密码的请求不能跟着跳转走。

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn new(method: &'static str, url: impl Into<String>) -> Self {
        Self { method, url: url.into(), headers: Vec::new(), body: Vec::new() }
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    /// 重发一次也不会多出什么的请求
    fn is_read_only(&self) -> bool {
        matches!(self.method, "GET" | "HEAD" | "PROPFIND" | "OPTIONS")
    }
}

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// 收发一个请求。`Err` 表示没有收到应答（连不上、超时、中途断开），带上原因
pub trait Transport: Send + Sync {
    fn send(&self, request: &Request) -> Result<Response, String>;
}

/// 发请求；只读的请求遇到网络错误或服务器暂时忙时等一会儿再试，最多三次
pub fn send(transport: &dyn Transport, request: &Request, cancel: &AtomicBool) -> Result<Response, String> {
    let attempts = if request.is_read_only() { 3 } else { 1 };
    let mut pause = Duration::from_millis(500);
    for attempt in 1.. {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let result = transport.send(request);
        let retry = match &result {
            Ok(r) => matches!(r.status, 429 | 500 | 502 | 503 | 504),
            Err(_) => true,
        };
        if !retry || attempt >= attempts {
            return result;
        }
        std::thread::sleep(pause);
        pause *= 3;
    }
    unreachable!()
}

/// 拆开的地址
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub https: bool,
    /// 主机名，带上不是默认的端口
    pub host: String,
    /// 以 `/` 开头、不以 `/` 结尾；没有路径时为空
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointError {
    /// 不是 http(s) 地址，或者带了账号、参数
    Invalid,
    /// 公网上用了不加密的 http
    Insecure,
}

/// 检查并拆开用户填的地址。没写协议时按 https；http 只允许本机和局域网，密码不能明文走公网
pub fn parse_endpoint(text: &str) -> Result<Endpoint, EndpointError> {
    let text = text.trim();
    let (https, rest) = match text.split_once("://") {
        None => (true, text),
        Some((s, rest)) if s.eq_ignore_ascii_case("https") => (true, rest),
        Some((s, rest)) if s.eq_ignore_ascii_case("http") => (false, rest),
        Some(_) => return Err(EndpointError::Invalid),
    };
    let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let bad = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '@' | '?' | '#' | '\\' | '"' | '<' | '>');
    if authority.is_empty() || authority.contains(bad) || path.contains(|c: char| c.is_control() || matches!(c, '?' | '#' | '\\')) {
        return Err(EndpointError::Invalid);
    }
    let (name, port) = match authority.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => (name, Some(port.parse::<u16>().map_err(|_| EndpointError::Invalid)?)),
        _ => (authority, None),
    };
    if name.is_empty() {
        return Err(EndpointError::Invalid);
    }
    if !https && !is_private_host(name) {
        return Err(EndpointError::Insecure);
    }
    let host = match port {
        Some(p) if p != if https { 443 } else { 80 } => format!("{}:{p}", name.to_lowercase()),
        _ => name.to_lowercase(),
    };
    Ok(Endpoint { https, host, path: path.trim_end_matches('/').to_string() })
}

/// 本机或局域网里的主机。连它们不走系统代理
pub fn is_private_host(name: &str) -> bool {
    let name = name.trim_start_matches('[').trim_end_matches(']').to_lowercase();
    match name.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00 || (ip.segments()[0] & 0xffc0) == 0xfe80,
        // 不带点的名字（`nas`）只在局域网里有
        Err(_) => !name.contains('.') || name.ends_with(".local") || name.ends_with(".lan") || name.ends_with(".home.arpa"),
    }
}

impl Endpoint {
    pub fn base(&self) -> String {
        format!("{}://{}", if self.https { "https" } else { "http" }, self.host)
    }

    /// 密码会不会明文经过网络：没用 https，又不是连本机
    pub fn exposes_password(&self) -> bool {
        let name = self.host_name();
        let this_computer = name == "localhost" || name.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        !self.https && !this_computer
    }

    /// 主机名，不带端口
    pub fn host_name(&self) -> &str {
        match self.host.rsplit_once(':') {
            Some((name, port)) if !port.contains(']') => name,
            _ => &self.host,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints() {
        let e = parse_endpoint(" https://Cloud.Example.com/remote.php/dav/files/me/ ").unwrap();
        assert_eq!((e.base().as_str(), e.path.as_str()), ("https://cloud.example.com", "/remote.php/dav/files/me"));
        assert_eq!(parse_endpoint("s3.example.com:443").unwrap().base(), "https://s3.example.com");
        assert_eq!(parse_endpoint("http://192.168.1.5:5005").unwrap().base(), "http://192.168.1.5:5005");
        for lan in ["http://nas/dav", "http://localhost:9000", "http://nas.local", "http://[::1]:80", "http://10.0.0.2"] {
            assert!(parse_endpoint(lan).is_ok(), "{lan}");
        }
        for public in ["http://example.com", "http://8.8.8.8", "http://172.32.0.1"] {
            assert_eq!(parse_endpoint(public), Err(EndpointError::Insecure), "{public}");
        }
        for (url, exposed) in [("http://localhost:9000", false), ("http://[::1]:80", false), ("http://nas:5005", true), ("http://192.168.1.2", true), ("nas", false)] {
            assert_eq!(parse_endpoint(url).unwrap().exposes_password(), exposed, "{url}");
        }
        for bad in ["", "ftp://x.com", "https://me:pw@x.com", "https://x.com/?a=b", "https://", "https://x.com:port", "x y.com"] {
            assert_eq!(parse_endpoint(bad), Err(EndpointError::Invalid), "{bad}");
        }
    }

    struct Flaky(std::sync::atomic::AtomicUsize);

    impl Transport for Flaky {
        fn send(&self, _: &Request) -> Result<Response, String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err("reset".into())
        }
    }

    #[test]
    fn writes_are_never_sent_twice() {
        let run = AtomicBool::new(false);
        for (method, sent) in [("PUT", 1), ("DELETE", 1), ("MOVE", 1), ("GET", 3)] {
            let t = Flaky(Default::default());
            assert!(send(&t, &Request::new(method, "https://x"), &run).is_err());
            assert_eq!(t.0.into_inner(), sent, "{method}");
        }
    }
}
