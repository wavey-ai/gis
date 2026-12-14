//! Pure-Rust headless static map renderer producing anti-aliased PNGs (`tiny-skia`)
//! and crisp SVGs from WGS84 geometries. Zero headless browser or C graphics libraries.

use gis_ops::{BBox, Coord, Geometry};
use gis_proj::Crs;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use thiserror::Error;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

/// Error returned while rendering a map snapshot.
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("invalid canvas dimensions {0}x{1}")]
    InvalidDimensions(u32, u32),
    #[error("scene has no geometries to fit viewport")]
    EmptyScene,
    #[error("PNG encoding error: {0}")]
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
    scale: f64,
    offset_x: f64,
    offset_y: f64,
}

impl Projector {
    fn fit(layers: &[RenderLayer], opts: &RenderOptions) -> Result<Self, RenderError> {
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
            acc.ok_or(RenderError::EmptyScene)?
        };

        let sw = Crs::WebMercator
            .forward([bbox.min_x, bbox.min_y])
            .unwrap_or([0.0, 0.0]);
        let ne = Crs::WebMercator
            .forward([bbox.max_x, bbox.max_y])
            .unwrap_or([0.0, 0.0]);

        let span_x = (ne[0] - sw[0]).max(1.0);
        let span_y = (ne[1] - sw[1]).max(1.0);
        let avail_w = (f64::from(opts.width) - 2.0 * f64::from(opts.padding_px)).max(1.0);
        let avail_h = (f64::from(opts.height) - 2.0 * f64::from(opts.padding_px)).max(1.0);
        let scale = (avail_w / span_x).min(avail_h / span_y);
        let draw_w = span_x * scale;
        let draw_h = span_y * scale;
        let offset_x = (f64::from(opts.width) - draw_w) * 0.5;
        let offset_y = (f64::from(opts.height) - draw_h) * 0.5;

        Ok(Self {
            min_x: sw[0],
            max_y: ne[1],
            scale,
            offset_x,
            offset_y,
        })
    }

    fn project(&self, c: Coord) -> (f32, f32) {
        let merc = Crs::WebMercator.forward(c).unwrap_or([0.0, 0.0]);
        let px = self.offset_x + (merc[0] - self.min_x) * self.scale;
        let py = self.offset_y + (self.max_y - merc[1]) * self.scale;
        (px as f32, py as f32)
    }
}

/// Render layers into an anti-aliased RGBA PNG buffer.
pub fn render_png(layers: &[RenderLayer], opts: &RenderOptions) -> Result<Vec<u8>, RenderError> {
    if opts.width == 0 || opts.height == 0 {
        return Err(RenderError::InvalidDimensions(opts.width, opts.height));
    }
    let proj = Projector::fit(layers, opts)?;
    let mut pixmap = Pixmap::new(opts.width, opts.height)
        .ok_or(RenderError::InvalidDimensions(opts.width, opts.height))?;
    pixmap.fill(opts.background.to_skia());

    for layer in layers {
        for geom in &layer.geometries {
            draw_geometry_skia(&mut pixmap, geom, &layer.style, &proj);
        }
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
    if opts.width == 0 || opts.height == 0 {
        return Err(RenderError::InvalidDimensions(opts.width, opts.height));
    }
    let proj = Projector::fit(layers, opts)?;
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
    for layer in layers {
        for geom in &layer.geometries {
            write_geometry_svg(&mut svg, geom, &layer.style, &proj);
        }
    }
    svg.push_str("</svg>\n");
    Ok(svg)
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
}
