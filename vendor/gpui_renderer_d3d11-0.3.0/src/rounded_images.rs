//! Plume patch: images that are drawn with rounded corners, although the code that paints them has
//! no way to ask for it: the text view of `gpui-base` paints the images of a document square.
//!
//! The corners are cut while drawing. The pixels of the image stay as they are, so copies of it
//! keep their corners.

use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use gpui::{AtlasTile, Corners, ImageId, PolychromeSprite, ScaledPixels};

/// How to round an image, in physical pixels. Only applies where it is painted with square corners
/// and at least this large; a tiny radius of its own keeps an image square.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundedCorners {
    pub radius: f32,
    pub min_width: f32,
    pub min_height: f32,
}

static ROUNDED: LazyLock<Mutex<HashMap<ImageId, RoundedCorners>>> = LazyLock::new(Mutex::default);

fn rounded() -> MutexGuard<'static, HashMap<ImageId, RoundedCorners>> {
    ROUNDED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Rounds the corners of an image from the next frame on, until [`forget_rounded_image`].
pub fn round_image(image_id: ImageId, corners: RoundedCorners) {
    rounded().insert(image_id, corners);
}

/// The image is gone, or is to be drawn as painted again.
pub fn forget_rounded_image(image_id: ImageId) {
    rounded().remove(&image_id);
}

pub(crate) fn all() -> Vec<(ImageId, RoundedCorners)> {
    rounded().iter().map(|(id, corners)| (*id, *corners)).collect()
}

/// The sprites to draw, with the corners of those that show one of `tiles` rounded.
pub(crate) fn round_sprites<'a>(
    sprites: &'a [PolychromeSprite],
    tiles: &[(AtlasTile, RoundedCorners)],
) -> Cow<'a, [PolychromeSprite]> {
    let mut sprites = Cow::Borrowed(sprites);
    for index in 0..sprites.len() {
        let sprite = &sprites[index];
        if sprite.corner_radii != Corners::default() {
            continue;
        }
        let size = sprite.bounds.size;
        let found = tiles.iter().find(|(tile, corners)| {
            tile.texture_id == sprite.tile.texture_id
                && tile.tile_id == sprite.tile.tile_id
                && size.width.0 >= corners.min_width
                && size.height.0 >= corners.min_height
        });
        if let Some((_, corners)) = found {
            sprites.to_mut()[index].corner_radii = Corners::all(ScaledPixels(corners.radius));
        }
    }
    sprites
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AtlasTextureId, AtlasTextureKind, Bounds, ContentMask, DevicePixels, Point, Size, TileId, size,
    };

    fn tile(id: u32) -> AtlasTile {
        AtlasTile {
            texture_id: AtlasTextureId { index: 0, kind: AtlasTextureKind::Polychrome },
            tile_id: TileId(id),
            padding: 0,
            bounds: Bounds { origin: Point::default(), size: Size::new(DevicePixels(8), DevicePixels(8)) },
        }
    }

    fn sprite(id: u32, width: f32, height: f32, radius: f32) -> PolychromeSprite {
        let bounds = Bounds { origin: Point::default(), size: size(ScaledPixels(width), ScaledPixels(height)) };
        PolychromeSprite {
            order: 0,
            pad: 0,
            tile: tile(id),
            grayscale: false.into(),
            opacity: 1.0,
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::all(ScaledPixels(radius)),
        }
    }

    #[test]
    fn only_large_square_sprites_of_rounded_images_change() {
        let corners = RoundedCorners { radius: 6.0, min_width: 220.0, min_height: 120.0 };
        let sprites = [
            sprite(1, 300.0, 200.0, 0.0),
            sprite(1, 219.0, 200.0, 0.0),
            sprite(1, 300.0, 119.0, 0.0),
            sprite(1, 300.0, 200.0, 0.01),
            sprite(2, 300.0, 200.0, 0.0),
        ];
        let drawn = round_sprites(&sprites, &[(tile(1), corners)]);
        let radii: Vec<f32> = drawn.iter().map(|sprite| sprite.corner_radii.top_left.0).collect();
        assert_eq!(radii, [6.0, 0.0, 0.0, 0.01, 0.0]);
        // Nothing to round: the scene's own sprites are drawn without a copy.
        assert!(matches!(round_sprites(&sprites[1..], &[(tile(1), corners)]), Cow::Borrowed(_)));
        assert!(matches!(round_sprites(&sprites, &[]), Cow::Borrowed(_)));
    }

    #[test]
    fn an_image_is_rounded_until_it_is_forgotten() {
        let corners = RoundedCorners { radius: 6.0, min_width: 1.0, min_height: 1.0 };
        let id = ImageId(987_654);
        round_image(id, corners);
        round_image(id, RoundedCorners { radius: 7.0, ..corners });
        let found: Vec<_> = all().into_iter().filter(|(other, _)| *other == id).collect();
        assert_eq!(found, [(id, RoundedCorners { radius: 7.0, ..corners })]);
        forget_rounded_image(id);
        assert!(all().iter().all(|(other, _)| *other != id));
    }
}
