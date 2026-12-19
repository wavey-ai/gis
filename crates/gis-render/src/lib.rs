//! Pure-Rust headless static map renderer producing anti-aliased PNGs (`tiny-skia`)
//! and crisp SVGs from WGS84 geometries, optional raster basemap tiles, numbered markers,
//! scale bars, legends, and attributions. Zero headless browser or C graphics libraries.

mod font;

use gis_ops::{BBox, Coord, Geometry};
use gis_proj::{Crs, TileCoord, WGS84_A, tiles_for_bbox};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::Cursor;
use thiserror::Error;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, IntSize, Paint, PathBuilder, Pixmap, PixmapPaint,
    PremultipliedColorU8, Rect, Stroke, Transform,
};

/// Error returned while rendering a map snapshot.
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("invalid canvas dimensions {0}x{1}")]
    InvalidDimensions(u32, u32),
    #[error("scene has no geometries or markers to fit viewport")]
    EmptyScene,
    #[error("PNG encoding/decoding error: {0}")]
    Png(String),
}

/// RGBA color (`0..=255` per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parse `#RRGGBB` or `#RRGGBBAA` hex color strings.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let h = hex.trim().strip_prefix('#')?;
        match h.len() {
            6 => Some(Self {
                r: u8::from_str_radix(&h[0..2], 16).ok()?,
                g: u8::from_str_radix(&h[2..4], 16).ok()?,
                b: u8::from_str_radix(&h[4..6], 16).ok()?,
                a: 255,
            }),
            8 => Some(Self {
                r: u8::from_str_radix(&h[0..2], 16).ok()?,
                g: u8::from_str_radix(&h[2..4], 16).ok()?,
                b: u8::from_str_radix(&h[4..6], 16).ok()?,
                a: u8::from_str_radix(&h[6..8], 16).ok()?,
            }),
            _ => None,
        }
    }

    fn to_skia(self) -> Color {
        Color::from_rgba8(self.r, self.g, self.b, self.a)
    }

    fn to_svg_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    fn opacity_f32(self) -> f32 {
        f32::from(self.a) / 255.0
    }
}

/// Visual styling for a rendered [`RenderLayer`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerStyle {
    pub fill: Option<Rgba>,
    pub stroke: Option<Rgba>,
    pub stroke_width: f32,
    pub point_radius: f32,
}

impl Default for LayerStyle {
    fn default() -> Self {
        Self {
            fill: Some(Rgba::new(37, 99, 235, 96)),
            stroke: Some(Rgba::new(30, 64, 175, 255)),
            stroke_width: 2.0,
            point_radius: 5.0,
        }
    }
}

/// A styled collection of WGS84 geometries to draw onto the map canvas.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderLayer {
    pub geometries: Vec<Geometry>,
    pub style: LayerStyle,
}

/// A circular badge marker with optional short label (e.g. `"1"`, `"A"`, `"S"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapMarker {
    pub coord: Coord,
    pub label: Option<String>,
    pub color: Rgba,
    pub radius: f32,
}

impl MapMarker {
    pub fn new(coord: Coord, label: impl Into<Option<String>>, color: Rgba) -> Self {
        Self {
            coord,
            label: label.into(),
            color,
            radius: 12.0,
        }
    }
}

/// A single entry displayed in the optional top-right legend card.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegendItem {
    pub title: String,
    pub color: Rgba,
}

/// Scale bar measurement unit system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleBarUnit {
    Imperial,
    Metric,
}

/// Decoded RGBA raster basemap tile at slippy coordinate `coord` composited behind vector layers.
#[derive(Debug, Clone)]
pub struct BasemapTile {
    pub coord: TileCoord,
    pub width: u32,
    pub height: u32,
    /// Straight (unpremultiplied) RGBA pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

impl BasemapTile {
    /// Decode a PNG tile payload into a [`BasemapTile`].
    pub fn from_png(coord: TileCoord, png_bytes: &[u8]) -> Result<Self, RenderError> {
        let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|e| RenderError::Png(e.to_string()))?;
        let mut buf = vec![
            0u8;
            reader
                .output_buffer_size()
                .ok_or_else(|| RenderError::Png("PNG output buffer size overflow".into()))?
        ];
        let info = reader
            .next_frame(&mut buf)
            .map_err(|e| RenderError::Png(e.to_string()))?;
        let raw = &buf[..info.buffer_size()];
        let rgba = match info.color_type {
            png::ColorType::Rgba => raw.to_vec(),
            png::ColorType::Rgb => {
                let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                for px in raw.as_chunks::<3>().0 {
                    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                for &g in raw {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            png::ColorType::GrayscaleAlpha => {
                let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                for px in raw.as_chunks::<2>().0 {
                    out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
                out
            }
            other => {
                return Err(RenderError::Png(format!(
                    "unsupported decoded PNG color type: {other:?}"
                )));
            }
        };
        Ok(Self {
            coord,
            width: info.width,
            height: info.height,
            rgba,
        })
    }
}

/// Complete static map scene combining optional basemap tiles, vector layers, markers,
/// legend items, scale bar, and attribution.
#[derive(Debug, Clone, Default)]
pub struct MapScene {
    pub basemap_tiles: Vec<BasemapTile>,
    pub layers: Vec<RenderLayer>,
    pub markers: Vec<MapMarker>,
    pub legend: Vec<LegendItem>,
    pub scale_bar: Option<ScaleBarUnit>,
    pub attribution: Option<String>,
}

/// Canvas configuration for static map rendering.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderOptions {
    pub width: u32,
    pub height: u32,
    pub padding_px: f32,
    pub background: Rgba,
    /// Optional explicit WGS84 viewport `[west, south, east, north]`; auto-fits all layers if `None`.
    pub viewport: Option<BBox>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            width: 800,
            height: 600,
            padding_px: 24.0,
            background: Rgba::new(248, 250, 252, 255),
            viewport: None,
        }
    }
}

struct Projector {
    min_x: f64,
    max_y: f64,
    scale: f64, // canvas pixels per Web Mercator meter
    offset_x: f64,
    offset_y: f64,
    center_lat: f64,
}

impl Projector {
    fn fit(
        layers: &[RenderLayer],
        markers: &[MapMarker],
        opts: &RenderOptions,
    ) -> Result<(Self, BBox), RenderError> {
        let bbox = if let Some(b) = opts.viewport {
            b
        } else {
            let mut acc: Option<BBox> = None;
            for layer in layers {
                for geom in &layer.geometries {
                    if let Ok(b) = geom.bbox() {
                        acc = Some(match acc {
                            Some(cur) => cur.union(b),
                            None => b,
                        });
                    }
                }
            }
            for m in markers {
                let mb = BBox {
                    min_x: m.coord[0],
                    min_y: m.coord[1],
                    max_x: m.coord[0],
                    max_y: m.coord[1],
                };
                acc = Some(match acc {
                    Some(cur) => cur.union(mb),
                    None => mb,
                });
            }
            acc.ok_or(RenderError::EmptyScene)?
        };

        let mut sw = Crs::WebMercator
            .forward([bbox.min_x, bbox.min_y])
            .unwrap_or([0.0, 0.0]);
        let mut ne = Crs::WebMercator
            .forward([bbox.max_x, bbox.max_y])
            .unwrap_or([0.0, 0.0]);
        // Pad single-point scenes to ~400m span so tiles & scale bar stay sensible
        if (ne[0] - sw[0]).abs() < 10.0 && (ne[1] - sw[1]).abs() < 10.0 {
            sw[0] -= 200.0;
            ne[0] += 200.0;
            sw[1] -= 200.0;
            ne[1] += 200.0;
        }

        let span_x = (ne[0] - sw[0]).max(1.0);
        let span_y = (ne[1] - sw[1]).max(1.0);
        let avail_w = (f64::from(opts.width) - 2.0 * f64::from(opts.padding_px)).max(1.0);
        let avail_h = (f64::from(opts.height) - 2.0 * f64::from(opts.padding_px)).max(1.0);
        let scale = (avail_w / span_x).min(avail_h / span_y);
        let draw_w = span_x * scale;
        let draw_h = span_y * scale;
        let offset_x = (f64::from(opts.width) - draw_w) * 0.5;
        let offset_y = (f64::from(opts.height) - draw_h) * 0.5;
        let center_lat = (bbox.min_y + bbox.max_y) * 0.5;

        // Compute full canvas WGS84 bbox (including padding / aspect letterbox)
        let full_sw_x = sw[0] - offset_x / scale;
        let full_ne_x = sw[0] + (f64::from(opts.width) - offset_x) / scale;
        let full_ne_y = ne[1] + offset_y / scale;
        let full_sw_y = ne[1] - (f64::from(opts.height) - offset_y) / scale;
        let ll_sw = Crs::WebMercator
            .inverse([full_sw_x, full_sw_y])
            .unwrap_or([bbox.min_x, bbox.min_y]);
        let ll_ne = Crs::WebMercator
            .inverse([full_ne_x, full_ne_y])
            .unwrap_or([bbox.max_x, bbox.max_y]);
        let full_bbox = BBox {
            min_x: ll_sw[0].clamp(-180.0, 180.0),
            min_y: ll_sw[1].clamp(-85.0, 85.0),
            max_x: ll_ne[0].clamp(-180.0, 180.0),
            max_y: ll_ne[1].clamp(-85.0, 85.0),
        };

        Ok((
            Self {
                min_x: sw[0],
                max_y: ne[1],
                scale,
                offset_x,
                offset_y,
                center_lat,
            },
            full_bbox,
        ))
    }

    fn project(&self, c: Coord) -> (f32, f32) {
        let merc = Crs::WebMercator.forward(c).unwrap_or([0.0, 0.0]);
        let px = self.offset_x + (merc[0] - self.min_x) * self.scale;
        let py = self.offset_y + (self.max_y - merc[1]) * self.scale;
        (px as f32, py as f32)
    }

    fn optimal_tile_zoom(&self, max_zoom: u8) -> u8 {
        // World Mercator circumference = 2 * PI * WGS84_A meters; zoom z has 256 * 2^z pixels.
        let world_m = 2.0 * std::f64::consts::PI * WGS84_A;
        let desired_tiles = (world_m * self.scale / 256.0).max(1.0);
        let z = desired_tiles.log2().ceil().clamp(0.0, f64::from(max_zoom)) as u8;
        z.min(max_zoom)
    }

    /// Ground meters per canvas pixel at `center_lat`.
    fn ground_meters_per_px(&self) -> f64 {
        self.center_lat.to_radians().cos().abs().max(0.05) / self.scale.max(1e-12)
    }
}

/// Compute the full canvas WGS84 bounds, optimal slippy-map zoom level, and XYZ [`TileCoord`]s
/// required to cover a static map canvas with raster basemap tiles.
pub fn required_basemap_tiles(
    layers: &[RenderLayer],
    markers: &[MapMarker],
    opts: &RenderOptions,
    max_zoom: u8,
) -> Result<(BBox, u8, Vec<TileCoord>), RenderError> {
    if opts.width == 0 || opts.height == 0 {
        return Err(RenderError::InvalidDimensions(opts.width, opts.height));
    }
    let (proj, full_bbox) = Projector::fit(layers, markers, opts)?;
    let zoom = proj.optimal_tile_zoom(max_zoom);
    let tiles = tiles_for_bbox(
        [
            full_bbox.min_x,
            full_bbox.min_y,
            full_bbox.max_x,
            full_bbox.max_y,
        ],
        zoom,
    );
    Ok((full_bbox, zoom, tiles))
}

/// Render layers into an anti-aliased RGBA PNG buffer.
pub fn render_png(layers: &[RenderLayer], opts: &RenderOptions) -> Result<Vec<u8>, RenderError> {
    let scene = MapScene {
        layers: layers.to_vec(),
        ..MapScene::default()
    };
    render_scene_png(&scene, opts)
}

/// Render a full [`MapScene`] (basemap tiles, vector layers, markers, scale bar, legend,
/// attribution) into an anti-aliased RGBA PNG buffer.
pub fn render_scene_png(scene: &MapScene, opts: &RenderOptions) -> Result<Vec<u8>, RenderError> {
    if opts.width == 0 || opts.height == 0 {
        return Err(RenderError::InvalidDimensions(opts.width, opts.height));
    }
    let (proj, _) = Projector::fit(&scene.layers, &scene.markers, opts)?;
    let mut pixmap = Pixmap::new(opts.width, opts.height)
        .ok_or(RenderError::InvalidDimensions(opts.width, opts.height))?;
    pixmap.fill(opts.background.to_skia());

    // 1. Composite raster basemap tiles
    for tile in &scene.basemap_tiles {
        draw_basemap_tile(&mut pixmap, tile, &proj);
    }

    // 2. Vector layers
    for layer in &scene.layers {
        for geom in &layer.geometries {
            draw_geometry_skia(&mut pixmap, geom, &layer.style, &proj);
        }
    }

    // 3. Numbered / lettered badge markers
    for marker in &scene.markers {
        draw_marker_skia(&mut pixmap, marker, &proj);
    }

    // 4. Chrome overlays (scale bar, legend, attribution)
    if let Some(unit) = scene.scale_bar {
        draw_scale_bar_skia(&mut pixmap, &proj, unit);
    }
    if !scene.legend.is_empty() {
        draw_legend_skia(&mut pixmap, &scene.legend);
    }
    if let Some(ref attr) = scene.attribution
        && !attr.trim().is_empty()
    {
        draw_attribution_skia(&mut pixmap, attr.trim());
    }

    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, opts.width, opts.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc
        .write_header()
        .map_err(|e| RenderError::Png(e.to_string()))?;
    // Unpremultiply tiny-skia premultiplied RGBA into straight RGBA for PNG.
    let mut straight = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.pixels() {
        let c = px.demultiply();
        straight.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    writer
        .write_image_data(&straight)
        .map_err(|e| RenderError::Png(e.to_string()))?;
    drop(writer);
    Ok(out)
}

fn draw_basemap_tile(pixmap: &mut Pixmap, tile: &BasemapTile, proj: &Projector) {
    if tile.width == 0
        || tile.height == 0
        || tile.rgba.len() != (tile.width * tile.height * 4) as usize
    {
        return;
    }
    let Some(size) = IntSize::from_wh(tile.width, tile.height) else {
        return;
    };
    let mut tile_pm = match Pixmap::new(size.width(), size.height()) {
        Some(pm) => pm,
        None => return,
    };
    for (dst, src) in tile_pm
        .pixels_mut()
        .iter_mut()
        .zip(tile.rgba.as_chunks::<4>().0)
    {
        let a = src[3];
        let premul = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        if let Some(p) = PremultipliedColorU8::from_rgba(premul(src[0]), premul(src[1]), premul(src[2]), a)
        {
            *dst = p;
        }
    }
    let tb = tile.coord.bounds_wgs84(); // [west, south, east, north]
    let (x0, y0) = proj.project([tb[0], tb[3]]); // NW corner
    let (x1, y1) = proj.project([tb[2], tb[1]]); // SE corner
    let sx = (x1 - x0) / tile.width as f32;
    let sy = (y1 - y0) / tile.height as f32;
    if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
        return;
    }
    let transform = Transform::from_row(sx, 0.0, 0.0, sy, x0, y0);
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    pixmap.draw_pixmap(0, 0, tile_pm.as_ref(), &paint, transform, None);
}

fn draw_marker_skia(pixmap: &mut Pixmap, marker: &MapMarker, proj: &Projector) {
    let (x, y) = proj.project(marker.coord);
    let r = marker.radius.max(5.0);
    let Some(circle) = PathBuilder::from_circle(x, y, r) else {
        return;
    };
    let mut fill_paint = Paint::default();
    fill_paint.set_color(marker.color.to_skia());
    fill_paint.anti_alias = true;
    pixmap.fill_path(
        &circle,
        &fill_paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    let mut ring_paint = Paint::default();
    ring_paint.set_color(Color::WHITE);
    ring_paint.anti_alias = true;
    let stroke = Stroke {
        width: 2.0,
        ..Stroke::default()
    };
    pixmap.stroke_path(&circle, &ring_paint, &stroke, Transform::identity(), None);

    if let Some(ref label) = marker.label {
        let text = label.trim();
        if !text.is_empty() {
            let scale = if r >= 14.0 { 2 } else { 1 };
            let tw = font::text_width(text, scale) as f32;
            let th = font::text_height(scale) as f32;
            font::draw_text(
                pixmap,
                text,
                (x - tw * 0.5).round() as i32,
                (y - th * 0.5).round() as i32,
                scale,
                Color::WHITE,
            );
        }
    }
}

fn compute_scale_bar(proj: &Projector, unit: ScaleBarUnit, max_px: f64) -> (f32, String) {
    let m_per_px = proj.ground_meters_per_px();
    let max_m = m_per_px * max_px;
    match unit {
        ScaleBarUnit::Imperial => {
            let max_ft = max_m * 3.280_839_895;
            let candidates_ft: &[(f64, &str)] = &[
                (50.0, "50 ft"),
                (100.0, "100 ft"),
                (250.0, "250 ft"),
                (500.0, "500 ft"),
                (1000.0, "1000 ft"),
                (1320.0, "0.25 mi"),
                (2640.0, "0.5 mi"),
                (5280.0, "1 mi"),
                (10_560.0, "2 mi"),
                (26_400.0, "5 mi"),
                (52_800.0, "10 mi"),
                (132_000.0, "25 mi"),
                (264_000.0, "50 mi"),
                (528_000.0, "100 mi"),
            ];
            let (chosen_ft, label) = candidates_ft
                .iter()
                .rev()
                .find(|(ft, _)| *ft <= max_ft)
                .copied()
                .unwrap_or(candidates_ft[0]);
            let px = ((chosen_ft / 3.280_839_895) / m_per_px).clamp(24.0, max_px) as f32;
            (px, label.to_owned())
        }
        ScaleBarUnit::Metric => {
            let candidates_m: &[(f64, &str)] = &[
                (20.0, "20 m"),
                (50.0, "50 m"),
                (100.0, "100 m"),
                (250.0, "250 m"),
                (500.0, "500 m"),
                (1000.0, "1 km"),
                (2000.0, "2 km"),
                (5000.0, "5 km"),
                (10_000.0, "10 km"),
                (25_000.0, "25 km"),
                (50_000.0, "50 km"),
                (100_000.0, "100 km"),
            ];
            let (chosen_m, label) = candidates_m
                .iter()
                .rev()
                .find(|(m, _)| *m <= max_m)
                .copied()
                .unwrap_or(candidates_m[0]);
            let px = (chosen_m / m_per_px).clamp(24.0, max_px) as f32;
            (px, label.to_owned())
        }
    }
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Color) {
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

fn draw_scale_bar_skia(pixmap: &mut Pixmap, proj: &Projector, unit: ScaleBarUnit) {
    let max_bar = (pixmap.width() as f64 * 0.25).clamp(60.0, 180.0);
    let (bar_px, label) = compute_scale_bar(proj, unit, max_bar);
    let pad = 8.0;
    let box_w = bar_px.max(font::text_width(&label, 1) as f32) + pad * 2.0;
    let box_h = 26.0;
    let bx = 12.0;
    let by = (pixmap.height() as f32 - box_h - 12.0).max(4.0);

    fill_rect(pixmap, bx, by, box_w, box_h, Color::from_rgba8(255, 255, 255, 224));
    let bar_x = bx + pad;
    let bar_y = by + box_h - 8.0;
    let ink = Color::from_rgba8(15, 23, 42, 255);
    fill_rect(pixmap, bar_x, bar_y, bar_px, 2.0, ink);
    fill_rect(pixmap, bar_x, bar_y - 4.0, 2.0, 6.0, ink);
    fill_rect(pixmap, bar_x + bar_px - 2.0, bar_y - 4.0, 2.0, 6.0, ink);
    font::draw_text(pixmap, &label, bar_x as i32, (by + 5.0) as i32, 1, ink);
}

fn draw_legend_skia(pixmap: &mut Pixmap, legend: &[LegendItem]) {
    let pad = 8.0;
    let row_h = 16.0;
    let swatch = 10.0;
    let max_text_w = legend
        .iter()
        .map(|item| font::text_width(&item.title, 1) as f32)
        .fold(0.0f32, f32::max);
    let box_w = pad * 2.0 + swatch + 6.0 + max_text_w;
    let box_h = pad * 2.0 + row_h * legend.len() as f32;
    let bx = (pixmap.width() as f32 - box_w - 12.0).max(4.0);
    let by = 12.0;

    fill_rect(pixmap, bx, by, box_w, box_h, Color::from_rgba8(255, 255, 255, 230));
    let ink = Color::from_rgba8(15, 23, 42, 255);
    for (i, item) in legend.iter().enumerate() {
        let ry = by + pad + i as f32 * row_h;
        fill_rect(pixmap, bx + pad, ry + 2.0, swatch, swatch, item.color.to_skia());
        font::draw_text(
            pixmap,
            &item.title,
            (bx + pad + swatch + 6.0) as i32,
            (ry + 3.0) as i32,
            1,
            ink,
        );
    }
}

fn draw_attribution_skia(pixmap: &mut Pixmap, attr: &str) {
    let pad_x = 6.0;
    let pad_y = 4.0;
    let tw = font::text_width(attr, 1) as f32;
    let th = font::text_height(1) as f32;
    let box_w = tw + pad_x * 2.0;
    let box_h = th + pad_y * 2.0;
    let bx = (pixmap.width() as f32 - box_w - 8.0).max(4.0);
    let by = (pixmap.height() as f32 - box_h - 8.0).max(4.0);
    fill_rect(pixmap, bx, by, box_w, box_h, Color::from_rgba8(255, 255, 255, 215));
    font::draw_text(
        pixmap,
        attr,
        (bx + pad_x) as i32,
        (by + pad_y) as i32,
        1,
        Color::from_rgba8(51, 65, 85, 255),
    );
}

fn draw_geometry_skia(pixmap: &mut Pixmap, geom: &Geometry, style: &LayerStyle, proj: &Projector) {
    match geom {
        Geometry::Point(c) => draw_point_skia(pixmap, *c, style, proj),
        Geometry::MultiPoint(pts) => {
            for &c in pts {
                draw_point_skia(pixmap, c, style, proj);
            }
        }
        Geometry::LineString(pts) => draw_line_skia(pixmap, pts, style, proj),
        Geometry::MultiLineString(lines) => {
            for l in lines {
                draw_line_skia(pixmap, l, style, proj);
            }
        }
        Geometry::Polygon { exterior, holes } => {
            draw_polygon_skia(pixmap, exterior, holes, style, proj);
        }
        Geometry::MultiPolygon(polys) => {
            for p in polys {
                draw_polygon_skia(pixmap, &p.exterior, &p.holes, style, proj);
            }
        }
        Geometry::GeometryCollection(geoms) => {
            for g in geoms {
                draw_geometry_skia(pixmap, g, style, proj);
            }
        }
    }
}

fn draw_point_skia(pixmap: &mut Pixmap, c: Coord, style: &LayerStyle, proj: &Projector) {
    let (x, y) = proj.project(c);
    let Some(path) = PathBuilder::from_circle(x, y, style.point_radius.max(1.0)) else {
        return;
    };
    if let Some(fill) = style.fill {
        let mut paint = Paint::default();
        paint.set_color(fill.to_skia());
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    if let Some(stroke_col) = style.stroke {
        let mut paint = Paint::default();
        paint.set_color(stroke_col.to_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: style.stroke_width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_line_skia(pixmap: &mut Pixmap, pts: &[Coord], style: &LayerStyle, proj: &Projector) {
    if pts.len() < 2 {
        return;
    }
    let Some(stroke_col) = style.stroke.or(style.fill) else {
        return;
    };
    let mut pb = PathBuilder::new();
    let (x0, y0) = proj.project(pts[0]);
    pb.move_to(x0, y0);
    for &c in &pts[1..] {
        let (x, y) = proj.project(c);
        pb.line_to(x, y);
    }
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(stroke_col.to_skia());
    paint.anti_alias = true;
    let stroke = Stroke {
        width: style.stroke_width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn draw_polygon_skia(
    pixmap: &mut Pixmap,
    exterior: &[Coord],
    holes: &[Vec<Coord>],
    style: &LayerStyle,
    proj: &Projector,
) {
    let mut pb = PathBuilder::new();
    let push_ring = |pb: &mut PathBuilder, ring: &[Coord]| {
        if ring.len() < 3 {
            return;
        }
        let (x0, y0) = proj.project(ring[0]);
        pb.move_to(x0, y0);
        for &c in &ring[1..] {
            let (x, y) = proj.project(c);
            pb.line_to(x, y);
        }
        pb.close();
    };
    push_ring(&mut pb, exterior);
    for hole in holes {
        push_ring(&mut pb, hole);
    }
    let Some(path) = pb.finish() else {
        return;
    };
    if let Some(fill) = style.fill {
        let mut paint = Paint::default();
        paint.set_color(fill.to_skia());
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
    }
    if let Some(stroke_col) = style.stroke {
        let mut paint = Paint::default();
        paint.set_color(stroke_col.to_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: style.stroke_width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// Render layers into a self-contained crisp SVG document.
pub fn render_svg(layers: &[RenderLayer], opts: &RenderOptions) -> Result<String, RenderError> {
    let scene = MapScene {
        layers: layers.to_vec(),
        ..MapScene::default()
    };
    render_scene_svg(&scene, opts)
}

/// Render a full [`MapScene`] (vector layers, numbered markers, scale bar, legend, attribution)
/// into a crisp self-contained SVG document.
pub fn render_scene_svg(scene: &MapScene, opts: &RenderOptions) -> Result<String, RenderError> {
    if opts.width == 0 || opts.height == 0 {
        return Err(RenderError::InvalidDimensions(opts.width, opts.height));
    }
    let (proj, _) = Projector::fit(&scene.layers, &scene.markers, opts)?;
    let mut svg = String::new();
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}">"#,
        opts.width, opts.height, opts.width, opts.height
    );
    let _ = writeln!(
        svg,
        r#"  <rect width="100%" height="100%" fill="{}" fill-opacity="{:.3}"/>"#,
        opts.background.to_svg_hex(),
        opts.background.opacity_f32()
    );
    for layer in &scene.layers {
        for geom in &layer.geometries {
            write_geometry_svg(&mut svg, geom, &layer.style, &proj);
        }
    }
    for marker in &scene.markers {
        let (x, y) = proj.project(marker.coord);
        let _ = writeln!(
            svg,
            r##"  <circle cx="{x:.2}" cy="{y:.2}" r="{:.2}" fill="{}" stroke="#ffffff" stroke-width="2"/>"##,
            marker.radius.max(5.0),
            marker.color.to_svg_hex()
        );
        if let Some(ref label) = marker.label {
            let text = xml_escape(label.trim());
            if !text.is_empty() {
                let _ = writeln!(
                    svg,
                    r##"  <text x="{x:.2}" y="{:.2}" text-anchor="middle" font-family="sans-serif" font-size="11" font-weight="700" fill="#ffffff">{text}</text>"##,
                    y + 4.0
                );
            }
        }
    }
    if let Some(unit) = scene.scale_bar {
        let max_bar = (f64::from(opts.width) * 0.25).clamp(60.0, 180.0);
        let (bar_px, label) = compute_scale_bar(&proj, unit, max_bar);
        let by = (f64::from(opts.height) - 38.0).max(4.0);
        let _ = writeln!(
            svg,
            r##"  <g font-family="sans-serif" font-size="11"><rect x="12" y="{by:.1}" width="{:.1}" height="26" rx="4" fill="#ffffff" fill-opacity="0.88"/><line x1="20" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="#0f172a" stroke-width="2"/><text x="20" y="{:.1}" fill="#0f172a">{}</text></g>"##,
            bar_px + 16.0,
            by + 19.0,
            20.0 + bar_px,
            by + 19.0,
            by + 13.0,
            xml_escape(&label)
        );
    }
    if !scene.legend.is_empty() {
        let row_h = 18.0;
        let box_h = 16.0 + row_h * scene.legend.len() as f64;
        let box_w = 160.0;
        let bx = (f64::from(opts.width) - box_w - 12.0).max(4.0);
        let _ = writeln!(
            svg,
            r##"  <g font-family="sans-serif" font-size="11"><rect x="{bx:.1}" y="12" width="{box_w:.1}" height="{box_h:.1}" rx="4" fill="#ffffff" fill-opacity="0.9"/>"##
        );
        for (i, item) in scene.legend.iter().enumerate() {
            let ry = 20.0 + i as f64 * row_h;
            let _ = writeln!(
                svg,
                r##"    <rect x="{:.1}" y="{ry:.1}" width="10" height="10" fill="{}"/><text x="{:.1}" y="{:.1}" fill="#0f172a">{}</text>"##,
                bx + 8.0,
                item.color.to_svg_hex(),
                bx + 24.0,
                ry + 9.0,
                xml_escape(&item.title)
            );
        }
        svg.push_str("  </g>\n");
    }
    if let Some(ref attr) = scene.attribution
        && !attr.trim().is_empty()
    {
        let _ = writeln!(
            svg,
            r##"  <text x="{}" y="{}" text-anchor="end" font-family="sans-serif" font-size="10" fill="#334155">{}</text>"##,
            opts.width.saturating_sub(10),
            opts.height.saturating_sub(10),
            xml_escape(attr.trim())
        );
    }
    svg.push_str("</svg>\n");
    Ok(svg)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn write_geometry_svg(out: &mut String, geom: &Geometry, style: &LayerStyle, proj: &Projector) {
    let fill_attr = match style.fill {
        Some(c) => format!(
            r#"fill="{}" fill-opacity="{:.3}""#,
            c.to_svg_hex(),
            c.opacity_f32()
        ),
        None => r#"fill="none""#.into(),
    };
    let stroke_attr = match style.stroke {
        Some(c) => format!(
            r#"stroke="{}" stroke-opacity="{:.3}" stroke-width="{:.2}""#,
            c.to_svg_hex(),
            c.opacity_f32(),
            style.stroke_width
        ),
        None => r#"stroke="none""#.into(),
    };
    match geom {
        Geometry::Point(c) => {
            let (x, y) = proj.project(*c);
            let _ = writeln!(
                out,
                r#"  <circle cx="{x:.2}" cy="{y:.2}" r="{:.2}" {fill_attr} {stroke_attr}/>"#,
                style.point_radius
            );
        }
        Geometry::MultiPoint(pts) => {
            for &c in pts {
                write_geometry_svg(out, &Geometry::Point(c), style, proj);
            }
        }
        Geometry::LineString(pts) if pts.len() >= 2 => {
            let mut d = String::new();
            for (i, &c) in pts.iter().enumerate() {
                let (x, y) = proj.project(c);
                let _ = write!(d, "{}{x:.2},{y:.2} ", if i == 0 { "M" } else { "L" });
            }
            let _ = writeln!(
                out,
                r#"  <path d="{}" fill="none" {stroke_attr}/>"#,
                d.trim()
            );
        }
        Geometry::MultiLineString(lines) => {
            for l in lines {
                write_geometry_svg(out, &Geometry::LineString(l.clone()), style, proj);
            }
        }
        Geometry::Polygon { exterior, holes } => {
            let mut d = String::new();
            for ring in std::iter::once(exterior).chain(holes.iter()) {
                if ring.len() < 3 {
                    continue;
                }
                for (i, &c) in ring.iter().enumerate() {
                    let (x, y) = proj.project(c);
                    let _ = write!(d, "{}{x:.2},{y:.2} ", if i == 0 { "M" } else { "L" });
                }
                d.push_str("Z ");
            }
            let _ = writeln!(
                out,
                r#"  <path d="{}" fill-rule="evenodd" {fill_attr} {stroke_attr}/>"#,
                d.trim()
            );
        }
        Geometry::MultiPolygon(polys) => {
            for p in polys {
                write_geometry_svg(
                    out,
                    &Geometry::Polygon {
                        exterior: p.exterior.clone(),
                        holes: p.holes.clone(),
                    },
                    style,
                    proj,
                );
            }
        }
        Geometry::GeometryCollection(geoms) => {
            for g in geoms {
                write_geometry_svg(out, g, style, proj);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_png_and_svg_for_parcel_and_pin() {
        let parcel = Geometry::from_wkt(
            "POLYGON ((-97.750 30.260, -97.740 30.260, -97.740 30.270, -97.750 30.270, -97.750 30.260))",
        )
        .unwrap();
        let pin = Geometry::Point([-97.745, 30.265]);
        let layers = vec![
            RenderLayer {
                geometries: vec![parcel],
                style: LayerStyle::default(),
            },
            RenderLayer {
                geometries: vec![pin],
                style: LayerStyle {
                    fill: Rgba::from_hex("#e5322d"),
                    stroke: Rgba::from_hex("#ffffff"),
                    stroke_width: 2.0,
                    point_radius: 6.0,
                },
            },
        ];
        let opts = RenderOptions {
            width: 256,
            height: 256,
            ..RenderOptions::default()
        };

        let png_bytes = render_png(&layers, &opts).expect("render_png");
        assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");

        let svg = render_svg(&layers, &opts).expect("render_svg");
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("<path "));
        assert!(svg.contains("<circle "));
    }

    #[test]
    fn renders_scene_with_basemap_tiles_markers_legend_and_scale_bar() {
        let parcel = Geometry::from_wkt(
            "POLYGON ((-97.750 30.260, -97.740 30.260, -97.740 30.270, -97.750 30.270, -97.750 30.260))",
        )
        .unwrap();
        let layers = vec![RenderLayer {
            geometries: vec![parcel],
            style: LayerStyle::default(),
        }];
        let markers = vec![MapMarker::new(
            [-97.745, 30.265],
            Some("1".into()),
            Rgba::new(220, 38, 38, 255),
        )];
        let opts = RenderOptions {
            width: 480,
            height: 320,
            ..RenderOptions::default()
        };
        let (_bbox, zoom, coords) =
            required_basemap_tiles(&layers, &markers, &opts, 16).expect("required tiles");
        assert!((10..=16).contains(&zoom));
        assert!(!coords.is_empty());

        // Synthesize solid dark-green 16x16 basemap tiles for every required coord
        let tiles: Vec<BasemapTile> = coords
            .into_iter()
            .map(|coord| BasemapTile {
                coord,
                width: 16,
                height: 16,
                rgba: [34, 84, 61, 255].repeat(16 * 16),
            })
            .collect();

        let scene = MapScene {
            basemap_tiles: tiles,
            layers,
            markers,
            legend: vec![LegendItem {
                title: "Subject Parcel".into(),
                color: Rgba::new(37, 99, 235, 255),
            }],
            scale_bar: Some(ScaleBarUnit::Imperial),
            attribution: Some("Kanu Map".into()),
        };

        let png_bytes = render_scene_png(&scene, &opts).expect("scene png");
        assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert!(png_bytes.len() > 1000);

        let svg = render_scene_svg(&scene, &opts).expect("scene svg");
        assert!(svg.contains("Subject Parcel"));
        assert!(svg.contains("Kanu Map"));
        assert!(svg.contains(">1<"));
    }
}
