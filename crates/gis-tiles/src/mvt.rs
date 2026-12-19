//! Spec-compliant Mapbox Vector Tiles (MVT v2.1) protobuf encoder, decoder, clipper,
//! and GeoJSON-to-PMTiles tiler.
//!
//! Hand-written zero-`protoc` protobuf wire codec supporting Points, LineStrings,
//! Polygons (with exterior/interior rings), feature IDs, Web Mercator projection,
//! tile-bounds clipping with buffer, MVT v2.1 winding enforcement, and typed property values.

use crate::TileError;
use crate::pmtiles::{PMTilesBuilder, TileCompression, TileType};
use gis_ops::{BBox, BooleanOp, Coord, Geometry, PolygonData, SpatialIndex, boolean_op, make_valid};
use gis_proj::{TileCoord, WEB_MERCATOR_MAX_LAT, tiles_for_bbox};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f64::consts::PI;

/// Default MVT tile extent (`4096` units per tile edge per MVT v2.1 spec).
pub const DEFAULT_EXTENT: u32 = 4096;

/// Default tile buffer in extent units (`64` units = ~1.56% around each edge).
pub const DEFAULT_BUFFER: i32 = 64;

/// Options controlling geometry projection, clipping, and simplification into MVT tile space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileEncodeOptions {
    pub extent: u32,
    pub buffer: i32,
    /// Optional Douglas-Peucker simplification tolerance in tile extent units (0.0 disables).
    pub simplify_tolerance: f64,
}

impl Default for TileEncodeOptions {
    fn default() -> Self {
        Self {
            extent: DEFAULT_EXTENT,
            buffer: DEFAULT_BUFFER,
            simplify_tolerance: 0.5,
        }
    }
}

/// Typed MVT feature property value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MvtValue {
    String(String),
    Float(f32),
    Double(f64),
    Int(i64),
    Uint(u64),
    Bool(bool),
}

/// Geometry type tag in MVT v2.1 (`GeomType` enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MvtGeomType {
    Unknown = 0,
    Point = 1,
    LineString = 2,
    Polygon = 3,
}

/// A single decoded/encodable MVT feature in tile-local integer coordinates `[0..extent]`.
#[derive(Debug, Clone, PartialEq)]
pub struct MvtFeature {
    pub id: Option<u64>,
    pub geom_type: MvtGeomType,
    /// Raw MVT command/parameter integer stream (MoveTo=1, LineTo=2, ClosePath=7).
    pub geometry: Vec<u32>,
    pub properties: BTreeMap<String, MvtValue>,
}

/// A single MVT layer.
#[derive(Debug, Clone, PartialEq)]
pub struct MvtLayer {
    pub name: String,
    pub version: u32,
    pub extent: u32,
    pub features: Vec<MvtFeature>,
}

/// A complete MVT tile containing zero or more named layers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MvtTile {
    pub layers: Vec<MvtLayer>,
}

/// Project WGS84 `[lon, lat]` into floating-point Web Mercator tile coordinates `[0..extent]`.
#[inline]
pub fn lon_lat_to_tile_px(c: Coord, tile: TileCoord, extent: u32) -> [f64; 2] {
    let n = f64::from(1u32 << tile.z);
    let ext = f64::from(extent);
    let x_global = (c[0] + 180.0) / 360.0 * n;
    let lat_rad = c[1]
        .clamp(-WEB_MERCATOR_MAX_LAT, WEB_MERCATOR_MAX_LAT)
        .to_radians();
    let y_global = (1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / PI) * 0.5 * n;
    [
        (x_global - f64::from(tile.x)) * ext,
        (y_global - f64::from(tile.y)) * ext,
    ]
}

/// Unproject floating-point Web Mercator tile coordinates `[0..extent]` back to WGS84 `[lon, lat]`.
#[inline]
pub fn tile_px_to_lon_lat(px: [f64; 2], tile: TileCoord, extent: u32) -> Coord {
    let n = f64::from(1u32 << tile.z);
    let ext = f64::from(extent);
    let x_global = f64::from(tile.x) + px[0] / ext;
    let y_global = f64::from(tile.y) + px[1] / ext;
    let lon = x_global / n * 360.0 - 180.0;
    let lat_rad = (PI * (1.0 - 2.0 * y_global / n)).sinh().atan();
    [lon, lat_rad.to_degrees()]
}

/// Project a WGS84 [`Geometry`] into a tile-local [`MvtFeature`] using default clipping & buffer.
pub fn feature_from_geometry(
    id: Option<u64>,
    geom: &Geometry,
    tile: TileCoord,
    extent: u32,
    properties: BTreeMap<String, MvtValue>,
) -> Option<MvtFeature> {
    feature_from_geometry_with_options(
        id,
        geom,
        tile,
        TileEncodeOptions {
            extent,
            ..TileEncodeOptions::default()
        },
        properties,
    )
}

/// Project, clip, simplify, and orient a WGS84 [`Geometry`] into an MVT v2.1 [`MvtFeature`].
pub fn feature_from_geometry_with_options(
    id: Option<u64>,
    geom: &Geometry,
    tile: TileCoord,
    opts: TileEncodeOptions,
    properties: BTreeMap<String, MvtValue>,
) -> Option<MvtFeature> {
    let ext_f = f64::from(opts.extent);
    let buf_f = f64::from(opts.buffer.max(0));
    let min_b = -buf_f;
    let max_b = ext_f + buf_f;

    match geom {
        Geometry::Point(c) => {
            let p = lon_lat_to_tile_px(*c, tile, opts.extent);
            if p[0] < min_b || p[0] > max_b || p[1] < min_b || p[1] > max_b {
                return None;
            }
            let (x, y) = (p[0].round() as i32, p[1].round() as i32);
            Some(MvtFeature {
                id,
                geom_type: MvtGeomType::Point,
                geometry: vec![cmd(1, 1), zigzag(x), zigzag(y)],
                properties,
            })
        }
        Geometry::MultiPoint(pts) => {
            let inside: Vec<(i32, i32)> = pts
                .iter()
                .map(|&c| lon_lat_to_tile_px(c, tile, opts.extent))
                .filter(|p| p[0] >= min_b && p[0] <= max_b && p[1] >= min_b && p[1] <= max_b)
                .map(|p| (p[0].round() as i32, p[1].round() as i32))
                .collect();
            if inside.is_empty() {
                return None;
            }
            let mut cmds = Vec::with_capacity(1 + inside.len() * 2);
            cmds.push(cmd(1, inside.len() as u32));
            let (mut cx, mut cy) = (0, 0);
            for (x, y) in inside {
                cmds.push(zigzag(x - cx));
                cmds.push(zigzag(y - cy));
                cx = x;
                cy = y;
            }
            Some(MvtFeature {
                id,
                geom_type: MvtGeomType::Point,
                geometry: cmds,
                properties,
            })
        }
        Geometry::LineString(pts) => {
            let mut cmds = Vec::new();
            let (mut cx, mut cy) = (0, 0);
            encode_clipped_line(pts, tile, opts, (min_b, max_b), &mut cx, &mut cy, &mut cmds);
            (!cmds.is_empty()).then_some(MvtFeature {
                id,
                geom_type: MvtGeomType::LineString,
                geometry: cmds,
                properties,
            })
        }
        Geometry::MultiLineString(lines) => {
            let mut cmds = Vec::new();
            let (mut cx, mut cy) = (0, 0);
            for line in lines {
                encode_clipped_line(line, tile, opts, (min_b, max_b), &mut cx, &mut cy, &mut cmds);
            }
            (!cmds.is_empty()).then_some(MvtFeature {
                id,
                geom_type: MvtGeomType::LineString,
                geometry: cmds,
                properties,
            })
        }
        Geometry::Polygon { .. } | Geometry::MultiPolygon(_) => {
            let tile_geom = project_poly_to_tile(geom, tile, opts.extent);
            let tile_geom = if opts.simplify_tolerance > 0.0 {
                tile_geom.simplify(opts.simplify_tolerance)
            } else {
                tile_geom
            };
            let clip_rect = Geometry::Polygon {
                exterior: vec![
                    [min_b, min_b],
                    [max_b, min_b],
                    [max_b, max_b],
                    [min_b, max_b],
                    [min_b, min_b],
                ],
                holes: Vec::new(),
            };
            let clipped = boolean_op(&tile_geom, &clip_rect, BooleanOp::Intersection);
            let mut cmds = Vec::new();
            let (mut cx, mut cy) = (0, 0);
            encode_clipped_polygons(&clipped, &mut cx, &mut cy, &mut cmds);
            (!cmds.is_empty()).then_some(MvtFeature {
                id,
                geom_type: MvtGeomType::Polygon,
                geometry: cmds,
                properties,
            })
        }
        _ => None,
    }
}

impl MvtFeature {
    /// Decode this MVT feature's command stream back into a WGS84 [`Geometry`].
    pub fn to_geometry(&self, tile: TileCoord, extent: u32) -> Result<Geometry, TileError> {
        let mut idx = 0usize;
        let g = &self.geometry;
        let (mut cx, mut cy) = (0i32, 0i32);

        match self.geom_type {
            MvtGeomType::Point => {
                let mut pts = Vec::new();
                while idx < g.len() {
                    let header = g[idx];
                    idx += 1;
                    let cmd_id = header & 0x7;
                    let count = (header >> 3) as usize;
                    if cmd_id != 1 {
                        return Err(TileError::Wire(format!(
                            "unexpected command {cmd_id} in MVT Point"
                        )));
                    }
                    for _ in 0..count {
                        let (dx, dy) = next_delta(g, &mut idx)?;
                        cx += dx;
                        cy += dy;
                        pts.push(tile_px_to_lon_lat(
                            [f64::from(cx), f64::from(cy)],
                            tile,
                            extent,
                        ));
                    }
                }
                match pts.len() {
                    0 => Err(TileError::Wire("empty MVT Point geometry".into())),
                    1 => Ok(Geometry::Point(pts[0])),
                    _ => Ok(Geometry::MultiPoint(pts)),
                }
            }
            MvtGeomType::LineString => {
                let mut lines: Vec<Vec<Coord>> = Vec::new();
                let mut current: Vec<Coord> = Vec::new();
                while idx < g.len() {
                    let header = g[idx];
                    idx += 1;
                    let cmd_id = header & 0x7;
                    let count = (header >> 3) as usize;
                    match cmd_id {
                        1 => {
                            if current.len() >= 2 {
                                lines.push(std::mem::take(&mut current));
                            } else {
                                current.clear();
                            }
                            for _ in 0..count {
                                let (dx, dy) = next_delta(g, &mut idx)?;
                                cx += dx;
                                cy += dy;
                                current.push(tile_px_to_lon_lat(
                                    [f64::from(cx), f64::from(cy)],
                                    tile,
                                    extent,
                                ));
                            }
                        }
                        2 => {
                            for _ in 0..count {
                                let (dx, dy) = next_delta(g, &mut idx)?;
                                cx += dx;
                                cy += dy;
                                current.push(tile_px_to_lon_lat(
                                    [f64::from(cx), f64::from(cy)],
                                    tile,
                                    extent,
                                ));
                            }
                        }
                        _ => {
                            return Err(TileError::Wire(format!(
                                "unexpected command {cmd_id} in MVT LineString"
                            )));
                        }
                    }
                }
                if current.len() >= 2 {
                    lines.push(current);
                }
                match lines.len() {
                    0 => Err(TileError::Wire("empty MVT LineString geometry".into())),
                    1 => Ok(Geometry::LineString(lines.pop().unwrap())),
                    _ => Ok(Geometry::MultiLineString(lines)),
                }
            }
            MvtGeomType::Polygon => {
                let mut raw_rings: Vec<Vec<(i32, i32)>> = Vec::new();
                let mut current: Vec<(i32, i32)> = Vec::new();
                while idx < g.len() {
                    let header = g[idx];
                    idx += 1;
                    let cmd_id = header & 0x7;
                    let count = (header >> 3) as usize;
                    match cmd_id {
                        1 => {
                            current.clear();
                            for _ in 0..count {
                                let (dx, dy) = next_delta(g, &mut idx)?;
                                cx += dx;
                                cy += dy;
                                current.push((cx, cy));
                            }
                        }
                        2 => {
                            for _ in 0..count {
                                let (dx, dy) = next_delta(g, &mut idx)?;
                                cx += dx;
                                cy += dy;
                                current.push((cx, cy));
                            }
                        }
                        7 => {
                            if current.len() >= 3 {
                                raw_rings.push(std::mem::take(&mut current));
                            } else {
                                current.clear();
                            }
                        }
                        _ => {
                            return Err(TileError::Wire(format!(
                                "unexpected command {cmd_id} in MVT Polygon"
                            )));
                        }
                    }
                }
                // Per MVT v2.1: positive shoelace area in Y-down space = exterior (CW on screen);
                // negative shoelace area = hole (CCW on screen) belonging to the preceding exterior.
                let mut polys: Vec<PolygonData> = Vec::new();
                for ring_px in raw_rings {
                    let area2 = signed_area_i32_2(&ring_px);
                    if area2 == 0 {
                        continue;
                    }
                    let mut coords: Vec<Coord> = ring_px
                        .iter()
                        .map(|&(x, y)| {
                            tile_px_to_lon_lat([f64::from(x), f64::from(y)], tile, extent)
                        })
                        .collect();
                    if let Some(&first) = coords.first() {
                        coords.push(first);
                    }
                    if area2 > 0 || polys.is_empty() {
                        polys.push(PolygonData {
                            exterior: coords,
                            holes: Vec::new(),
                        });
                    } else if let Some(last) = polys.last_mut() {
                        last.holes.push(coords);
                    }
                }
                match polys.len() {
                    0 => Err(TileError::Wire("empty MVT Polygon geometry".into())),
                    1 => {
                        let p = polys.pop().unwrap();
                        Ok(Geometry::Polygon {
                            exterior: p.exterior,
                            holes: p.holes,
                        })
                    }
                    _ => Ok(Geometry::MultiPolygon(polys)),
                }
            }
            MvtGeomType::Unknown => Err(TileError::Wire("unknown MVT geometry type".into())),
        }
    }
}

fn next_delta(g: &[u32], idx: &mut usize) -> Result<(i32, i32), TileError> {
    if *idx + 2 > g.len() {
        return Err(TileError::Wire("truncated MVT geometry parameters".into()));
    }
    let dx = unzigzag(g[*idx]);
    let dy = unzigzag(g[*idx + 1]);
    *idx += 2;
    Ok((dx, dy))
}

/// Convert a GeoJSON `properties` object into MVT-typed key/value properties.
pub fn json_props_to_mvt(props: &serde_json::Value) -> BTreeMap<String, MvtValue> {
    let mut out = BTreeMap::new();
    let Some(obj) = props.as_object() else {
        return out;
    };
    for (k, v) in obj {
        let mv = match v {
            serde_json::Value::String(s) => MvtValue::String(s.clone()),
            serde_json::Value::Bool(b) => MvtValue::Bool(*b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    MvtValue::Int(i)
                } else if let Some(u) = n.as_u64() {
                    MvtValue::Uint(u)
                } else if let Some(f) = n.as_f64() {
                    MvtValue::Double(f)
                } else {
                    continue;
                }
            }
            serde_json::Value::Null => continue,
            other => MvtValue::String(other.to_string()),
        };
        out.insert(k.clone(), mv);
    }
    out
}

/// Compile a GeoJSON `FeatureCollection` into a gzip-compressed, deduplicated PMTiles v3 vector
/// tile archive covering `min_zoom..=max_zoom` with TileJSON `vector_layers` metadata.
pub fn build_vector_pmtiles(
    geojson: &serde_json::Value,
    layer_name: &str,
    min_zoom: u8,
    max_zoom: u8,
    opts: TileEncodeOptions,
) -> Result<Vec<u8>, TileError> {
    let features_arr = geojson
        .get("features")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| TileError::PmTiles("GeoJSON must be a FeatureCollection".into()))?;

    struct ParsedFeature {
        id: Option<u64>,
        geom: Geometry,
        props: BTreeMap<String, MvtValue>,
        bbox: BBox,
    }

    let mut parsed: Vec<ParsedFeature> = Vec::with_capacity(features_arr.len());
    let mut field_types: BTreeMap<String, &'static str> = BTreeMap::new();

    for (idx, feat) in features_arr.iter().enumerate() {
        let Some(geom_val) = feat.get("geometry") else {
            continue;
        };
        let Ok(raw_geom) = Geometry::from_geojson(geom_val) else {
            continue;
        };
        let geom = if raw_geom.is_valid() {
            raw_geom
        } else {
            make_valid(&raw_geom)
        };
        let Ok(bbox) = geom.bbox() else {
            continue;
        };
        let props = feat
            .get("properties")
            .map(json_props_to_mvt)
            .unwrap_or_default();
        for (k, v) in &props {
            field_types.entry(k.clone()).or_insert(match v {
                MvtValue::String(_) => "String",
                MvtValue::Bool(_) => "Boolean",
                _ => "Number",
            });
        }
        let id = feat
            .get("id")
            .and_then(|v| v.as_u64().or_else(|| v.as_i64().and_then(|i| u64::try_from(i).ok())))
            .or(Some((idx + 1) as u64));
        parsed.push(ParsedFeature {
            id,
            geom,
            props,
            bbox,
        });
    }

    if parsed.is_empty() {
        return Err(TileError::PmTiles(
            "FeatureCollection contains no valid features".into(),
        ));
    }

    let mut global_bbox = parsed[0].bbox;
    for item in &parsed[1..] {
        global_bbox = global_bbox.union(item.bbox);
    }

    let index = SpatialIndex::bulk_load(
        parsed
            .iter()
            .enumerate()
            .map(|(i, item)| (item.bbox, i))
            .collect(),
    );

    let mut builder = PMTilesBuilder::new(TileType::Mvt)
        .with_tile_compression(TileCompression::Gzip)
        .with_metadata(serde_json::json!({
            "name": layer_name,
            "format": "pbf",
            "minzoom": min_zoom,
            "maxzoom": max_zoom,
            "bounds": [global_bbox.min_x, global_bbox.min_y, global_bbox.max_x, global_bbox.max_y],
            "vector_layers": [{
                "id": layer_name,
                "minzoom": min_zoom,
                "maxzoom": max_zoom,
                "fields": field_types,
            }]
        }));

    let clamped_max = max_zoom.max(min_zoom);
    for z in min_zoom..=clamped_max {
        let tiles = tiles_for_bbox(
            [
                global_bbox.min_x,
                global_bbox.min_y,
                global_bbox.max_x,
                global_bbox.max_y,
            ],
            z,
        );
        for tile_coord in tiles {
            let tb = tile_coord.bounds_wgs84();
            // Pad query box slightly to account for tile buffer
            let pad_x = (tb[2] - tb[0]) * (f64::from(opts.buffer.max(0)) / f64::from(opts.extent));
            let pad_y = (tb[3] - tb[1]) * (f64::from(opts.buffer.max(0)) / f64::from(opts.extent));
            let query_bbox = BBox {
                min_x: tb[0] - pad_x,
                min_y: tb[1] - pad_y,
                max_x: tb[2] + pad_x,
                max_y: tb[3] + pad_y,
            };
            let candidate_ids = index.query_bbox(query_bbox);
            if candidate_ids.is_empty() {
                continue;
            }
            let mut mvt_features = Vec::new();
            for &&feat_idx in &candidate_ids {
                let item = &parsed[feat_idx];
                if let Some(mf) = feature_from_geometry_with_options(
                    item.id,
                    &item.geom,
                    tile_coord,
                    opts,
                    item.props.clone(),
                ) {
                    mvt_features.push(mf);
                }
            }
            if !mvt_features.is_empty() {
                let tile = MvtTile {
                    layers: vec![MvtLayer {
                        name: layer_name.to_owned(),
                        version: 2,
                        extent: opts.extent,
                        features: mvt_features,
                    }],
                };
                builder.insert(tile_coord, encode_mvt(&tile));
            }
        }
    }

    builder.build()
}

fn project_poly_to_tile(geom: &Geometry, tile: TileCoord, extent: u32) -> Geometry {
    let map_ring = |ring: &[Coord]| -> Vec<Coord> {
        ring.iter()
            .map(|&c| lon_lat_to_tile_px(c, tile, extent))
            .collect()
    };
    match geom {
        Geometry::Polygon { exterior, holes } => Geometry::Polygon {
            exterior: map_ring(exterior),
            holes: holes.iter().map(|h| map_ring(h)).collect(),
        },
        Geometry::MultiPolygon(polys) => Geometry::MultiPolygon(
            polys
                .iter()
                .map(|p| PolygonData {
                    exterior: map_ring(&p.exterior),
                    holes: p.holes.iter().map(|h| map_ring(h)).collect(),
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn encode_clipped_polygons(
    geom: &Geometry,
    cx: &mut i32,
    cy: &mut i32,
    out: &mut Vec<u32>,
) {
    match geom {
        Geometry::Polygon { exterior, holes } => {
            // Exterior must be CW in Y-down tile space (positive signed area).
            if encode_tile_ring(exterior, true, cx, cy, out) {
                for hole in holes {
                    // Holes must be CCW in Y-down tile space (negative signed area).
                    encode_tile_ring(hole, false, cx, cy, out);
                }
            }
        }
        Geometry::MultiPolygon(polys) => {
            for p in polys {
                if encode_tile_ring(&p.exterior, true, cx, cy, out) {
                    for hole in &p.holes {
                        encode_tile_ring(hole, false, cx, cy, out);
                    }
                }
            }
        }
        Geometry::GeometryCollection(geoms) => {
            for g in geoms {
                encode_clipped_polygons(g, cx, cy, out);
            }
        }
        _ => {}
    }
}

fn encode_tile_ring(
    ring: &[Coord],
    positive_area: bool,
    cx: &mut i32,
    cy: &mut i32,
    out: &mut Vec<u32>,
) -> bool {
    let open = if ring.len() >= 2 && ring.first() == ring.last() {
        &ring[..ring.len() - 1]
    } else {
        ring
    };
    let mut pts: Vec<(i32, i32)> = Vec::with_capacity(open.len());
    for c in open {
        let p = (c[0].round() as i32, c[1].round() as i32);
        if pts.last().copied() != Some(p) {
            pts.push(p);
        }
    }
    if pts.len() >= 2 && pts.first() == pts.last() {
        pts.pop();
    }
    if pts.len() < 3 {
        return false;
    }
    let area2 = signed_area_i32_2(&pts);
    if area2 == 0 {
        return false;
    }
    if (positive_area && area2 < 0) || (!positive_area && area2 > 0) {
        pts.reverse();
    }
    emit_int_linestring(&pts, cx, cy, out);
    out.push(cmd(7, 1)); // ClosePath
    true
}

fn signed_area_i32_2(pts: &[(i32, i32)]) -> i64 {
    let n = pts.len();
    if n < 3 {
        return 0;
    }
    let mut sum = 0i64;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += i64::from(a.0) * i64::from(b.1) - i64::from(b.0) * i64::from(a.1);
    }
    sum
}

fn encode_clipped_line(
    pts: &[Coord],
    tile: TileCoord,
    opts: TileEncodeOptions,
    bounds: (f64, f64),
    cx: &mut i32,
    cy: &mut i32,
    out: &mut Vec<u32>,
) {
    let (min_b, max_b) = bounds;
    if pts.len() < 2 {
        return;
    }
    let px: Vec<[f64; 2]> = pts
        .iter()
        .map(|&c| lon_lat_to_tile_px(c, tile, opts.extent))
        .collect();
    let px = if opts.simplify_tolerance > 0.0 {
        match Geometry::LineString(px).simplify(opts.simplify_tolerance) {
            Geometry::LineString(v) => v,
            _ => Vec::new(),
        }
    } else {
        px
    };

    let mut runs: Vec<Vec<(i32, i32)>> = Vec::new();
    let mut current: Vec<(i32, i32)> = Vec::new();

    for w in px.windows(2) {
        if let Some((a, b)) = clip_segment_liang_barsky(w[0], w[1], min_b, min_b, max_b, max_b) {
            let ia = (a[0].round() as i32, a[1].round() as i32);
            let ib = (b[0].round() as i32, b[1].round() as i32);
            if current.last().copied() != Some(ia) {
                if current.len() >= 2 {
                    runs.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
                current.push(ia);
            }
            if current.last().copied() != Some(ib) {
                current.push(ib);
            }
        } else if current.len() >= 2 {
            runs.push(std::mem::take(&mut current));
        } else {
            current.clear();
        }
    }
    if current.len() >= 2 {
        runs.push(current);
    }

    for run in runs {
        if run.len() >= 2 {
            emit_int_linestring(&run, cx, cy, out);
        }
    }
}

fn clip_segment_liang_barsky(
    p0: [f64; 2],
    p1: [f64; 2],
    xmin: f64,
    ymin: f64,
    xmax: f64,
    ymax: f64,
) -> Option<([f64; 2], [f64; 2])> {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let checks = [
        (-dx, p0[0] - xmin),
        (dx, xmax - p0[0]),
        (-dy, p0[1] - ymin),
        (dy, ymax - p0[1]),
    ];
    for (p, q) in checks {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                if t > t1 {
                    return None;
                }
                t0 = t0.max(t);
            } else {
                if t < t0 {
                    return None;
                }
                t1 = t1.min(t);
            }
        }
    }
    Some((
        [p0[0] + t0 * dx, p0[1] + t0 * dy],
        [p0[0] + t1 * dx, p0[1] + t1 * dy],
    ))
}

fn emit_int_linestring(pts: &[(i32, i32)], cx: &mut i32, cy: &mut i32, out: &mut Vec<u32>) {
    let (x0, y0) = pts[0];
    out.push(cmd(1, 1));
    out.push(zigzag(x0 - *cx));
    out.push(zigzag(y0 - *cy));
    *cx = x0;
    *cy = y0;

    out.push(cmd(2, (pts.len() - 1) as u32));
    for &(x, y) in &pts[1..] {
        out.push(zigzag(x - *cx));
        out.push(zigzag(y - *cy));
        *cx = x;
        *cy = y;
    }
}

#[inline]
fn cmd(id: u32, count: u32) -> u32 {
    (id & 0x7) | (count << 3)
}

#[inline]
fn zigzag(n: i32) -> u32 {
    ((n << 1) ^ (n >> 31)) as u32
}

#[inline]
fn unzigzag(n: u32) -> i32 {
    ((n >> 1) as i32) ^ -((n & 1) as i32)
}

// ---------------------------------------------------------------------------
// Protobuf Wire Encoder / Decoder (MVT v2.1)
// ---------------------------------------------------------------------------

/// Encode an [`MvtTile`] into Mapbox Vector Tile v2.1 protobuf bytes.
pub fn encode_mvt(tile: &MvtTile) -> Vec<u8> {
    let mut out = Vec::new();
    for layer in &tile.layers {
        let layer_bytes = encode_layer(layer);
        write_bytes_field(&mut out, 3, &layer_bytes);
    }
    out
}

fn encode_layer(layer: &MvtLayer) -> Vec<u8> {
    let mut keys: Vec<String> = Vec::new();
    let mut values: Vec<MvtValue> = Vec::new();

    let mut key_idx = |k: &str| -> u32 {
        if let Some(pos) = keys.iter().position(|existing| existing == k) {
            pos as u32
        } else {
            keys.push(k.to_owned());
            (keys.len() - 1) as u32
        }
    };
    let mut val_idx = |v: &MvtValue| -> u32 {
        if let Some(pos) = values.iter().position(|existing| existing == v) {
            pos as u32
        } else {
            values.push(v.clone());
            (values.len() - 1) as u32
        }
    };

    let mut encoded_features = Vec::with_capacity(layer.features.len());
    for feat in &layer.features {
        let mut fbuf = Vec::new();
        if let Some(id) = feat.id {
            write_varint_field(&mut fbuf, 1, id);
        }
        if !feat.properties.is_empty() {
            let mut tags = Vec::new();
            for (k, v) in &feat.properties {
                write_varint(&mut tags, u64::from(key_idx(k)));
                write_varint(&mut tags, u64::from(val_idx(v)));
            }
            write_bytes_field(&mut fbuf, 2, &tags);
        }
        write_varint_field(&mut fbuf, 3, feat.geom_type as u64);
        if !feat.geometry.is_empty() {
            let mut gbuf = Vec::new();
            for &g in &feat.geometry {
                write_varint(&mut gbuf, u64::from(g));
            }
            write_bytes_field(&mut fbuf, 4, &gbuf);
        }
        encoded_features.push(fbuf);
    }

    let mut out = Vec::new();
    write_varint_field(&mut out, 15, u64::from(layer.version));
    write_bytes_field(&mut out, 1, layer.name.as_bytes());
    for fbuf in encoded_features {
        write_bytes_field(&mut out, 2, &fbuf);
    }
    for k in keys {
        write_bytes_field(&mut out, 3, k.as_bytes());
    }
    for v in values {
        let vbuf = encode_value(&v);
        write_bytes_field(&mut out, 4, &vbuf);
    }
    write_varint_field(&mut out, 5, u64::from(layer.extent));
    out
}

fn encode_value(v: &MvtValue) -> Vec<u8> {
    let mut out = Vec::new();
    match v {
        MvtValue::String(s) => write_bytes_field(&mut out, 1, s.as_bytes()),
        MvtValue::Float(f) => {
            write_tag(&mut out, 2, 5);
            out.extend_from_slice(&f.to_le_bytes());
        }
        MvtValue::Double(d) => {
            write_tag(&mut out, 3, 1);
            out.extend_from_slice(&d.to_le_bytes());
        }
        MvtValue::Int(i) => write_varint_field(&mut out, 4, *i as u64),
        MvtValue::Uint(u) => write_varint_field(&mut out, 5, *u),
        MvtValue::Bool(b) => write_varint_field(&mut out, 7, u64::from(*b)),
    }
    out
}

/// Decode Mapbox Vector Tile v2.1 protobuf bytes into an [`MvtTile`].
pub fn decode_mvt(mut data: &[u8]) -> Result<MvtTile, TileError> {
    let mut layers = Vec::new();
    while !data.is_empty() {
        let (field, wire) = read_tag(&mut data)?;
        match (field, wire) {
            (3, 2) => {
                let slice = read_bytes(&mut data)?;
                layers.push(decode_layer(slice)?);
            }
            _ => skip_field(&mut data, wire)?,
        }
    }
    Ok(MvtTile { layers })
}

fn decode_layer(mut data: &[u8]) -> Result<MvtLayer, TileError> {
    let mut name = String::new();
    let mut version = 1u32;
    let mut extent = DEFAULT_EXTENT;
    let mut raw_features = Vec::new();
    let mut keys = Vec::new();
    let mut values = Vec::new();

    while !data.is_empty() {
        let (field, wire) = read_tag(&mut data)?;
        match (field, wire) {
            (1, 2) => {
                let s = read_bytes(&mut data)?;
                name = String::from_utf8_lossy(s).into_owned();
            }
            (2, 2) => raw_features.push(read_bytes(&mut data)?),
            (3, 2) => {
                let s = read_bytes(&mut data)?;
                keys.push(String::from_utf8_lossy(s).into_owned());
            }
            (4, 2) => {
                let s = read_bytes(&mut data)?;
                values.push(decode_value(s)?);
            }
            (5, 0) => extent = read_varint(&mut data)? as u32,
            (15, 0) => version = read_varint(&mut data)? as u32,
            _ => skip_field(&mut data, wire)?,
        }
    }

    let mut features = Vec::with_capacity(raw_features.len());
    for raw in raw_features {
        features.push(decode_feature(raw, &keys, &values)?);
    }

    Ok(MvtLayer {
        name,
        version,
        extent,
        features,
    })
}

fn decode_feature(
    mut data: &[u8],
    keys: &[String],
    values: &[MvtValue],
) -> Result<MvtFeature, TileError> {
    let mut id = None;
    let mut geom_type = MvtGeomType::Unknown;
    let mut tags = Vec::new();
    let mut geometry = Vec::new();

    while !data.is_empty() {
        let (field, wire) = read_tag(&mut data)?;
        match (field, wire) {
            (1, 0) => id = Some(read_varint(&mut data)?),
            (2, 2) => {
                let mut slice = read_bytes(&mut data)?;
                while !slice.is_empty() {
                    tags.push(read_varint(&mut slice)? as usize);
                }
            }
            (3, 0) => {
                geom_type = match read_varint(&mut data)? {
                    1 => MvtGeomType::Point,
                    2 => MvtGeomType::LineString,
                    3 => MvtGeomType::Polygon,
                    _ => MvtGeomType::Unknown,
                };
            }
            (4, 2) => {
                let mut slice = read_bytes(&mut data)?;
                while !slice.is_empty() {
                    geometry.push(read_varint(&mut slice)? as u32);
                }
            }
            _ => skip_field(&mut data, wire)?,
        }
    }

    let mut properties = BTreeMap::new();
    for pair in tags.as_chunks::<2>().0 {
        if let (Some(k), Some(v)) = (keys.get(pair[0]), values.get(pair[1])) {
            properties.insert(k.clone(), v.clone());
        }
    }

    Ok(MvtFeature {
        id,
        geom_type,
        geometry,
        properties,
    })
}

fn decode_value(mut data: &[u8]) -> Result<MvtValue, TileError> {
    while !data.is_empty() {
        let (field, wire) = read_tag(&mut data)?;
        match (field, wire) {
            (1, 2) => {
                let s = read_bytes(&mut data)?;
                return Ok(MvtValue::String(String::from_utf8_lossy(s).into_owned()));
            }
            (2, 5) => {
                if data.len() < 4 {
                    return Err(TileError::Wire("truncated float".into()));
                }
                let f = f32::from_le_bytes(data[..4].try_into().unwrap());
                return Ok(MvtValue::Float(f));
            }
            (3, 1) => {
                if data.len() < 8 {
                    return Err(TileError::Wire("truncated double".into()));
                }
                let d = f64::from_le_bytes(data[..8].try_into().unwrap());
                return Ok(MvtValue::Double(d));
            }
            (4, 0) => return Ok(MvtValue::Int(read_varint(&mut data)? as i64)),
            (5, 0) => return Ok(MvtValue::Uint(read_varint(&mut data)?)),
            (6, 0) => {
                let z = read_varint(&mut data)?;
                let sint = ((z >> 1) as i64) ^ -((z & 1) as i64);
                return Ok(MvtValue::Int(sint));
            }
            (7, 0) => return Ok(MvtValue::Bool(read_varint(&mut data)? != 0)),
            _ => skip_field(&mut data, wire)?,
        }
    }
    Err(TileError::Wire("empty MVT Value message".into()))
}

fn write_tag(out: &mut Vec<u8>, field: u32, wire: u32) {
    write_varint(out, u64::from((field << 3) | wire));
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn write_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    write_tag(out, field, 0);
    write_varint(out, v);
}

fn write_bytes_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    write_tag(out, field, 2);
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn read_varint(data: &mut &[u8]) -> Result<u64, TileError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let Some((&b, rest)) = data.split_first() else {
            return Err(TileError::Wire("unexpected EOF in varint".into()));
        };
        *data = rest;
        result |= u64::from(b & 0x7F) << shift;
        if b < 0x80 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(TileError::Wire("varint overflow".into()))
}

fn read_tag(data: &mut &[u8]) -> Result<(u32, u32), TileError> {
    let tag = read_varint(data)? as u32;
    Ok((tag >> 3, tag & 0x7))
}

fn read_bytes<'a>(data: &mut &'a [u8]) -> Result<&'a [u8], TileError> {
    let len = read_varint(data)? as usize;
    if data.len() < len {
        return Err(TileError::Wire(
            "unexpected EOF in length-delimited field".into(),
        ));
    }
    let (slice, rest) = data.split_at(len);
    *data = rest;
    Ok(slice)
}

fn skip_field(data: &mut &[u8], wire: u32) -> Result<(), TileError> {
    match wire {
        0 => {
            let _ = read_varint(data)?;
            Ok(())
        }
        1 => {
            if data.len() < 8 {
                return Err(TileError::Wire("truncated 64-bit field".into()));
            }
            *data = &data[8..];
            Ok(())
        }
        2 => {
            let _ = read_bytes(data)?;
            Ok(())
        }
        5 => {
            if data.len() < 4 {
                return Err(TileError::Wire("truncated 32-bit field".into()));
            }
            *data = &data[4..];
            Ok(())
        }
        other => Err(TileError::Wire(format!("unsupported wire type {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pmtiles::PMTilesArchive;

    #[test]
    fn mvt_round_trips_polygon_and_properties() {
        let tile_coord = TileCoord::from_lon_lat(-97.745, 30.265, 14);
        let parcel = Geometry::from_wkt(
            "POLYGON ((-97.750 30.260, -97.740 30.260, -97.740 30.270, -97.750 30.270, -97.750 30.260))",
        )
        .unwrap();
        let mut props = BTreeMap::new();
        props.insert("zoning".into(), MvtValue::String("CBD".into()));
        props.insert("acres".into(), MvtValue::Double(2.5));
        props.insert("active".into(), MvtValue::Bool(true));

        let feat = feature_from_geometry(Some(42), &parcel, tile_coord, DEFAULT_EXTENT, props)
            .expect("feature");
        let tile = MvtTile {
            layers: vec![MvtLayer {
                name: "parcels".into(),
                version: 2,
                extent: DEFAULT_EXTENT,
                features: vec![feat],
            }],
        };

        let bytes = encode_mvt(&tile);
        let decoded = decode_mvt(&bytes).expect("decode_mvt");
        assert_eq!(decoded, tile);

        // Decode geometry back to WGS84 and verify valid clipped polygon
        let back = decoded.layers[0].features[0]
            .to_geometry(tile_coord, DEFAULT_EXTENT)
            .expect("to_geometry");
        assert!(back.is_valid());
    }

    #[test]
    fn web_mercator_y_projection_matches_slippy_tiles_at_low_zoom() {
        // At z=1, tile (1, 0, 0) spans lat 0..85.0511; lat=45° is NOT halfway linearly
        // (linear would give 47% from top, true Web Mercator gives ~72% from top = ~2951/4096)
        let tile = TileCoord { z: 1, x: 0, y: 0 };
        let px = lon_lat_to_tile_px([-90.0, 45.0], tile, DEFAULT_EXTENT);
        assert!((px[0] - 2048.0).abs() < 1e-6);
        let expected_y = (1.0 - (45.0_f64.to_radians().tan() + 1.0 / 45.0_f64.to_radians().cos()).ln() / PI)
            * 4096.0;
        assert!((px[1] - expected_y).abs() < 1e-6);
        assert!(px[1] > 2800.0, "expected Mercator y > 2800, got {}", px[1]);

        let back = tile_px_to_lon_lat(px, tile, DEFAULT_EXTENT);
        assert!((back[0] - (-90.0)).abs() < 1e-6);
        assert!((back[1] - 45.0).abs() < 1e-6);
    }

    #[test]
    fn feature_clipping_drops_out_of_tile_and_clips_lines_and_polygons() {
        let tile = TileCoord::from_lon_lat(-97.745, 30.265, 14);
        // Far-away point in New York must be dropped
        assert!(
            feature_from_geometry(
                Some(1),
                &Geometry::Point([-74.006, 40.7128]),
                tile,
                DEFAULT_EXTENT,
                BTreeMap::new()
            )
            .is_none()
        );
        // Long line crossing the tile should clip cleanly
        let line = Geometry::LineString(vec![[-98.0, 30.265], [-97.5, 30.265]]);
        let mf = feature_from_geometry(Some(2), &line, tile, DEFAULT_EXTENT, BTreeMap::new())
            .expect("clipped line");
        let back = mf.to_geometry(tile, DEFAULT_EXTENT).unwrap();
        let bbox = back.bbox().unwrap();
        let tb = tile.bounds_wgs84();
        assert!(bbox.min_x >= tb[0] - 0.01 && bbox.max_x <= tb[2] + 0.01);
    }

    #[test]
    fn build_vector_pmtiles_compiles_geojson_feature_collection() {
        let fc = serde_json::json!({
            "type": "FeatureCollection",
            "features": [
                {
                    "type": "Feature",
                    "id": 101,
                    "properties": { "apn": "A-1", "acres": 12.4 },
                    "geometry": {
                        "type": "Polygon",
                        "coordinates": [[
                            [-97.750, 30.260], [-97.740, 30.260],
                            [-97.740, 30.270], [-97.750, 30.270],
                            [-97.750, 30.260]
                        ]]
                    }
                },
                {
                    "type": "Feature",
                    "id": 102,
                    "properties": { "name": "Center Pin" },
                    "geometry": { "type": "Point", "coordinates": [-97.745, 30.265] }
                }
            ]
        });
        let pmtiles_bytes =
            build_vector_pmtiles(&fc, "parcels", 10, 14, TileEncodeOptions::default())
                .expect("build_vector_pmtiles");
        let archive = PMTilesArchive::from_bytes(pmtiles_bytes).expect("parse archive");
        assert_eq!(archive.header().tile_compression, TileCompression::Gzip);
        assert_eq!(archive.header().min_zoom, 10);
        assert_eq!(archive.header().max_zoom, 14);
        assert_eq!(archive.metadata()["vector_layers"][0]["id"], "parcels");

        let coord = TileCoord::from_lon_lat(-97.745, 30.265, 14);
        let raw_mvt = archive.get_tile(coord).unwrap().expect("tile exists");
        let decoded = decode_mvt(&raw_mvt).unwrap();
        assert_eq!(decoded.layers.len(), 1);
        assert_eq!(decoded.layers[0].name, "parcels");
        assert_eq!(decoded.layers[0].features.len(), 2);
    }
}
