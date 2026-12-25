use etagere::AtlasAllocator;
use parking_lot::Mutex;
use windows::Win32::Graphics::{
    Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView, ID3D11Texture2D,
    },
    Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_SAMPLE_DESC,
    },
};

use gpui::{
    AtlasBackend, AtlasInvalidationFlag, AtlasKey, AtlasState, AtlasTextureId, AtlasTextureKind,
    AtlasTextureList, AtlasTile, Bounds, DevicePixels, ImageId, PlatformAtlas, Point,
    RenderImageParams, Scene, Size,
};

use crate::live_image::{self, RequestPresent};
use crate::rounded_images::{self, RoundedCorners};

const DEFAULT_ATLAS_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(1024),
    height: DevicePixels(1024),
};

const MAX_ATLAS_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(16384),
    height: DevicePixels(16384),
};

const DEDICATED_TEXTURE_THRESHOLD: i32 = 512;
const MAX_PACKED_TILES_PER_TEXTURE: u32 = 16_384;

fn is_dedicated_size(size: Size<DevicePixels>, kind: AtlasTextureKind) -> bool {
    size.width.0 > DEDICATED_TEXTURE_THRESHOLD
        || size.height.0 > DEDICATED_TEXTURE_THRESHOLD
        || is_plume_dedicated_polychrome_size(size, kind)
}

/// Plume patch: 彩色大图（正文截图、Mermaid、大图公式等）使用精确尺寸的独占纹理，
/// 避免被列宽解码图装入 1024×1024（4MB）共享页并与常驻 UI 图标混排，导致离屏/关文档后无法销毁 D3D11 纹理。
/// 小图标与细长徽章/短行内公式（例如 280×24）仍留在共享图集，减少纹理切换开销。
fn is_plume_dedicated_polychrome_size(size: Size<DevicePixels>, kind: AtlasTextureKind) -> bool {
    if kind != AtlasTextureKind::Polychrome {
        return false;
    }
    let w = size.width.0;
    let h = size.height.0;
    w >= 512 || h >= 512 || (w >= 256 && h >= 64) || (h >= 256 && w >= 64)
}

pub(crate) struct DirectXAtlas {
    state: Mutex<AtlasState<DirectXAtlasTextures>>,
    glyphs_invalidated: AtlasInvalidationFlag,
}

struct DirectXAtlasTextures {
    device: ID3D11Device,
    device_context: ID3D11DeviceContext,
    monochrome_textures: AtlasTextureList<DirectXAtlasTexture>,
    polychrome_textures: AtlasTextureList<DirectXAtlasTexture>,
    subpixel_textures: AtlasTextureList<DirectXAtlasTexture>,
}

struct DirectXAtlasTexture {
    id: AtlasTextureId,
    dedicated: bool,
    is_image: bool,
    byte_size: usize,
    bytes_per_pixel: u32,
    allocator: AtlasAllocator,
    texture: ID3D11Texture2D,
    view: [Option<ID3D11ShaderResourceView>; 1],
    live_atlas_keys: u32,
}

impl DirectXAtlas {
    pub(crate) fn new(device: &ID3D11Device, device_context: &ID3D11DeviceContext) -> Self {
        let state = AtlasState::new(DirectXAtlasTextures {
            device: device.clone(),
            device_context: device_context.clone(),
            monochrome_textures: Default::default(),
            polychrome_textures: Default::default(),
            subpixel_textures: Default::default(),
        });
        let glyphs_invalidated = state.glyphs_invalidated_flag();
        DirectXAtlas {
            state: Mutex::new(state),
            glyphs_invalidated,
        }
    }

    /// Returns the view backing `id`, or `None` once every tile in it has been
    /// removed. A scene can still reference such a texture when a cached view
    /// replays a paint from before the image was dropped, so callers must skip
    /// those sprites rather than assume the texture exists.
    pub(crate) fn get_texture_view(
        &self,
        id: AtlasTextureId,
    ) -> Option<[Option<ID3D11ShaderResourceView>; 1]> {
        let lock = self.state.lock();
        let texture = lock.backend.texture(id)?;
        Some(texture.view.clone())
    }

    /// Total GPU texture bytes currently held by Monochrome and Subpixel glyph/icon atlas pages.
    #[cfg(test)]
    pub(crate) fn glyph_atlas_bytes(&self) -> usize {
        self.state.lock().backend.glyph_atlas_bytes()
    }

    /// Plume patch: reclaims Monochrome and Subpixel atlas pages when their total size is at
    /// least `min_bytes`. Polychrome image/emoji textures are left untouched. Returns `true` when
    /// any pages were released (callers must schedule a forced render on the next visible frame
    /// so cached views repopulate tiles instead of replaying removed texture IDs). Removing glyph
    /// keys marks the atlas's glyph invalidation flag, so GPUI drops its per-window glyph cache.
    pub(crate) fn clear_glyph_atlases(&self, min_bytes: usize) -> bool {
        let mut lock = self.state.lock();
        let current_bytes = lock.backend.glyph_atlas_bytes();
        if current_bytes == 0 || current_bytes < min_bytes {
            return false;
        }
        lock.remove_where(|key| {
            matches!(
                key.texture_kind(),
                AtlasTextureKind::Monochrome | AtlasTextureKind::Subpixel
            )
        });
        lock.backend.compact_empty_glyph_lists();
        unsafe {
            lock.backend.device_context.Flush();
        }
        true
    }

    /// Plume patch: removes every image tile (`AtlasKey::Image`) and flushes so the freed
    /// textures go back to the OS. Called when the window is minimized.
    ///
    /// GPUI 0.3.0 defers `Window::drop_image` for images painted in the last frame until a
    /// later frame finishes, and a minimized window draws no frames, so images on screen at
    /// minimize time stayed resident (about 6 MB for one 1200×675 picture). Painting looks
    /// tiles up with `get_or_insert_with`, so the next visible frame uploads them again; the
    /// forced redraw on restore (glyph pages are cleared at the same time) repaints every view.
    /// Returns `true` when any tile was removed.
    pub(crate) fn release_image_tiles(&self) -> bool {
        let mut lock = self.state.lock();
        let mut removed = false;
        lock.remove_where(|key| {
            let is_image = matches!(key, AtlasKey::Image(_));
            removed |= is_image;
            is_image
        });
        if removed {
            unsafe {
                lock.backend.device_context.Flush();
            }
        }
        removed
    }

    /// Plume patch: brings the tiles of the live images in `scene` up to date, and tells every live
    /// image whether the window shows it.
    pub(crate) fn sync_live_images(
        &self,
        scene: &Scene,
        hwnd: isize,
        request_present: &RequestPresent,
    ) {
        for live in live_image::all() {
            let tile = self.existing_tile(live.image_id()).filter(|tile| {
                scene.polychrome_sprites.iter().any(|sprite| {
                    sprite.tile.texture_id == tile.texture_id && sprite.tile.tile_id == tile.tile_id
                })
            });
            match tile {
                Some(tile) => live.drawn_in(hwnd, request_present, |bgra| self.rewrite(&tile, bgra)),
                None => live.left(hwnd),
            }
        }
    }

    /// Plume patch: the tiles of the images that are drawn with rounded corners.
    pub(crate) fn rounded_tiles(&self) -> Vec<(AtlasTile, RoundedCorners)> {
        rounded_images::all()
            .into_iter()
            .filter_map(|(image_id, corners)| Some((self.existing_tile(image_id)?, corners)))
            .collect()
    }

    fn existing_tile(&self, image_id: ImageId) -> Option<AtlasTile> {
        let key = AtlasKey::Image(RenderImageParams {
            image_id,
            frame_index: 0,
        });
        self.state
            .lock()
            .get_or_insert_with(key, &mut || Ok(None))
            .ok()
            .flatten()
    }

    /// Writes new pixels over an image tile. Pixels of another size are ignored.
    fn rewrite(&self, tile: &AtlasTile, bgra: &[u8]) {
        let size = tile.bounds.size;
        if bgra.len() != size.width.0 as usize * size.height.0 as usize * 4 {
            return;
        }
        let lock = self.state.lock();
        if let Some(texture) = lock.backend.texture(tile.texture_id) {
            texture.upload(&lock.backend.device_context, tile.bounds, bgra);
        }
    }

    pub(crate) fn handle_device_lost(
        &self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
    ) {
        self.state.lock().clear(|textures| {
            textures.device = device.clone();
            textures.device_context = device_context.clone();
            textures.monochrome_textures = AtlasTextureList::default();
            textures.polychrome_textures = AtlasTextureList::default();
            textures.subpixel_textures = AtlasTextureList::default();
        });
    }
}

impl PlatformAtlas for DirectXAtlas {
    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> anyhow::Result<
            Option<(Size<DevicePixels>, std::borrow::Cow<'a, [u8]>)>,
        >,
    ) -> anyhow::Result<Option<AtlasTile>> {
        // Plume patch: a live image whose tile was dropped comes back with its newest frame.
        let live = match &key {
            AtlasKey::Image(params) if params.frame_index == 0 => live_image::find(params.image_id),
            _ => None,
        };
        let Some(live) = live else {
            return self.state.lock().get_or_insert_with(key, build);
        };
        let mut inserted = false;
        let tile = self.state.lock().get_or_insert_with(key, &mut || {
            inserted = true;
            build()
        })?;
        if inserted && let Some(tile) = &tile {
            live.with_pixels(|bgra| self.rewrite(tile, bgra));
        }
        Ok(tile)
    }

    fn remove(&self, key: &AtlasKey) {
        self.state.lock().remove(key);
    }

    fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
        self.state.lock().remove_where(predicate);
    }

    fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
        self.state.lock().texture_bytes(texture_id)
    }

    fn take_glyphs_invalidated(&self) -> bool {
        self.glyphs_invalidated.take()
    }
}

impl AtlasBackend for DirectXAtlasTextures {
    fn insert(
        &mut self,
        kind: AtlasTextureKind,
        is_image: bool,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> anyhow::Result<AtlasTile> {
        let tile = self
            .allocate(size, kind, is_image)
            .ok_or_else(|| anyhow::anyhow!("failed to allocate"))?;
        let texture = self
            .texture(tile.texture_id)
            .ok_or_else(|| anyhow::anyhow!("allocated tile refers to a missing texture"))?;
        texture.upload(&self.device_context, tile.bounds, bytes);
        Ok(tile)
    }

    fn remove(&mut self, tile: AtlasTile) {
        let id = tile.texture_id;

        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
        };

        let Some(texture_slot) = textures.textures.get_mut(id.index as usize) else {
            return;
        };

        if let Some(mut texture) = texture_slot.take() {
            texture.allocator.deallocate(tile.tile_id.into());
            texture.decrement_ref_count();
            if texture.is_unreferenced() {
                let idx = texture.id.index as usize;
                let should_flush = id.kind == AtlasTextureKind::Polychrome;
                drop(texture);
                textures.free_list.push(idx);
                if should_flush {
                    // Plume patch: 立即冲刷 D3D11 延迟销毁队列，使释放的图片纹理显存/共享系统内存尽快归还操作系统。
                    unsafe {
                        self.device_context.Flush();
                    }
                }
            } else {
                *texture_slot = Some(texture);
            }
        }
    }

    fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
        self.texture(texture_id)
            .map_or(0, |texture| texture.byte_size)
    }
}

impl DirectXAtlasTextures {
    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        texture_kind: AtlasTextureKind,
        is_image: bool,
    ) -> Option<AtlasTile> {
        if size.width.0 <= 0
            || size.height.0 <= 0
            || size.width > MAX_ATLAS_SIZE.width
            || size.height > MAX_ATLAS_SIZE.height
        {
            return None;
        }
        let dedicated = is_dedicated_size(size, texture_kind);
        if !dedicated {
            let textures = match texture_kind {
                AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
                AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
                AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
            };

            // Plume patch: 从最旧纹理页开始顺序分配：常驻小图标/字形紧凑留在前几页，避免钉死后续为大图新开的临时纹理页。
            if let Some(tile) = textures
                .iter_mut()
                .filter(|texture| !texture.dedicated && texture.is_image == is_image)
                .find_map(|texture| texture.allocate(size))
            {
                return Some(tile);
            }
        }

        let texture = self.push_texture(size, texture_kind, dedicated, is_image)?;
        texture.allocate(size)
    }

    fn push_texture(
        &mut self,
        min_size: Size<DevicePixels>,
        kind: AtlasTextureKind,
        dedicated: bool,
        is_image: bool,
    ) -> Option<&mut DirectXAtlasTexture> {
        let size = if dedicated {
            min_size.min(&MAX_ATLAS_SIZE)
        } else {
            DEFAULT_ATLAS_SIZE
        };
        let pixel_format;
        let bind_flag;
        let bytes_per_pixel;
        match kind {
            AtlasTextureKind::Monochrome => {
                pixel_format = DXGI_FORMAT_R8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 1;
            }
            AtlasTextureKind::Polychrome => {
                pixel_format = DXGI_FORMAT_B8G8R8A8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 4;
            }
            AtlasTextureKind::Subpixel => {
                pixel_format = DXGI_FORMAT_R8G8B8A8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 4;
            }
        }
        let texture_desc = D3D11_TEXTURE2D_DESC {
            Width: size.width.0 as u32,
            Height: size.height.0 as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: pixel_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind_flag.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe {
            // This only returns None if the device is lost, which we will recreate later.
            // So it's ok to return None here.
            self.device
                .CreateTexture2D(&texture_desc, None, Some(&mut texture))
                .ok()?;
        }
        let texture = texture.unwrap();

        let texture_list = match kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
        };
        let index = texture_list.free_list.pop();
        let view = unsafe {
            let mut view = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut view))
                .ok()?;
            [view]
        };
        let byte_size = (size.width.0 as usize)
            .saturating_mul(size.height.0 as usize)
            .saturating_mul(bytes_per_pixel as usize);
        let atlas_texture = DirectXAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(texture_list.textures.len()) as u32,
                kind,
            },
            dedicated,
            is_image,
            byte_size,
            bytes_per_pixel,
            allocator: AtlasAllocator::new(device_size_to_etagere(size)),
            texture,
            view,
            live_atlas_keys: 0,
        };
        if let Some(ix) = index {
            texture_list.textures[ix] = Some(atlas_texture);
            texture_list.textures.get_mut(ix).unwrap().as_mut()
        } else {
            texture_list.textures.push(Some(atlas_texture));
            texture_list.textures.last_mut().unwrap().as_mut()
        }
    }

    fn texture(&self, id: AtlasTextureId) -> Option<&DirectXAtlasTexture> {
        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &self.monochrome_textures,
            AtlasTextureKind::Polychrome => &self.polychrome_textures,
            AtlasTextureKind::Subpixel => &self.subpixel_textures,
        };
        textures.textures.get(id.index as usize)?.as_ref()
    }

    fn glyph_atlas_bytes(&self) -> usize {
        self.monochrome_textures
            .textures
            .iter()
            .flatten()
            .chain(self.subpixel_textures.textures.iter().flatten())
            .map(|t| t.byte_size)
            .sum()
    }

    fn compact_empty_glyph_lists(&mut self) {
        if self.monochrome_textures.textures.iter().all(Option::is_none) {
            self.monochrome_textures = AtlasTextureList::default();
        }
        if self.subpixel_textures.textures.iter().all(Option::is_none) {
            self.subpixel_textures = AtlasTextureList::default();
        }
    }
}

impl DirectXAtlasTexture {
    fn allocate(&mut self, size: Size<DevicePixels>) -> Option<AtlasTile> {
        if !self.dedicated && self.live_atlas_keys >= MAX_PACKED_TILES_PER_TEXTURE {
            return None;
        }
        let allocation = self.allocator.allocate(device_size_to_etagere(size))?;
        let tile = AtlasTile {
            texture_id: self.id,
            tile_id: allocation.id.into(),
            bounds: Bounds {
                origin: etagere_point_to_device(allocation.rectangle.min),
                size,
            },
            padding: 0,
        };
        self.live_atlas_keys += 1;
        Some(tile)
    }

    fn upload(
        &self,
        device_context: &ID3D11DeviceContext,
        bounds: Bounds<DevicePixels>,
        bytes: &[u8],
    ) {
        // `UpdateSubresource` reads `row_pitch * height` bytes from `bytes` based on the
        // `D3D11_BOX` below. If the caller hands us a slice shorter than that, the driver would
        // over-read past the end of the source buffer (potentially by multiple megabytes), so bail
        // out instead. This is a first-insert path rather than a per-frame one, so the check is
        // effectively free.
        let row_bytes = bounds.size.width.to_bytes(self.bytes_per_pixel as u8) as usize;
        let expected = row_bytes * bounds.size.height.0.max(0) as usize;
        if bytes.len() < expected {
            log::error!(
                "DirectXAtlasTexture::upload: source slice is {} bytes but the {}x{} region \
                 requires {} bytes; skipping upload to avoid a driver over-read",
                bytes.len(),
                bounds.size.width.0,
                bounds.size.height.0,
                expected,
            );
            return;
        }
        unsafe {
            device_context.UpdateSubresource(
                &self.texture,
                0,
                Some(&D3D11_BOX {
                    left: bounds.left().0 as u32,
                    top: bounds.top().0 as u32,
                    front: 0,
                    right: bounds.right().0 as u32,
                    bottom: bounds.bottom().0 as u32,
                    back: 1,
                }),
                bytes.as_ptr() as _,
                bounds.size.width.to_bytes(self.bytes_per_pixel as u8),
                0,
            );
        }
    }

    fn decrement_ref_count(&mut self) {
        self.live_atlas_keys -= 1;
    }

    fn is_unreferenced(&mut self) -> bool {
        self.live_atlas_keys == 0
    }
}

fn device_size_to_etagere(size: Size<DevicePixels>) -> etagere::Size {
    etagere::Size::new(size.width.into(), size.height.into())
}

fn etagere_point_to_device(value: etagere::Point) -> Point<DevicePixels> {
    Point {
        x: DevicePixels::from(value.x),
        y: DevicePixels::from(value.y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{borrow::Cow, sync::Arc};
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice},
        },
    };

    fn create_atlas() -> Option<DirectXAtlas> {
        let mut device: Option<ID3D11Device> = None;
        let mut device_context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut device_context),
            )
        }
        .ok()?;
        Some(DirectXAtlas::new(&device?, &device_context?))
    }

    fn make_image_key(image_id: usize) -> AtlasKey {
        AtlasKey::Image(RenderImageParams {
            image_id: ImageId(image_id),
            frame_index: 0,
        })
    }

    fn insert_tile(atlas: &DirectXAtlas, key: AtlasKey, size: Size<DevicePixels>) -> AtlasTile {
        atlas
            .get_or_insert_with(key, &mut || {
                let byte_count = (size.width.0 as usize) * (size.height.0 as usize) * 4;
                Ok(Some((size, Cow::Owned(vec![0u8; byte_count]))))
            })
            .expect("allocation should succeed")
            .expect("callback returns Some")
    }

    #[test]
    fn test_remove_deallocates_tile_space_for_reuse() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let small = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };
        // 240×240 位于共享图集阈值以内，1024×1024 页可排下多块，右侧余量容纳 keeper。
        let tile_size = Size {
            width: DevicePixels(240),
            height: DevicePixels(240),
        };

        let keeper_tile = insert_tile(&atlas, make_image_key(1), small);
        let mut on_first_page = Vec::new();
        let mut spilled_key = None;
        for i in 0..32 {
            let key = make_image_key(100 + i);
            let t = insert_tile(&atlas, key.clone(), tile_size);
            if t.texture_id == keeper_tile.texture_id {
                on_first_page.push(key);
            } else {
                spilled_key = Some(key);
                break;
            }
        }
        assert!(
            !on_first_page.is_empty() && spilled_key.is_some(),
            "first shared page should hold multiple 240x240 tiles before spilling to a second page"
        );
        atlas.remove(&spilled_key.unwrap());
        // 释放第 0 页上的全部 240×240 块（仅保留 keeper_tile 钉住第 0 页），确保回收的空间可供后续复用
        for key in &on_first_page {
            atlas.remove(key);
        }

        let reused_tile = insert_tile(&atlas, make_image_key(200), tile_size);
        assert_eq!(
            reused_tile.texture_id, keeper_tile.texture_id,
            "removed shared-page tile space must be reusable without allocating a new page"
        );
    }

    /// Reads one pixel of an image tile back from the GPU.
    fn first_pixel(atlas: &DirectXAtlas, tile: &AtlasTile) -> [u8; 4] {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
        };
        let lock = atlas.state.lock();
        let source = &lock.backend.texture(tile.texture_id).unwrap().texture;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        let mut staging = None;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            source.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            lock.backend
                .device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .unwrap();
            let staging = staging.unwrap();
            let context = &lock.backend.device_context;
            context.CopyResource(&staging, source);
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let at = tile.bounds.origin;
            let offset = at.y.0 as usize * mapped.RowPitch as usize + at.x.0 as usize * 4;
            let pixel = *mapped.pData.cast::<u8>().add(offset).cast::<[u8; 4]>();
            context.Unmap(&staging, 0);
            pixel
        }
    }

    #[test]
    fn test_live_image_rewrites_its_tile_and_survives_eviction() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let Some(atlas) = create_atlas() else {
            return;
        };
        let size = Size {
            width: DevicePixels(300),
            height: DevicePixels(100),
        };
        let key = make_image_key(42);
        let wakes = Arc::new(AtomicUsize::new(0));
        let presents = Arc::new(AtomicUsize::new(0));
        let live = live_image::LiveImage::new(ImageId(42), {
            let wakes = wakes.clone();
            move || {
                wakes.fetch_add(1, Ordering::Relaxed);
            }
        });
        let request_present: RequestPresent = Arc::new({
            let presents = presents.clone();
            move || {
                presents.fetch_add(1, Ordering::Relaxed);
            }
        });
        let frame = |value: u8| vec![value; 300 * 100 * 4];

        let tile = insert_tile(&atlas, key.clone(), size);
        live.publish(frame(7));
        assert_eq!(presents.load(Ordering::Relaxed), 0, "no window shows it yet");

        // The scene has no sprites: the image is out of view.
        atlas.sync_live_images(&Scene::default(), 1, &request_present);
        assert!(live.windows().is_empty());
        assert_eq!(first_pixel(&atlas, &tile), [0; 4]);

        live.drawn_in(1, &request_present, |bgra| atlas.rewrite(&tile, bgra));
        assert_eq!((live.windows(), wakes.load(Ordering::Relaxed)), (vec![1], 1));
        assert_eq!(first_pixel(&atlas, &tile), [7; 4]);

        live.publish(frame(9));
        assert_eq!(presents.load(Ordering::Relaxed), 1);
        live.drawn_in(1, &request_present, |bgra| atlas.rewrite(&tile, bgra));
        assert_eq!(first_pixel(&atlas, &tile), [9; 4]);
        live.drawn_in(1, &request_present, |_| panic!("the tile already has this frame"));

        // A frame of another size is ignored, and a tile made anew has the newest frame.
        atlas.rewrite(&tile, &[1; 8]);
        assert_eq!(first_pixel(&atlas, &tile), [9; 4]);
        atlas.remove(&key);
        let tile = insert_tile(&atlas, key.clone(), size);
        assert_eq!(first_pixel(&atlas, &tile), [9; 4]);

        drop(live);
        atlas.remove(&key);
        let tile = insert_tile(&atlas, key, size);
        assert_eq!(first_pixel(&atlas, &tile), [0; 4]);
    }

    #[test]
    fn test_oversized_tiles_use_dedicated_exact_size_textures() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let wide = Size {
            width: DevicePixels(1400),
            height: DevicePixels(300),
        };
        let small = Size {
            width: DevicePixels(32),
            height: DevicePixels(32),
        };

        let wide_key = make_image_key(1);
        let small_key = make_image_key(2);

        let wide_tile = insert_tile(&atlas, wide_key.clone(), wide);
        let small_tile = insert_tile(&atlas, small_key, small);

        assert_ne!(wide_tile.texture_id, small_tile.texture_id);
        atlas.remove(&wide_key);
        assert!(atlas.get_texture_view(wide_tile.texture_id).is_none());
        assert!(atlas.get_texture_view(small_tile.texture_id).is_some());
    }

    #[test]
    fn test_tiny_tile_churn_does_not_overlap_live_tile() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let total = 65_535usize;
        let tiny = Size {
            width: DevicePixels(1),
            height: DevicePixels(1),
        };
        let mut tiles = Vec::with_capacity(total);
        for index in 0..total {
            tiles.push(insert_tile(&atlas, make_image_key(index + 1), tiny));
        }

        let keeper_tile = *tiles.last().expect("keeper tile should exist");
        for index in 0..(total - 1) {
            atlas.remove(&make_image_key(index + 1));
        }

        let replacement = insert_tile(&atlas, make_image_key(total + 1), tiny);
        if replacement.texture_id == keeper_tile.texture_id {
            assert_ne!(replacement.bounds.origin, keeper_tile.bounds.origin);
        }
    }

    #[test]
    fn test_column_width_image_gets_dedicated_polychrome_texture_and_frees_immediately() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        // 1× 屏按正文列宽解码后的 820×487 截图必须走独占纹理，关文档/离屏即刻释放，不被 16×16 图标钉死
        let column_shot = Size {
            width: DevicePixels(820),
            height: DevicePixels(487),
        };
        let icon = Size {
            width: DevicePixels(16),
            height: DevicePixels(16),
        };
        let badge = Size {
            width: DevicePixels(280),
            height: DevicePixels(24),
        };

        let shot_key = make_image_key(20);
        let icon_key = make_image_key(21);
        let badge_key = make_image_key(22);

        let shot_tile = insert_tile(&atlas, shot_key.clone(), column_shot);
        let icon_tile = insert_tile(&atlas, icon_key, icon);
        let badge_tile = insert_tile(&atlas, badge_key, badge);

        assert_ne!(
            shot_tile.texture_id, icon_tile.texture_id,
            "column-width document image must not share a 4MB page with persistent UI icons"
        );
        assert_eq!(
            icon_tile.texture_id, badge_tile.texture_id,
            "thin badges and small icons should keep sharing the polychrome atlas page"
        );

        atlas.remove(&shot_key);
        assert!(
            atlas.get_texture_view(shot_tile.texture_id).is_none(),
            "dropping column-width image must immediately destroy its dedicated D3D11 texture"
        );
        assert!(atlas.get_texture_view(icon_tile.texture_id).is_some());
    }

    #[test]
    fn test_mid_size_image_gets_dedicated_texture() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        // 400×300 低于上游 512px 阈值，但按 Plume 规则仍应独占纹理，不与常驻图标混排
        let mid = Size {
            width: DevicePixels(400),
            height: DevicePixels(300),
        };
        let icon = Size {
            width: DevicePixels(16),
            height: DevicePixels(16),
        };
        let mid_key = make_image_key(30);
        let mid_tile = insert_tile(&atlas, mid_key.clone(), mid);
        let icon_tile = insert_tile(&atlas, make_image_key(31), icon);
        assert_ne!(mid_tile.texture_id, icon_tile.texture_id);

        atlas.remove(&mid_key);
        assert!(atlas.get_texture_view(mid_tile.texture_id).is_none());
        assert!(atlas.get_texture_view(icon_tile.texture_id).is_some());
    }

    #[test]
    fn test_dedicated_large_polychrome_texture_is_freed_despite_small_icons() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let small = Size {
            width: DevicePixels(32),
            height: DevicePixels(32),
        };
        let huge = Size {
            width: DevicePixels(1600),
            height: DevicePixels(1200),
        };

        let huge_key = make_image_key(10);
        let icon_key = make_image_key(11);

        let huge_tile = insert_tile(&atlas, huge_key.clone(), huge);
        let icon_tile = insert_tile(&atlas, icon_key, small);
        assert_ne!(
            huge_tile.texture_id, icon_tile.texture_id,
            "small persistent icons must not share a dedicated oversized image texture"
        );

        atlas.remove(&huge_key);
        assert!(
            atlas.get_texture_view(huge_tile.texture_id).is_none(),
            "dropping oversized image must immediately free its dedicated D3D11 texture"
        );
        assert!(
            atlas.get_texture_view(icon_tile.texture_id).is_some(),
            "small icon texture remains alive"
        );
    }

    #[test]
    fn test_release_image_tiles_frees_images_and_keeps_glyphs() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let glyph_key = AtlasKey::Glyph(gpui::RenderGlyphParams {
            font_id: gpui::FontId(0),
            glyph_id: gpui::GlyphId(7),
            font_size: gpui::px(16.0),
            subpixel_variant: gpui::Point::default(),
            scale_factor: 1.0,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        });
        let glyph_tile = atlas
            .get_or_insert_with(glyph_key, &mut || {
                Ok(Some((
                    Size {
                        width: DevicePixels(16),
                        height: DevicePixels(16),
                    },
                    Cow::Owned(vec![0u8; 16 * 16]),
                )))
            })
            .unwrap()
            .unwrap();
        // One small image in a shared page and one large image in a dedicated texture.
        let small_key = make_image_key(1);
        let large_key = make_image_key(2);
        let small = insert_tile(
            &atlas,
            small_key.clone(),
            Size {
                width: DevicePixels(32),
                height: DevicePixels(32),
            },
        );
        let large = insert_tile(
            &atlas,
            large_key.clone(),
            Size {
                width: DevicePixels(1200),
                height: DevicePixels(675),
            },
        );
        assert!(!atlas.take_glyphs_invalidated());

        assert!(atlas.release_image_tiles());
        assert!(atlas.get_texture_view(small.texture_id).is_none());
        assert!(atlas.get_texture_view(large.texture_id).is_none());
        assert!(
            atlas.get_texture_view(glyph_tile.texture_id).is_some(),
            "glyph pages are handled by clear_glyph_atlases, not image release"
        );
        assert!(
            !atlas.take_glyphs_invalidated(),
            "removing images must not invalidate the window glyph cache"
        );

        // Nothing left to release; a later paint simply uploads the image again.
        assert!(!atlas.release_image_tiles());
        let again = insert_tile(
            &atlas,
            large_key,
            Size {
                width: DevicePixels(1200),
                height: DevicePixels(675),
            },
        );
        assert!(atlas.get_texture_view(again.texture_id).is_some());
        // GPUI's image cache may still remove a key the renderer already released.
        atlas.remove(&small_key);
    }

    #[test]
    fn test_clear_glyph_atlases_drops_glyphs_without_touching_polychrome() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let glyph_size = Size {
            width: DevicePixels(24),
            height: DevicePixels(24),
        };
        let subpixel_key = AtlasKey::Glyph(gpui::RenderGlyphParams {
            font_id: gpui::FontId(0),
            glyph_id: gpui::GlyphId(42),
            font_size: gpui::px(16.0),
            subpixel_variant: gpui::Point::default(),
            scale_factor: 1.5,
            is_emoji: false,
            subpixel_rendering: true,
            dilation: 0,
        });
        let mono_key = AtlasKey::Glyph(gpui::RenderGlyphParams {
            font_id: gpui::FontId(0),
            glyph_id: gpui::GlyphId(43),
            font_size: gpui::px(16.0),
            subpixel_variant: gpui::Point::default(),
            scale_factor: 1.5,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        });
        let img_key = make_image_key(99);

        let subpixel_tile = atlas
            .get_or_insert_with(subpixel_key.clone(), &mut || {
                Ok(Some((glyph_size, Cow::Owned(vec![0u8; 24 * 24 * 4]))))
            })
            .unwrap()
            .unwrap();
        let mono_tile = atlas
            .get_or_insert_with(mono_key.clone(), &mut || {
                Ok(Some((glyph_size, Cow::Owned(vec![0u8; 24 * 24]))))
            })
            .unwrap()
            .unwrap();
        let img_tile = insert_tile(
            &atlas,
            img_key,
            Size {
                width: DevicePixels(32),
                height: DevicePixels(32),
            },
        );
        // Inserting glyphs does not invalidate the window glyph cache.
        assert!(!atlas.take_glyphs_invalidated());

        // 1 Subpixel 1024x1024x4 (4MB) + 1 Monochrome 1024x1024x1 (1MB) = 5MB
        let bytes = atlas.glyph_atlas_bytes();
        assert_eq!(bytes, 5 * 1024 * 1024);

        // Threshold above current bytes must be a no-op
        assert!(!atlas.clear_glyph_atlases(bytes + 1));
        assert!(atlas.get_texture_view(subpixel_tile.texture_id).is_some());
        assert!(!atlas.take_glyphs_invalidated());

        // Clearing with threshold <= current bytes drops glyph pages only
        assert!(atlas.clear_glyph_atlases(bytes));
        assert_eq!(atlas.glyph_atlas_bytes(), 0);
        assert!(atlas.get_texture_view(subpixel_tile.texture_id).is_none());
        assert!(atlas.get_texture_view(mono_tile.texture_id).is_none());
        assert!(
            atlas.get_texture_view(img_tile.texture_id).is_some(),
            "polychrome textures must survive glyph atlas eviction"
        );
        assert!(
            atlas.take_glyphs_invalidated(),
            "evicting glyphs must tell GPUI to drop its per-window glyph cache"
        );

        // Re-inserting cleared glyph keys works cleanly
        let reloaded = atlas
            .get_or_insert_with(subpixel_key, &mut || {
                Ok(Some((glyph_size, Cow::Owned(vec![0u8; 24 * 24 * 4]))))
            })
            .unwrap()
            .unwrap();
        assert!(atlas.get_texture_view(reloaded.texture_id).is_some());
    }
}
