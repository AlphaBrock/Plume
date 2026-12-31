//! 用系统自带的 Media Foundation 把音视频文件里的声音解成 PCM。
//!
//! Windows N 版默认没有 Media Foundation，直接链接 `mfplat.dll` 会让整个程序无法启动，
//! 因此两个 DLL 都在用到时才加载，加载不到就返回 [`MfOpenError::Unavailable`]。

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSourceReader, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_MEDIASOURCE, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFAudioFormat_Float, MFAudioFormat_PCM,
    MFMediaType_Audio, MFSTARTUP_LITE,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR, s, w};

use super::audio::ComGuard;
use crate::asr::resample::SampleFormat;

const AUDIO_STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
/// Media Foundation 的时间单位：100 纳秒
const TICKS_PER_SEC: f64 = 10_000_000.0;

type StartupFn = unsafe extern "system" fn(u32, u32) -> HRESULT;
type CreateMediaTypeFn = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type CreateReaderFn = unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT;

struct Mf {
    create_media_type: CreateMediaTypeFn,
    create_reader: CreateReaderFn,
}

/// 首次使用时加载并启动 Media Foundation，之后一直保留（反复启停可能与正在用它的其他代码冲突）。
fn mf() -> Option<&'static Mf> {
    static MF: OnceLock<Option<Mf>> = OnceLock::new();
    MF.get_or_init(|| unsafe {
        let load = |dll: PCWSTR| LoadLibraryExW(dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok();
        let plat = load(w!("mfplat.dll"))?;
        let readwrite = load(w!("mfreadwrite.dll"))?;
        let find = |module, name: PCSTR| GetProcAddress(module, name);
        // 函数签名与系统头文件 mfapi.h、mfreadwrite.h 一致
        let startup: StartupFn = std::mem::transmute(find(plat, s!("MFStartup"))?);
        let create_media_type: CreateMediaTypeFn = std::mem::transmute(find(plat, s!("MFCreateMediaType"))?);
        let create_reader: CreateReaderFn = std::mem::transmute(find(readwrite, s!("MFCreateSourceReaderFromURL"))?);
        startup(MF_VERSION, MFSTARTUP_LITE).ok().ok()?;
        Some(Mf { create_media_type, create_reader })
    })
    .as_ref()
}

#[derive(Debug)]
pub enum MfOpenError {
    /// 系统里没有 Media Foundation
    Unavailable,
    /// 能读文件，但里面没有音轨
    NoAudio,
    /// 系统解不了这种格式
    Unsupported,
}

/// 当前输出的采样格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample: SampleFormat,
    pub channels: u16,
    pub rate: u32,
}

/// 读出的一块声音。
pub struct PcmBlock<'a> {
    pub format: PcmFormat,
    /// 这一块在文件里的起始秒数
    pub start_secs: f64,
    pub bytes: &'a [u8],
}

/// 只读一个文件的第一条音轨。只能在创建它的线程上使用。
pub struct MfAudioReader {
    reader: IMFSourceReader,
    format: PcmFormat,
    duration_secs: Option<f64>,
    // 声明在最后：先释放读取器，再退出 COM
    _com: ComGuard,
}

impl MfAudioReader {
    pub fn open(path: &Path) -> Result<Self, MfOpenError> {
        let com = ComGuard::init_mta();
        let mf = mf().ok_or(MfOpenError::Unavailable)?;
        let url: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            let mut raw = std::ptr::null_mut();
            (mf.create_reader)(PCWSTR(url.as_ptr()), std::ptr::null_mut(), &mut raw)
                .ok()
                .map_err(|_| MfOpenError::Unsupported)?;
            let reader = IMFSourceReader::from_raw(raw);
            // 视频等其他轨一律不解
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader.SetStreamSelection(AUDIO_STREAM, true).map_err(|_| MfOpenError::NoAudio)?;
            // 有的解码器只给 16 位整数
            request_format(mf, &reader, &MFAudioFormat_Float)
                .or_else(|_| request_format(mf, &reader, &MFAudioFormat_PCM))
                .map_err(|_| MfOpenError::Unsupported)?;
            let format = current_format(&reader).map_err(|_| MfOpenError::Unsupported)?;
            let duration_secs = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|value| u64::try_from(&value).ok())
                .map(|ticks| ticks as f64 / TICKS_PER_SEC)
                .filter(|secs| *secs > 0.0);
            Ok(Self { reader, format, duration_secs, _com: com })
        }
    }

    pub fn duration_secs(&self) -> Option<f64> {
        self.duration_secs
    }

    /// 读下一块交给 `sink`；文件读完时返回 `false`。
    pub fn read(&mut self, mut sink: impl FnMut(PcmBlock<'_>)) -> windows::core::Result<bool> {
        unsafe {
            let (mut flags, mut ticks) = (0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            self.reader.ReadSample(
                AUDIO_STREAM,
                0,
                None,
                Some(&mut flags),
                Some(&mut ticks),
                Some(&mut sample),
            )?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }
            // 采样率、声道数可能中途改变（如 HE-AAC 解出第一帧之后），新格式从这一块开始生效
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.format = current_format(&self.reader)?;
            }
            if let Some(sample) = sample {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut data, None, Some(&mut len))?;
                if !data.is_null() && len > 0 {
                    sink(PcmBlock {
                        format: self.format,
                        start_secs: ticks as f64 / TICKS_PER_SEC,
                        bytes: std::slice::from_raw_parts(data, len as usize),
                    });
                }
                buffer.Unlock()?;
            }
            Ok(flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 == 0)
        }
    }
}

unsafe fn request_format(mf: &Mf, reader: &IMFSourceReader, subtype: &GUID) -> windows::core::Result<()> {
    unsafe {
        let mut raw = std::ptr::null_mut();
        (mf.create_media_type)(&mut raw).ok()?;
        let wanted = IMFMediaType::from_raw(raw);
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        reader.SetCurrentMediaType(AUDIO_STREAM, None, &wanted)
    }
}

#[allow(non_upper_case_globals)]
unsafe fn current_format(reader: &IMFSourceReader) -> windows::core::Result<PcmFormat> {
    unsafe {
        let kind = reader.GetCurrentMediaType(AUDIO_STREAM)?;
        let bits = kind.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?;
        let sample = match (kind.GetGUID(&MF_MT_SUBTYPE)?, bits) {
            (MFAudioFormat_Float, 32) => SampleFormat::F32,
            (MFAudioFormat_PCM, 16) => SampleFormat::I16,
            (MFAudioFormat_PCM, 24) => SampleFormat::I24,
            (MFAudioFormat_PCM, 32) => SampleFormat::I32,
            _ => return Err(windows::Win32::Foundation::E_NOTIMPL.into()),
        };
        Ok(PcmFormat {
            sample,
            channels: kind.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?.clamp(1, 64) as u16,
            rate: kind.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
        })
    }
}
