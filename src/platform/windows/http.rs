//! 原生 WinHTTP 客户端：自动跟随系统代理、兼容 TLS 1.2/1.3 与自动解压，带取消和进度回调的下载。

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use anyhow::{Context as _, bail};
use bytes::Bytes;
use futures::{AsyncReadExt, FutureExt};
use futures::future::BoxFuture;
use gpui_kit::http_client::{
    AsyncBody, HttpClient, Response, Url,
    http::{HeaderValue, Request, StatusCode},
};
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_TIMEOUT,
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
    WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
    WINHTTP_INTERNET_SCHEME_HTTP, WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_DECOMPRESSION, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

// ============================================================================
// 原生 WinHTTP 客户端（用于加载远程 HTTP/HTTPS 图片资源，兼容代理与 TLS 1.2/1.3）
// ============================================================================

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// 将 URL 路径与查询中的空格及非 ASCII UTF-8 字符安全编码，保留已编码的 `%XX` 与标准保留字符。
pub fn sanitize_url_for_winhttp(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len() + 16);
    for b in trimmed.bytes() {
        if b > 0x20 && b < 0x7F && !matches!(b, b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'\\' | b'^' | b'`') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(super) fn crack_url(url: &str) -> anyhow::Result<(bool, String, u16, String)> {
    let sanitized = sanitize_url_for_winhttp(url);
    if sanitized.is_empty() {
        bail!("empty URL");
    }
    let url_wide: Vec<u16> = sanitized.encode_utf16().collect();
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 4096];
    let mut extra_buf = vec![0u16; 4096];
    let mut comps = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        lpszExtraInfo: PWSTR(extra_buf.as_mut_ptr()),
        dwExtraInfoLength: extra_buf.len() as u32,
        ..Default::default()
    };

    unsafe { WinHttpCrackUrl(&url_wide, 0, &mut comps) }
        .with_context(|| format!("WinHttpCrackUrl failed for {url}"))?;

    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let mut path_and_query = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    if comps.dwExtraInfoLength > 0 {
        let extra = String::from_utf16_lossy(&extra_buf[..comps.dwExtraInfoLength as usize]);
        // RFC 9110: HTTP 请求行不得包含 `#fragment`，WinHttpCrackUrl 会把 `#...` 放进 lpszExtraInfo，需在此截断
        let query_only = extra.split_once('#').map_or(extra.as_str(), |(q, _)| q);
        path_and_query.push_str(query_only);
    }
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    let is_https = match comps.nScheme {
        WINHTTP_INTERNET_SCHEME_HTTPS => true,
        WINHTTP_INTERNET_SCHEME_HTTP => false,
        _ => bail!("unsupported URL scheme for {url}"),
    };
    if host.is_empty() {
        bail!("empty host in URL: {url}");
    }
    let port = comps.nPort;
    Ok((is_https, host, port, path_and_query))
}

fn fetch_with_winhttp_once(
    url: &str,
    method: &str,
    access_type: WINHTTP_ACCESS_TYPE,
    force_legacy_tls12: bool,
    extra_headers: &[(&str, &str)],
    request_body: Option<&[u8]>,
) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    let (is_https, host, port, path_and_query) = crack_url(url)?;

    let custom_ua = extra_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("User-Agent"))
        .map(|(_, v)| *v);
    let agent = if let Some(ua) = custom_ua {
        HSTRING::from(ua)
    } else if !extra_headers.is_empty() {
        HSTRING::from(concat!(
            "Plume/",
            env!("CARGO_PKG_VERSION"),
            " (Windows NT; Win64; x64)"
        ))
    } else {
        HSTRING::from(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
    };
    let mut session_raw = unsafe {
        WinHttpOpen(&agent, access_type, PCWSTR::null(), PCWSTR::null(), 0)
    };
    if session_raw.is_null() && access_type == WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY {
        session_raw = unsafe {
            WinHttpOpen(
                &agent,
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
    }
    if session_raw.is_null() {
        bail!("WinHttpOpen failed");
    }
    let session = WinHttpHandle(session_raw);
    let _ = unsafe { WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 25_000) };

    // 优先使用系统默认安全协议（Win10/11 自动协商 TLS 1.3 + TLS 1.2）；
    // 仅在旧版 Windows Server 2016 握手失败重试时显式启用 TLS 1.2（绝不降级至已废弃的 TLS 1.0/1.1）。
    if force_legacy_tls12 {
        let tls_protocols: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
        let _ = unsafe {
            WinHttpSetOption(
                Some(session.0),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&tls_protocols.to_le_bytes()),
            )
        };
    }

    // 启用 gzip/deflate 自动解压
    let decomp: u32 = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
    let _ = unsafe {
        WinHttpSetOption(
            Some(session.0),
            WINHTTP_OPTION_DECOMPRESSION,
            Some(&decomp.to_le_bytes()),
        )
    };

    let host_h = HSTRING::from(host);
    let conn_raw = unsafe { WinHttpConnect(session.0, &host_h, port, 0) };
    if conn_raw.is_null() {
        bail!("WinHttpConnect failed for {url}");
    }
    let conn = WinHttpHandle(conn_raw);

    let verb_h = HSTRING::from(method);
    let path_h = HSTRING::from(path_and_query);
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req_raw = unsafe {
        WinHttpOpenRequest(
            conn.0,
            &verb_h,
            &path_h,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        bail!("WinHttpOpenRequest failed for {url}");
    }
    let req = WinHttpHandle(req_raw);

    let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    let _ = unsafe {
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_le_bytes()),
        )
    };

    if extra_headers.is_empty() {
        let accept_header: Vec<u16> =
            "Accept: image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/*;q=0.9,*/*;q=0.8\r\n"
                .encode_utf16()
                .collect();
        let _ = unsafe {
            WinHttpAddRequestHeaders(
                req.0,
                &accept_header,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
        };
    } else {
        for &(name, value) in extra_headers {
            if name.eq_ignore_ascii_case("User-Agent")
                || name.is_empty()
                || name.contains(['\r', '\n', ':'])
                || value.contains(['\r', '\n'])
            {
                continue;
            }
            let header_line: Vec<u16> = format!("{name}: {value}\r\n").encode_utf16().collect();
            let _ = unsafe {
                WinHttpAddRequestHeaders(
                    req.0,
                    &header_line,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                )
            };
        }
    }

    let (body_ptr, body_len) = match request_body {
        Some(bytes) if !bytes.is_empty() => {
            let len = u32::try_from(bytes.len()).context("request body exceeds 4 GiB")?;
            (Some(bytes.as_ptr().cast::<c_void>()), len)
        }
        _ => (None, 0u32),
    };
    unsafe { WinHttpSendRequest(req.0, None, body_ptr, body_len, body_len, 0) }
        .with_context(|| format!("WinHttpSendRequest failed for {url}"))?;

    unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
        .with_context(|| format!("WinHttpReceiveResponse failed for {url}"))?;

    let mut status_code: u32 = 200;
    let mut status_len = size_of::<u32>() as u32;
    let _ = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
    };

    let mut ct_buf = [0u16; 256];
    let mut ct_len = (ct_buf.len() * size_of::<u16>()) as u32;
    let content_type = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_TYPE,
            PCWSTR::null(),
            Some(ct_buf.as_mut_ptr().cast()),
            &mut ct_len,
            std::ptr::null_mut(),
        )
    }
    .ok()
    .map(|_| {
        let units = (ct_len as usize) / 2;
        String::from_utf16_lossy(&ct_buf[..units.min(ct_buf.len())])
            .trim_end_matches('\0')
            .to_string()
    });

    let mut body = Vec::new();
    loop {
        let mut available: u32 = 0;
        unsafe { WinHttpQueryDataAvailable(req.0, &mut available) }
            .with_context(|| format!("WinHttpQueryDataAvailable failed for {url}"))?;
        if available == 0 {
            break;
        }
        let chunk_len = (available as usize).min(64 * 1024);
        if body.len() + chunk_len > MAX_RESPONSE_BYTES {
            bail!("response exceeds 32 MB limit for {url}");
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(
                req.0,
                body[start..].as_mut_ptr().cast(),
                chunk_len as u32,
                &mut read,
            )
        }
        .with_context(|| format!("WinHttpReadData failed for {url}"))?;
        body.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }

    Ok((status_code as u16, content_type, body))
}

fn is_timeout(err: &anyhow::Error) -> bool {
    let timeout = windows::core::HRESULT::from_win32(ERROR_WINHTTP_TIMEOUT);
    err.chain().any(|e| e.downcast_ref::<windows::core::Error>().is_some_and(|e| e.code() == timeout))
}

/// 发起 HTTP/HTTPS 请求（支持自定义请求头与可选请求体），自动处理系统代理回退与 TLS 1.3 / 1.2 兼容回退。
pub fn fetch_url_bytes_with_headers_and_body(
    url: &str,
    method: &str,
    extra_headers: &[(&str, &str)],
    request_body: Option<&[u8]>,
) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    let first = fetch_with_winhttp_once(
        url,
        method,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        false,
        extra_headers,
        request_body,
    );
    if first.is_ok() {
        return first;
    }
    if let Err(err) = &first
        && (err.to_string().contains("exceeds ")
            || err.to_string().contains("empty URL")
            || err.to_string().contains("unsupported URL scheme"))
    {
        return first;
    }
    // 若系统自动代理/PAC 失败，回退直连重试
    let direct = fetch_with_winhttp_once(
        url,
        method,
        WINHTTP_ACCESS_TYPE_NO_PROXY,
        false,
        extra_headers,
        request_body,
    );
    if direct.is_ok() {
        return direct;
    }
    // 直连也是等到超时：对方根本不响应，换 TLS 版本只会再白等两轮
    if direct.as_ref().is_err_and(is_timeout) {
        return first;
    }
    // 若是 HTTPS 且在老旧 Windows Server 2016 上默认未开 TLS 1.2，显式启用 TLS 1.2 重试
    let is_https = url
        .trim()
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if is_https {
        if let Ok(ok) = fetch_with_winhttp_once(
            url,
            method,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            true,
            extra_headers,
            request_body,
        ) {
            return Ok(ok);
        }
        if let Ok(ok) = fetch_with_winhttp_once(
            url,
            method,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            true,
            extra_headers,
            request_body,
        ) {
            return Ok(ok);
        }
    }
    first
}

/// 发起 HTTP/HTTPS 请求（支持自定义请求头），自动处理系统代理回退与 TLS 1.3 / 1.2 兼容回退。
pub fn fetch_url_bytes_with_headers(
    url: &str,
    method: &str,
    extra_headers: &[(&str, &str)],
) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    fetch_url_bytes_with_headers_and_body(url, method, extra_headers, None)
}

/// 发起 HTTP/HTTPS 请求，自动处理系统代理回退与 TLS 1.3 / 1.2 兼容回退。
pub fn fetch_url_bytes(url: &str, method: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    fetch_url_bytes_with_headers(url, method, &[])
}

pub const DOWNLOAD_CANCELLED_ERR: &str = "download cancelled";

/// 下载多少
#[derive(Clone, Copy)]
enum DownloadLimit {
    /// 下载全部，超过这么多字节就报错
    Max(usize),
    /// 只要开头这么多字节
    Prefix(usize),
}

fn download_with_winhttp_into(
    url: &str,
    access_type: WINHTTP_ACCESS_TYPE,
    force_legacy_tls12: bool,
    limit: DownloadLimit,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    writer: &mut dyn std::io::Write,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> anyhow::Result<u16> {
    if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
        bail!("{DOWNLOAD_CANCELLED_ERR}");
    }
    let (is_https, host, port, path_and_query) = crack_url(url)?;
    let ua = HSTRING::from(concat!(
        "Plume/",
        env!("CARGO_PKG_VERSION"),
        " (Windows NT; Win64; x64)"
    ));
    let session_raw = unsafe {
        WinHttpOpen(
            &ua,
            access_type,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    let session_raw = if session_raw.is_null() && access_type == WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    {
        unsafe {
            WinHttpOpen(
                &ua,
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        }
    } else {
        session_raw
    };
    if session_raw.is_null() {
        bail!("WinHttpOpen failed for {url}");
    }
    let session = WinHttpHandle(session_raw);
    let _ = unsafe { WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000) };

    if force_legacy_tls12 {
        let tls_protocols: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
        let _ = unsafe {
            WinHttpSetOption(
                Some(session.0),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&tls_protocols.to_le_bytes()),
            )
        };
    }

    let host_h = HSTRING::from(host);
    let conn_raw = unsafe { WinHttpConnect(session.0, &host_h, port, 0) };
    if conn_raw.is_null() {
        bail!("WinHttpConnect failed for {url}");
    }
    let conn = WinHttpHandle(conn_raw);

    let verb_h = HSTRING::from("GET");
    let path_h = HSTRING::from(path_and_query);
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req_raw = unsafe {
        WinHttpOpenRequest(
            conn.0,
            &verb_h,
            &path_h,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        bail!("WinHttpOpenRequest failed for {url}");
    }
    let req = WinHttpHandle(req_raw);

    let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    let _ = unsafe {
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_le_bytes()),
        )
    };

    if let DownloadLimit::Prefix(len) = limit {
        // 服务器不理会 Range 也没关系：读够了就停
        let range: Vec<u16> = format!("Range: bytes=0-{}\r\n", len.saturating_sub(1)).encode_utf16().collect();
        let _ = unsafe {
            WinHttpAddRequestHeaders(req.0, &range, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE)
        };
    }

    unsafe { WinHttpSendRequest(req.0, None, None, 0, 0, 0) }
        .with_context(|| format!("WinHttpSendRequest failed for {url}"))?;
    unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
        .with_context(|| format!("WinHttpReceiveResponse failed for {url}"))?;

    let mut status_code: u32 = 200;
    let mut status_len = size_of::<u32>() as u32;
    let _ = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
    };

    let mut cl_buf = [0u16; 64];
    let mut cl_len = (cl_buf.len() * size_of::<u16>()) as u32;
    let total_len: Option<u64> = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(cl_buf.as_mut_ptr().cast()),
            &mut cl_len,
            std::ptr::null_mut(),
        )
    }
    .ok()
    .and_then(|_| {
        let units = (cl_len as usize) / 2;
        String::from_utf16_lossy(&cl_buf[..units.min(cl_buf.len())])
            .trim_end_matches('\0')
            .trim()
            .parse::<u64>()
            .ok()
    });
    let total_len = match limit {
        DownloadLimit::Max(_) => total_len,
        DownloadLimit::Prefix(len) => Some(total_len.map_or(len as u64, |t| t.min(len as u64))),
    };

    let mut buf = vec![0u8; 128 * 1024];
    let mut written: usize = 0;
    on_progress(0, total_len);
    loop {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            bail!("{DOWNLOAD_CANCELLED_ERR}");
        }
        let mut available: u32 = 0;
        unsafe { WinHttpQueryDataAvailable(req.0, &mut available) }
            .with_context(|| format!("WinHttpQueryDataAvailable failed for {url}"))?;
        if available == 0 {
            break;
        }
        let mut chunk_len = (available as usize).min(buf.len());
        match limit {
            DownloadLimit::Max(max_bytes) if written.saturating_add(chunk_len) > max_bytes => {
                bail!("download exceeds {} MB limit for {url}", max_bytes / (1024 * 1024));
            }
            DownloadLimit::Max(_) => {}
            DownloadLimit::Prefix(len) => chunk_len = chunk_len.min(len - written),
        }
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(
                req.0,
                buf.as_mut_ptr().cast(),
                chunk_len as u32,
                &mut read,
            )
        }
        .with_context(|| format!("WinHttpReadData failed for {url}"))?;
        if read == 0 {
            break;
        }
        writer
            .write_all(&buf[..read as usize])
            .with_context(|| format!("failed to write download chunk for {url}"))?;
        written += read as usize;
        on_progress(written as u64, total_len);
        if matches!(limit, DownloadLimit::Prefix(len) if written >= len) {
            break;
        }
    }

    writer
        .flush()
        .with_context(|| format!("failed to flush download stream for {url}"))?;
    Ok(status_code as u16)
}

fn download_with_winhttp_once(
    url: &str,
    access_type: WINHTTP_ACCESS_TYPE,
    force_legacy_tls12: bool,
    max_bytes: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> anyhow::Result<(u16, Vec<u8>)> {
    let mut body = Vec::with_capacity(256 * 1024);
    let status = download_with_winhttp_into(
        url,
        access_type,
        force_legacy_tls12,
        DownloadLimit::Max(max_bytes),
        cancel,
        &mut body,
        on_progress,
    )?;
    Ok((status, body))
}

fn download_to_file_once(
    url: &str,
    dest: &std::path::Path,
    access_type: WINHTTP_ACCESS_TYPE,
    force_legacy_tls12: bool,
    limit: DownloadLimit,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> anyhow::Result<u16> {
    let file = std::fs::File::create(dest)
        .with_context(|| format!("failed to create download file {}", dest.display()))?;
    let mut writer = std::io::BufWriter::with_capacity(128 * 1024, file);
    let res = download_with_winhttp_into(
        url,
        access_type,
        force_legacy_tls12,
        limit,
        cancel,
        &mut writer,
        on_progress,
    );
    drop(writer);
    if res.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    res
}

/// 流式下载远程大文件直接落盘（不将几十 MB 滞留内存），支持代理自动回退、TLS 1.2 兜底、取消与进度回调。
pub fn download_url_to_file_cancellable(
    url: &str,
    dest: &std::path::Path,
    max_bytes: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<u16> {
    download_url_to_file_limited(url, dest, DownloadLimit::Max(max_bytes), cancel, on_progress)
}

/// 同上，但只下载开头 `len` 字节（只要归档里的第一个文件时不必下载整包）。
pub fn download_url_prefix_to_file_cancellable(
    url: &str,
    dest: &std::path::Path,
    len: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<u16> {
    download_url_to_file_limited(url, dest, DownloadLimit::Prefix(len), cancel, on_progress)
}

fn download_url_to_file_limited(
    url: &str,
    dest: &std::path::Path,
    limit: DownloadLimit,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<u16> {
    let is_cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    let first = download_to_file_once(
        url,
        dest,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        false,
        limit,
        cancel,
        &mut on_progress,
    );
    if first.is_ok() || is_cancelled() {
        return first;
    }
    if let Err(err) = &first
        && (err.to_string().contains("exceeds ")
            || err.to_string().contains("empty URL")
            || err.to_string().contains(DOWNLOAD_CANCELLED_ERR))
    {
        return first;
    }
    if let Ok(ok) = download_to_file_once(
        url,
        dest,
        WINHTTP_ACCESS_TYPE_NO_PROXY,
        false,
        limit,
        cancel,
        &mut on_progress,
    ) {
        return Ok(ok);
    }
    if is_cancelled() {
        bail!("{DOWNLOAD_CANCELLED_ERR}");
    }
    let is_https = url
        .trim()
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if is_https {
        if let Ok(ok) = download_to_file_once(
            url,
            dest,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            true,
            limit,
            cancel,
            &mut on_progress,
        ) {
            return Ok(ok);
        }
        if is_cancelled() {
            bail!("{DOWNLOAD_CANCELLED_ERR}");
        }
        if let Ok(ok) = download_to_file_once(
            url,
            dest,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            true,
            limit,
            cancel,
            &mut on_progress,
        ) {
            return Ok(ok);
        }
    }
    first
}

/// 流式下载远程二进制资产（支持大文件上限、取消标记与实时进度回调）。
pub fn download_url_bytes_cancellable(
    url: &str,
    max_bytes: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<(u16, Vec<u8>)> {
    let is_cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    let first = download_with_winhttp_once(
        url,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        false,
        max_bytes,
        cancel,
        &mut on_progress,
    );
    if first.is_ok() || is_cancelled() {
        return first;
    }
    if let Err(err) = &first
        && (err.to_string().contains("exceeds ")
            || err.to_string().contains("empty URL")
            || err.to_string().contains(DOWNLOAD_CANCELLED_ERR))
    {
        return first;
    }
    if let Ok(ok) = download_with_winhttp_once(
        url,
        WINHTTP_ACCESS_TYPE_NO_PROXY,
        false,
        max_bytes,
        cancel,
        &mut on_progress,
    ) {
        return Ok(ok);
    }
    if is_cancelled() {
        bail!("{DOWNLOAD_CANCELLED_ERR}");
    }
    let is_https = url
        .trim()
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if is_https {
        if let Ok(ok) = download_with_winhttp_once(
            url,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            true,
            max_bytes,
            cancel,
            &mut on_progress,
        ) {
            return Ok(ok);
        }
        if is_cancelled() {
            bail!("{DOWNLOAD_CANCELLED_ERR}");
        }
        if let Ok(ok) = download_with_winhttp_once(
            url,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            true,
            max_bytes,
            cancel,
            &mut on_progress,
        ) {
            return Ok(ok);
        }
    }
    first
}

/// 流式下载远程二进制资产（支持大文件上限与实时进度回调，用于方案 A 热更新）。
pub fn download_url_bytes_with_progress(
    url: &str,
    max_bytes: usize,
    on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<(u16, Vec<u8>)> {
    download_url_bytes_cancellable(url, max_bytes, None, on_progress)
}

type WinHttpJob = Box<dyn FnOnce() + Send + 'static>;

fn winhttp_pool() -> &'static Arc<(Mutex<VecDeque<WinHttpJob>>, Condvar)> {
    const WORKER_COUNT: usize = 8;
    static POOL: OnceLock<Arc<(Mutex<VecDeque<WinHttpJob>>, Condvar)>> = OnceLock::new();
    POOL.get_or_init(|| {
        let queue = Arc::new((Mutex::new(VecDeque::<WinHttpJob>::new()), Condvar::new()));
        for idx in 0..WORKER_COUNT {
            let q = Arc::clone(&queue);
            let _ = std::thread::Builder::new()
                .name(format!("plume-winhttp-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cv) = &*q;
                            let mut guard = match lock.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            while guard.is_empty() {
                                guard = match cv.wait(guard) {
                                    Ok(g) => g,
                                    Err(e) => e.into_inner(),
                                };
                            }
                            guard.pop_front()
                        };
                        if let Some(job) = job {
                            job();
                        }
                    }
                });
        }
        queue
    })
}

pub struct WinHttpClient {
    user_agent: HeaderValue,
}

impl WinHttpClient {
    pub fn new() -> Self {
        Self {
            user_agent: HeaderValue::from_static(concat!("Plume/", env!("CARGO_PKG_VERSION"))),
        }
    }
}

impl HttpClient for WinHttpClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let (parts, mut body_stream) = req.into_parts();
        let url = parts.uri.to_string();
        let method = parts.method.as_str().to_string();
        let headers: Vec<(String, String)> = parts
            .headers
            .iter()
            .filter_map(|(k, v)| {
                let val = v.to_str().ok()?;
                Some((k.as_str().to_string(), val.to_string()))
            })
            .collect();
        async move {
            let mut req_body = Vec::new();
            body_stream.read_to_end(&mut req_body).await?;
            let (tx, rx) = futures::channel::oneshot::channel();
            let pool = winhttp_pool();
            let job: WinHttpJob = Box::new(move || {
                let header_refs: Vec<(&str, &str)> = headers
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let body_opt = (!req_body.is_empty()).then_some(req_body.as_slice());
                let result = fetch_url_bytes_with_headers_and_body(&url, &method, &header_refs, body_opt)
                    .and_then(|(status, ct, bytes)| {
                        let mut builder = Response::builder()
                            .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK));
                        if let Some(ct) = ct
                            && let Ok(hv) = HeaderValue::from_str(&ct)
                        {
                            builder = builder.header("content-type", hv);
                        }
                        builder
                            .body(AsyncBody::from_bytes(Bytes::from(bytes)))
                            .map_err(anyhow::Error::from)
                    });
                let _ = tx.send(result);
            });
            {
                let (lock, cv) = &**pool;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                guard.push_back(job);
                cv.notify_one();
            }
            rx.await.map_err(|_| anyhow::anyhow!("HTTP worker dropped"))?
        }
        .boxed()
    }
}
