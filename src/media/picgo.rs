//! PicGo (app) 图片上传客户端与路径格式化工具：
//! - 优先通过 PicGo 内置 HTTP Server（`http://127.0.0.1:36677/upload`，自动读取 `%APPDATA%\picgo\data.json` 端口配置）上传，零进程闪烁
//! - 服务连不上时：PicGo / PicList 桌面程序先启动起来，等服务就绪再传；其他程序当作命令行版，
//!   调用 `picgo upload <path...>` 并解析 `[PicGo SUCCESS]:` 返回的图床 URL
//! - 记住本次运行里传过的图，同样的内容再传时直接用已有地址
//! - 提供「验证图片上传选项」测试图上传与 Markdown 图片路径相对化 / `./` 前缀 / URL 转义纯函数

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::media::image_cache;
use crate::storage::ImageInsertAction;

/// PicGo 官方发布页（供「下载 PicGo (app)」按钮打开）
pub const PICGO_DOWNLOAD_URL: &str = "https://github.com/Molunerfinn/PicGo/releases";

const DEFAULT_PICGO_PORT: u16 = 36677;
/// PicGo 本地 HTTP 响应上限（防止异常服务返回无限流撑爆内存）
const MAX_PICGO_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

/// 自动探测本机常见的 PicGo (app) / PicList 可执行文件路径。
pub fn detect_default_picgo_path() -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            candidates.push(base.join("Programs").join("PicGo").join("PicGo.exe"));
            candidates.push(base.join("Programs").join("piclist").join("PicList.exe"));
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            let base = PathBuf::from(pf);
            candidates.push(base.join("PicGo").join("PicGo.exe"));
            candidates.push(base.join("PicList").join("PicList.exe"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/Applications/PicGo.app/Contents/MacOS/PicGo"));
        candidates.push(PathBuf::from("/Applications/PicList.app/Contents/MacOS/PicList"));
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

/// PicGo（`app` 为 `picgo`）或 PicList（`piclist`）的配置
fn app_config(app: &str) -> Option<serde_json::Value> {
    let path = PathBuf::from(std::env::var_os("APPDATA")?).join(app).join("data.json");
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// 读取 PicGo / PicList 的 `data.json` 获取本地 HTTP Server 主机与端口，失败则回退 `127.0.0.1:36677`。
fn resolve_picgo_server_addr() -> (String, u16) {
    for val in ["picgo", "piclist"].into_iter().filter_map(app_config) {
        if let Some(server) = val.get("settings").and_then(|s| s.get("server")) {
            let host = server
                .get("host")
                .and_then(|h| h.as_str())
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .unwrap_or("127.0.0.1")
                .to_string();
            let port = server
                .get("port")
                .and_then(|p| p.as_u64())
                .and_then(|p| u16::try_from(p).ok())
                .filter(|&p| p > 0)
                .unwrap_or(DEFAULT_PICGO_PORT);
            return (host, port);
        }
    }
    ("127.0.0.1".to_string(), DEFAULT_PICGO_PORT)
}

/// 配置里明确关掉了本地服务：启动程序也没有用
fn server_turned_off(config: &serde_json::Value) -> bool {
    config.pointer("/settings/server/enable") == Some(&serde_json::Value::Bool(false))
}

/// 上传失败的大类，决定给用户看哪句话
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadErrorKind {
    /// 没连上服务，也没有可以调用的 PicGo 程序
    NotFound,
    /// 有程序但没有正常响应
    NotRunning,
    /// PicGo 设置里关掉了 Server
    ServerOff,
    /// 连上了但迟迟没有结果，图片可能其实已传到图床
    Timeout,
    /// 本地图片不在了
    MissingFile,
    /// PicGo 或图床给出的原因
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadError {
    pub kind: UploadErrorKind,
    pub detail: String,
}

impl UploadError {
    pub fn new(kind: UploadErrorKind, detail: impl Into<String>) -> Self {
        Self { kind, detail: detail.into() }
    }
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

enum HttpUploadOutcome {
    Uploaded(Vec<String>),
    /// 已连上 PicGo Server 但图床返回了明确失败原因
    ServerRejected(String),
    /// 已连上但等不到结果
    TimedOut(String),
    /// 未连上（PicGo 未运行或未开启 Server）
    Unreachable(String),
}

fn parse_loopback_host(raw: &str) -> IpAddr {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return IpAddr::V4(Ipv4Addr::LOCALHOST);
    }
    match trimmed.parse::<IpAddr>() {
        Ok(ip) if ip.is_loopback() => ip,
        _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
    }
}

/// 本机服务的地址：强制仅连本机回环地址（阻断非本机 SSRF）
fn server_addr() -> SocketAddr {
    let (raw_host, port) = resolve_picgo_server_addr();
    SocketAddr::new(parse_loopback_host(&raw_host), port)
}

fn upload_via_http(addr: SocketAddr, image_paths: &[PathBuf]) -> HttpUploadOutcome {
    // 规范化 IP 拼装 Host 头（阻断 CRLF 头注入）
    let host_header = addr.to_string();
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(1200)) {
        Ok(s) => s,
        Err(err) => {
            return HttpUploadOutcome::Unreachable(format!(
                "PicGo Server ({host_header}) unreachable: {err}"
            ));
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let list: Vec<String> = image_paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let body = serde_json::json!({ "list": list }).to_string();
    let request = format!(
        "POST /upload HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    if let Err(err) = stream.write_all(request.as_bytes()) {
        return HttpUploadOutcome::Unreachable(format!("Failed to write to PicGo Server: {err}"));
    }

    let mut response = Vec::new();
    if let Err(err) = stream
        .take(MAX_PICGO_RESPONSE_BYTES + 1)
        .read_to_end(&mut response)
    {
        let detail = format!("Failed to read PicGo Server response: {err}");
        return if matches!(err.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) {
            HttpUploadOutcome::TimedOut(detail)
        } else {
            HttpUploadOutcome::ServerRejected(detail)
        };
    }
    if response.len() as u64 > MAX_PICGO_RESPONSE_BYTES {
        return HttpUploadOutcome::ServerRejected(
            "PicGo Server response exceeds 2 MB limit".into(),
        );
    }

    let Some((headers, raw_body)) = split_http_response(&response) else {
        return HttpUploadOutcome::ServerRejected("Malformed HTTP response from PicGo Server".into());
    };
    let is_chunked = headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");
    let decoded = if is_chunked {
        decode_chunked_body(raw_body)
    } else {
        raw_body.to_vec()
    };
    let body_text = String::from_utf8_lossy(&decoded);
    match parse_picgo_http_json(&body_text) {
        Ok(urls) => HttpUploadOutcome::Uploaded(urls),
        Err(msg) => HttpUploadOutcome::ServerRejected(msg),
    }
}

fn split_http_response(bytes: &[u8]) -> Option<(String, &[u8])> {
    let sep = bytes.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_str = String::from_utf8_lossy(&bytes[..sep]).into_owned();
    Some((header_str, &bytes[sep + 4..]))
}

fn decode_chunked_body(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while !raw.is_empty() {
        let Some(crlf) = raw.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = String::from_utf8_lossy(&raw[..crlf]);
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        raw = &raw[crlf + 2..];
        if len == 0 || raw.len() < len {
            break;
        }
        out.extend_from_slice(&raw[..len]);
        raw = &raw[len..];
        if raw.starts_with(b"\r\n") {
            raw = &raw[2..];
        }
    }
    out
}

fn parse_picgo_http_json(body: &str) -> Result<Vec<String>, String> {
    let val: serde_json::Value = serde_json::from_str(body.trim())
        .map_err(|e| format!("Invalid PicGo JSON response: {e}"))?;
    let success = val
        .get("success")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !success {
        let msg = val
            .get("message")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("PicGo upload failed");
        return Err(msg.to_string());
    }
    let urls: Vec<String> = val
        .get("result")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if urls.is_empty() {
        return Err("PicGo returned success without image URLs".into());
    }
    Ok(urls)
}

fn parse_picgo_cli_output(output: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut in_success = false;
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.contains("[PicGo SUCCESS]") {
            in_success = true;
            if let Some(after) = line.split("[PicGo SUCCESS]:").nth(1) {
                let tail = after.trim();
                if tail.starts_with("http://") || tail.starts_with("https://") {
                    urls.push(tail.to_string());
                }
            }
            continue;
        }
        if line.starts_with("[PicGo ") {
            in_success = false;
            continue;
        }
        if (in_success || line.starts_with("http://") || line.starts_with("https://"))
            && (line.starts_with("http://") || line.starts_with("https://"))
        {
            urls.push(line.to_string());
        }
    }
    urls
}

/// 启动 PicGo 后最多等它的服务这么久
const START_PATIENCE: Duration = Duration::from_secs(20);
/// 这段时间里不重复启动：PicGo 已经在运行时，再启动一次会把它的设置窗口弹到最前
const START_COOLDOWN: Duration = Duration::from_secs(60);

/// 上次由 Plume 启动的 PicGo
struct Launch {
    at: Instant,
    process: Child,
    /// 启动后服务起来过
    served: bool,
}

impl Launch {
    /// 服务起来过、进程又没了：是用户关掉的，可以再启动。没起来过就退出的不算，
    /// 那多半是 PicGo 早就在运行，新启动的这个把窗口交给它就走了
    fn closed_by_user(&mut self) -> bool {
        self.served && self.process.try_wait().is_ok_and(|status| status.is_some())
    }
}

/// 桌面版程序对应的配置目录名；命令行版（npm 装的是 `picgo.cmd`）返回 `None`
fn desktop_app(exe: &Path) -> Option<&'static str> {
    let name = exe.file_name()?.to_str()?.to_ascii_lowercase();
    let is_app = name.ends_with(".exe") || name.ends_with(".appimage") || exe.to_string_lossy().contains(".app/Contents/MacOS/");
    ["piclist", "picgo"].into_iter().find(|app| is_app && name.starts_with(app))
}

/// 启动后就不管了：Plume 退出时它继续运行。
/// 不带 `upload` 参数，否则它启动时会自己传一遍，之后走服务又传一遍
fn start_detached(exe: &Path) -> std::io::Result<Child> {
    use std::process::Stdio;
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
}

/// 服务没起来就启动 `exe`，等到连得上为止，最多等 `patience`
fn ensure_server(
    exe: &Path,
    addr: SocketAddr,
    last: &mut Option<Launch>,
    patience: Duration,
) -> Result<(), UploadError> {
    let ready = || TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok();
    // 等锁的时候可能已经被别的上传启动好了
    if ready() {
        return Ok(());
    }
    if last.as_mut().is_none_or(|launch| launch.at.elapsed() >= START_COOLDOWN || launch.closed_by_user()) {
        let process = start_detached(exe).map_err(|e| {
            UploadError::new(UploadErrorKind::NotRunning, format!("Failed to start PicGo ({}): {e}", exe.display()))
        })?;
        *last = Some(Launch { at: Instant::now(), process, served: false });
    }
    let waiting = Instant::now();
    while waiting.elapsed() < patience {
        std::thread::sleep(Duration::from_millis(250));
        if ready() {
            if let Some(launch) = last {
                launch.served = true;
            }
            return Ok(());
        }
    }
    Err(UploadError::new(UploadErrorKind::NotRunning, format!("PicGo Server ({addr}) did not come up")))
}

/// 命令行上传最长等多久。不设上限的话，程序不退出就会一直占住后台线程，图片永远停在上传中。
const CLI_UPLOAD_TIMEOUT: Duration = Duration::from_secs(90);

/// 运行命令行程序时不弹出控制台窗口
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn upload_via_cli(exe: &Path, image_paths: &[PathBuf]) -> Result<Vec<String>, UploadError> {
    let mut cmd = Command::new(exe);
    cmd.arg("upload");
    for p in image_paths {
        cmd.arg(p);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let (status, combined) = run_with_timeout(cmd, CLI_UPLOAD_TIMEOUT)
        .map_err(|e| {
            UploadError::new(UploadErrorKind::NotRunning, format!("Failed to run PicGo ({}): {e}", exe.display()))
        })?;
    let urls = parse_picgo_cli_output(&combined);
    if !urls.is_empty() {
        return Ok(urls);
    }
    let detail = combined.trim();
    if detail.is_empty() {
        Err(UploadError::new(
            UploadErrorKind::NotRunning,
            format!(
                "PicGo exited with {status} without returning an image URL (please enable PicGo Server on port {DEFAULT_PICGO_PORT})"
            ),
        ))
    } else {
        let snippet: String = detail.chars().take(240).collect();
        Err(UploadError::new(UploadErrorKind::Rejected, snippet))
    }
}

/// 运行子进程并收集 stdout + stderr，超过 `timeout` 还没退出就结束它并报超时。
/// 两路输出各用一个线程读，避免子进程写满管道缓冲区后卡住；子进程退出后最多再等 2 秒收尾，
/// 因为它拉起的辅助进程（Electron）可能继承了管道、迟迟不关。
fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> std::io::Result<(std::process::ExitStatus, String)> {
    collect_with_timeout(spawn_piped(&mut cmd)?, timeout)
}

fn spawn_piped(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

/// `run_with_timeout` 启动之后的部分，`timeout` 从子进程已经创建好算起。
fn collect_with_timeout(
    mut child: std::process::Child,
    timeout: Duration,
) -> std::io::Result<(std::process::ExitStatus, String)> {
    use std::sync::mpsc;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
        rx
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            // 子进程没能退出时，两个读线程会留到管道关闭为止，不影响这里返回
            crate::platform::kill_with_grace(&mut child);
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "no result after {}s; is PicGo running with its server enabled?",
                    timeout.as_secs()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let grace = Duration::from_secs(2);
    let stdout = out.recv_timeout(grace).unwrap_or_default();
    let stderr = err.recv_timeout(grace).unwrap_or_default();
    Ok((
        status,
        [String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr)].join("\n"),
    ))
}

/// 使用 PicGo (app) 上传一张或多张本地图片，返回对应的远程 URL 列表。
pub fn upload_images(picgo_path: &str, image_paths: &[PathBuf]) -> Result<Vec<String>, UploadError> {
    if image_paths.is_empty() {
        return Err(UploadError::new(UploadErrorKind::MissingFile, "No images to upload"));
    }
    for p in image_paths {
        if !p.is_file() {
            return Err(UploadError::new(
                UploadErrorKind::MissingFile,
                format!("Image file not found: {}", p.display()),
            ));
        }
    }

    let configured = picgo_path.trim();
    if !configured.is_empty() && !Path::new(configured).is_file() {
        return Err(UploadError::new(
            UploadErrorKind::NotFound,
            format!("PicGo executable not found: {configured}"),
        ));
    }

    let http_err = match http_result(upload_via_http(server_addr(), image_paths)) {
        Ok(result) => return result,
        Err(unreachable) => unreachable,
    };
    let exe = if !configured.is_empty() {
        Some(PathBuf::from(configured))
    } else {
        detect_default_picgo_path().map(PathBuf::from)
    };
    let Some(exe) = exe else {
        return Err(UploadError::new(
            UploadErrorKind::NotFound,
            format!("{http_err}. Please configure PicGo (app) path or start PicGo Server."),
        ));
    };
    let Some(app) = desktop_app(&exe) else {
        return upload_via_cli(&exe, image_paths);
    };
    if app_config(app).is_some_and(|config| server_turned_off(&config)) {
        return Err(UploadError::new(UploadErrorKind::ServerOff, "PicGo Server is turned off in PicGo settings"));
    }
    // 锁一直拿到服务就绪：同时有几处要传时只启动一次
    static LAST: Mutex<Option<Launch>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        ensure_server(&exe, server_addr(), &mut last, START_PATIENCE)?;
    }
    // 第一次运行时端口写在它刚生成的配置里，重新读一次
    http_result(upload_via_http(server_addr(), image_paths))
        .unwrap_or_else(|err| Err(UploadError::new(UploadErrorKind::NotRunning, err)))
}

/// 服务给出了结果就是 `Ok`；没连上时 `Err` 里是原因
fn http_result(outcome: HttpUploadOutcome) -> Result<Result<Vec<String>, UploadError>, String> {
    match outcome {
        HttpUploadOutcome::Uploaded(urls) => Ok(Ok(urls)),
        HttpUploadOutcome::ServerRejected(err) => Ok(Err(UploadError::new(UploadErrorKind::Rejected, err))),
        HttpUploadOutcome::TimedOut(err) => Ok(Err(UploadError::new(UploadErrorKind::Timeout, err))),
        HttpUploadOutcome::Unreachable(err) => Err(err),
    }
}

/// 一张图：图床配置的哈希、内容长度、内容哈希。换了图床或文件被覆盖就算另一张
type ImageKey = (u64, u64, u64);

/// 本次运行里传过的图和它们的地址
static UPLOADED: LazyLock<Mutex<HashMap<ImageKey, String>>> = LazyLock::new(Default::default);

fn image_key(picgo_path: &str, path: &Path) -> Option<ImageKey> {
    let bytes = fs::read(path).ok()?;
    let hosts: Vec<String> = ["picgo", "piclist"]
        .into_iter()
        .filter_map(app_config)
        .flat_map(|config| ["picBed", "uploader"].map(|key| config.get(key).map_or_else(String::new, |v| v.to_string())))
        .collect();
    let host = image_cache::fnv1a_64(&[picgo_path.as_bytes(), hosts.concat().as_bytes()]);
    Some((host, bytes.len() as u64, image_cache::fnv1a_64(&[&bytes])))
}

/// 上传一张图，返回图床地址。本次运行里传过同样的内容、而且那个地址现在还打得开，就直接用它。
/// 要读盘、联网，不能在界面线程调用
pub fn upload_image(picgo_path: &str, path: &Path) -> Result<String, UploadError> {
    let key = image_key(picgo_path, path);
    let known = key.and_then(|key| UPLOADED.lock().ok()?.get(&key).cloned());
    if let Some(url) = known.filter(|url| image_cache::remote_image_opens(url)) {
        return Ok(url);
    }
    let urls = upload_images(picgo_path, &[path.to_path_buf()])?;
    let url = urls.into_iter().next().ok_or_else(|| UploadError::new(UploadErrorKind::Rejected, "empty URL"))?;
    if let (Some(key), Ok(mut uploaded)) = (key, UPLOADED.lock()) {
        uploaded.insert(key, url.clone());
    }
    Ok(url)
}

/// 生成一张 8×8 测试 PNG 并调用 PicGo 上传，用于设置页「验证图片上传选项」。
pub fn verify_upload(picgo_path: &str) -> Result<String, String> {
    let mut rgba = Vec::with_capacity(8 * 8 * 4);
    for _ in 0..64 {
        rgba.extend_from_slice(&[0x00, 0x6c, 0xca, 0xff]);
    }
    let png = crate::media::image_cache::encode_rgba_to_png(&rgba, 8, 8)
        .map_err(|e| format!("Failed to encode test PNG: {e}"))?;
    let tmp = std::env::temp_dir().join(format!(
        "plume-picgo-test-{}-{}.png",
        std::process::id(),
        crate::platform::timestamp_slug()
    ));
    fs::write(&tmp, &png).map_err(|e| format!("Failed to write temp image: {e}"))?;
    let res = upload_images(picgo_path, std::slice::from_ref(&tmp));
    let _ = fs::remove_file(&tmp);
    res.map_err(|e| e.to_string()).and_then(|urls| {
        urls.into_iter()
            .next()
            .ok_or_else(|| "PicGo returned empty result".to_string())
    })
}

/// 对 Markdown 图片路径/URL 中需要转义的字符进行百分号编码（保留 `/`、`\`、`:`、`%` 等路径分隔与已有转义）。
pub fn escape_markdown_image_url(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '[' => out.push_str("%5B"),
            ']' => out.push_str("%5D"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '"' => out.push_str("%22"),
            '#' => out.push_str("%23"),
            _ => out.push(ch),
        }
    }
    out
}

/// 计算 `target` 相对于 `base_dir` 的相对路径（跨盘符或不同前缀时返回 `None`）。
pub fn relative_path_from(target: &Path, base_dir: &Path) -> Option<PathBuf> {
    let a: Vec<Component<'_>> = base_dir.components().collect();
    let b: Vec<Component<'_>> = target.components().collect();
    if a.is_empty() || b.is_empty() {
        return None;
    }
    // Windows 盘符大小写不敏感比对
    let same_comp = |x: &Component<'_>, y: &Component<'_>| match (x, y) {
        (Component::Prefix(px), Component::Prefix(py)) => px
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&py.as_os_str().to_string_lossy()),
        (Component::Normal(nx), Component::Normal(ny)) => {
            #[cfg(windows)]
            {
                nx.to_string_lossy()
                    .eq_ignore_ascii_case(&ny.to_string_lossy())
            }
            #[cfg(not(windows))]
            {
                nx == ny
            }
        }
        _ => x == y,
    };
    if matches!(a[0], Component::Prefix(_)) != matches!(b[0], Component::Prefix(_)) {
        return None;
    }
    if matches!(a[0], Component::Prefix(_)) && !same_comp(&a[0], &b[0]) {
        return None;
    }
    let mut common = 0usize;
    while common < a.len() && common < b.len() && same_comp(&a[common], &b[common]) {
        common += 1;
    }
    let mut rel = PathBuf::new();
    for comp in &a[common..] {
        if matches!(comp, Component::Normal(_)) {
            rel.push("..");
        }
    }
    for comp in &b[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    Some(rel)
}

/// 按用户的「图片语法偏好」格式化最终写入 Markdown 的本地图片路径。
pub fn format_local_image_markdown_path(
    stored: &Path,
    doc_path: Option<&Path>,
    prefer_relative: bool,
    prepend_dot_slash: bool,
    escape_url: bool,
) -> String {
    let mut formatted = if prefer_relative {
        if let Some(doc_dir) = doc_path.and_then(Path::parent) {
            if let Some(rel) = relative_path_from(stored, doc_dir) {
                let s = rel.to_string_lossy().replace('\\', "/");
                if prepend_dot_slash && !s.starts_with("./") && !s.starts_with("../") {
                    format!("./{s}")
                } else {
                    s
                }
            } else {
                crate::storage::markdown_abs_path(stored)
            }
        } else {
            crate::storage::markdown_abs_path(stored)
        }
    } else {
        crate::storage::markdown_abs_path(stored)
    };
    if escape_url {
        formatted = escape_markdown_image_url(&formatted);
    }
    formatted
}

/// 根据「插入图片时…」动作解析本地复制目标目录；返回 `None` 表示不复制（保留原路径或走上传）。
pub fn resolve_copy_target_dir(
    action: ImageInsertAction,
    custom_path: &str,
    doc_path: Option<&Path>,
) -> Option<PathBuf> {
    let doc_dir = doc_path.and_then(Path::parent);
    let stem = doc_path
        .and_then(Path::file_stem)
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("untitled");

    match action {
        ImageInsertAction::NoAction | ImageInsertAction::Upload => None,
        ImageInsertAction::CopyToCurrentFolder => doc_dir.map(Path::to_path_buf),
        ImageInsertAction::CopyToAssets => doc_dir.map(|d| d.join("assets")),
        ImageInsertAction::CopyToFilenameAssets => doc_dir.map(|d| d.join(format!("{stem}.assets"))),
        ImageInsertAction::CopyToCustomPath => {
            let trimmed = custom_path.trim();
            if trimmed.is_empty() {
                return None;
            }
            let expanded = trimmed.replace("${filename}", stem);
            let p = PathBuf::from(expanded);
            if p.is_absolute() {
                Some(p)
            } else {
                doc_dir.map(|d| d.join(p))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 设了这个环境变量时，`hung_child_helper` 才真的挂住
    #[cfg(windows)]
    const HUNG_CHILD_ENV: &str = "PLUME_TEST_HUNG_CHILD";
    /// 挂住的子进程活多久：远大于 `HUNG_LIMIT`，断言才能区分「被结束」和「自己退出」
    #[cfg(windows)]
    const HUNG_CHILD_LIFETIME: Duration = Duration::from_secs(300);
    /// 从子进程创建好到返回超时的上限，正常约 1～2 秒
    #[cfg(windows)]
    const HUNG_LIMIT: Duration = Duration::from_secs(10);

    /// 不是测试：由下面的用例以子进程方式运行，扮演不退出的 PicGo。
    /// 不用 powershell：高负载下它曾在 800 毫秒内自己退出（原因未明），也曾被结束后迟迟不消失。
    #[cfg(windows)]
    #[test]
    fn hung_child_helper() {
        if std::env::var_os(HUNG_CHILD_ENV).is_some() {
            std::thread::sleep(HUNG_CHILD_LIFETIME);
        }
    }

    #[cfg(windows)]
    fn hung_command() -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "media::picgo::tests::hung_child_helper"])
            .env(HUNG_CHILD_ENV, "1");
        cmd
    }

    #[cfg(windows)]
    fn assert_times_out_promptly(mut cmd: Command) {
        // 创建进程不计时：电脑同时在编译时，系统创建一个进程就可能要十几秒
        let child = spawn_piped(&mut cmd).unwrap();
        let started = std::time::Instant::now();
        let err = collect_with_timeout(child, Duration::from_millis(800)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < HUNG_LIMIT, "{:?}", started.elapsed());
    }

    #[cfg(windows)]
    #[test]
    fn cli_runner_collects_output_and_kills_hung_processes() {
        use std::os::windows::process::CommandExt as _;
        let mut quick = Command::new("cmd");
        quick.args(["/C", "echo [PicGo SUCCESS]: && echo https://img.example/a.png"]);
        // 弹出的窗口一关，命令就会被中断
        quick.creation_flags(CREATE_NO_WINDOW);
        // 上限只为防止测试卡死；满载时光启动 cmd 就可能超过 20 秒
        let (status, out) = run_with_timeout(quick, Duration::from_secs(300)).unwrap();
        assert!(status.success());
        assert_eq!(parse_picgo_cli_output(&out), ["https://img.example/a.png"]);

        // 模拟 PicGo 拉起图形界面后不退出：到点结束进程并报超时，而不是一直等下去
        assert_times_out_promptly(hung_command());
    }

    /// `kill()` 成功但进程迟迟不退出时也要按时返回。
    /// 用「被调试但没人处理调试事件」造出这种进程：结束后退出码已写入，句柄却不触发；
    /// 调试对象随测试进程关闭，子进程那时才真正消失。
    #[cfg(windows)]
    #[test]
    fn cli_runner_returns_even_if_killed_process_never_exits() {
        use std::os::windows::process::CommandExt as _;
        const DEBUG_ONLY_THIS_PROCESS: u32 = 0x0000_0002;
        let mut stuck = hung_command();
        stuck.creation_flags(DEBUG_ONLY_THIS_PROCESS);
        assert_times_out_promptly(stuck);
    }

    /// 测试里绝不启动真的 PicGo：程序和地址都是传进去的
    #[cfg(windows)]
    #[test]
    fn starts_the_app_once_and_waits_for_its_server() {
        let harmless = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("hostname.exe");
        let gone = Path::new("Z:/no/such/PicGo.exe");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut last = None;
        // 服务已经在了：不启动
        ensure_server(gone, addr, &mut last, Duration::ZERO).unwrap();
        assert!(last.is_none());
        drop(listener);

        let err = ensure_server(gone, addr, &mut last, Duration::ZERO).unwrap_err();
        assert!(err.kind == UploadErrorKind::NotRunning && last.is_none());

        // 启动后过一会儿服务才起来
        let serve_later = || {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(600));
                std::net::TcpListener::bind(addr).unwrap()
            })
        };
        let late = serve_later();
        ensure_server(&harmless, addr, &mut last, Duration::from_secs(15)).unwrap();
        drop(late.join().unwrap());
        let launch = last.as_mut().expect("记下这次启动");
        assert!(launch.served);
        launch.process.wait().unwrap();

        // 服务起来过、程序又被关掉了：马上可以再启动
        let err = ensure_server(gone, addr, &mut last, Duration::ZERO).unwrap_err();
        assert!(err.detail.contains("Failed to start"), "{}", err.detail);

        // 刚启动过、服务还没起来：不重复启动，但照样等它，哪怕离启动已经很久了
        let launch = last.as_mut().unwrap();
        launch.served = false;
        launch.at = Instant::now().checked_sub(Duration::from_secs(30)).unwrap();
        let err = ensure_server(gone, addr, &mut last, Duration::ZERO).unwrap_err();
        assert!(err.detail.contains("did not come up"), "{}", err.detail);
        let late = serve_later();
        ensure_server(gone, addr, &mut last, Duration::from_secs(15)).unwrap();
        drop(late.join().unwrap());
    }

    #[test]
    fn tells_the_desktop_app_from_the_command_line_tool() {
        for (exe, app) in [
            ("C:/Program Files/PicGo/PicGo.exe", Some("picgo")),
            ("D:/tools/PicGo-2.4.0.exe", Some("picgo")),
            ("C:/Users/me/AppData/Local/Programs/piclist/PicList.exe", Some("piclist")),
            ("/Applications/PicGo.app/Contents/MacOS/PicGo", Some("picgo")),
            ("C:/Users/me/AppData/Roaming/npm/picgo.cmd", None),
            ("/usr/local/bin/picgo", None),
        ] {
            assert_eq!(desktop_app(Path::new(exe)), app, "{exe}");
        }
        let config = |raw: &str| serde_json::from_str::<serde_json::Value>(raw).unwrap();
        assert!(server_turned_off(&config(r#"{"settings":{"server":{"port":36677,"enable":false}}}"#)));
        assert!(!server_turned_off(&config(r#"{"settings":{"server":{"port":36677,"enable":true}}}"#)));
        assert!(!server_turned_off(&config("{}")));
    }

    #[test]
    fn the_same_picture_is_recognised_by_its_content() {
        let dir = std::env::temp_dir().join(format!("plume-image-key-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.png"), dir.join("b.png"));
        fs::write(&a, b"one").unwrap();
        fs::write(&b, b"one").unwrap();
        let first = image_key("", &a);
        assert!(first.is_some() && first == image_key("", &b));
        assert_ne!(first, image_key("other/picgo.cmd", &a), "换了上传程序要重新传");
        fs::write(&a, b"two").unwrap();
        assert_ne!(first, image_key("", &a), "文件被覆盖过就是另一张图");
        assert_eq!(image_key("", &dir.join("gone.png")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_picgo_http_json_and_cli_output() {
        let ok = parse_picgo_http_json(
            r#"{"success":true,"result":["https://cdn.example.com/a.png"]}"#,
        )
        .unwrap();
        assert_eq!(ok, vec!["https://cdn.example.com/a.png"]);

        let err = parse_picgo_http_json(r#"{"success":false,"message":"token expired"}"#);
        assert_eq!(err.unwrap_err(), "token expired");

        let cli = "[PicGo INFO]: Uploading...\n[PicGo SUCCESS]:\nhttps://img.example.com/1.png\nhttps://img.example.com/2.png\n";
        assert_eq!(
            parse_picgo_cli_output(cli),
            vec![
                "https://img.example.com/1.png".to_string(),
                "https://img.example.com/2.png".to_string()
            ]
        );
    }

    #[test]
    fn formats_relative_dot_slash_and_escaped_image_paths() {
        let doc = Path::new("C:/Docs/notes/guide.md");
        let img = Path::new("C:/Docs/notes/guide.assets/my shot (1).png");
        assert_eq!(
            format_local_image_markdown_path(img, Some(doc), true, false, true),
            "guide.assets/my%20shot%20%281%29.png"
        );
        assert_eq!(
            format_local_image_markdown_path(img, Some(doc), true, true, true),
            "./guide.assets/my%20shot%20%281%29.png"
        );
        assert_eq!(
            format_local_image_markdown_path(img, Some(doc), false, true, false),
            "C:/Docs/notes/guide.assets/my shot (1).png"
        );
    }

    #[test]
    fn resolves_copy_target_directories_for_all_actions() {
        let doc = Path::new("C:/Docs/report.md");
        assert_eq!(
            resolve_copy_target_dir(ImageInsertAction::CopyToCurrentFolder, "", Some(doc)),
            Some(PathBuf::from("C:/Docs"))
        );
        assert_eq!(
            resolve_copy_target_dir(ImageInsertAction::CopyToAssets, "", Some(doc)),
            Some(PathBuf::from("C:/Docs/assets"))
        );
        assert_eq!(
            resolve_copy_target_dir(ImageInsertAction::CopyToFilenameAssets, "", Some(doc)),
            Some(PathBuf::from("C:/Docs/report.assets"))
        );
        assert_eq!(
            resolve_copy_target_dir(
                ImageInsertAction::CopyToCustomPath,
                "./images/${filename}",
                Some(doc)
            ),
            Some(PathBuf::from("C:/Docs/./images/report"))
        );
        assert_eq!(
            resolve_copy_target_dir(ImageInsertAction::Upload, "", Some(doc)),
            None
        );
    }

    #[test]
    fn picgo_http_host_enforces_loopback_and_rejects_crlf_or_remote_ips() {
        assert_eq!(parse_loopback_host("127.0.0.1"), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(parse_loopback_host("localhost"), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(parse_loopback_host("::1"), IpAddr::V6(std::net::Ipv6Addr::LOCALHOST));
        assert_eq!(parse_loopback_host("192.168.1.5"), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(parse_loopback_host("10.0.0.1"), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(
            parse_loopback_host("127.0.0.1\r\nX-Injected: 1"),
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        );
    }
}
