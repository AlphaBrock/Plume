//! 动图播放（GIF、动态 WebP、APNG）。
//!
//! 几百帧的 GIF 全部解成位图要上百 MB，所以这里从来只有一帧：一个后台线程按每帧自己的时长往前解，
//! 解好一帧就换掉屏幕上的那帧像素（[`LiveImage`]，改写同一块纹理后把现成的画面再呈现一次，界面不重排也不重画）。
//! 源文件分块读，不整份留在内存里，也不一直占着文件句柄。
//!
//! 看不见就停：画面里没有这张图（滚出视口、切到别的标签页、主页或源码模式）、窗口最小化、在别的虚拟桌面、
//! 或者被别的窗口完全盖住时不解码；停久了连解码画布也放掉，回来时从头快进到停下的那一帧接着播。

use std::io::{self, BufRead, Cursor, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::RenderImage;
use gpui_platform_windows::{LiveImage, WindowSight, window_sight};
use image::codecs::gif::GifDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, Delay, Frames, ImageDecoder, Rgba, RgbaImage};

use super::CachedImage;

/// 画布（原图尺寸）最多这么多像素，再大就只显示第一帧：解码画布要占 16 MB，每帧也解不快。
pub(super) const MAX_CANVAS_PIXELS: u64 = 4 * 1024 * 1024;
/// 只能整份留在内存里的动图（`data:` 内嵌）最多这么大。
const MAX_BYTES_IN_MEMORY: usize = 8 * 1024 * 1024;
/// 停播这么久之后放掉解码画布。
const RELEASE_AFTER: Duration = Duration::from_secs(5);
/// 被盖住的窗口露出来时系统不会通知，隔这么久看一次。
const COVERED_CHECK: Duration = Duration::from_millis(500);
/// 窗口看不看得见，这么久之内不重复问系统。
const SIGHT_REUSE: Duration = Duration::from_millis(200);
/// 快进时一口气最多解这么久，免得别的动图跟着停。
const CATCH_UP_SLICE: Duration = Duration::from_millis(20);
/// 分块读文件的块大小。
const CHUNK: usize = 64 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- 源文件 ----

/// 从哪里读动图。
#[derive(Clone)]
pub(super) enum AnimSource {
    File(PathBuf),
    Bytes(Arc<[u8]>),
}

impl AnimSource {
    fn open(&self) -> io::Result<SourceReader> {
        match self {
            Self::File(path) => ChunkedFile::open(path).map(SourceReader::File),
            Self::Bytes(bytes) => Ok(SourceReader::Bytes(Cursor::new(bytes.clone()))),
        }
    }

    fn bytes_in_memory(&self) -> usize {
        match self {
            Self::File(_) => CHUNK,
            Self::Bytes(bytes) => bytes.len(),
        }
    }
}

/// 每次读一块，读完就关：不把整份文件留在内存里，也不占着句柄（占着的话用户改不了它所在文件夹的名字）。
/// 中途文件变了就报错，由播放的一方从头再来。
struct ChunkedFile {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    /// `buf` 第一个字节在文件里的位置
    base: u64,
    buf: Vec<u8>,
    at: usize,
}

impl ChunkedFile {
    fn open(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self { path: path.to_path_buf(), len: meta.len(), modified: meta.modified().ok(), base: 0, buf: Vec::new(), at: 0 })
    }

    fn position(&self) -> u64 {
        self.base + self.at as u64
    }
}

impl BufRead for ChunkedFile {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.at >= self.buf.len() && self.position() < self.len {
            let start = self.position();
            let mut file = std::fs::File::open(&self.path)?;
            let meta = file.metadata()?;
            if meta.len() != self.len || meta.modified().ok() != self.modified {
                return Err(io::Error::other("file changed while playing"));
            }
            file.seek(SeekFrom::Start(start))?;
            self.buf.clear();
            file.take(CHUNK as u64).read_to_end(&mut self.buf)?;
            (self.base, self.at) = (start, 0);
        }
        Ok(&self.buf[self.at.min(self.buf.len())..])
    }

    fn consume(&mut self, amount: usize) {
        self.at = (self.at + amount).min(self.buf.len());
    }
}

impl Read for ChunkedFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

impl Seek for ChunkedFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position().checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        match target.checked_sub(self.base) {
            Some(at) if at <= self.buf.len() as u64 => self.at = at as usize,
            _ => {
                self.buf.clear();
                (self.base, self.at) = (target, 0);
            }
        }
        Ok(target)
    }
}

enum SourceReader {
    File(ChunkedFile),
    Bytes(Cursor<Arc<[u8]>>),
}

impl Read for SourceReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.read(out),
            Self::Bytes(bytes) => bytes.read(out),
        }
    }
}

impl BufRead for SourceReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        match self {
            Self::File(file) => file.fill_buf(),
            Self::Bytes(bytes) => bytes.fill_buf(),
        }
    }

    fn consume(&mut self, amount: usize) {
        match self {
            Self::File(file) => file.consume(amount),
            Self::Bytes(bytes) => bytes.consume(amount),
        }
    }
}

impl Seek for SourceReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(file) => file.seek(to),
            Self::Bytes(bytes) => bytes.seek(to),
        }
    }
}

// ---- 文件头 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Gif,
    WebP,
    Png,
}

/// 只读文件头得到的信息。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spec {
    format: Format,
    width: u32,
    height: u32,
    /// 一共播几遍，0 表示一直循环
    plays: u32,
}

/// 是不是动图。静态图、认不出的格式和读不动的文件都返回 `None`。
fn probe(reader: &mut (impl BufRead + Seek)) -> Option<Spec> {
    let mut magic = [0u8; 12];
    reader.read_exact(&mut magic).ok()?;
    if magic.starts_with(b"GIF8") {
        reader.seek(SeekFrom::Start(6)).ok()?;
        probe_gif(reader)
    } else if magic.starts_with(b"\x89PNG\r\n\x1a\n") {
        reader.seek(SeekFrom::Start(8)).ok()?;
        probe_png(reader)
    } else if magic.starts_with(b"RIFF") && &magic[8..12] == b"WEBP" {
        probe_webp(reader)
    } else {
        None
    }
}

pub(super) fn is_animated(bytes: &[u8]) -> bool {
    probe(&mut Cursor::new(bytes)).is_some()
}

fn take<const N: usize>(reader: &mut impl Read) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    reader.read_exact(&mut out).ok()?;
    Some(out)
}

fn skip(reader: &mut impl Seek, bytes: u64) -> Option<()> {
    reader.seek(SeekFrom::Current(i64::try_from(bytes).ok()?)).ok().map(|_| ())
}

/// 跳过一串 GIF 子块，返回第一块开头的几个字节。
fn skip_gif_blocks(reader: &mut (impl BufRead + Seek)) -> Option<[u8; 3]> {
    let mut first = None;
    loop {
        let len = u64::from(take::<1>(reader)?[0]);
        if len == 0 {
            return Some(first.unwrap_or_default());
        }
        if first.is_none() && len >= 3 {
            first = Some(take::<3>(reader)?);
            skip(reader, len - 3)?;
        } else {
            first.get_or_insert_default();
            skip(reader, len)?;
        }
    }
}

/// 往后找到第二帧为止。循环次数写在应用扩展块里，通常在第一帧之前。
fn probe_gif(reader: &mut (impl BufRead + Seek)) -> Option<Spec> {
    let color_table = |flags: u8| if flags & 0x80 != 0 { 3u64 << ((flags & 7) + 1) } else { 0 };
    let [w0, w1, h0, h1, flags, _, _] = take::<7>(reader)?;
    skip(reader, color_table(flags))?;
    // 没写循环次数的只播一遍；写了 N 是「再来 N 遍」，0 是一直循环。各浏览器都是这样
    let mut plays = 1;
    let mut frames = 0;
    while frames < 2 {
        match take::<1>(reader)?[0] {
            0x21 => {
                if take::<1>(reader)?[0] == 0xff {
                    let len = take::<1>(reader)?[0];
                    let mut app = vec![0u8; usize::from(len)];
                    reader.read_exact(&mut app).ok()?;
                    let [id, lo, hi] = skip_gif_blocks(reader)?;
                    if matches!(app.as_slice(), b"NETSCAPE2.0" | b"ANIMEXTS1.0") && id & 7 == 1 {
                        plays = match u16::from_le_bytes([lo, hi]) {
                            0 => 0,
                            again => u32::from(again) + 1,
                        };
                    }
                } else {
                    skip_gif_blocks(reader)?;
                }
            }
            0x2c => {
                let descriptor = take::<9>(reader)?;
                frames += 1;
                skip(reader, color_table(descriptor[8]) + 1)?;
                if frames < 2 {
                    skip_gif_blocks(reader)?;
                }
            }
            _ => return None,
        }
    }
    Some(Spec {
        format: Format::Gif,
        width: u32::from(u16::from_le_bytes([w0, w1])),
        height: u32::from(u16::from_le_bytes([h0, h1])),
        plays,
    })
}

/// `acTL` 必须在 `IDAT` 之前，普通截图读几个块就知道不是动图。
fn probe_png(reader: &mut (impl BufRead + Seek)) -> Option<Spec> {
    let (mut width, mut height) = (0, 0);
    loop {
        let len = u32::from_be_bytes(take::<4>(reader)?);
        match &take::<4>(reader)? {
            b"IHDR" => {
                width = u32::from_be_bytes(take::<4>(reader)?);
                height = u32::from_be_bytes(take::<4>(reader)?);
                skip(reader, u64::from(len.checked_sub(8)?) + 4)?;
            }
            b"acTL" => {
                let frames = u32::from_be_bytes(take::<4>(reader)?);
                let plays = u32::from_be_bytes(take::<4>(reader)?);
                return (frames > 1).then_some(Spec { format: Format::Png, width, height, plays });
            }
            b"IDAT" | b"IEND" => return None,
            _ => skip(reader, u64::from(len) + 4)?,
        }
    }
}

fn probe_webp(reader: &mut (impl BufRead + Seek)) -> Option<Spec> {
    let le24 = |b: [u8; 3]| u32::from_le_bytes([b[0], b[1], b[2], 0]);
    let mut size = None;
    let mut plays = 1;
    let mut frames = 0;
    loop {
        let name = take::<4>(reader)?;
        let len = u32::from_le_bytes(take::<4>(reader)?);
        let mut left = u64::from(len) + u64::from(len & 1);
        match &name {
            b"VP8X" => {
                let [flags, _, _, _] = take::<4>(reader)?;
                if flags & 0b10 == 0 {
                    return None;
                }
                size = Some((le24(take(reader)?) + 1, le24(take(reader)?) + 1));
                left = left.checked_sub(10)?;
            }
            b"ANIM" => {
                let [_, _, _, _, lo, hi] = take::<6>(reader)?;
                plays = u32::from(u16::from_le_bytes([lo, hi]));
                left = left.checked_sub(6)?;
            }
            b"ANMF" => {
                frames += 1;
                if frames == 2 {
                    let (width, height) = size?;
                    return Some(Spec { format: Format::WebP, width, height, plays });
                }
            }
            // 第一块不是 VP8X 的是普通静态图
            _ if size.is_none() => return None,
            _ => {}
        }
        skip(reader, left)?;
    }
}

/// 从头打开解码器。各格式的合成（透明、disposal、混合方式）都由 `image` 做好，每帧给出整张画面。
fn open_frames(source: &AnimSource, format: Format) -> Result<Frames<'static>, String> {
    let reader = source.open().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_CANVAS_PIXELS * 4 * 6);
    let text = |e: image::ImageError| e.to_string();
    Ok(match format {
        Format::Gif => {
            let mut decoder = GifDecoder::new(reader).map_err(text)?;
            decoder.set_limits(limits).map_err(text)?;
            decoder.into_frames()
        }
        Format::Png => PngDecoder::with_limits(reader, limits).and_then(PngDecoder::apng).map_err(text)?.into_frames(),
        Format::WebP => {
            let mut decoder = WebPDecoder::new(reader).map_err(text)?;
            // 不设背景色的话，要清掉的帧不会被清掉。浏览器也不理会文件里写的背景色
            decoder.set_background_color(Rgba([0, 0, 0, 0])).map_err(text)?;
            decoder.into_frames()
        }
    })
}

/// 这一帧显示多久。写成 0 或 10 毫秒以内的按 100 毫秒算，各浏览器都是这样。
fn frame_delay(delay: Delay) -> Duration {
    let (numer, denom) = delay.numer_denom_ms();
    let ms = numer / denom.max(1);
    Duration::from_millis(if ms <= 10 { 100 } else { u64::from(ms) })
}

/// 缩到显示尺寸（和第一帧用同一种缩法），换成 GPUI 的 BGRA。
fn to_display(frame: RgbaImage, (width, height): (u32, u32)) -> Option<Vec<u8>> {
    let mut pixels = if frame.dimensions() == (width, height) {
        frame.into_raw()
    } else {
        let (sw, sh) = frame.dimensions();
        super::resample::downscale(frame.as_raw(), 4, sw, sh, width, height)?
    };
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(pixels)
}

// ---- 动图 ----

/// 用户对这张图的选择，没选过时跟随「动画」设置。
const FOLLOW_SETTING: u8 = 0;
const PLAY: u8 = 1;
const PAUSE: u8 = 2;

static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);

/// 界面每次绘制时调用：减少动画时，没有手动点过播放的动图都停住。
pub fn set_reduce_motion(reduce: bool) {
    if REDUCE_MOTION.swap(reduce, Ordering::Relaxed) != reduce {
        HUB.wake();
    }
}

/// 挂在 [`CachedImage`] 上的动图。图片从缓存里淘汰时一起释放。
pub struct Animation {
    live: Arc<LiveImage>,
    spec: Spec,
    /// 播放用的像素尺寸，和 `RenderImage` 一致
    out: (u32, u32),
    /// 按顺序试，第一个打不开就换下一个（上传后本地副本可能会删掉）
    sources: Mutex<Vec<AnimSource>>,
    choice: AtomicU8,
    /// 屏幕上是第几帧
    position: AtomicUsize,
    /// 屏幕上的像素还不是 `position` 那一帧，解到它时要补上
    stale: AtomicBool,
    /// 播完几遍
    played: AtomicU32,
    /// 有限循环的播完了
    ended: AtomicBool,
    /// 后面的帧解不出来，停在现在这一帧
    broken: AtomicBool,
}

impl Animation {
    /// 是动图就开始播；不是，或者太大只能显示第一帧时返回 `None`。
    pub(super) fn attach(image: &RenderImage, out: (u32, u32), source: AnimSource) -> Option<Arc<Self>> {
        if matches!(&source, AnimSource::Bytes(bytes) if bytes.len() > MAX_BYTES_IN_MEMORY) {
            return None;
        }
        let spec = probe(&mut source.open().ok()?)?;
        if u64::from(spec.width) * u64::from(spec.height) > MAX_CANVAS_PIXELS || out.0 > spec.width || out.1 > spec.height {
            return None;
        }
        let animation = Arc::new(Self {
            live: LiveImage::new(image.id, || HUB.wake()),
            spec,
            out,
            sources: Mutex::new(vec![source]),
            choice: AtomicU8::new(FOLLOW_SETTING),
            position: AtomicUsize::new(0),
            // APNG 的静态图不一定是动画的第一帧，动态 WebP 的带着文件里写的背景色
            stale: AtomicBool::new(spec.format != Format::Gif),
            played: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            broken: AtomicBool::new(false),
        });
        HUB.add(&animation);
        Some(animation)
    }

    /// 播放时除了 `RenderImage` 之外要占的内存：解码画布、屏幕上那一帧、读文件的缓冲。
    /// 停着的时候画布会放掉，这里仍按播放时算，缓存的账不用跟着变。
    pub(super) fn byte_size(&self) -> usize {
        let canvas = self.spec.width as usize * self.spec.height as usize * 4;
        // APNG 要另留一张画布，用来恢复上一帧
        let canvases = if self.spec.format == Format::Png { 2 } else { 1 };
        let source: usize = lock(&self.sources).first().map_or(0, AnimSource::bytes_in_memory);
        canvas * canvases + self.out.0 as usize * self.out.1 as usize * 4 + source
    }

    /// 播放按钮该是什么样：正在播（或一看得见就会播）是 `Some(true)`，停着是 `Some(false)`，放不了的没有按钮。
    pub fn playing(&self) -> Option<bool> {
        (!self.broken.load(Ordering::Relaxed)).then(|| self.is_playing())
    }

    fn is_playing(&self) -> bool {
        let wanted = match self.choice.load(Ordering::Relaxed) {
            PLAY => true,
            PAUSE => false,
            _ => !REDUCE_MOTION.load(Ordering::Relaxed),
        };
        wanted && !self.ended.load(Ordering::Relaxed) && !self.broken.load(Ordering::Relaxed)
    }

    /// 要不要解码：在播，或者停着但屏幕上那帧是缩放来顶替的，要补一张清楚的。
    fn wants_frames(&self) -> bool {
        self.is_playing() || (self.stale.load(Ordering::Relaxed) && !self.broken.load(Ordering::Relaxed))
    }

    /// 播放和暂停互换。播完了的从头再播。
    pub fn toggle(&self) {
        let play = !self.is_playing();
        if play && self.ended.swap(false, Ordering::Relaxed) {
            self.position.store(0, Ordering::Relaxed);
            self.stale.store(true, Ordering::Relaxed);
        }
        self.choice.store(if play { PLAY } else { PAUSE }, Ordering::Relaxed);
        HUB.wake();
    }

    /// 同一张图按别的宽度重新解码了：从原来那帧接着播，保留用户的选择。
    /// 先把原来那帧缩放过来顶着，免得快进时闪回第一帧。
    fn continue_from(&self, old: &Self) {
        self.choice.store(old.choice.load(Ordering::Relaxed), Ordering::Relaxed);
        if old.spec != self.spec {
            return;
        }
        let shown = old.live.frame().and_then(|pixels| RgbaImage::from_raw(old.out.0, old.out.1, pixels));
        if let Some(shown) = shown {
            let shown = if old.out == self.out {
                shown
            } else {
                image::imageops::resize(&shown, self.out.0, self.out.1, image::imageops::FilterType::Triangle)
            };
            self.live.publish(shown.into_raw());
            self.stale.store(true, Ordering::Relaxed);
        }
        self.position.store(old.position.load(Ordering::Relaxed), Ordering::Relaxed);
        self.played.store(old.played.load(Ordering::Relaxed), Ordering::Relaxed);
        self.ended.store(old.ended.load(Ordering::Relaxed), Ordering::Relaxed);
        HUB.wake();
    }

    /// 多一个能读到同样内容的地方。
    pub(super) fn add_source(&self, source: AnimSource) {
        lock(&self.sources).push(source);
    }

    fn open(&self) -> Option<Frames<'static>> {
        let sources = lock(&self.sources).clone();
        sources.iter().find_map(|source| open_frames(source, self.spec.format).ok())
    }
}

impl Drop for Animation {
    fn drop(&mut self) {
        // 让播放线程马上放掉解码画布
        HUB.wake();
    }
}

impl CachedImage {
    /// 换掉同一张图原来的画面之前调用，动图从原来那帧接着播。要缩放像素，不在界面线程调用。
    pub(super) fn continue_from(&self, old: &CachedImage) {
        if let (Some(animation), Some(old)) = (&self.animation, &old.animation) {
            animation.continue_from(old);
        }
    }

    /// 是动图就接上播放。读文件头，只在后台线程或本来就在读这个文件的地方调用。
    pub(super) fn animated_from(mut self, source: AnimSource) -> Self {
        if !self.has_embedded_scene {
            self.animation = Animation::attach(&self.render_image, (self.width, self.height), source);
        }
        self
    }
}

// ---- 播放线程 ----

static HUB: Hub = Hub { state: Mutex::new(HubState { added: Vec::new(), woken: false, running: false }), wake: Condvar::new() };

struct Hub {
    state: Mutex<HubState>,
    wake: Condvar,
}

struct HubState {
    added: Vec<Weak<Animation>>,
    woken: bool,
    running: bool,
}

impl Hub {
    fn wake(&self) {
        lock(&self.state).woken = true;
        self.wake.notify_one();
    }

    fn add(&self, animation: &Arc<Animation>) {
        let mut state = lock(&self.state);
        state.added.push(Arc::downgrade(animation));
        state.woken = true;
        if !state.running {
            state.running = std::thread::Builder::new().name("plume-anim".into()).spawn(play_all).is_ok();
        }
        drop(state);
        self.wake.notify_one();
    }
}

/// 一直转到没有动图为止。没有要播的就睡着，不占 CPU。
fn play_all() {
    let mut players: Vec<Player> = Vec::new();
    let mut sights = Sights::default();
    loop {
        {
            let mut state = lock(&HUB.state);
            state.woken = false;
            players.extend(state.added.drain(..).map(Player::new));
            players.retain(|player| player.animation.strong_count() > 0);
            if players.is_empty() {
                state.running = false;
                return;
            }
        }
        // 同时播的总量有上限（至少播一张），超出的停在当前帧，等别的滚走了再播
        let mut room = super::active_memory_budget().1 * 2;
        let next = players
            .iter_mut()
            .filter_map(|player| {
                let animation = player.animation.upgrade()?;
                catch_unwind(AssertUnwindSafe(|| player.tick(&animation, &mut sights, &mut room))).unwrap_or_else(|_| {
                    animation.broken.store(true, Ordering::Relaxed);
                    player.frames = None;
                    None
                })
            })
            .min();
        wait_until(next);
    }
}

/// 睡到 `at` 或被叫醒。条件变量只准到一个系统时钟周期（约 16 毫秒），最后一小段改用高精度的 `sleep`。
fn wait_until(at: Option<Instant>) {
    const COARSE: Duration = Duration::from_millis(20);
    let mut state = lock(&HUB.state);
    loop {
        if state.woken {
            return;
        }
        let Some(at) = at else {
            state = HUB.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let left = at.saturating_duration_since(Instant::now());
        if left <= COARSE {
            drop(state);
            std::thread::sleep(left);
            return;
        }
        state = HUB.wake.wait_timeout(state, left - COARSE).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// 各窗口看不看得见，短时间内不重复问。
#[derive(Default)]
struct Sights(Vec<(isize, Instant, WindowSight)>);

impl Sights {
    /// 不用之前的答案。
    fn fresh(&mut self, windows: &[isize], now: Instant) -> Option<WindowSight> {
        self.0.retain(|(window, ..)| !windows.contains(window));
        self.of(windows, now)
    }

    fn of(&mut self, windows: &[isize], now: Instant) -> Option<WindowSight> {
        self.0.retain(|(_, at, _)| now.saturating_duration_since(*at) < SIGHT_REUSE);
        let mut best = None;
        for &window in windows {
            let sight = match self.0.iter().find(|(known, ..)| *known == window) {
                Some((_, _, sight)) => *sight,
                None => {
                    let sight = window_sight(window);
                    self.0.push((window, now, sight));
                    sight
                }
            };
            best = match (best, sight) {
                (_, WindowSight::OnScreen) => return Some(WindowSight::OnScreen),
                (Some(WindowSight::Covered), _) => best,
                _ => Some(sight),
            };
        }
        best
    }
}

struct Player {
    animation: Weak<Animation>,
    /// 解码器：停久了会放掉
    frames: Option<Frames<'static>>,
    /// 解码器已经吐出几帧
    decoded: usize,
    /// 屏幕上这一帧显示多久
    delay: Duration,
    due: Option<Instant>,
    idle_since: Option<Instant>,
    /// 一遍里连两帧都解不出来，已经重新打开过一次
    retried: bool,
}

impl Player {
    fn new(animation: Weak<Animation>) -> Self {
        Self { animation, frames: None, decoded: 0, delay: Duration::ZERO, due: None, idle_since: None, retried: false }
    }

    /// 到点了就换下一帧，返回下次要醒的时间；`None` 表示等人叫。
    fn tick(&mut self, animation: &Animation, sights: &mut Sights, room: &mut usize) -> Option<Instant> {
        let now = Instant::now();
        if !animation.wants_frames() {
            return self.idle(now);
        }
        let windows = animation.live.windows();
        let mut sight = sights.of(&windows, now);
        if sight == Some(WindowSight::Hidden) {
            // 恢复时窗口会重画，到时再叫醒。先登记再看一眼，免得正好在两步之间恢复了
            animation.live.wake_on_next_draw();
            sight = sights.fresh(&windows, now);
        }
        match sight {
            None | Some(WindowSight::Hidden) => return self.idle(now),
            Some(WindowSight::Covered) => {
                let check = now + COVERED_CHECK;
                return Some(self.idle(now).map_or(check, |at| at.min(check)));
            }
            Some(WindowSight::OnScreen) => {}
        }
        let budget = super::active_memory_budget().1 * 2;
        let need = animation.byte_size();
        if need > *room && *room < budget {
            let retry = now + COVERED_CHECK;
            return Some(self.idle(now).map_or(retry, |at| at.min(retry)));
        }
        *room = room.saturating_sub(need);
        self.idle_since = None;
        let started = Instant::now();
        let next = self.play(animation, now)?;
        // 解一帧花了多久就至少歇多久，再慢的图也不会占满一个核心
        let rest = started + started.elapsed() * 2;
        if self.due.is_some_and(|due| due < rest) {
            self.due = Some(rest);
            return self.due;
        }
        Some(next)
    }

    fn idle(&mut self, now: Instant) -> Option<Instant> {
        self.due = None;
        let since = *self.idle_since.get_or_insert(now);
        self.frames.as_ref()?;
        let release = since + RELEASE_AFTER;
        if now >= release {
            self.frames = None;
            return None;
        }
        Some(release)
    }

    /// `now` 之外不看钟，只量解码用了多久。
    fn play(&mut self, animation: &Animation, now: Instant) -> Option<Instant> {
        let started = Instant::now();
        let position = animation.position.load(Ordering::Relaxed);
        if self.frames.is_none() || self.decoded > position + 1 {
            self.frames = animation.open();
            self.decoded = 0;
            self.due = None;
            if self.frames.is_none() {
                animation.broken.store(true, Ordering::Relaxed);
                return None;
            }
        }
        // 刚打开：快进到停下的那一帧
        while self.decoded <= position {
            let Some((frame, delay)) = self.decode() else {
                return self.end_of_pass(animation, now);
            };
            self.delay = delay;
            if self.decoded == position + 1
                && animation.stale.swap(false, Ordering::Relaxed)
                && !self.show(animation, frame)
            {
                return None;
            }
            if self.decoded <= position && started.elapsed() > CATCH_UP_SLICE {
                return Some(now);
            }
        }
        let due = *self.due.get_or_insert(now + self.delay);
        if now < due {
            return Some(due);
        }
        let Some((frame, delay)) = self.decode() else {
            return self.end_of_pass(animation, now);
        };
        if !self.show(animation, frame) {
            return None;
        }
        animation.position.store(self.decoded - 1, Ordering::Relaxed);
        self.delay = delay;
        // 按理想的时间线排下一帧，小误差不累积；落后太多就从现在重新算，不追帧
        self.due = Some((due + delay).max(now));
        self.due
    }

    fn decode(&mut self) -> Option<(RgbaImage, Duration)> {
        // 坏掉的后半截当作到此为止，和浏览器一样播已经有的
        let frame = self.frames.as_mut()?.next()?.ok()?;
        self.decoded += 1;
        let delay = frame_delay(frame.delay());
        Some((frame.into_buffer(), delay))
    }

    fn show(&self, animation: &Animation, frame: RgbaImage) -> bool {
        // 文件中途换成了别的图
        let same_size = frame.dimensions() == (animation.spec.width, animation.spec.height);
        match same_size.then(|| to_display(frame, animation.out)).flatten() {
            Some(pixels) => {
                animation.live.publish(pixels);
                true
            }
            None => {
                animation.broken.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    /// 播完一遍：还有就从头再来，没有就停在最后一帧。
    fn end_of_pass(&mut self, animation: &Animation, now: Instant) -> Option<Instant> {
        self.frames = None;
        if self.decoded < 2 {
            // 可能是文件刚被改过或移走了，重新打开试一次
            if std::mem::replace(&mut self.retried, true) {
                animation.broken.store(true, Ordering::Relaxed);
                return None;
            }
            return Some(now);
        }
        self.retried = false;
        let played = animation.played.load(Ordering::Relaxed).saturating_add(1);
        animation.played.store(played, Ordering::Relaxed);
        if animation.spec.plays != 0 && played >= animation.spec.plays {
            animation.played.store(0, Ordering::Relaxed);
            animation.ended.store(true, Ordering::Relaxed);
            // 工具条上的按钮要从暂停换成播放
            super::notify_ui_refresh();
            return None;
        }
        self.frames = animation.open();
        self.decoded = 0;
        self.due = None;
        let Some((frame, delay)) = self.decode() else {
            animation.broken.store(true, Ordering::Relaxed);
            return None;
        };
        if !self.show(animation, frame) {
            return None;
        }
        animation.position.store(0, Ordering::Relaxed);
        self.delay = delay;
        self.due = Some(now + delay);
        self.due
    }
}

#[cfg(test)]
mod tests {
    use super::super::decode::{decode_image_bytes_max, encode_base64, encode_rgba_to_png};
    use super::*;

    const RED: usize = 1;
    const BLUE: usize = 2;
    const CLEAR: usize = 0;
    /// 0 号当透明色用
    const COLORS: [[u8; 3]; 4] = [[0, 0, 0], [255, 0, 0], [0, 0, 255], [0, 255, 0]];

    #[derive(Clone)]
    struct GifFrame {
        /// 单位是 10 毫秒
        delay: u16,
        disposal: u8,
        area: (u16, u16, u16, u16),
        pixels: Vec<u8>,
    }

    fn solid(delay: u16, disposal: u8, area: (u16, u16, u16, u16), color: usize) -> GifFrame {
        GifFrame { delay, disposal, area, pixels: vec![color as u8; usize::from(area.2) * usize::from(area.3)] }
    }

    /// 不压缩的 GIF：码长固定 8 位，定期清字典，每个像素正好一个字节。`repeat` 是文件里写的数，`None` 是没写。
    fn gif(size: (u16, u16), repeat: Option<u16>, frames: &[GifFrame]) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend(size.0.to_le_bytes());
        out.extend(size.1.to_le_bytes());
        out.extend([0x81, 0, 0]);
        out.extend(COLORS.as_flattened());
        if let Some(repeat) = repeat {
            out.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01");
            out.extend(repeat.to_le_bytes());
            out.push(0);
        }
        for frame in frames {
            let [lo, hi] = frame.delay.to_le_bytes();
            out.extend([0x21, 0xf9, 4, (frame.disposal << 2) | 1, lo, hi, CLEAR as u8, 0, 0x2c]);
            for value in [frame.area.0, frame.area.1, frame.area.2, frame.area.3] {
                out.extend(value.to_le_bytes());
            }
            out.extend([0, 7]);
            for chunk in frame.pixels.chunks(100) {
                out.push(chunk.len() as u8 + 1);
                out.push(0x80);
                out.extend(chunk);
            }
            out.extend([1, 0x81, 0]);
        }
        out.push(0x3b);
        out
    }

    fn cached(bytes: &[u8], max_width: u32) -> CachedImage {
        decode_image_bytes_max(bytes, None, max_width).unwrap()
    }

    fn animate(bytes: &[u8]) -> Arc<Animation> {
        let img = cached(bytes, 1600).animated_from(AnimSource::Bytes(bytes.into()));
        img.animation.expect("应当能播放")
    }

    /// 屏幕上的画面，按 RGBA 给出；还没换过画面时没有
    fn screen(animation: &Animation) -> Option<Vec<[u8; 4]>> {
        let pixels = animation.live.frame()?;
        Some(pixels.as_chunks::<4>().0.iter().map(|&[b, g, r, a]| [r, g, b, a]).collect())
    }

    fn rgba(color: usize) -> [u8; 4] {
        let [r, g, b] = COLORS[color];
        if color == CLEAR { [0; 4] } else { [r, g, b, 255] }
    }

    /// 假装时间正好走到每次该醒的时候，返回 `(第几毫秒, 第几帧)`
    fn timeline(animation: &Arc<Animation>, steps: usize) -> Vec<(u128, usize)> {
        let mut player = Player::new(Arc::downgrade(animation));
        let start = Instant::now();
        let mut now = start;
        let mut out = Vec::new();
        for _ in 0..steps {
            let Some(next) = player.play(animation, now) else { break };
            out.push(((now - start).as_millis(), animation.position.load(Ordering::Relaxed)));
            now = next;
        }
        out
    }

    #[test]
    fn frames_change_at_their_own_pace_and_very_short_ones_take_100ms() {
        let area = (0, 0, 4, 4);
        let frames = [(50, RED), (0, BLUE), (1, RED), (2, BLUE)].map(|(delay, color)| solid(delay, 1, area, color));
        let animation = animate(&gif((4, 4), Some(0), &frames));
        assert_eq!(timeline(&animation, 6), [(0, 0), (500, 1), (600, 2), (700, 3), (720, 0), (1220, 1)]);
    }

    #[test]
    fn plays_as_many_times_as_the_file_says_then_stops_on_the_last_frame() {
        let area = (0, 0, 2, 2);
        let frames = [solid(5, 1, area, RED), solid(5, 1, area, BLUE)];
        // 没写次数的播一遍，写 1 的再来一遍，写 0 的一直播
        for (repeat, passes) in [(None, 1), (Some(1), 2), (Some(3), 4)] {
            let animation = animate(&gif((2, 2), repeat, &frames));
            let seen = timeline(&animation, 100);
            assert_eq!(seen.len(), passes * 2, "{repeat:?}");
            assert_eq!(animation.playing(), Some(false));
            assert_eq!(screen(&animation).unwrap(), [rgba(BLUE); 4]);
            // 再点播放从头来
            animation.toggle();
            assert_eq!(animation.playing(), Some(true));
            let mut player = Player::new(Arc::downgrade(&animation));
            player.play(&animation, Instant::now());
            assert_eq!(screen(&animation).unwrap(), [rgba(RED); 4]);
        }
        let animation = animate(&gif((2, 2), Some(0), &frames));
        assert_eq!(timeline(&animation, 100).len(), 100);
    }

    /// 各种处置方式加上透明，逐帧和手算的画面比
    #[test]
    fn every_disposal_method_composes_the_right_picture() {
        let full = (0, 0, 2, 1);
        let right = (1, 0, 1, 1);
        // 第二帧画在右半边，第三帧只画左半边：右半边剩什么取决于第二帧的处置方式
        for (disposal, left_over) in [(0, BLUE), (1, BLUE), (2, CLEAR), (3, RED)] {
            let frames = [
                solid(5, 1, full, RED),
                solid(5, disposal, right, BLUE),
                GifFrame { delay: 5, disposal: 1, area: full, pixels: vec![3, CLEAR as u8] },
            ];
            let animation = animate(&gif((2, 1), Some(0), &frames));
            let mut player = Player::new(Arc::downgrade(&animation));
            let mut now = player.play(&animation, Instant::now()).unwrap();
            now = player.play(&animation, now).unwrap();
            assert_eq!(screen(&animation).unwrap(), [rgba(RED), rgba(BLUE)]);
            now = player.play(&animation, now).unwrap();
            assert_eq!(screen(&animation).unwrap(), [rgba(3), rgba(left_over)], "disposal {disposal}");
            // 第二遍不能带着上一遍的画面
            player.play(&animation, now).unwrap();
            assert_eq!(screen(&animation).unwrap(), [rgba(RED); 2]);
        }
    }

    #[test]
    fn oversized_and_static_pictures_only_show_the_first_frame() {
        let dot = |color| solid(5, 1, (0, 0, 1, 1), color);
        let side = 2100;
        let huge = gif((side, side), Some(0), &[dot(RED), dot(BLUE)]);
        assert!(u64::from(side) * u64::from(side) > MAX_CANVAS_PIXELS);
        let img = cached(&huge, 100).animated_from(AnimSource::Bytes(huge.into()));
        assert!(img.animation.is_none());
        assert_eq!(img.byte_size(), 100 * 100 * 4);

        let single = gif((2, 2), Some(0), &[dot(RED)]);
        assert!(!is_animated(&single));
        assert!(!is_animated(&encode_rgba_to_png(&[9; 16], 2, 2).unwrap()));
        assert!(!is_animated(b"GIF89a"));
        assert!(!is_animated(b""));

        let big = vec![0u8; MAX_BYTES_IN_MEMORY + 1];
        let small = gif((2, 2), Some(0), &[dot(RED), dot(BLUE)]);
        assert!(cached(&small, 100).animated_from(AnimSource::Bytes(big.into())).animation.is_none());
    }

    /// 后半截坏了的文件播已有的几帧；只剩一帧能解的停在第一帧
    #[test]
    fn damaged_files_play_what_is_left() {
        let area = (0, 0, 2, 2);
        let whole = gif((2, 2), Some(0), &[RED, BLUE, 3].map(|color| solid(5, 1, area, color)));
        let animation = animate(&whole[..whole.len() - 6]);
        let seen: Vec<usize> = timeline(&animation, 6).into_iter().map(|(_, frame)| frame).collect();
        assert!(seen.starts_with(&[0, 1]) && seen.contains(&0) && animation.playing() == Some(true), "{seen:?}");

        let mut two = gif((2, 2), Some(0), &[solid(5, 1, area, RED), solid(5, 1, area, BLUE)]);
        two.truncate(two.len() - 9);
        let img = cached(&two, 100).animated_from(AnimSource::Bytes(two.into()));
        let animation = img.animation.unwrap();
        timeline(&animation, 6);
        assert_eq!(animation.playing(), None);
    }

    #[test]
    fn frames_shrink_like_the_first_one() {
        let area = (0, 0, 64, 32);
        let bytes = gif((64, 32), Some(0), &[solid(5, 1, area, RED), solid(5, 1, area, BLUE)]);
        let img = cached(&bytes, 16).animated_from(AnimSource::Bytes(bytes.clone().into()));
        assert_eq!((img.width, img.height), (16, 8));
        let animation = img.animation.clone().unwrap();
        timeline(&animation, 2);
        assert_eq!(screen(&animation).unwrap(), vec![rgba(BLUE); 16 * 8]);
        // 画布、屏幕上那一帧、源文件都算进去，几帧都一样多
        assert_eq!(img.byte_size(), 16 * 8 * 4 * 2 + 64 * 32 * 4 + bytes.len());
        // 缩放后换了一张，接着原来那帧播，不闪回第一帧
        let wider = cached(&bytes, 32).animated_from(AnimSource::Bytes(bytes.into()));
        wider.continue_from(&img);
        let animation = wider.animation.unwrap();
        assert_eq!(animation.position.load(Ordering::Relaxed), 1);
        assert_eq!(screen(&animation).unwrap(), vec![rgba(BLUE); 32 * 16]);
        assert_eq!(timeline(&animation, 2), [(0, 1), (50, 0)]);
    }

    #[test]
    fn the_cache_counts_animations_and_lets_go_of_them() {
        let area = (0, 0, 64, 64);
        let frames: Vec<_> = (0..40).map(|i| solid(5, 1, area, 1 + i % 3)).collect();
        let bytes = gif((64, 64), Some(0), &frames);
        let img = Arc::new(cached(&bytes, 1600).animated_from(AnimSource::Bytes(bytes.clone().into())));
        let size = img.byte_size();
        assert_eq!(size, 64 * 64 * 4 * 3 + bytes.len());
        let weak = Arc::downgrade(img.animation.as_ref().unwrap());

        let mut store = super::super::ImageStore::default();
        store.begin_render_frame();
        store.insert_with_budget("a.gif".into(), super::super::CacheEntry::Ready(img), false, 8, size);
        assert_eq!(store.total_bytes, size);
        // 播放不改变占用
        timeline(&weak.upgrade().unwrap(), 50);
        assert_eq!(store.entries["a.gif"].entry.byte_size(), size);
        store.begin_render_frame();
        store.begin_render_frame();
        let still = Arc::new(cached(&bytes, 1600));
        store.insert_with_budget("b.gif".into(), super::super::CacheEntry::Ready(still), false, 8, size);
        assert_eq!(store.total_bytes, 64 * 64 * 4);
        assert!(weak.upgrade().is_none(), "淘汰后不该还有人拿着");
    }

    #[test]
    fn files_are_read_in_pieces_and_can_be_renamed_while_playing() {
        let dir = std::env::temp_dir().join(format!("plume-anim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let area = (0, 0, 200, 200);
        let bytes = gif((200, 200), Some(0), &[1, 2, 3, 1].map(|color| solid(5, 1, area, color)));
        assert!(bytes.len() > CHUNK * 2);
        let path = dir.join("动图.gif");
        std::fs::write(&path, &bytes).unwrap();

        let mut reader = ChunkedFile::open(&path).unwrap();
        let mut copy = Vec::new();
        reader.read_to_end(&mut copy).unwrap();
        assert_eq!(copy, bytes);
        for at in [CHUNK + 5, 3, bytes.len() - 1] {
            reader.seek(SeekFrom::Start(at as u64)).unwrap();
            assert_eq!(take::<1>(&mut reader).unwrap()[0], bytes[at]);
        }
        assert!(reader.buf.capacity() <= CHUNK * 2);

        let animation = cached(&bytes, 1600).animated_from(AnimSource::File(path.clone())).animation.unwrap();
        let mut player = Player::new(Arc::downgrade(&animation));
        let now = player.play(&animation, Instant::now()).unwrap();
        let moved = dir.join("copy.gif");
        std::fs::rename(&path, &moved).unwrap();
        // 上传后本地副本没了，从新地址的缓存接着播
        animation.add_source(AnimSource::File(moved));
        let mut next = player.play(&animation, now);
        for _ in 0..8 {
            next = next.and_then(|now| player.play(&animation, now));
        }
        assert_eq!(animation.playing(), Some(true));
        drop(player);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_is_decoded_while_nobody_can_see_it() {
        let area = (0, 0, 2, 2);
        let animation = animate(&gif((2, 2), Some(0), &[solid(5, 1, area, RED), solid(5, 1, area, BLUE)]));
        let mut player = Player::new(Arc::downgrade(&animation));
        let mut room = usize::MAX;
        assert_eq!(player.tick(&animation, &mut Sights::default(), &mut room), None);
        assert!(player.frames.is_none() && screen(&animation).is_none());
        // 停久了放掉解码画布，回来接着原来那帧
        let mut player = Player::new(Arc::downgrade(&animation));
        let now = player.play(&animation, Instant::now()).unwrap();
        player.play(&animation, now).unwrap();
        assert!(player.frames.is_some());
        let release = player.idle(now).unwrap();
        assert_eq!(release, now + RELEASE_AFTER);
        assert_eq!(player.idle(release), None);
        assert!(player.frames.is_none());
        let mut next = player.play(&animation, release).unwrap();
        while next == release {
            next = player.play(&animation, release).unwrap();
        }
        assert_eq!(next, release + Duration::from_millis(50));
        assert_eq!(animation.position.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn pausing_wins_over_the_motion_setting() {
        let area = (0, 0, 2, 2);
        let animation = animate(&gif((2, 2), Some(0), &[solid(5, 1, area, RED), solid(5, 1, area, BLUE)]));
        assert_eq!(animation.playing(), Some(true));
        animation.toggle();
        assert_eq!(animation.playing(), Some(false));
        assert_eq!(Player::new(Arc::downgrade(&animation)).tick(&animation, &mut Sights::default(), &mut 0), None);
        // 停着的时候窗口变宽，只补清楚停下的那一帧，不往后播
        assert!(!animation.wants_frames());
        animation.position.store(1, Ordering::Relaxed);
        animation.stale.store(true, Ordering::Relaxed);
        assert!(animation.wants_frames());
        Player::new(Arc::downgrade(&animation)).play(&animation, Instant::now());
        assert_eq!(screen(&animation).unwrap(), [rgba(BLUE); 4]);
        assert_eq!(animation.position.load(Ordering::Relaxed), 1);
        assert!(!animation.wants_frames());
        animation.toggle();
        assert_eq!(animation.choice.load(Ordering::Relaxed), PLAY);
    }

    // ---- APNG 与动态 WebP：用静态编码器的结果拼出来 ----

    fn png_chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend(name);
        out.extend(data);
        let mut crc = !0u32;
        for &byte in &out[start..] {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        out.extend((!crc).to_be_bytes());
    }

    fn apng(plays: u32, colors: &[usize]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut seq = 0u32;
        for (i, &color) in colors.iter().enumerate() {
            let still = encode_rgba_to_png(&rgba(color).repeat(4), 2, 2).unwrap();
            let mut at = 8;
            let mut data = Vec::new();
            while at < still.len() {
                let len = u32::from_be_bytes(still[at..at + 4].try_into().unwrap()) as usize;
                let body = &still[at + 8..at + 8 + len];
                match &still[at + 4..at + 8] {
                    b"IHDR" if i == 0 => {
                        png_chunk(&mut out, b"IHDR", body);
                        let counts = [(colors.len() as u32).to_be_bytes(), plays.to_be_bytes()];
                        png_chunk(&mut out, b"acTL", counts.as_flattened());
                    }
                    b"IDAT" => data.extend(body),
                    _ => {}
                }
                at += len + 12;
            }
            let mut control = seq.to_be_bytes().to_vec();
            for value in [2u32, 2, 0, 0] {
                control.extend(value.to_be_bytes());
            }
            // 每帧 80/1000 秒，整张覆盖
            control.extend([0, 80, 3, 232, 0, 0]);
            png_chunk(&mut out, b"fcTL", &control);
            seq += 1;
            if i == 0 {
                png_chunk(&mut out, b"IDAT", &data);
            } else {
                png_chunk(&mut out, b"fdAT", &[&seq.to_be_bytes(), data.as_slice()].concat());
                seq += 1;
            }
        }
        png_chunk(&mut out, b"IEND", &[]);
        out
    }

    fn webp(plays: u16, colors: &[usize]) -> Vec<u8> {
        let mut body = b"WEBPVP8X\x0a\0\0\0\x12\0\0\0\x01\0\0\x01\0\0ANIM\x06\0\0\0\xff\xff\xff\xff".to_vec();
        body.extend(plays.to_le_bytes());
        for &color in colors {
            let mut still = Vec::new();
            image::codecs::webp::WebPEncoder::new_lossless(&mut still)
                .encode(&rgba(color).repeat(4), 2, 2, image::ExtendedColorType::Rgba8)
                .unwrap();
            let picture = &still[12..];
            body.extend(b"ANMF");
            body.extend((picture.len() as u32 + 16).to_le_bytes());
            // 位置 0,0，尺寸 2×2，80 毫秒，显示完清掉，不混合
            body.extend([0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 80, 0, 0, 0b11]);
            body.extend(picture);
        }
        let mut out = b"RIFF".to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    #[test]
    fn animated_png_and_webp_play_too() {
        let colors = [RED, CLEAR, BLUE];
        for (name, bytes) in [("apng", apng(2, &colors)), ("webp", webp(2, &colors))] {
            let spec = probe(&mut Cursor::new(&bytes)).expect(name);
            assert_eq!((spec.width, spec.height, spec.plays), (2, 2, 2), "{name}");
            let animation = animate(&bytes);
            let mut player = Player::new(Arc::downgrade(&animation));
            let mut now = Instant::now();
            for pass in 0..2 {
                for color in colors {
                    let next = player.play(&animation, now).unwrap();
                    assert_eq!(next - now, Duration::from_millis(80), "{name}");
                    let shown = screen(&animation).unwrap();
                    let same = |px: &[u8; 4]| if color == CLEAR { px[3] == 0 } else { *px == rgba(color) };
                    assert!(shown.iter().all(same), "{name} 第 {pass} 遍 {color}: {shown:?}");
                    now = next;
                }
            }
            assert_eq!(player.play(&animation, now), None);
            assert_eq!(animation.playing(), Some(false), "{name}");
        }
    }

    #[test]
    fn inline_data_images_play() {
        let area = (0, 0, 2, 2);
        let bytes = gif((2, 2), Some(0), &[solid(5, 1, area, RED), solid(5, 1, area, BLUE)]);
        let uri = format!("data:image/gif;base64,{}", encode_base64(&bytes));
        assert!(super::super::decode::decode_data_uri(&uri).unwrap().animation.is_some());
    }
}
