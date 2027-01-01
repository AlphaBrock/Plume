//! 同步用的 WinHTTP 收发：不跟随跳转、不自动重发、不带 Cookie，返回全部响应头。

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_NAME_NOT_RESOLVED, WINHTTP_ACCESS_TYPE, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH, WINHTTP_DISABLE_COOKIES,
    WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_AUTOLOGON_POLICY,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WinHttpWriteData,
};
use windows::core::{Error, HRESULT, HSTRING, PCWSTR};

use super::http::{WinHttpHandle, crack_url};
use crate::sync::http::{Request, Response, Transport, is_private_host};

/// 比允许同步的最大文件（100 MB）再宽一点，列表也够用
const MAX_RESPONSE_BYTES: usize = 128 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

/// 会话可以几个线程一起用，连接由它复用
struct Session(WinHttpHandle);

// WinHTTP 的会话句柄允许多个线程同时在上面建连接和请求
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Session {
    fn open(access: WINHTTP_ACCESS_TYPE) -> Option<Self> {
        let agent = HSTRING::from(concat!("Plume/", env!("CARGO_PKG_VERSION")));
        let raw = unsafe { WinHttpOpen(&agent, access, PCWSTR::null(), PCWSTR::null(), 0) };
        if raw.is_null() {
            return None;
        }
        let session = Self(WinHttpHandle(raw));
        // 服务器存一个大文件、列一个大文件夹可能要想一会儿
        let _ = unsafe { WinHttpSetTimeouts(session.0.0, 10_000, 10_000, 30_000, 90_000) };
        Some(session)
    }
}

pub struct SyncTransport {
    proxied: Option<Session>,
    direct: Option<Session>,
    cancel: Arc<AtomicBool>,
}

enum Trouble {
    /// 请求还没有发出去，换条路再发是安全的
    NotSent(Error),
    Failed(String),
}

impl Trouble {
    fn text(self) -> String {
        match self {
            Self::NotSent(e) => describe(&e),
            Self::Failed(text) => text,
        }
    }
}

fn describe(e: &Error) -> String {
    let message = e.message();
    // WinHTTP 的错误说明不在系统的消息表里，常常是空的，至少给出编号
    if message.trim().is_empty() { format!("WinHTTP error {}", e.code().0 & 0xffff) } else { message.trim().to_string() }
}

fn failed(e: Error) -> Trouble {
    Trouble::Failed(describe(&e))
}

impl SyncTransport {
    /// `cancel` 变成真时，正在传的文件也会很快停下
    pub fn new(cancel: Arc<AtomicBool>) -> Self {
        Self { proxied: Session::open(WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY), direct: Session::open(WINHTTP_ACCESS_TYPE_NO_PROXY), cancel }
    }

    fn check_cancel(&self) -> Result<(), Trouble> {
        if self.cancel.load(Ordering::Relaxed) { Err(Trouble::Failed("cancelled".into())) } else { Ok(()) }
    }

    fn exchange(&self, session: &Session, r: &Request) -> Result<Response, Trouble> {
        let (https, host, port, path) = crack_url(&r.url).map_err(|e| Trouble::Failed(e.to_string()))?;
        let open = |raw: *mut c_void| if raw.is_null() { Err(failed(Error::from_thread())) } else { Ok(WinHttpHandle(raw)) };
        let connection = open(unsafe { WinHttpConnect(session.0.0, &HSTRING::from(host), port, 0) })?;
        let flags = if https { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let (verb, path) = (HSTRING::from(r.method), HSTRING::from(path));
        let request = open(unsafe {
            WinHttpOpenRequest(connection.0, &verb, &path, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags)
        })?;
        // 跳转会把密码带去别处，还可能把 PUT 变成 GET：设不上就不发
        let disabled = WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES;
        unsafe { WinHttpSetOption(Some(request.0), WINHTTP_OPTION_DISABLE_FEATURE, Some(&disabled.to_le_bytes())) }.map_err(failed)?;
        // 服务器要求登录时，不拿 Windows 账号去试
        let policy: u32 = WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH;
        let _ = unsafe { WinHttpSetOption(Some(request.0), WINHTTP_OPTION_AUTOLOGON_POLICY, Some(&policy.to_le_bytes())) };
        for (name, value) in &r.headers {
            if name.is_empty() || name.contains(['\r', '\n', ':']) || value.contains(['\r', '\n']) {
                return Err(Trouble::Failed(format!("bad header {name}")));
            }
            let line: Vec<u16> = format!("{name}: {value}\r\n").encode_utf16().collect();
            unsafe { WinHttpAddRequestHeaders(request.0, &line, WINHTTP_ADDREQ_FLAG_ADD) }.map_err(failed)?;
        }
        let total = u32::try_from(r.body.len()).map_err(|e| Trouble::Failed(e.to_string()))?;
        unsafe { WinHttpSendRequest(request.0, None, None, 0, total, 0) }.map_err(|e| {
            let not_sent = [ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_NAME_NOT_RESOLVED].map(HRESULT::from_win32).contains(&e.code());
            if not_sent { Trouble::NotSent(e) } else { failed(e) }
        })?;
        for chunk in r.body.chunks(CHUNK) {
            self.check_cancel()?;
            let mut rest = chunk;
            while !rest.is_empty() {
                let mut written = 0u32;
                unsafe { WinHttpWriteData(request.0, Some(rest.as_ptr().cast()), rest.len() as u32, &mut written) }.map_err(failed)?;
                if written == 0 {
                    return Err(Trouble::Failed("the connection was closed".into()));
                }
                rest = &rest[written as usize..];
            }
        }
        unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }.map_err(failed)?;
        let mut response = Response { status: status_code(&request)?, headers: headers(&request)?, body: Vec::new() };
        if r.method == "HEAD" {
            return Ok(response);
        }
        loop {
            self.check_cancel()?;
            let mut available = 0u32;
            unsafe { WinHttpQueryDataAvailable(request.0, &mut available) }.map_err(failed)?;
            if available == 0 {
                return Ok(response);
            }
            let (start, chunk) = (response.body.len(), (available as usize).min(CHUNK));
            if start + chunk > MAX_RESPONSE_BYTES {
                return Err(Trouble::Failed("the response is too large".into()));
            }
            response.body.resize(start + chunk, 0);
            let mut read = 0u32;
            unsafe { WinHttpReadData(request.0, response.body[start..].as_mut_ptr().cast(), chunk as u32, &mut read) }.map_err(failed)?;
            response.body.truncate(start + read as usize);
            if read == 0 {
                return Ok(response);
            }
        }
    }
}

fn status_code(request: &WinHttpHandle) -> Result<u16, Trouble> {
    let (mut status, mut len) = (0u32, size_of::<u32>() as u32);
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
    }
    .map_err(failed)?;
    Ok(status as u16)
}

fn headers(request: &WinHttpHandle) -> Result<Vec<(String, String)>, Trouble> {
    let query = |buffer: Option<*mut c_void>, len: &mut u32| unsafe {
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_RAW_HEADERS_CRLF, PCWSTR::null(), buffer, len, std::ptr::null_mut())
    };
    // 第一次只问要多大
    let mut len = 0u32;
    let _ = query(None, &mut len);
    let mut buffer = vec![0u16; len as usize / 2 + 1];
    len = (buffer.len() * 2) as u32;
    query(Some(buffer.as_mut_ptr().cast()), &mut len).map_err(failed)?;
    let text = String::from_utf16_lossy(&buffer[..(len as usize / 2).min(buffer.len())]);
    // 第一行是状态，没有冒号后的头部那种写法
    Ok(text.lines().skip(1).filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect())
}

impl Transport for SyncTransport {
    fn send(&self, request: &Request) -> Result<Response, String> {
        let local = crate::sync::http::parse_endpoint(request.url.split('?').next().unwrap_or_default())
            .is_ok_and(|e| is_private_host(e.host_name()));
        let sessions = if local { [&self.direct, &None] } else { [&self.proxied, &self.direct] };
        let mut last = "WinHTTP is not available".to_string();
        for session in sessions.into_iter().flatten() {
            match self.exchange(session, request) {
                Ok(response) => return Ok(response),
                // 代理没开：不走代理再试一次
                Err(Trouble::NotSent(e)) => last = describe(&e),
                Err(trouble) => return Err(trouble.text()),
            }
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// 应答一次请求，返回收到的全部内容
    fn serve_once(answer: &'static str) -> (String, std::thread::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                head += &line;
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            stream.write_all(answer.as_bytes()).unwrap();
            (head, body)
        });
        (address, served)
    }

    #[test]
    fn requests_go_out_as_written_and_redirects_come_back() {
        let transport = SyncTransport::new(Arc::default());
        let (address, served) = serve_once("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/x\r\nETag: \"e\"\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let body = vec![7u8; 200_000];
        let request = Request::new("PUT", format!("{address}/%E7%AC%94%20a%2Bb.md?list-type=2&prefix=a%2Fb"))
            .header("If-Match", "\"v1\"")
            .header("x-amz-date", "now")
            .body(body.clone());
        let response = transport.send(&request).unwrap();
        assert_eq!((response.status, response.header("etag"), response.body.as_slice()), (302, Some("\"e\""), b"ok".as_slice()));
        let (head, received) = served.join().unwrap();
        assert!(head.starts_with("PUT /%E7%AC%94%20a%2Bb.md?list-type=2&prefix=a%2Fb HTTP/1.1"), "{head}");
        assert!(head.contains("If-Match: \"v1\"") && head.contains("x-amz-date: now"), "{head}");
        assert_eq!(received, body);
    }

    #[test]
    fn empty_uploads_and_custom_methods() {
        let transport = SyncTransport::new(Arc::default());
        for method in ["PUT", "MKCOL", "PROPFIND", "HEAD"] {
            let (address, served) = serve_once("HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            assert_eq!(transport.send(&Request::new(method, format!("{address}/a"))).unwrap().status, 201);
            let (head, _) = served.join().unwrap();
            assert!(head.starts_with(method), "{head}");
            // 没有长度的 PUT 会被 S3 拒绝
            assert!(method != "PUT" || head.to_lowercase().contains("content-length: 0"), "{head}");
        }
        assert!(transport.send(&Request::new("GET", "http://127.0.0.1:1/")).is_err());
    }
}
