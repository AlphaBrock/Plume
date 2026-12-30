//! Plume addition: draws glyphs with widened strokes, for weights a font has no face for.
//!
//! DirectWrite can only fake one bold, by smearing the glyph. Here the outline itself is
//! stroked, as reading apps do for their weight setting: it is read from the font file and
//! hinted the way DirectWrite hints (vertically only, so layout is unaffected), then filled
//! together with a stroke along it.

use std::{ffi::c_void, slice};

use gpui::*;
use gpui_util::collections::FxHashMap;
use skrifa::{
    FontRef, GlyphId as OutlineGlyphId, MetadataProvider, Tag,
    instance::{Location, Size as OutlineSize},
    outline::{DrawSettings, HintingInstance, HintingOptions, OutlinePen, SmoothMode, Target},
};
use windows::{Win32::Graphics::DirectWrite::*, core::Interface};
use zeno::{Command, Join, Mask, Stroke, Style, Transform, Vector};

/// How much of the widening horizontal strokes get. Bold faces thicken those far less than
/// vertical ones; widened in full they would close the gaps of dense CJK glyphs.
const HORIZONTAL_STROKES: f32 = 0.5;

/// The least height of the stroke, relative to its width. Practically nothing, but the path has
/// to be stretched by the inverse.
const MIN_STROKE_HEIGHT: f32 = 0.02;

/// Samples per pixel. Fill and stroke are merged sample by sample, which at pixel size would
/// lose most of the widening where both cover the same pixel in part. Six columns are two for
/// each stripe of a subpixel display.
const COLUMNS: usize = 6;
const ROWS: usize = 4;

/// The slant of oblique faces that DirectWrite derives from upright ones (20 degrees).
const OBLIQUE_SLANT: f32 = 0.364;

/// Hinting programs run when a font is set up for a size, so a few sizes are kept.
const MAX_HINTERS: usize = 16;

/// How a glyph is drawn.
pub(crate) struct WidenedGlyph {
    pub(crate) glyph_id: u16,
    /// Device pixels per em.
    pub(crate) size: f32,
    /// How much wider strokes get, in device pixels.
    pub(crate) widen: f32,
    /// Where the origin of the glyph lies within its pixel.
    pub(crate) origin: (f32, f32),
    pub(crate) hinted: bool,
    /// Whether DirectWrite would smooth the glyph vertically at this size; hinting programs ask
    /// for it, and put edges on whole rows of pixels only if not.
    pub(crate) symmetric: bool,
    /// Whether the mask has three samples per pixel, one for each stripe.
    pub(crate) subpixel: bool,
}

#[derive(Default)]
pub(crate) struct GlyphOutlines {
    /// By the address of the face, which each entry keeps alive. `None` for faces whose
    /// outlines cannot be used.
    faces: FxHashMap<usize, Option<OutlineFace>>,
    /// The most recently used last.
    hinters: Vec<((usize, u32), HintingInstance)>,
}

impl GlyphOutlines {
    /// The coverage of `glyph` and the pixels it is for; `None` if it has to be drawn by
    /// DirectWrite, without widening.
    pub(crate) fn rasterize(
        &mut self,
        face: &IDWriteFontFace3,
        glyph: &WidenedGlyph,
    ) -> Option<(Bounds<DevicePixels>, Vec<u8>)> {
        let key = face.as_raw().addr();
        let face = self
            .faces
            .entry(key)
            .or_insert_with(|| OutlineFace::open(face))
            .as_ref()?;
        let font = face.font()?;
        let outlines = font.outline_glyphs();
        let outline = outlines.get(OutlineGlyphId::new(glyph.glyph_id.into()))?;
        let size = OutlineSize::new(glyph.size);

        let mut pen = PathPen {
            slant: face.slant,
            ..Default::default()
        };
        let hinter = glyph
            .hinted
            .then(|| {
                let key = (key, glyph.size.to_bits());
                if let Some(at) = self.hinters.iter().position(|(known, _)| *known == key) {
                    let known = self.hinters.remove(at);
                    self.hinters.push(known);
                } else {
                    let options = HintingOptions::from(Target::Smooth {
                        mode: SmoothMode::Lcd,
                        symmetric_rendering: glyph.symmetric,
                        preserve_linear_metrics: true,
                    });
                    let hinter =
                        HintingInstance::new(&outlines, size, &face.location, options).ok()?;
                    if self.hinters.len() >= MAX_HINTERS {
                        self.hinters.remove(0);
                    }
                    self.hinters.push((key, hinter));
                }
                self.hinters.last().map(|(_, hinter)| hinter)
            })
            .flatten();
        let hinted = hinter
            .is_some_and(|hinter| outline.draw(DrawSettings::hinted(hinter, false), &mut pen).is_ok());
        if !hinted {
            pen.clear();
            outline
                .draw(DrawSettings::unhinted(size, &face.location), &mut pen)
                .ok()?;
        }
        Some(pen.rasterize(glyph))
    }
}

/// The font file behind a DirectWrite face.
struct OutlineFace {
    stream: IDWriteFontFileStream,
    data: *const u8,
    len: usize,
    fragment: *mut c_void,
    index: u32,
    location: Location,
    slant: f32,
    /// Keeps the address that finds this entry from being reused.
    _face: IDWriteFontFace3,
}

// SAFETY: the fragment is read-only and lives until `drop`; DirectWrite objects may be used from
// any thread.
unsafe impl Send for OutlineFace {}

impl Drop for OutlineFace {
    fn drop(&mut self) {
        unsafe { self.stream.ReleaseFileFragment(self.fragment) };
    }
}

impl OutlineFace {
    fn open(face: &IDWriteFontFace3) -> Option<Self> {
        unsafe {
            let simulations = face.GetSimulations();
            let mut count = 1;
            let mut file = None;
            face.GetFiles(&mut count, Some(&mut file)).ok()?;
            let file: IDWriteFontFile = file?;
            let mut key = std::ptr::null_mut();
            let mut key_len = 0;
            file.GetReferenceKey(&mut key, &mut key_len).ok()?;
            let stream = file.GetLoader().ok()?.CreateStreamFromKey(key, key_len).ok()?;
            let len = stream.GetFileSize().ok()?;
            let mut data = std::ptr::null_mut();
            let mut fragment = std::ptr::null_mut();
            stream.ReadFileFragment(&mut data, 0, len, &mut fragment).ok()?;
            let mut this = Self {
                stream,
                data: data.cast_const().cast(),
                len: len as usize,
                fragment,
                index: face.GetIndex(),
                location: Location::default(),
                slant: if simulations.contains(DWRITE_FONT_SIMULATIONS_OBLIQUE) {
                    OBLIQUE_SLANT
                } else {
                    0.0
                },
                _face: face.clone(),
            };
            let location = this.font()?.axes().location(axis_values(face));
            this.location = location;
            Some(this)
        }
    }

    fn font(&self) -> Option<FontRef<'_>> {
        let data = unsafe { slice::from_raw_parts(self.data, self.len) };
        FontRef::from_index(data, self.index).ok()
    }
}

/// Where a face of a variable font lies on its axes.
fn axis_values(face: &IDWriteFontFace3) -> Vec<(Tag, f32)> {
    let Ok(face) = face.cast::<IDWriteFontFace5>() else {
        return Vec::new();
    };
    unsafe {
        if !face.HasVariations().as_bool() {
            return Vec::new();
        }
        let mut values =
            vec![DWRITE_FONT_AXIS_VALUE::default(); face.GetFontAxisValueCount() as usize];
        if face.GetFontAxisValues(&mut values).is_err() {
            return Vec::new();
        }
        values
            .iter()
            .map(|axis| (Tag::new(&axis.axisTag.0.to_le_bytes()), axis.value))
            .collect()
    }
}

/// Collects an outline with y pointing down.
#[derive(Default)]
struct PathPen {
    path: Vec<Command>,
    slant: f32,
    /// Left, top, right and bottom of all points.
    extent: Option<[f32; 4]>,
}

impl PathPen {
    fn clear(&mut self) {
        self.path.clear();
        self.extent = None;
    }

    fn point(&mut self, x: f32, y: f32) -> Vector {
        let (x, y) = (x + y * self.slant, -y);
        let [left, top, right, bottom] = self.extent.get_or_insert([x, y, x, y]);
        (*left, *top) = (left.min(x), top.min(y));
        (*right, *bottom) = (right.max(x), bottom.max(y));
        Vector::new(x, y)
    }

    fn rasterize(&self, glyph: &WidenedGlyph) -> (Bounds<DevicePixels>, Vec<u8>) {
        let Some([left, top, right, bottom]) = self.extent else {
            return Default::default();
        };
        let (x, y) = glyph.origin;
        // The stroke reaches half its width out, twice that at sharp corners. The stripes of a
        // subpixel display take light from their neighbours.
        let reach = glyph.widen + if glyph.subpixel { 0.5 } else { 0.0 };
        let left = (left + x - reach).floor();
        let top = (top + y - reach).floor();
        let width = ((right + x + reach).ceil() - left) as usize;
        let height = ((bottom + y + reach).ceil() - top) as usize;

        let (columns, rows) = (COLUMNS as f32, ROWS as f32);
        let draw = |path: &Vec<Command>, style: Style, squeeze: f32, rise: f32| {
            let mut mask = vec![0u8; width * COLUMNS * height * ROWS];
            Mask::new(path)
                .style(style)
                .transform(Some(Transform::scale(columns, rows * squeeze)))
                .size((width * COLUMNS) as u32, (height * ROWS) as u32)
                .offset(Vector::new((x - left) * columns, (y - top - rise) * rows))
                .render_into(&mut mask, None);
            mask
        };
        let mut samples = draw(&self.path, Style::Fill(zeno::Fill::NonZero), 1.0, 0.0);
        if glyph.widen > 0.0 {
            let (stroke_height, rise) = stroke_height(glyph.widen, glyph.hinted);
            // The stroke is as wide in every direction, so its height is set by squeezing: the
            // path is stretched here and brought back when it is drawn.
            let squeeze = (stroke_height / glyph.widen).max(MIN_STROKE_HEIGHT);
            let path = stretched(&self.path, 1.0 / squeeze);
            let mut stroke = Stroke::new(glyph.widen);
            stroke.join(Join::Miter).miter_limit(2.0);
            let stroke = draw(&path, Style::Stroke(stroke), squeeze, rise);
            for (sample, stroke) in samples.iter_mut().zip(stroke) {
                *sample = (*sample).max(stroke);
            }
        }

        let bounds = Bounds {
            origin: point(DevicePixels(left as i32), DevicePixels(top as i32)),
            size: size(DevicePixels(width as i32), DevicePixels(height as i32)),
        };
        (bounds, downsample(&samples, (width, height), glyph.subpixel))
    }
}

/// How much horizontal strokes grow, and how far up the stroke along the outline is moved for it.
///
/// Hinting puts their edges between two rows of pixels. Growing by part of a pixel, or by half of
/// one on either side, would leave a gray row along them, so they grow by whole ones or not at
/// all, and upwards where they cannot do so evenly.
fn stroke_height(widen: f32, hinted: bool) -> (f32, f32) {
    let height = widen * HORIZONTAL_STROKES;
    if !hinted {
        return (height, 0.0);
    }
    let height = height.round();
    (height, height % 2.0 / 2.0)
}

fn stretched(path: &[Command], by: f32) -> Vec<Command> {
    let stretch = |to: Vector| Vector::new(to.x, to.y * by);
    path.iter()
        .map(|command| match *command {
            Command::MoveTo(to) => Command::MoveTo(stretch(to)),
            Command::LineTo(to) => Command::LineTo(stretch(to)),
            Command::QuadTo(control, to) => Command::QuadTo(stretch(control), stretch(to)),
            Command::CurveTo(first, second, to) => {
                Command::CurveTo(stretch(first), stretch(second), stretch(to))
            }
            Command::Close => Command::Close,
        })
        .collect()
}

/// Averages the samples of each pixel, or for each stripe those of one pixel's width around it.
fn downsample(samples: &[u8], (width, height): (usize, usize), subpixel: bool) -> Vec<u8> {
    let stripes = if subpixel { 3 } else { 1 };
    let row_len = width * COLUMNS;
    let mut mask = Vec::with_capacity(width * height * stripes);
    let mut sums = vec![0u32; row_len];
    for rows in samples.chunks_exact(row_len * ROWS) {
        sums.fill(0);
        for row in rows.chunks_exact(row_len) {
            for (sum, &sample) in sums.iter_mut().zip(row) {
                *sum += u32::from(sample);
            }
        }
        for stripe in 0..width * stripes {
            let center = (stripe * 2 + 1) * COLUMNS / (stripes * 2);
            let around = center.saturating_sub(COLUMNS / 2)..(center + COLUMNS / 2).min(row_len);
            mask.push((sums[around].iter().sum::<u32>() / (COLUMNS * ROWS) as u32) as u8);
        }
    }
    mask
}

impl OutlinePen for PathPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let to = self.point(x, y);
        self.path.push(Command::MoveTo(to));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = self.point(x, y);
        self.path.push(Command::LineTo(to));
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (control, to) = (self.point(cx, cy), self.point(x, y));
        self.path.push(Command::QuadTo(control, to));
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (first, second) = (self.point(cx0, cy0), self.point(cx1, cy1));
        let to = self.point(x, y);
        self.path.push(Command::CurveTo(first, second, to));
    }

    fn close(&mut self) {
        self.path.push(Command::Close);
    }
}

#[cfg(test)]
mod tests {
    use super::{PathPen, WidenedGlyph};
    use gpui::{Bounds, DevicePixels};
    use skrifa::outline::OutlinePen;

    /// A horizontal bar two pixels high and ten wide, its edges between pixels.
    fn bar(widen: f32, hinted: bool) -> (Bounds<DevicePixels>, Vec<u8>) {
        let mut pen = PathPen::default();
        pen.move_to(0.0, 5.0);
        pen.line_to(10.0, 5.0);
        pen.line_to(10.0, 7.0);
        pen.line_to(0.0, 7.0);
        pen.close();
        pen.rasterize(&WidenedGlyph {
            glyph_id: 0,
            size: 20.0,
            widen,
            origin: (0.0, 0.0),
            hinted,
            symmetric: false,
            subpixel: false,
        })
    }

    /// The coverage of each row, top to bottom, in the middle of the bar.
    fn rows((bounds, mask): (Bounds<DevicePixels>, Vec<u8>)) -> Vec<u8> {
        let width = bounds.size.width.0 as usize;
        mask.chunks_exact(width).map(|row| row[width / 2]).collect()
    }

    #[test]
    fn hinted_horizontal_strokes_keep_sharp_edges() {
        for (widen, height) in [(0.3, 2), (0.6, 2), (1.0, 3), (2.0, 3), (4.0, 4)] {
            let rows = rows(bar(widen, true));
            let gray = |&c: &u8| (12..243).contains(&c);
            assert!(!rows.iter().any(gray), "{widen}: {rows:?}");
            assert_eq!(rows.iter().filter(|&&c| c >= 243).count(), height, "{widen}");
        }
        // Without hinting nothing lies on pixel edges, so they grow evenly.
        assert!(rows(bar(0.6, false)).iter().any(|c| (12..243).contains(c)));
    }

    #[test]
    fn vertical_strokes_grow_with_the_weight() {
        let ink = |widen| bar(widen, true).1.iter().map(|&c| u32::from(c)).sum::<u32>();
        assert!(ink(0.0) < ink(0.3) && ink(0.3) < ink(0.6));
    }
}
