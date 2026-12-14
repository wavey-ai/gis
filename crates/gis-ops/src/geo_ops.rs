//! Pure-Rust geospatial geometry engine (replacing `shapely` for CRE parcel & site analysis).
//!
//! Coordinates follow GeoJSON / WKT `[lon, lat]` (`[x, y]`) convention in WGS84 degrees
//! for geodesic calculations, with planar metrics provided alongside geodesic outputs.

use crate::GeoError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::f64::consts::PI;

const EARTH_RADIUS_M: f64 = 6_371_008.8;
const WGS84_A: f64 = 6_378_137.0;
const WGS84_F: f64 = 1.0 / 298.257_223_563;
const WGS84_B: f64 = WGS84_A * (1.0 - WGS84_F);
const SQ_FT_PER_SQ_M: f64 = 10.763_910_416_709_722;
const SQ_M_PER_ACRE: f64 = 4_046.856_422_4;
const FT_PER_M: f64 = 3.280_839_895_013_123;
const M_PER_MILE: f64 = 1_609.344;

/// A 2D coordinate `[x, y]` (`[lon, lat]` for WGS84).
pub type Coord = [f64; 2];

/// Polygon ring data (exterior CCW/CW ring plus optional interior holes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolygonData {
    pub exterior: Vec<Coord>,
    #[serde(default)]
    pub holes: Vec<Vec<Coord>>,
}

/// Complete OGC Simple Features / GeoJSON geometry enum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Geometry {
    Point(Coord),
    MultiPoint(Vec<Coord>),
    LineString(Vec<Coord>),
    MultiLineString(Vec<Vec<Coord>>),
    Polygon {
        exterior: Vec<Coord>,
        #[serde(default)]
        holes: Vec<Vec<Coord>>,
    },
    MultiPolygon(Vec<PolygonData>),
    GeometryCollection(Vec<Geometry>),
}

/// Area measurement in planar and geodesic units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AreaResult {
    pub planar: f64,
    pub sq_meters: f64,
    pub sq_feet: f64,
    pub acres: f64,
    pub hectares: f64,
}

/// Length/perimeter/distance measurement in planar and geodesic units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LengthResult {
    pub planar: f64,
    pub meters: f64,
    pub feet: f64,
    pub miles: f64,
    pub km: f64,
}

/// Axis-aligned bounding box `[min_x, min_y, max_x, max_y]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BBox {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl BBox {
    pub fn as_array(self) -> [f64; 4] {
        [self.min_x, self.min_y, self.max_x, self.max_y]
    }

    pub fn envelope(self) -> Geometry {
        Geometry::Polygon {
            exterior: vec![
                [self.min_x, self.min_y],
                [self.max_x, self.min_y],
                [self.max_x, self.max_y],
                [self.min_x, self.max_y],
                [self.min_x, self.min_y],
            ],
            holes: Vec::new(),
        }
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    pub fn intersects(self, other: Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }
}

/// Typed geospatial operations dispatched by [`run_geo_op`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GeoOp {
    Area {
        geometry: Geometry,
    },
    Length {
        geometry: Geometry,
    },
    Perimeter {
        geometry: Geometry,
    },
    Distance {
        a: Geometry,
        b: Geometry,
    },
    Centroid {
        geometry: Geometry,
    },
    BoundingBox {
        geometry: Geometry,
    },
    Contains {
        container: Geometry,
        target: Geometry,
    },
    Intersects {
        a: Geometry,
        b: Geometry,
    },
    Overlaps {
        a: Geometry,
        b: Geometry,
    },
    ConvexHull {
        geometry: Geometry,
    },
    Buffer {
        geometry: Geometry,
        distance_meters: f64,
        #[serde(default = "default_buffer_segments")]
        segments: usize,
    },
    Simplify {
        geometry: Geometry,
        tolerance: f64,
    },
    UnionBbox {
        geometries: Vec<Geometry>,
    },
    IntersectionArea {
        a: Geometry,
        b: Geometry,
    },
}

fn default_buffer_segments() -> usize {
    32
}

/// Result returned by [`run_geo_op`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GeoOpResult {
    Area(AreaResult),
    Length(LengthResult),
    Point {
        point: Coord,
        geojson: Value,
        wkt: String,
    },
    BoundingBox {
        bbox: BBox,
        envelope_geojson: Value,
        envelope_wkt: String,
    },
    Bool {
        value: bool,
    },
    Geometry {
        geometry: Geometry,
        geojson: Value,
        wkt: String,
    },
}

/// Execute a typed [`GeoOp`].
pub fn run_geo_op(op: &GeoOp) -> Result<GeoOpResult, GeoError> {
    match op {
        GeoOp::Area { geometry } => Ok(GeoOpResult::Area(geometry.area())),
        GeoOp::Length { geometry } | GeoOp::Perimeter { geometry } => {
            Ok(GeoOpResult::Length(geometry.length()))
        }
        GeoOp::Distance { a, b } => Ok(GeoOpResult::Length(a.distance(b)?)),
        GeoOp::Centroid { geometry } => {
            let c = geometry.centroid()?;
            let g = Geometry::Point(c);
            Ok(GeoOpResult::Point {
                point: c,
                geojson: g.to_geojson(),
                wkt: g.to_wkt(),
            })
        }
        GeoOp::BoundingBox { geometry } => {
            let bbox = geometry.bbox()?;
            let env = bbox.envelope();
            Ok(GeoOpResult::BoundingBox {
                bbox,
                envelope_geojson: env.to_geojson(),
                envelope_wkt: env.to_wkt(),
            })
        }
        GeoOp::Contains { container, target } => Ok(GeoOpResult::Bool {
            value: container.contains(target),
        }),
        GeoOp::Intersects { a, b } => Ok(GeoOpResult::Bool {
            value: a.intersects(b),
        }),
        GeoOp::Overlaps { a, b } => Ok(GeoOpResult::Bool {
            value: a.overlaps(b),
        }),
        GeoOp::ConvexHull { geometry } => {
            let hull = geometry.convex_hull()?;
            Ok(GeoOpResult::Geometry {
                geojson: hull.to_geojson(),
                wkt: hull.to_wkt(),
                geometry: hull,
            })
        }
        GeoOp::Buffer {
            geometry,
            distance_meters,
            segments,
        } => {
            let buffered = geometry.buffer(*distance_meters, (*segments).clamp(8, 256))?;
            Ok(GeoOpResult::Geometry {
                geojson: buffered.to_geojson(),
                wkt: buffered.to_wkt(),
                geometry: buffered,
            })
        }
        GeoOp::Simplify {
            geometry,
            tolerance,
        } => {
            let simp = geometry.simplify(*tolerance);
            Ok(GeoOpResult::Geometry {
                geojson: simp.to_geojson(),
                wkt: simp.to_wkt(),
                geometry: simp,
            })
        }
        GeoOp::UnionBbox { geometries } => {
            if geometries.is_empty() {
                return Err(GeoError::Geo(
                    "union_bbox requires at least one geometry".into(),
                ));
            }
            let mut acc = geometries[0].bbox()?;
            for g in &geometries[1..] {
                acc = acc.union(g.bbox()?);
            }
            let env = acc.envelope();
            Ok(GeoOpResult::BoundingBox {
                bbox: acc,
                envelope_geojson: env.to_geojson(),
                envelope_wkt: env.to_wkt(),
            })
        }
        GeoOp::IntersectionArea { a, b } => Ok(GeoOpResult::Area(a.intersection_area(b))),
    }
}

// ---------------------------------------------------------------------------
// GeoJSON parsing & serialization
// ---------------------------------------------------------------------------

impl Geometry {
    /// Parse a GeoJSON Geometry, Feature, or FeatureCollection.
    pub fn from_geojson(value: &Value) -> Result<Self, GeoError> {
        let obj = value
            .as_object()
            .ok_or_else(|| GeoError::Geo("GeoJSON must be an object".into()))?;
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| GeoError::Geo("GeoJSON missing 'type'".into()))?;
        match kind {
            "Feature" => {
                let geom = obj
                    .get("geometry")
                    .ok_or_else(|| GeoError::Geo("GeoJSON Feature missing 'geometry'".into()))?;
                Self::from_geojson(geom)
            }
            "FeatureCollection" => {
                let feats = obj
                    .get("features")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        GeoError::Geo("GeoJSON FeatureCollection missing 'features'".into())
                    })?;
                let mut geoms = Vec::with_capacity(feats.len());
                for f in feats {
                    geoms.push(Self::from_geojson(f)?);
                }
                Ok(Self::GeometryCollection(geoms))
            }
            "Point" => Ok(Self::Point(parse_coord(
                obj.get("coordinates")
                    .ok_or_else(|| GeoError::Geo("Point missing coordinates".into()))?,
            )?)),
            "MultiPoint" => Ok(Self::MultiPoint(parse_coord_list(
                obj.get("coordinates")
                    .ok_or_else(|| GeoError::Geo("MultiPoint missing coordinates".into()))?,
            )?)),
            "LineString" => Ok(Self::LineString(parse_coord_list(
                obj.get("coordinates")
                    .ok_or_else(|| GeoError::Geo("LineString missing coordinates".into()))?,
            )?)),
            "MultiLineString" => Ok(Self::MultiLineString(parse_ring_list(
                obj.get("coordinates")
                    .ok_or_else(|| GeoError::Geo("MultiLineString missing coordinates".into()))?,
            )?)),
            "Polygon" => {
                let rings = parse_ring_list(
                    obj.get("coordinates")
                        .ok_or_else(|| GeoError::Geo("Polygon missing coordinates".into()))?,
                )?;
                let mut it = rings.into_iter();
                let exterior = it.next().unwrap_or_default();
                let holes = it.collect();
                Ok(Self::Polygon { exterior, holes })
            }
            "MultiPolygon" => {
                let arr = obj
                    .get("coordinates")
                    .and_then(Value::as_array)
                    .ok_or_else(|| GeoError::Geo("MultiPolygon missing coordinates".into()))?;
                let mut polys = Vec::with_capacity(arr.len());
                for poly_val in arr {
                    let rings = parse_ring_list(poly_val)?;
                    let mut it = rings.into_iter();
                    let exterior = it.next().unwrap_or_default();
                    let holes = it.collect();
                    polys.push(PolygonData { exterior, holes });
                }
                Ok(Self::MultiPolygon(polys))
            }
            "GeometryCollection" => {
                let arr = obj
                    .get("geometries")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        GeoError::Geo("GeometryCollection missing 'geometries'".into())
                    })?;
                let mut out = Vec::with_capacity(arr.len());
                for g in arr {
                    out.push(Self::from_geojson(g)?);
                }
                Ok(Self::GeometryCollection(out))
            }
            other => Err(GeoError::Geo(format!("unsupported GeoJSON type '{other}'"))),
        }
    }

    /// Serialize to standard GeoJSON geometry [`serde_json::Value`].
    pub fn to_geojson(&self) -> Value {
        match self {
            Self::Point(c) => json!({ "type": "Point", "coordinates": [c[0], c[1]] }),
            Self::MultiPoint(pts) => json!({ "type": "MultiPoint", "coordinates": pts }),
            Self::LineString(pts) => json!({ "type": "LineString", "coordinates": pts }),
            Self::MultiLineString(lines) => {
                json!({ "type": "MultiLineString", "coordinates": lines })
            }
            Self::Polygon { exterior, holes } => {
                let mut rings = Vec::with_capacity(1 + holes.len());
                rings.push(exterior.clone());
                rings.extend(holes.iter().cloned());
                json!({ "type": "Polygon", "coordinates": rings })
            }
            Self::MultiPolygon(polys) => {
                let coords: Vec<Vec<Vec<Coord>>> = polys
                    .iter()
                    .map(|p| {
                        let mut rings = Vec::with_capacity(1 + p.holes.len());
                        rings.push(p.exterior.clone());
                        rings.extend(p.holes.iter().cloned());
                        rings
                    })
                    .collect();
                json!({ "type": "MultiPolygon", "coordinates": coords })
            }
            Self::GeometryCollection(geoms) => {
                let list: Vec<Value> = geoms.iter().map(Self::to_geojson).collect();
                json!({ "type": "GeometryCollection", "geometries": list })
            }
        }
    }

    /// Parse OGC Well-Known Text (WKT).
    pub fn from_wkt(input: &str) -> Result<Self, GeoError> {
        let mut p = WktParser::new(input);
        p.parse_geometry()
    }

    /// Serialize to OGC Well-Known Text (WKT).
    pub fn to_wkt(&self) -> String {
        fn fmt_coord(c: Coord) -> String {
            format!("{} {}", c[0], c[1])
        }
        fn fmt_ring(r: &[Coord]) -> String {
            let inner: String = r
                .iter()
                .map(|&c| fmt_coord(c))
                .collect::<Vec<_>>()
                .join(", ");
            format!("({inner})")
        }
        match self {
            Self::Point(c) => format!("POINT ({})", fmt_coord(*c)),
            Self::MultiPoint(pts) => {
                if pts.is_empty() {
                    "MULTIPOINT EMPTY".into()
                } else {
                    let inner: String = pts
                        .iter()
                        .map(|&c| format!("({})", fmt_coord(c)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("MULTIPOINT ({inner})")
                }
            }
            Self::LineString(pts) => {
                if pts.is_empty() {
                    "LINESTRING EMPTY".into()
                } else {
                    format!("LINESTRING {}", fmt_ring(pts))
                }
            }
            Self::MultiLineString(lines) => {
                if lines.is_empty() {
                    "MULTILINESTRING EMPTY".into()
                } else {
                    let inner: String = lines
                        .iter()
                        .map(|l| fmt_ring(l))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("MULTILINESTRING ({inner})")
                }
            }
            Self::Polygon { exterior, holes } => {
                if exterior.is_empty() {
                    "POLYGON EMPTY".into()
                } else {
                    let mut parts = vec![fmt_ring(exterior)];
                    for h in holes {
                        parts.push(fmt_ring(h));
                    }
                    format!("POLYGON ({})", parts.join(", "))
                }
            }
            Self::MultiPolygon(polys) => {
                if polys.is_empty() {
                    "MULTIPOLYGON EMPTY".into()
                } else {
                    let parts: Vec<String> = polys
                        .iter()
                        .map(|p| {
                            let mut rings = vec![fmt_ring(&p.exterior)];
                            for h in &p.holes {
                                rings.push(fmt_ring(h));
                            }
                            format!("({})", rings.join(", "))
                        })
                        .collect();
                    format!("MULTIPOLYGON ({})", parts.join(", "))
                }
            }
            Self::GeometryCollection(geoms) => {
                if geoms.is_empty() {
                    "GEOMETRYCOLLECTION EMPTY".into()
                } else {
                    let parts: Vec<String> = geoms.iter().map(Self::to_wkt).collect();
                    format!("GEOMETRYCOLLECTION ({})", parts.join(", "))
                }
            }
        }
    }
}

fn parse_coord(v: &Value) -> Result<Coord, GeoError> {
    let arr = v
        .as_array()
        .ok_or_else(|| GeoError::Geo("coordinate must be array".into()))?;
    if arr.len() < 2 {
        return Err(GeoError::Geo("coordinate requires at least [x, y]".into()));
    }
    let x = arr[0]
        .as_f64()
        .ok_or_else(|| GeoError::Geo("coordinate x must be number".into()))?;
    let y = arr[1]
        .as_f64()
        .ok_or_else(|| GeoError::Geo("coordinate y must be number".into()))?;
    Ok([x, y])
}

fn parse_coord_list(v: &Value) -> Result<Vec<Coord>, GeoError> {
    let arr = v
        .as_array()
        .ok_or_else(|| GeoError::Geo("expected coordinate list".into()))?;
    arr.iter().map(parse_coord).collect()
}

fn parse_ring_list(v: &Value) -> Result<Vec<Vec<Coord>>, GeoError> {
    let arr = v
        .as_array()
        .ok_or_else(|| GeoError::Geo("expected ring list".into()))?;
    arr.iter().map(parse_coord_list).collect()
}

struct WktParser<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> WktParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.s.as_bytes().get(self.pos) {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.pos).copied()
    }

    fn expect(&mut self, ch: u8) -> Result<(), GeoError> {
        self.skip_ws();
        if self.peek() == Some(ch) {
            self.pos += 1;
            Ok(())
        } else {
            Err(GeoError::Geo(format!(
                "WKT syntax error at byte {}: expected '{}'",
                self.pos, ch as char
            )))
        }
    }

    fn read_word(&mut self) -> String {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphabetic() {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.s[start..self.pos].to_ascii_uppercase()
    }

    fn read_number(&mut self) -> Result<f64, GeoError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.s[start..self.pos]
            .parse::<f64>()
            .map_err(|_| GeoError::Geo(format!("invalid WKT number at byte {start}")))
    }

    fn parse_coord(&mut self) -> Result<Coord, GeoError> {
        let x = self.read_number()?;
        let y = self.read_number()?;
        // Consume optional Z / M dimensions if present
        loop {
            self.skip_ws();
            if self
                .peek()
                .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.'))
            {
                let _ = self.read_number()?;
            } else {
                break;
            }
        }
        Ok([x, y])
    }

    fn parse_coord_seq(&mut self) -> Result<Vec<Coord>, GeoError> {
        self.expect(b'(')?;
        let mut pts = Vec::new();
        loop {
            pts.push(self.parse_coord()?);
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect(b')')?;
        Ok(pts)
    }

    fn parse_rings(&mut self) -> Result<Vec<Vec<Coord>>, GeoError> {
        self.expect(b'(')?;
        let mut rings = Vec::new();
        loop {
            rings.push(self.parse_coord_seq()?);
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect(b')')?;
        Ok(rings)
    }

    fn consume_optional_zm(&mut self) {
        let saved = self.pos;
        let w = self.read_word();
        if !matches!(w.as_str(), "Z" | "M" | "ZM") {
            self.pos = saved;
        }
    }

    fn consume_empty(&mut self) -> bool {
        let saved = self.pos;
        if self.read_word() == "EMPTY" {
            true
        } else {
            self.pos = saved;
            false
        }
    }

    fn parse_geometry(&mut self) -> Result<Geometry, GeoError> {
        let kw = self.read_word();
        self.consume_optional_zm();
        match kw.as_str() {
            "POINT" => {
                if self.consume_empty() {
                    return Err(GeoError::Geo("POINT EMPTY not supported".into()));
                }
                self.expect(b'(')?;
                let c = self.parse_coord()?;
                self.expect(b')')?;
                Ok(Geometry::Point(c))
            }
            "MULTIPOINT" => {
                if self.consume_empty() {
                    return Ok(Geometry::MultiPoint(Vec::new()));
                }
                self.expect(b'(')?;
                let mut pts = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b'(') {
                        self.pos += 1;
                        pts.push(self.parse_coord()?);
                        self.expect(b')')?;
                    } else {
                        pts.push(self.parse_coord()?);
                    }
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                self.expect(b')')?;
                Ok(Geometry::MultiPoint(pts))
            }
            "LINESTRING" => {
                if self.consume_empty() {
                    return Ok(Geometry::LineString(Vec::new()));
                }
                Ok(Geometry::LineString(self.parse_coord_seq()?))
            }
            "MULTILINESTRING" => {
                if self.consume_empty() {
                    return Ok(Geometry::MultiLineString(Vec::new()));
                }
                Ok(Geometry::MultiLineString(self.parse_rings()?))
            }
            "POLYGON" => {
                if self.consume_empty() {
                    return Ok(Geometry::Polygon {
                        exterior: Vec::new(),
                        holes: Vec::new(),
                    });
                }
                let mut rings = self.parse_rings()?.into_iter();
                let exterior = rings.next().unwrap_or_default();
                let holes = rings.collect();
                Ok(Geometry::Polygon { exterior, holes })
            }
            "MULTIPOLYGON" => {
                if self.consume_empty() {
                    return Ok(Geometry::MultiPolygon(Vec::new()));
                }
                self.expect(b'(')?;
                let mut polys = Vec::new();
                loop {
                    let mut rings = self.parse_rings()?.into_iter();
                    let exterior = rings.next().unwrap_or_default();
                    let holes = rings.collect();
                    polys.push(PolygonData { exterior, holes });
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                self.expect(b')')?;
                Ok(Geometry::MultiPolygon(polys))
            }
            "GEOMETRYCOLLECTION" => {
                if self.consume_empty() {
                    return Ok(Geometry::GeometryCollection(Vec::new()));
                }
                self.expect(b'(')?;
                let mut geoms = Vec::new();
                loop {
                    geoms.push(self.parse_geometry()?);
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                self.expect(b')')?;
                Ok(Geometry::GeometryCollection(geoms))
            }
            other => Err(GeoError::Geo(format!("unknown WKT type '{other}'"))),
        }
    }
}

// ---------------------------------------------------------------------------
// Core geometry operations
// ---------------------------------------------------------------------------

/// Geodesic distance in meters between two WGS84 `[lon, lat]` points (Vincenty with Haversine fallback).
pub fn geodesic_distance_m(a: Coord, b: Coord) -> f64 {
    let lon1 = a[0].to_radians();
    let lat1 = a[1].to_radians();
    let lon2 = b[0].to_radians();
    let lat2 = b[1].to_radians();

    if (lon1 - lon2).abs() < 1e-13 && (lat1 - lat2).abs() < 1e-13 {
        return 0.0;
    }

    // Vincenty inverse formula on WGS84 ellipsoid
    let u1 = ((1.0 - WGS84_F) * lat1.tan()).atan();
    let u2 = ((1.0 - WGS84_F) * lat2.tan()).atan();
    let sin_u1 = u1.sin();
    let cos_u1 = u1.cos();
    let sin_u2 = u2.sin();
    let cos_u2 = u2.cos();
    let l = lon2 - lon1;
    let mut lambda = l;

    for _ in 0..100 {
        let sin_lam = lambda.sin();
        let cos_lam = lambda.cos();
        let sin_sigma = ((cos_u2 * sin_lam).powi(2)
            + (cos_u1 * sin_u2 - sin_u1 * cos_u2 * cos_lam).powi(2))
        .sqrt();
        if sin_sigma < 1e-12 {
            return 0.0;
        }
        let cos_sigma = sin_u1 * sin_u2 + cos_u1 * cos_u2 * cos_lam;
        let sigma = sin_sigma.atan2(cos_sigma);
        let sin_alpha = cos_u1 * cos_u2 * sin_lam / sin_sigma;
        let cos2_alpha = 1.0 - sin_alpha * sin_alpha;
        let cos2_sigma_m = if cos2_alpha > 1e-12 {
            cos_sigma - 2.0 * sin_u1 * sin_u2 / cos2_alpha
        } else {
            0.0
        };
        let c = (WGS84_F / 16.0) * cos2_alpha * (4.0 + WGS84_F * (4.0 - 3.0 * cos2_alpha));
        let prev = lambda;
        lambda = l
            + (1.0 - c)
                * WGS84_F
                * sin_alpha
                * (sigma
                    + c * sin_sigma
                        * (cos2_sigma_m + c * cos_sigma * (-1.0 + 2.0 * cos2_sigma_m.powi(2))));
        if (lambda - prev).abs() < 1e-11 {
            let u_sq = cos2_alpha * (WGS84_A * WGS84_A - WGS84_B * WGS84_B) / (WGS84_B * WGS84_B);
            let big_a =
                1.0 + u_sq / 16384.0 * (4096.0 + u_sq * (-768.0 + u_sq * (320.0 - 175.0 * u_sq)));
            let big_b = u_sq / 1024.0 * (256.0 + u_sq * (-128.0 + u_sq * (74.0 - 47.0 * u_sq)));
            let delta_sigma = big_b
                * sin_sigma
                * (cos2_sigma_m
                    + big_b / 4.0
                        * (cos_sigma * (-1.0 + 2.0 * cos2_sigma_m.powi(2))
                            - big_b / 6.0
                                * cos2_sigma_m
                                * (-3.0 + 4.0 * sin_sigma.powi(2))
                                * (-3.0 + 4.0 * cos2_sigma_m.powi(2))));
            return WGS84_B * big_a * (sigma - delta_sigma);
        }
    }

    // Haversine fallback for near-antipodal points
    let dlat = lat2 - lat1;
    let dlon = lon2 - lon1;
    let h = (dlat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_M * h.sqrt().min(1.0).asin()
}

fn ring_planar_signed_area(ring: &[Coord]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let a = ring[i];
        let b = ring[(i + 1) % ring.len()];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum * 0.5
}

/// Chamberlain-Duquette spherical excess geodesic polygon area in square meters.
fn ring_geodesic_area_sqm(ring: &[Coord]) -> f64 {
    let pts = open_ring(ring);
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let p1 = pts[i];
        let p2 = pts[(i + 1) % n];
        let p3 = pts[(i + 2) % n];
        let lon1 = p1[0].to_radians();
        let lon3 = p3[0].to_radians();
        let lat2 = p2[1].to_radians();
        sum += (lon3 - lon1) * lat2.sin();
    }
    (sum * EARTH_RADIUS_M * EARTH_RADIUS_M * 0.5).abs()
}

fn open_ring(ring: &[Coord]) -> &[Coord] {
    if ring.len() >= 2 && coords_eq(ring[0], *ring.last().unwrap()) {
        &ring[..ring.len() - 1]
    } else {
        ring
    }
}

fn close_ring(mut pts: Vec<Coord>) -> Vec<Coord> {
    if pts.len() >= 2 && !coords_eq(pts[0], *pts.last().unwrap()) {
        pts.push(pts[0]);
    }
    pts
}

fn coords_eq(a: Coord, b: Coord) -> bool {
    (a[0] - b[0]).abs() < 1e-12 && (a[1] - b[1]).abs() < 1e-12
}

fn polyline_lengths(pts: &[Coord], closed: bool) -> (f64, f64) {
    if pts.len() < 2 {
        return (0.0, 0.0);
    }
    let mut planar = 0.0;
    let mut meters = 0.0;
    for w in pts.windows(2) {
        planar += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        meters += geodesic_distance_m(w[0], w[1]);
    }
    if closed && !coords_eq(pts[0], *pts.last().unwrap()) {
        let last = *pts.last().unwrap();
        planar += (pts[0][0] - last[0]).hypot(pts[0][1] - last[1]);
        meters += geodesic_distance_m(last, pts[0]);
    }
    (planar, meters)
}

fn make_area_result(planar: f64, sq_meters: f64) -> AreaResult {
    AreaResult {
        planar,
        sq_meters,
        sq_feet: sq_meters * SQ_FT_PER_SQ_M,
        acres: sq_meters / SQ_M_PER_ACRE,
        hectares: sq_meters / 10_000.0,
    }
}

fn make_length_result(planar: f64, meters: f64) -> LengthResult {
    LengthResult {
        planar,
        meters,
        feet: meters * FT_PER_M,
        miles: meters / M_PER_MILE,
        km: meters / 1000.0,
    }
}

impl Geometry {
    pub fn area(&self) -> AreaResult {
        match self {
            Self::Polygon { exterior, holes } => {
                let mut planar = ring_planar_signed_area(exterior).abs();
                let mut sqm = ring_geodesic_area_sqm(exterior);
                for h in holes {
                    planar = (planar - ring_planar_signed_area(h).abs()).max(0.0);
                    sqm = (sqm - ring_geodesic_area_sqm(h)).max(0.0);
                }
                make_area_result(planar, sqm)
            }
            Self::MultiPolygon(polys) => {
                let mut planar = 0.0;
                let mut sqm = 0.0;
                for p in polys {
                    let g = Self::Polygon {
                        exterior: p.exterior.clone(),
                        holes: p.holes.clone(),
                    };
                    let a = g.area();
                    planar += a.planar;
                    sqm += a.sq_meters;
                }
                make_area_result(planar, sqm)
            }
            Self::GeometryCollection(geoms) => {
                let mut planar = 0.0;
                let mut sqm = 0.0;
                for g in geoms {
                    let a = g.area();
                    planar += a.planar;
                    sqm += a.sq_meters;
                }
                make_area_result(planar, sqm)
            }
            _ => make_area_result(0.0, 0.0),
        }
    }

    pub fn length(&self) -> LengthResult {
        match self {
            Self::LineString(pts) => {
                let (p, m) = polyline_lengths(pts, false);
                make_length_result(p, m)
            }
            Self::MultiLineString(lines) => {
                let (mut p, mut m) = (0.0, 0.0);
                for l in lines {
                    let (lp, lm) = polyline_lengths(l, false);
                    p += lp;
                    m += lm;
                }
                make_length_result(p, m)
            }
            Self::Polygon { exterior, holes } => {
                let (mut p, mut m) = polyline_lengths(exterior, true);
                for h in holes {
                    let (hp, hm) = polyline_lengths(h, true);
                    p += hp;
                    m += hm;
                }
                make_length_result(p, m)
            }
            Self::MultiPolygon(polys) => {
                let (mut p, mut m) = (0.0, 0.0);
                for poly in polys {
                    let g = Self::Polygon {
                        exterior: poly.exterior.clone(),
                        holes: poly.holes.clone(),
                    };
                    let l = g.length();
                    p += l.planar;
                    m += l.meters;
                }
                make_length_result(p, m)
            }
            Self::GeometryCollection(geoms) => {
                let (mut p, mut m) = (0.0, 0.0);
                for g in geoms {
                    let l = g.length();
                    p += l.planar;
                    m += l.meters;
                }
                make_length_result(p, m)
            }
            _ => make_length_result(0.0, 0.0),
        }
    }

    pub fn collect_coords(&self, out: &mut Vec<Coord>) {
        match self {
            Self::Point(c) => out.push(*c),
            Self::MultiPoint(pts) | Self::LineString(pts) => out.extend_from_slice(pts),
            Self::MultiLineString(lines) => {
                for l in lines {
                    out.extend_from_slice(l);
                }
            }
            Self::Polygon { exterior, holes } => {
                out.extend_from_slice(exterior);
                for h in holes {
                    out.extend_from_slice(h);
                }
            }
            Self::MultiPolygon(polys) => {
                for p in polys {
                    out.extend_from_slice(&p.exterior);
                    for h in &p.holes {
                        out.extend_from_slice(h);
                    }
                }
            }
            Self::GeometryCollection(geoms) => {
                for g in geoms {
                    g.collect_coords(out);
                }
            }
        }
    }

    pub fn bbox(&self) -> Result<BBox, GeoError> {
        let mut pts = Vec::new();
        self.collect_coords(&mut pts);
        if pts.is_empty() {
            return Err(GeoError::Geo(
                "cannot compute bbox of empty geometry".into(),
            ));
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for c in pts {
            min_x = min_x.min(c[0]);
            min_y = min_y.min(c[1]);
            max_x = max_x.max(c[0]);
            max_y = max_y.max(c[1]);
        }
        Ok(BBox {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    pub fn centroid(&self) -> Result<Coord, GeoError> {
        match self {
            Self::Point(c) => Ok(*c),
            Self::Polygon { exterior, holes } => polygon_centroid(exterior, holes),
            Self::MultiPolygon(polys) => {
                let mut total_a = 0.0;
                let mut wx = 0.0;
                let mut wy = 0.0;
                for p in polys {
                    let a = ring_planar_signed_area(&p.exterior).abs();
                    if a > 1e-15
                        && let Ok(c) = polygon_centroid(&p.exterior, &p.holes)
                    {
                        wx += c[0] * a;
                        wy += c[1] * a;
                        total_a += a;
                    }
                }
                if total_a > 1e-15 {
                    Ok([wx / total_a, wy / total_a])
                } else {
                    mean_coords(self)
                }
            }
            Self::LineString(pts) => linestring_centroid(pts),
            _ => mean_coords(self),
        }
    }

    pub fn contains_point(&self, pt: Coord) -> bool {
        match self {
            Self::Point(c) => coords_eq(*c, pt),
            Self::MultiPoint(pts) => pts.iter().any(|&c| coords_eq(c, pt)),
            Self::LineString(pts) => pts
                .windows(2)
                .any(|w| point_to_segment_planar(pt, w[0], w[1]).0 < 1e-9),
            Self::MultiLineString(lines) => lines.iter().any(|l| {
                l.windows(2)
                    .any(|w| point_to_segment_planar(pt, w[0], w[1]).0 < 1e-9)
            }),
            Self::Polygon { exterior, holes } => point_in_polygon(pt, exterior, holes),
            Self::MultiPolygon(polys) => polys
                .iter()
                .any(|p| point_in_polygon(pt, &p.exterior, &p.holes)),
            Self::GeometryCollection(geoms) => geoms.iter().any(|g| g.contains_point(pt)),
        }
    }

    pub fn contains(&self, other: &Self) -> bool {
        let mut pts = Vec::new();
        other.collect_coords(&mut pts);
        if pts.is_empty() {
            return false;
        }
        if !pts.iter().all(|&p| self.contains_point(p)) {
            return false;
        }
        // Also ensure no boundary segment of `other` crosses outside `self`
        let self_segs = self.boundary_segments();
        let other_segs = other.boundary_segments();
        for &(a1, a2) in &other_segs {
            let mid = [(a1[0] + a2[0]) * 0.5, (a1[1] + a2[1]) * 0.5];
            if !self.contains_point(mid) {
                return false;
            }
            for &(b1, b2) in &self_segs {
                if segments_proper_cross(a1, a2, b1, b2) {
                    return false;
                }
            }
        }
        true
    }

    pub fn intersects(&self, other: &Self) -> bool {
        if let (Ok(ba), Ok(bb)) = (self.bbox(), other.bbox())
            && !ba.intersects(bb)
        {
            return false;
        }
        let mut pts_a = Vec::new();
        let mut pts_b = Vec::new();
        self.collect_coords(&mut pts_a);
        other.collect_coords(&mut pts_b);
        if pts_a.iter().any(|&p| other.contains_point(p))
            || pts_b.iter().any(|&p| self.contains_point(p))
        {
            return true;
        }
        let segs_a = self.boundary_segments();
        let segs_b = other.boundary_segments();
        for &(a1, a2) in &segs_a {
            for &(b1, b2) in &segs_b {
                if segments_intersect(a1, a2, b1, b2) {
                    return true;
                }
            }
        }
        false
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.intersects(other) && !self.contains(other) && !other.contains(self)
    }

    pub fn distance(&self, other: &Self) -> Result<LengthResult, GeoError> {
        if self.intersects(other) {
            return Ok(make_length_result(0.0, 0.0));
        }
        let mut pts_a = Vec::new();
        let mut pts_b = Vec::new();
        self.collect_coords(&mut pts_a);
        other.collect_coords(&mut pts_b);
        if pts_a.is_empty() || pts_b.is_empty() {
            return Err(GeoError::Geo(
                "cannot compute distance for empty geometry".into(),
            ));
        }

        let segs_a = self.boundary_segments();
        let segs_b = other.boundary_segments();

        let mut best_planar = f64::INFINITY;
        let mut best_pair = (pts_a[0], pts_b[0]);

        for &pa in &pts_a {
            for &pb in &pts_b {
                let d = (pa[0] - pb[0]).hypot(pa[1] - pb[1]);
                if d < best_planar {
                    best_planar = d;
                    best_pair = (pa, pb);
                }
            }
            for &(b1, b2) in &segs_b {
                let (d, closest) = point_to_segment_planar(pa, b1, b2);
                if d < best_planar {
                    best_planar = d;
                    best_pair = (pa, closest);
                }
            }
        }
        for &pb in &pts_b {
            for &(a1, a2) in &segs_a {
                let (d, closest) = point_to_segment_planar(pb, a1, a2);
                if d < best_planar {
                    best_planar = d;
                    best_pair = (closest, pb);
                }
            }
        }

        let meters = geodesic_distance_m(best_pair.0, best_pair.1);
        Ok(make_length_result(best_planar, meters))
    }

    /// Convex hull via Andrew's monotone chain.
    pub fn convex_hull(&self) -> Result<Self, GeoError> {
        let mut pts = Vec::new();
        self.collect_coords(&mut pts);
        if pts.is_empty() {
            return Err(GeoError::Geo("convex hull of empty geometry".into()));
        }
        pts.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
        pts.dedup_by(|a, b| coords_eq(*a, *b));
        if pts.len() == 1 {
            return Ok(Self::Point(pts[0]));
        }
        if pts.len() == 2 {
            return Ok(Self::LineString(pts));
        }

        let mut lower: Vec<Coord> = Vec::new();
        for &p in &pts {
            while lower.len() >= 2
                && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0
            {
                lower.pop();
            }
            lower.push(p);
        }
        let mut upper: Vec<Coord> = Vec::new();
        for &p in pts.iter().rev() {
            while upper.len() >= 2
                && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0
            {
                upper.pop();
            }
            upper.push(p);
        }
        lower.pop();
        upper.pop();
        lower.extend(upper);
        if lower.len() < 3 {
            return Ok(Self::LineString(lower));
        }
        Ok(Self::Polygon {
            exterior: close_ring(lower),
            holes: Vec::new(),
        })
    }

    /// Geodesic local-tangent-plane buffer in meters projected back to WGS84.
    pub fn buffer(&self, distance_meters: f64, segments: usize) -> Result<Self, GeoError> {
        if distance_meters <= 0.0 {
            return Err(GeoError::InvalidInput(
                "buffer distance_meters must be > 0".into(),
            ));
        }
        let center = self.centroid()?;
        let proj = LocalTangentPlane::new(center);

        match self {
            Self::Point(c) => {
                let p = proj.to_meters(*c);
                let ring = circle_ring(p, distance_meters, segments)
                    .into_iter()
                    .map(|m| proj.to_wgs84(m))
                    .collect();
                Ok(Self::Polygon {
                    exterior: close_ring(ring),
                    holes: Vec::new(),
                })
            }
            Self::Polygon { exterior, .. } => {
                let mut ring_m: Vec<Coord> = open_ring(exterior)
                    .iter()
                    .map(|&c| proj.to_meters(c))
                    .collect();
                if ring_m.len() < 3 {
                    return Err(GeoError::Geo("polygon ring needs >= 3 points".into()));
                }
                // Ensure counter-clockwise orientation so outward normals point right
                if ring_planar_signed_area(&ring_m) < 0.0 {
                    ring_m.reverse();
                }
                let buffered_m = offset_ccw_ring(&ring_m, distance_meters, (segments / 4).max(3));
                let ring_ll = buffered_m.into_iter().map(|m| proj.to_wgs84(m)).collect();
                Ok(Self::Polygon {
                    exterior: close_ring(ring_ll),
                    holes: Vec::new(),
                })
            }
            _ => {
                // Buffer convex hull of vertices around point/line/collection
                let mut pts = Vec::new();
                self.collect_coords(&mut pts);
                let mut cloud = Vec::new();
                for c in pts {
                    let p = proj.to_meters(c);
                    for m in circle_ring(p, distance_meters, segments) {
                        cloud.push(proj.to_wgs84(m));
                    }
                }
                Self::MultiPoint(cloud).convex_hull()
            }
        }
    }

    /// Ramer-Douglas-Peucker simplification preserving ring closure.
    pub fn simplify(&self, tolerance: f64) -> Self {
        let tol = tolerance.max(0.0);
        match self {
            Self::LineString(pts) => Self::LineString(rdp_simplify(pts, tol)),
            Self::MultiLineString(lines) => {
                Self::MultiLineString(lines.iter().map(|l| rdp_simplify(l, tol)).collect())
            }
            Self::Polygon { exterior, holes } => Self::Polygon {
                exterior: simplify_ring(exterior, tol),
                holes: holes.iter().map(|h| simplify_ring(h, tol)).collect(),
            },
            Self::MultiPolygon(polys) => Self::MultiPolygon(
                polys
                    .iter()
                    .map(|p| PolygonData {
                        exterior: simplify_ring(&p.exterior, tol),
                        holes: p.holes.iter().map(|h| simplify_ring(h, tol)).collect(),
                    })
                    .collect(),
            ),
            Self::GeometryCollection(geoms) => {
                Self::GeometryCollection(geoms.iter().map(|g| g.simplify(tol)).collect())
            }
            other => other.clone(),
        }
    }

    /// Exact polygon-polygon intersection area using ear-clipping triangulation + triangle clipping.
    pub fn intersection_area(&self, other: &Self) -> AreaResult {
        let polys_a = self.as_polygons();
        let polys_b = other.as_polygons();
        if polys_a.is_empty() || polys_b.is_empty() {
            return make_area_result(0.0, 0.0);
        }
        let mut planar_total = 0.0;
        let mut sqm_total = 0.0;
        for pa in &polys_a {
            for pb in &polys_b {
                let (p, s) = clip_polygon_pair_area(pa, pb);
                planar_total += p;
                sqm_total += s;
            }
        }
        make_area_result(planar_total, sqm_total)
    }

    fn as_polygons(&self) -> Vec<PolygonData> {
        match self {
            Self::Polygon { exterior, holes } => vec![PolygonData {
                exterior: exterior.clone(),
                holes: holes.clone(),
            }],
            Self::MultiPolygon(polys) => polys.clone(),
            Self::GeometryCollection(geoms) => geoms.iter().flat_map(Self::as_polygons).collect(),
            _ => Vec::new(),
        }
    }

    fn boundary_segments(&self) -> Vec<(Coord, Coord)> {
        let mut segs = Vec::new();
        match self {
            Self::LineString(pts) => {
                for w in pts.windows(2) {
                    segs.push((w[0], w[1]));
                }
            }
            Self::MultiLineString(lines) => {
                for l in lines {
                    for w in l.windows(2) {
                        segs.push((w[0], w[1]));
                    }
                }
            }
            Self::Polygon { exterior, holes } => {
                push_ring_segments(exterior, &mut segs);
                for h in holes {
                    push_ring_segments(h, &mut segs);
                }
            }
            Self::MultiPolygon(polys) => {
                for p in polys {
                    push_ring_segments(&p.exterior, &mut segs);
                    for h in &p.holes {
                        push_ring_segments(h, &mut segs);
                    }
                }
            }
            Self::GeometryCollection(geoms) => {
                for g in geoms {
                    segs.extend(g.boundary_segments());
                }
            }
            _ => {}
        }
        segs
    }
}

fn push_ring_segments(ring: &[Coord], segs: &mut Vec<(Coord, Coord)>) {
    let pts = open_ring(ring);
    if pts.len() < 2 {
        return;
    }
    for i in 0..pts.len() {
        segs.push((pts[i], pts[(i + 1) % pts.len()]));
    }
}

fn mean_coords(g: &Geometry) -> Result<Coord, GeoError> {
    let mut pts = Vec::new();
    g.collect_coords(&mut pts);
    if pts.is_empty() {
        return Err(GeoError::Geo(
            "cannot compute centroid of empty geometry".into(),
        ));
    }
    let n = pts.len() as f64;
    let sx: f64 = pts.iter().map(|c| c[0]).sum();
    let sy: f64 = pts.iter().map(|c| c[1]).sum();
    Ok([sx / n, sy / n])
}

fn linestring_centroid(pts: &[Coord]) -> Result<Coord, GeoError> {
    if pts.is_empty() {
        return Err(GeoError::Geo("empty linestring".into()));
    }
    if pts.len() == 1 {
        return Ok(pts[0]);
    }
    let mut total = 0.0;
    let mut wx = 0.0;
    let mut wy = 0.0;
    for w in pts.windows(2) {
        let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        wx += (w[0][0] + w[1][0]) * 0.5 * len;
        wy += (w[0][1] + w[1][1]) * 0.5 * len;
        total += len;
    }
    if total > 1e-15 {
        Ok([wx / total, wy / total])
    } else {
        Ok(pts[0])
    }
}

fn ring_centroid_area(ring: &[Coord]) -> (Coord, f64) {
    let pts = open_ring(ring);
    let n = pts.len();
    if n < 3 {
        return ([0.0, 0.0], 0.0);
    }
    let mut a2 = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for i in 0..n {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % n];
        let cr = p0[0] * p1[1] - p1[0] * p0[1];
        a2 += cr;
        cx += (p0[0] + p1[0]) * cr;
        cy += (p0[1] + p1[1]) * cr;
    }
    let area = a2 * 0.5;
    if area.abs() < 1e-15 {
        let mx = pts.iter().map(|p| p[0]).sum::<f64>() / n as f64;
        let my = pts.iter().map(|p| p[1]).sum::<f64>() / n as f64;
        ([mx, my], 0.0)
    } else {
        ([cx / (3.0 * a2), cy / (3.0 * a2)], area.abs())
    }
}

fn polygon_centroid(exterior: &[Coord], holes: &[Vec<Coord>]) -> Result<Coord, GeoError> {
    if exterior.is_empty() {
        return Err(GeoError::Geo("empty polygon".into()));
    }
    let (ec, ea) = ring_centroid_area(exterior);
    if ea < 1e-15 {
        return Ok(ec);
    }
    let mut net_a = ea;
    let mut wx = ec[0] * ea;
    let mut wy = ec[1] * ea;
    for h in holes {
        let (hc, ha) = ring_centroid_area(h);
        net_a -= ha;
        wx -= hc[0] * ha;
        wy -= hc[1] * ha;
    }
    if net_a.abs() > 1e-15 {
        Ok([wx / net_a, wy / net_a])
    } else {
        Ok(ec)
    }
}

fn point_in_ring(pt: Coord, ring: &[Coord]) -> bool {
    let pts = open_ring(ring);
    let n = pts.len();
    if n < 3 {
        return false;
    }
    // Check boundary inclusion first
    for i in 0..n {
        if point_to_segment_planar(pt, pts[i], pts[(i + 1) % n]).0 < 1e-10 {
            return true;
        }
    }
    // Ray casting
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let pi = pts[i];
        let pj = pts[j];
        let intersects = ((pi[1] > pt[1]) != (pj[1] > pt[1]))
            && (pt[0] < (pj[0] - pi[0]) * (pt[1] - pi[1]) / (pj[1] - pi[1]) + pi[0]);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn point_in_polygon(pt: Coord, exterior: &[Coord], holes: &[Vec<Coord>]) -> bool {
    if !point_in_ring(pt, exterior) {
        return false;
    }
    for h in holes {
        let on_hole_edge = {
            let pts = open_ring(h);
            (0..pts.len())
                .any(|i| point_to_segment_planar(pt, pts[i], pts[(i + 1) % pts.len()]).0 < 1e-10)
        };
        if !on_hole_edge && point_in_ring(pt, h) {
            return false;
        }
    }
    true
}

fn cross(o: Coord, a: Coord, b: Coord) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn point_to_segment_planar(p: Coord, a: Coord, b: Coord) -> (f64, Coord) {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-24 {
        return ((p[0] - a[0]).hypot(p[1] - a[1]), a);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len_sq).clamp(0.0, 1.0);
    let proj = [a[0] + t * dx, a[1] + t * dy];
    ((p[0] - proj[0]).hypot(p[1] - proj[1]), proj)
}

fn on_segment(p: Coord, q: Coord, r: Coord) -> bool {
    q[0] <= p[0].max(r[0]) + 1e-12
        && q[0] >= p[0].min(r[0]) - 1e-12
        && q[1] <= p[1].max(r[1]) + 1e-12
        && q[1] >= p[1].min(r[1]) - 1e-12
}

fn segments_intersect(p1: Coord, q1: Coord, p2: Coord, q2: Coord) -> bool {
    let o1 = cross(p1, q1, p2);
    let o2 = cross(p1, q1, q2);
    let o3 = cross(p2, q2, p1);
    let o4 = cross(p2, q2, q1);
    let eps = 1e-12;
    if (o1 > eps && o2 < -eps || o1 < -eps && o2 > eps)
        && (o3 > eps && o4 < -eps || o3 < -eps && o4 > eps)
    {
        return true;
    }
    if o1.abs() <= eps && on_segment(p1, p2, q1) {
        return true;
    }
    if o2.abs() <= eps && on_segment(p1, q2, q1) {
        return true;
    }
    if o3.abs() <= eps && on_segment(p2, p1, q2) {
        return true;
    }
    if o4.abs() <= eps && on_segment(p2, q1, q2) {
        return true;
    }
    false
}

fn segments_proper_cross(p1: Coord, q1: Coord, p2: Coord, q2: Coord) -> bool {
    let o1 = cross(p1, q1, p2);
    let o2 = cross(p1, q1, q2);
    let o3 = cross(p2, q2, p1);
    let o4 = cross(p2, q2, q1);
    let eps = 1e-11;
    ((o1 > eps && o2 < -eps) || (o1 < -eps && o2 > eps))
        && ((o3 > eps && o4 < -eps) || (o3 < -eps && o4 > eps))
}

// ---------------------------------------------------------------------------
// Local tangent-plane projection & buffering
// ---------------------------------------------------------------------------

struct LocalTangentPlane {
    lon0: f64,
    lat0: f64,
    m_per_deg_lon: f64,
    m_per_deg_lat: f64,
}

impl LocalTangentPlane {
    fn new(origin: Coord) -> Self {
        let lat_rad = origin[1].to_radians();
        let m_per_deg_lat =
            111_132.92 - 559.82 * (2.0 * lat_rad).cos() + 1.175 * (4.0 * lat_rad).cos();
        let m_per_deg_lon = (111_412.84 * lat_rad.cos() - 93.5 * (3.0 * lat_rad).cos()).max(1.0);
        Self {
            lon0: origin[0],
            lat0: origin[1],
            m_per_deg_lon,
            m_per_deg_lat,
        }
    }

    fn to_meters(&self, c: Coord) -> Coord {
        [
            (c[0] - self.lon0) * self.m_per_deg_lon,
            (c[1] - self.lat0) * self.m_per_deg_lat,
        ]
    }

    fn to_wgs84(&self, m: Coord) -> Coord {
        [
            self.lon0 + m[0] / self.m_per_deg_lon,
            self.lat0 + m[1] / self.m_per_deg_lat,
        ]
    }
}

fn circle_ring(center: Coord, radius: f64, segments: usize) -> Vec<Coord> {
    (0..segments)
        .map(|i| {
            let theta = 2.0 * PI * (i as f64) / (segments as f64);
            [
                center[0] + radius * theta.cos(),
                center[1] + radius * theta.sin(),
            ]
        })
        .collect()
}

fn offset_ccw_ring(ring: &[Coord], dist: f64, arc_steps: usize) -> Vec<Coord> {
    let n = ring.len();
    let mut out = Vec::with_capacity(n * arc_steps);
    for i in 0..n {
        let prev = ring[(i + n - 1) % n];
        let curr = ring[i];
        let next = ring[(i + 1) % n];
        let n1 = outward_normal(prev, curr);
        let n2 = outward_normal(curr, next);
        let a1 = n1[1].atan2(n1[0]);
        let mut a2 = n2[1].atan2(n2[0]);
        // Walk counter-clockwise arc for convex corners
        while a2 < a1 {
            a2 += 2.0 * PI;
        }
        let sweep = a2 - a1;
        if sweep <= PI + 1e-6 {
            let steps = ((sweep / (PI * 0.5) * arc_steps as f64).ceil() as usize).max(1);
            for s in 0..=steps {
                let ang = a1 + sweep * (s as f64 / steps as f64);
                out.push([curr[0] + dist * ang.cos(), curr[1] + dist * ang.sin()]);
            }
        } else {
            // Concave corner: miter intersection
            let bis = [n1[0] + n2[0], n1[1] + n2[1]];
            let blen = bis[0].hypot(bis[1]).max(1e-9);
            out.push([
                curr[0] + dist * bis[0] / blen,
                curr[1] + dist * bis[1] / blen,
            ]);
        }
    }
    out
}

fn outward_normal(a: Coord, b: Coord) -> Coord {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy).max(1e-12);
    // For CCW ring, outward normal points to the right of edge (a -> b)
    [dy / len, -dx / len]
}

// ---------------------------------------------------------------------------
// Ramer-Douglas-Peucker simplification
// ---------------------------------------------------------------------------

fn rdp_simplify(pts: &[Coord], tol: f64) -> Vec<Coord> {
    if pts.len() <= 2 || tol <= 0.0 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        let mut max_d = 0.0;
        let mut idx = start;
        for (i, &p) in pts.iter().enumerate().take(end).skip(start + 1) {
            let (d, _) = point_to_segment_planar(p, pts[start], pts[end]);
            if d > max_d {
                max_d = d;
                idx = i;
            }
        }
        if max_d > tol && idx != start {
            keep[idx] = true;
            stack.push((start, idx));
            stack.push((idx, end));
        }
    }
    pts.iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

fn simplify_ring(ring: &[Coord], tol: f64) -> Vec<Coord> {
    let open = open_ring(ring);
    if open.len() <= 3 {
        return ring.to_vec();
    }
    let simp = rdp_simplify(open, tol);
    if simp.len() < 3 {
        ring.to_vec()
    } else {
        close_ring(simp)
    }
}

// ---------------------------------------------------------------------------
// Exact polygon-polygon clipping area via ear-clipping + Sutherland-Hodgman
// ---------------------------------------------------------------------------

fn clip_polygon_pair_area(a: &PolygonData, b: &PolygonData) -> (f64, f64) {
    let ext_a = triangulate_ring(&a.exterior);
    let ext_b = triangulate_ring(&b.exterior);
    let (mut p_area, mut s_area) = clip_triangle_sets(&ext_a, &ext_b);

    // Subtract intersections with holes of A and B (inclusion-exclusion)
    for ha in &a.holes {
        let tha = triangulate_ring(ha);
        let (p, s) = clip_triangle_sets(&tha, &ext_b);
        p_area -= p;
        s_area -= s;
    }
    for hb in &b.holes {
        let thb = triangulate_ring(hb);
        let (p, s) = clip_triangle_sets(&ext_a, &thb);
        p_area -= p;
        s_area -= s;
    }
    for ha in &a.holes {
        let tha = triangulate_ring(ha);
        for hb in &b.holes {
            let thb = triangulate_ring(hb);
            let (p, s) = clip_triangle_sets(&tha, &thb);
            p_area += p;
            s_area += s;
        }
    }
    (p_area.max(0.0), s_area.max(0.0))
}

fn clip_triangle_sets(tris_a: &[[Coord; 3]], tris_b: &[[Coord; 3]]) -> (f64, f64) {
    let mut planar = 0.0;
    let mut sqm = 0.0;
    for ta in tris_a {
        for tb in tris_b {
            let clipped = sutherland_hodgman_convex(ta, tb);
            if clipped.len() >= 3 {
                planar += ring_planar_signed_area(&clipped).abs();
                sqm += ring_geodesic_area_sqm(&clipped);
            }
        }
    }
    (planar, sqm)
}

/// Ear-clipping triangulation of any simple polygon ring into CCW triangles.
fn triangulate_ring(ring: &[Coord]) -> Vec<[Coord; 3]> {
    let mut verts: Vec<Coord> = open_ring(ring).to_vec();
    if verts.len() < 3 {
        return Vec::new();
    }
    if ring_planar_signed_area(&verts) < 0.0 {
        verts.reverse();
    }
    let mut tris = Vec::with_capacity(verts.len().saturating_sub(2));
    let mut guard = verts.len() * verts.len() + 10;
    while verts.len() > 3 && guard > 0 {
        guard -= 1;
        let n = verts.len();
        let mut clipped_ear = false;
        for i in 0..n {
            let prev = verts[(i + n - 1) % n];
            let curr = verts[i];
            let next = verts[(i + 1) % n];
            if cross(prev, curr, next) <= 1e-14 {
                continue;
            }
            let any_inside = (0..n).any(|j| {
                j != i
                    && j != (i + n - 1) % n
                    && j != (i + 1) % n
                    && point_in_triangle(verts[j], prev, curr, next)
            });
            if !any_inside {
                tris.push([prev, curr, next]);
                verts.remove(i);
                clipped_ear = true;
                break;
            }
        }
        if !clipped_ear {
            break;
        }
    }
    if verts.len() == 3 {
        tris.push([verts[0], verts[1], verts[2]]);
    }
    tris
}

fn point_in_triangle(p: Coord, a: Coord, b: Coord, c: Coord) -> bool {
    let c1 = cross(a, b, p);
    let c2 = cross(b, c, p);
    let c3 = cross(c, a, p);
    c1 >= -1e-14 && c2 >= -1e-14 && c3 >= -1e-14
}

/// Clip a subject polygon against a CCW convex clip polygon (Sutherland-Hodgman).
fn sutherland_hodgman_convex(subject: &[Coord], clip_ccw: &[Coord]) -> Vec<Coord> {
    let mut output = subject.to_vec();
    let m = clip_ccw.len();
    for i in 0..m {
        let cp1 = clip_ccw[i];
        let cp2 = clip_ccw[(i + 1) % m];
        let input = output;
        output = Vec::new();
        if input.is_empty() {
            break;
        }
        let mut s = *input.last().unwrap();
        for &e in &input {
            let e_in = cross(cp1, cp2, e) >= -1e-14;
            let s_in = cross(cp1, cp2, s) >= -1e-14;
            if e_in {
                if !s_in && let Some(inter) = line_intersect(s, e, cp1, cp2) {
                    output.push(inter);
                }
                output.push(e);
            } else if s_in && let Some(inter) = line_intersect(s, e, cp1, cp2) {
                output.push(inter);
            }
            s = e;
        }
    }
    output
}

fn line_intersect(a1: Coord, a2: Coord, b1: Coord, b2: Coord) -> Option<Coord> {
    let dax = a2[0] - a1[0];
    let day = a2[1] - a1[1];
    let dbx = b2[0] - b1[0];
    let dby = b2[1] - b1[1];
    let denom = dax * dby - day * dbx;
    if denom.abs() < 1e-18 {
        return None;
    }
    let t = ((b1[0] - a1[0]) * dby - (b1[1] - a1[1]) * dbx) / denom;
    Some([a1[0] + t * dax, a1[1] + t * day])
}
