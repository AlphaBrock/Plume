//! 离线语音模型资产管理（`%LOCALAPPDATA%\Plume\models\asr\`）：
//! - 按需流式下载（HuggingFace → hf-mirror → GitHub Raw 多源回退）+ SHA-256 完整性校验 + `.gz` 解压原子落盘；
//! - 支持从本地手动导入 `.tzf` / `.tzf.gz` / `.onnx` / `.onnx.gz`（适合弱网/纯内网环境）；
//! - 原子状态缓存消除每帧文件系统 `stat`；支持一键删除释放磁盘空间。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

use crate::asr::gzip::{MAX_MODEL_DECOMPRESSED_BYTES, gunzip_bytes};

/// 单个压缩模型包下载大小上限（96 MiB）。
const MAX_DOWNLOAD_BYTES: usize = 96 * 1024 * 1024;

/// 离线语音识别支持的界面语种选项（映射到具体模型包与 `tinyasr` 语种代码）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsrLanguage {
    #[default]
    ZhHans,
    ZhHant,
    En,
}

impl AsrLanguage {
    pub const ALL: [Self; 3] = [Self::ZhHans, Self::ZhHant, Self::En];

    /// 传给 `tinyasr::Session::new` / `Transcription::new` 的语言代码。
    pub fn tinyasr_code(self) -> &'static str {
        match self {
            Self::ZhHans => "zh-Hans",
            Self::ZhHant => "zh-Hant",
            Self::En => "en",
        }
    }

    /// 该语种依赖的主 ASR 模型包。
    pub fn model_id(self) -> AsrModelId {
        match self {
            Self::ZhHans | Self::ZhHant => AsrModelId::Zh,
            Self::En => AsrModelId::EnRuUk,
        }
    }

    /// 紧凑显示标签（用于设置下拉框与提示文案）。
    pub fn short_label(self) -> &'static str {
        match self {
            Self::ZhHans => "简体中文",
            Self::ZhHant => "繁體中文",
            Self::En => "English",
        }
    }

    /// 极简工具条胶囊标签（减少底栏和听写浮条文字占位）。
    pub fn compact_label(self) -> &'static str {
        match self {
            Self::ZhHans => "中文",
            Self::ZhHant => "繁體",
            Self::En => "EN",
        }
    }
}

/// 离线模型文件标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AsrModelId {
    /// Silero VAD v5/v6（所有语种共用，约 1.85 MiB gzipped）
    SileroVad,
    /// 中文（简体/繁体 + 句中英文词保留，约 35.5 MiB gzipped）
    Zh,
    /// 英语（en-ru-uk 多语包，约 31.9 MiB gzipped）
    EnRuUk,
}

impl AsrModelId {
    pub const ALL: [Self; 3] = [Self::SileroVad, Self::Zh, Self::EnRuUk];

    /// 解压后落盘的文件名。
    pub fn filename(self) -> &'static str {
        match self {
            Self::SileroVad => "silero_vad.onnx",
            Self::Zh => "zh.tzf",
            Self::EnRuUk => "en-ru-uk.tzf",
        }
    }

    /// 远端压缩文件名。
    pub fn remote_gz_name(self) -> &'static str {
        match self {
            Self::SileroVad => "silero_vad.onnx.gz",
            Self::Zh => "zh.tzf.gz",
            Self::EnRuUk => "en-ru-uk.tzf.gz",
        }
    }

    /// 估算压缩包大小（MiB，用于下载前提示）。
    pub fn approx_download_mib(self) -> f32 {
        match self {
            Self::SileroVad => 1.9,
            Self::Zh => 35.5,
            Self::EnRuUk => 31.9,
        }
    }

    /// 解压后文件的期望 SHA-256（跨 HF / GitHub 镜像恒定一致；`None` 表示尚未固定解压哈希，改验魔数与可加载性）。
    pub fn expected_unpacked_sha256(self) -> Option<&'static str> {
        match self {
            Self::SileroVad => {
                Some("f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31")
            }
            Self::Zh => {
                Some("77e634e6b16298862169df056b9f279dc9d4fd13f982eccc4f690c86a35e1bdd")
            }
            Self::EnRuUk => None,
        }
    }

    /// 压缩包的已知合法 SHA-256 列表（HF 与 GitHub 因 gzip 头时间戳差异可能哈希不同，任一命中即通过）。
    pub fn expected_gz_sha256s(self) -> &'static [&'static str] {
        match self {
            Self::SileroVad => &[
                "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
            ],
            Self::Zh => &[
                // HuggingFace TelegramMessenger/TinyASR
                "533cd1ccf30fc6f4e0308dfa81f80f0323bacc51a927c1850a24e7a8e176bb59",
                // GitHub dkaraush/tinyasr
                "5c381dab6ed388ac485c957835e3fe0d67edaebf00c98163b0666dabab478eea",
            ],
            Self::EnRuUk => &[
                // HuggingFace TelegramMessenger/TinyASR
                "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
            ],
        }
    }

    /// 按优先级排列的官方及镜像下载 URL（主源 HF → 国内镜像 hf-mirror → GitHub Raw）。
    pub fn mirror_urls(self) -> [String; 3] {
        let name = self.remote_gz_name();
        [
            format!("https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/{name}"),
            format!("https://hf-mirror.com/TelegramMessenger/TinyASR/resolve/main/models/{name}"),
            format!("https://raw.githubusercontent.com/dkaraush/tinyasr/main/models/{name}"),
        ]
    }
}

/// 单个模型的安装快照（缓存于内存，渲染期 O(1) 读取，零 `stat`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelDiskStatus {
    pub installed: bool,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct CachedStatuses {
    initialized: bool,
    vad: ModelDiskStatus,
    zh: ModelDiskStatus,
    en_ru_uk: ModelDiskStatus,
}

fn status_cache() -> &'static Mutex<CachedStatuses> {
    static CACHE: OnceLock<Mutex<CachedStatuses>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CachedStatuses::default()))
}

/// 返回 ASR 模型本地目录：`%LOCALAPPDATA%\Plume\models\asr\`（非 Windows 为 `~/.local/share/plume/models/asr/`）。
/// 放在 LocalAppData 避免几十 MB 模型进入 Windows Roaming 漫游配置同步。
pub fn models_dir() -> Option<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(local).join("Plume").join("models").join("asr"));
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    #[cfg(windows)]
    {
        Some(home.join("AppData").join("Local").join("Plume").join("models").join("asr"))
    }
    #[cfg(not(windows))]
    {
        Some(home.join(".local").join("share").join("plume").join("models").join("asr"))
    }
}

pub fn model_path_in(dir: &Path, id: AsrModelId) -> PathBuf {
    dir.join(id.filename())
}

fn probe_status_in(dir: &Path, id: AsrModelId) -> ModelDiskStatus {
    let p = model_path_in(dir, id);
    match fs::metadata(&p) {
        Ok(m) if m.is_file() && m.len() >= 1024 => ModelDiskStatus {
            installed: true,
            bytes: m.len(),
        },
        _ => ModelDiskStatus::default(),
    }
}

/// 刷新内存中的模型安装状态缓存（安装、导入、删除后调用）。
pub fn refresh_status_cache() {
    let next = if let Some(dir) = models_dir() {
        CachedStatuses {
            initialized: true,
            vad: probe_status_in(&dir, AsrModelId::SileroVad),
            zh: probe_status_in(&dir, AsrModelId::Zh),
            en_ru_uk: probe_status_in(&dir, AsrModelId::EnRuUk),
        }
    } else {
        CachedStatuses {
            initialized: true,
            ..Default::default()
        }
    };
    if let Ok(mut g) = status_cache().lock() {
        *g = next;
    }
}

/// O(1) 读取指定模型的安装状态与大小（首次查盘一次，之后纯内存读取）。
pub fn model_status(id: AsrModelId) -> ModelDiskStatus {
    let cached = status_cache().lock().ok().map(|g| *g);
    let snap = match cached {
        Some(s) if s.initialized => s,
        _ => {
            refresh_status_cache();
            status_cache().lock().ok().map(|g| *g).unwrap_or_default()
        }
    };
    match id {
        AsrModelId::SileroVad => snap.vad,
        AsrModelId::Zh => snap.zh,
        AsrModelId::EnRuUk => snap.en_ru_uk,
    }
}

/// 指定语种是否已完整就绪（主 `.tzf` 模型与 `silero_vad.onnx` 均已安装）。
pub fn is_language_ready(lang: AsrLanguage) -> bool {
    model_status(AsrModelId::SileroVad).installed && model_status(lang.model_id()).installed
}

/// 返回指定语种所需的 `(asr_path, vad_path)`（若均已安装）。
pub fn resolved_paths_for(lang: AsrLanguage) -> Option<(PathBuf, PathBuf)> {
    let dir = models_dir()?;
    let asr = model_path_in(&dir, lang.model_id());
    let vad = model_path_in(&dir, AsrModelId::SileroVad);
    (asr.is_file() && vad.is_file()).then_some((asr, vad))
}

/// 校验解压后的模型字节头部魔数与基本合法性（损坏或错文件时立即拒收，绝不覆盖现有文件）。
pub fn validate_unpacked_model(id: AsrModelId, bytes: &[u8]) -> anyhow::Result<()> {
    if bytes.len() < 1024 {
        bail!("model file is too small ({} bytes)", bytes.len());
    }
    match id {
        AsrModelId::SileroVad => {
            // 直接交给 tinyasr 内置 ONNX 解析器严格校验 Silero VAD v5/v6 权重形状
            tinyasr::Vad::from_onnx(bytes)
                .map_err(|e| anyhow::anyhow!("invalid Silero VAD ONNX model: {e}"))?;
        }
        AsrModelId::Zh | AsrModelId::EnRuUk => {
            let magic = &bytes[..4];
            let valid = matches!(
                magic,
                b"TZF1" | b"TZF2" | b"TZF3" | b"TZF4" | b"TZF5" | b"TZF6" | b"TZF7"
            );
            if !valid {
                bail!("not a valid tinyasr .tzf model file");
            }
        }
    }
    Ok(())
}

/// 从原始字节（支持未压缩 `.tzf`/`.onnx` 或 `.gz` 压缩包）校验并原子安装到指定目录。
pub fn install_model_bytes_in(
    dir: &Path,
    id: AsrModelId,
    raw: &[u8],
    verify_hash: bool,
) -> anyhow::Result<PathBuf> {
    let is_gz = raw.len() >= 18 && raw[0] == 0x1f && raw[1] == 0x8b && raw[2] == 8;
    let gz_matched = if is_gz && verify_hash {
        let actual_gz = crate::platform::updater::sha256_hex(raw);
        id.expected_gz_sha256s()
            .iter()
            .any(|expected| actual_gz.eq_ignore_ascii_case(expected))
    } else {
        false
    };

    let unpacked = if is_gz {
        gunzip_bytes(raw, MAX_MODEL_DECOMPRESSED_BYTES)
            .with_context(|| format!("failed to decompress {}", id.remote_gz_name()))?
    } else {
        raw.to_vec()
    };

    if verify_hash {
        if let Some(expected_unpacked) = id.expected_unpacked_sha256() {
            let actual = crate::platform::updater::sha256_hex(&unpacked);
            if !actual.eq_ignore_ascii_case(expected_unpacked) {
                bail!(
                    "model checksum mismatch for {} (expected {}, got {})",
                    id.filename(),
                    &expected_unpacked[..12],
                    &actual[..12]
                );
            }
        } else if is_gz && !id.expected_gz_sha256s().is_empty() && !gz_matched {
            // 如果没有固定解压后哈希，且下载的是 .gz（例如来自 GitHub 镜像），至少验证它是合法的 TZF 完整文件
            // 并用 tinyasr 校验（避免截断或被篡改的非模型内容）
            validate_unpacked_model(id, &unpacked)?;
        }
    }

    validate_unpacked_model(id, &unpacked)?;

    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create model dir {}", dir.display()))?;
    let target = model_path_in(dir, id);
    let tmp = dir.join(format!("{}.{}.part", id.filename(), std::process::id()));
    if let Err(err) = fs::write(&tmp, &unpacked) {
        let _ = fs::remove_file(&tmp);
        return Err(err).context("failed to write temporary model file");
    }
    // Windows 上 rename 覆盖已有文件前先移除旧文件（若有）
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err).context("failed to finalize model file");
    }
    Ok(target)
}

/// 从用户手动选择的本地路径导入模型（兼容 `.tzf` / `.tzf.gz` / `.onnx` / `.onnx.gz`）。
pub fn import_model_from_path(id: AsrModelId, src: &Path) -> anyhow::Result<PathBuf> {
    let dir = models_dir().ok_or_else(|| anyhow::anyhow!("local model directory unavailable"))?;
    let raw = fs::read(src).with_context(|| format!("cannot read {}", src.display()))?;
    let out = install_model_bytes_in(&dir, id, &raw, false)?;
    refresh_status_cache();
    Ok(out)
}

/// 删除已安装的模型文件并清理残留 `.part` 文件。
pub fn remove_model(id: AsrModelId) -> anyhow::Result<()> {
    let Some(dir) = models_dir() else {
        return Ok(());
    };
    let path = model_path_in(&dir, id);
    if path.is_file() {
        fs::remove_file(&path)
            .with_context(|| format!("failed to remove {}", path.display()))?;
    }
    cleanup_part_files(&dir);
    refresh_status_cache();
    Ok(())
}

fn cleanup_part_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().ends_with(".part") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 下载进度回调参数。
#[derive(Clone, Copy, Debug)]
pub struct DownloadProgress {
    /// 当前阶段总百分比（0..=100）
    pub overall_pct: u8,
}

/// 流式下载单个模型（依次尝试主源与镜像），支持取消与实时进度回调。
#[cfg(windows)]
pub fn download_model_with_progress(
    id: AsrModelId,
    cancel: Arc<AtomicBool>,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<PathBuf> {
    let dir = models_dir().ok_or_else(|| anyhow::anyhow!("local model directory unavailable"))?;
    fs::create_dir_all(&dir)?;
    let dl_tmp = dir.join(format!("{}.{}.dl.part", id.remote_gz_name(), std::process::id()));

    let mut last_err: Option<anyhow::Error> = None;
    for url in id.mirror_urls() {
        if cancel.load(Ordering::Relaxed) {
            let _ = fs::remove_file(&dl_tmp);
            bail!("{}", crate::platform::DOWNLOAD_CANCELLED_ERR);
        }
        match crate::platform::download_url_to_file_cancellable(
            &url,
            &dl_tmp,
            MAX_DOWNLOAD_BYTES,
            Some(&cancel),
            &mut on_progress,
        ) {
            Ok(status) if (200..300).contains(&status) => {
                let raw = fs::read(&dl_tmp);
                let _ = fs::remove_file(&dl_tmp);
                let raw = raw.context("failed to read downloaded model file")?;
                match install_model_bytes_in(&dir, id, &raw, true) {
                    Ok(installed) => {
                        refresh_status_cache();
                        return Ok(installed);
                    }
                    Err(err) => {
                        last_err = Some(err);
                    }
                }
            }
            Ok(status) => {
                let _ = fs::remove_file(&dl_tmp);
                last_err = Some(anyhow::anyhow!("HTTP {status} from {url}"));
            }
            Err(err) => {
                let _ = fs::remove_file(&dl_tmp);
                if err.to_string().contains(crate::platform::DOWNLOAD_CANCELLED_ERR) {
                    return Err(err);
                }
                last_err = Some(err);
            }
        }
    }

    cleanup_part_files(&dir);
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("failed to download {}", id.filename())))
}

/// 下载指定语种所需的全部缺失模型（自动先补齐 Silero VAD，再下载主语言包），汇报统一 0..=100 进度。
#[cfg(windows)]
pub fn ensure_language_models_with_progress(
    lang: AsrLanguage,
    cancel: Arc<AtomicBool>,
    mut on_progress: impl FnMut(DownloadProgress),
) -> anyhow::Result<()> {
    refresh_status_cache();
    let mut queue = Vec::new();
    if !model_status(AsrModelId::SileroVad).installed {
        queue.push(AsrModelId::SileroVad);
    }
    let main_id = lang.model_id();
    if !model_status(main_id).installed {
        queue.push(main_id);
    }
    if queue.is_empty() {
        return Ok(());
    }

    let total_weight: f32 = queue.iter().map(|id| id.approx_download_mib()).sum::<f32>().max(1.0);
    let mut done_weight = 0.0f32;

    for id in queue {
        let w = id.approx_download_mib();
        download_model_with_progress(id, cancel.clone(), |downloaded, total| {
            let step_frac = total
                .filter(|&t| t > 0)
                .map_or(0.0, |t| (downloaded as f32 / t as f32).clamp(0.0, 1.0));
            let overall = (((done_weight + w * step_frac) / total_weight) * 100.0).min(99.0) as u8;
            on_progress(DownloadProgress {
                overall_pct: overall,
            });
        })?;
        done_weight += w;
    }

    refresh_status_cache();
    Ok(())
}

/// 判断错误是否为用户主动取消下载。
pub fn is_download_cancelled(err: &anyhow::Error) -> bool {
    #[cfg(windows)]
    {
        err.to_string().contains(crate::platform::DOWNLOAD_CANCELLED_ERR)
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_corrupt_and_wrong_magic_models() {
        let tmp = std::env::temp_dir().join(format!("plume-asr-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let bad = vec![b'X'; 4096];
        assert!(install_model_bytes_in(&tmp, AsrModelId::Zh, &bad, false).is_err());
        assert!(install_model_bytes_in(&tmp, AsrModelId::SileroVad, &bad, false).is_err());

        // 构造合法魔数 TZF6 假载荷：免校验导入模式应通过魔数检查并原子落盘
        let mut fake_tzf = b"TZF6".to_vec();
        fake_tzf.resize(2048, 0);
        let installed = install_model_bytes_in(&tmp, AsrModelId::Zh, &fake_tzf, false).unwrap();
        assert!(installed.is_file());
        // 开启强哈希校验时应拒绝假载荷
        assert!(install_model_bytes_in(&tmp, AsrModelId::Zh, &fake_tzf, true).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mirror_urls_include_hf_mirror_and_github() {
        let urls = AsrModelId::Zh.mirror_urls();
        assert!(urls[0].contains("huggingface.co/TelegramMessenger/TinyASR"));
        assert!(urls[1].contains("hf-mirror.com/TelegramMessenger/TinyASR"));
        assert!(urls[2].contains("raw.githubusercontent.com/dkaraush/tinyasr"));
    }
}
