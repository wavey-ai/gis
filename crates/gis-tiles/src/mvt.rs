//! Spec-compliant Mapbox Vector Tiles (MVT v2.1) protobuf encoder and decoder.
//!
//! Hand-written zero-`protoc` protobuf wire codec supporting Points, LineStrings,
//! Polygons (with exterior/interior rings), feature IDs, and typed property values
//! (String, Float, Double, Int, Uint, Sint, Bool).

use crate::TileError;
use gis_ops::{Coord, Geometry};
use gis_proj::TileCoord;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default MVT tile extent (`4096` units per tile edge per MVT v2.1 spec).
pub const DEFAULT_EXTENT: u32 = 4096;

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

/// Project a WGS84 [`Geometry`] into a tile-local [`MvtFeature`] for `tile` at `extent`.
pub fn feature_from_geometry(
    id: Option<u64>,
    geom: &Geometry,
    tile: TileCoord,
    extent: u32,
    properties: BTreeMap<String, MvtValue>,
) -> Option<MvtFeature> {
    let bounds = tile.bounds_wgs84(); // [west, south, east, north]
    let to_xy = |c: Coord| -> (i32, i32) {
        let tx = (c[0] - bounds[0]) / (bounds[2] - bounds[0]);
        let ty = (bounds[3] - c[1]) / (bounds[3] - bounds[1]);
        let ext = f64::from(extent);
        ((tx * ext).round() as i32, (ty * ext).round() as i32)
    };

    match geom {
        Geometry::Point(c) => {
            let (x, y) = to_xy(*c);
            let cmds = vec![cmd(1, 1), zigzag(x), zigzag(y)];
            Some(MvtFeature {
                id,
                geom_type: MvtGeomType::Point,
                geometry: cmds,
                properties,
            })
        }
        Geometry::MultiPoint(pts) if !pts.is_empty() => {
            let mut cmds = Vec::with_capacity(1 + pts.len() * 2);
            cmds.push(cmd(1, pts.len() as u32));
            let (mut cx, mut cy) = (0, 0);
            for &pt in pts {
                let (x, y) = to_xy(pt);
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
        Geometry::LineString(pts) if pts.len() >= 2 => {
            let mut cmds = Vec::new();
            let (mut cx, mut cy) = (0, 0);
            encode_linestring(pts, &to_xy, &mut cx, &mut cy, &mut cmds);
            Some(MvtFeature {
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
                if line.len() >= 2 {
                    encode_linestring(line, &to_xy, &mut cx, &mut cy, &mut cmds);
                }
            }
            (!cmds.is_empty()).then_some(MvtFeature {
                id,
                geom_type: MvtGeomType::LineString,
                geometry: cmds,
                properties,
            })
        }
        Geometry::Polygon { exterior, holes } => {
            let mut cmds = Vec::new();
            let (mut cx, mut cy) = (0, 0);
            encode_ring(exterior, &to_xy, &mut cx, &mut cy, &mut cmds);
            for hole in holes {
                encode_ring(hole, &to_xy, &mut cx, &mut cy, &mut cmds);
            }
            (!cmds.is_empty()).then_some(MvtFeature {
                id,
                geom_type: MvtGeomType::Polygon,
                geometry: cmds,
                properties,
            })
        }
        Geometry::MultiPolygon(polys) => {
            let mut cmds = Vec::new();
            let (mut cx, mut cy) = (0, 0);
            for p in polys {
                encode_ring(&p.exterior, &to_xy, &mut cx, &mut cy, &mut cmds);
                for hole in &p.holes {
                    encode_ring(hole, &to_xy, &mut cx, &mut cy, &mut cmds);
                }
            }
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

#[inline]
fn cmd(id: u32, count: u32) -> u32 {
    (id & 0x7) | (count << 3)
}

#[inline]
fn zigzag(n: i32) -> u32 {
    ((n << 1) ^ (n >> 31)) as u32
}

fn encode_linestring(
    pts: &[Coord],
    to_xy: &impl Fn(Coord) -> (i32, i32),
    cx: &mut i32,
    cy: &mut i32,
    out: &mut Vec<u32>,
) {
    let (x0, y0) = to_xy(pts[0]);
    out.push(cmd(1, 1));
    out.push(zigzag(x0 - *cx));
    out.push(zigzag(y0 - *cy));
    *cx = x0;
    *cy = y0;

    out.push(cmd(2, (pts.len() - 1) as u32));
    for &pt in &pts[1..] {
        let (x, y) = to_xy(pt);
        out.push(zigzag(x - *cx));
        out.push(zigzag(y - *cy));
        *cx = x;
        *cy = y;
    }
}

fn encode_ring(
    ring: &[Coord],
    to_xy: &impl Fn(Coord) -> (i32, i32),
    cx: &mut i32,
    cy: &mut i32,
    out: &mut Vec<u32>,
) {
    let open = if ring.len() >= 2 && ring.first() == ring.last() {
        &ring[..ring.len() - 1]
    } else {
        ring
    };
    if open.len() < 3 {
        return;
    }
    encode_linestring(open, to_xy, cx, cy, out);
    out.push(cmd(7, 1)); // ClosePath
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
    }
}
