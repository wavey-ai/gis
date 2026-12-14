//! Pure-Rust geospatial Coordinate Reference Systems (CRS), high-precision WGS84
//! projections (Web Mercator, Krüger UTM, Albers Equal Area Conic), and slippy-map
//! XYZ / Quadkey tile math. Zero C/C++ dependencies (`PROJ`/`GDAL` not required).

use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use thiserror::Error;

/// WGS84 ellipsoid semi-major axis (meters).
pub const WGS84_A: f64 = 6_378_137.0;
/// WGS84 ellipsoid flattening.
pub const WGS84_F: f64 = 1.0 / 298.257_223_563;
/// WGS84 first eccentricity squared.
pub const WGS84_E2: f64 = WGS84_F * (2.0 - WGS84_F);
/// Web Mercator maximum latitude (~85.05112878°).
pub const WEB_MERCATOR_MAX_LAT: f64 = 85.051_128_779_806_6;

/// Error returned by projection or tile coordinate operations.
#[derive(Debug, Error, PartialEq)]
pub enum ProjError {
    #[error("unsupported EPSG code: {0}")]
    UnsupportedEpsg(u32),
    #[error("invalid UTM zone {0} (must be 1..=60)")]
    InvalidUtmZone(u8),
    #[error("non-finite or out-of-range coordinate: [{0}, {1}]")]
    InvalidCoordinate(f64, f64),
    #[error("invalid quadkey: {0}")]
    InvalidQuadkey(String),
}

/// Supported Coordinate Reference Systems.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "crs", rename_all = "snake_case")]
pub enum Crs {
    /// WGS84 geographic longitude/latitude in degrees (`EPSG:4326`).
    Wgs84,
    /// Spherical Web Mercator in meters (`EPSG:3857`).
    WebMercator,
    /// Universal Transverse Mercator (`EPSG:32601..32660` north, `32701..32760` south).
    Utm { zone: u8, north: bool },
    /// WGS84 Albers Equal Area Conic in meters (e.g. `EPSG:5070` CONUS Albers).
    AlbersEqualArea {
        lat1: f64,
        lat2: f64,
        lat0: f64,
        lon0: f64,
        false_easting: f64,
        false_northing: f64,
    },
}

impl Crs {
    /// Contiguous US Albers Equal Area Conic (`EPSG:5070`).
    pub const fn us_albers() -> Self {
        Self::AlbersEqualArea {
            lat1: 29.5,
            lat2: 45.5,
            lat0: 23.0,
            lon0: -96.0,
            false_easting: 0.0,
            false_northing: 0.0,
        }
    }

    /// Construct a [`Crs`] from a standard EPSG code.
    pub fn from_epsg(code: u32) -> Result<Self, ProjError> {
        match code {
            4326 => Ok(Self::Wgs84),
            3857 | 900913 => Ok(Self::WebMercator),
            5070 => Ok(Self::us_albers()),
            32601..=32660 => Ok(Self::Utm {
                zone: (code - 32600) as u8,
                north: true,
            }),
            32701..=32760 => Ok(Self::Utm {
                zone: (code - 32700) as u8,
                north: false,
            }),
            other => Err(ProjError::UnsupportedEpsg(other)),
        }
    }

    /// Return the EPSG code for standard CRSs, if defined.
    pub fn to_epsg(&self) -> Option<u32> {
        match *self {
            Self::Wgs84 => Some(4326),
            Self::WebMercator => Some(3857),
            Self::Utm { zone, north } if (1..=60).contains(&zone) => {
                Some(if north { 32600 } else { 32700 } + u32::from(zone))
            }
            Self::AlbersEqualArea {
                lat1,
                lat2,
                lat0,
                lon0,
                false_easting,
                false_northing,
            } if (lat1 - 29.5).abs() < 1e-9
                && (lat2 - 45.5).abs() < 1e-9
                && (lat0 - 23.0).abs() < 1e-9
                && (lon0 - (-96.0)).abs() < 1e-9
                && false_easting == 0.0
                && false_northing == 0.0 =>
            {
                Some(5070)
            }
            _ => None,
        }
    }

    /// Automatically pick the local metric UTM zone for a WGS84 `(lon, lat)` coordinate
    /// (including standard Norway and Svalbard exceptions).
    pub fn utm_for_lon_lat(lon: f64, lat: f64) -> Result<Self, ProjError> {
        if !lon.is_finite() || !lat.is_finite() || !(-80.0..=84.0).contains(&lat) {
            return Err(ProjError::InvalidCoordinate(lon, lat));
        }
        let lon_norm = ((lon + 180.0).rem_euclid(360.0)) - 180.0;
        let mut zone = (((lon_norm + 180.0) / 6.0).floor() as i32 + 1).clamp(1, 60) as u8;
        if (56.0..64.0).contains(&lat) && (3.0..12.0).contains(&lon_norm) {
            zone = 32;
        } else if (72.0..84.0).contains(&lat) {
            if (0.0..9.0).contains(&lon_norm) {
                zone = 31;
            } else if (9.0..21.0).contains(&lon_norm) {
                zone = 33;
            } else if (21.0..33.0).contains(&lon_norm) {
                zone = 35;
            } else if (33.0..42.0).contains(&lon_norm) {
                zone = 37;
            }
        }
        Ok(Self::Utm {
            zone,
            north: lat >= 0.0,
        })
    }

    /// Project a WGS84 `[lon, lat]` coordinate (degrees) into this CRS.
    pub fn forward(&self, lon_lat: [f64; 2]) -> Result<[f64; 2], ProjError> {
        let [lon, lat] = lon_lat;
        if !lon.is_finite() || !lat.is_finite() {
            return Err(ProjError::InvalidCoordinate(lon, lat));
        }
        match *self {
            Self::Wgs84 => Ok([lon, lat]),
            Self::WebMercator => {
                let lat_clamped = lat.clamp(-WEB_MERCATOR_MAX_LAT, WEB_MERCATOR_MAX_LAT);
                let x = WGS84_A * lon.to_radians();
                let y = WGS84_A * (FRAC_PI_4 + lat_clamped.to_radians() * 0.5).tan().ln();
                Ok([x, y])
            }
            Self::Utm { zone, north } => utm_forward(lon, lat, zone, north),
            Self::AlbersEqualArea {
                lat1,
                lat2,
                lat0,
                lon0,
                false_easting,
                false_northing,
            } => albers_forward(
                lon,
                lat,
                lat1,
                lat2,
                lat0,
                lon0,
                false_easting,
                false_northing,
            ),
        }
    }

    /// Unproject a coordinate `[x, y]` in this CRS back to WGS84 `[lon, lat]` degrees.
    pub fn inverse(&self, xy: [f64; 2]) -> Result<[f64; 2], ProjError> {
        let [x, y] = xy;
        if !x.is_finite() || !y.is_finite() {
            return Err(ProjError::InvalidCoordinate(x, y));
        }
        match *self {
            Self::Wgs84 => Ok([x, y]),
            Self::WebMercator => {
                let lon = (x / WGS84_A).to_degrees();
                let lat = (2.0 * (y / WGS84_A).exp().atan() - FRAC_PI_2).to_degrees();
                Ok([lon, lat])
            }
            Self::Utm { zone, north } => utm_inverse(x, y, zone, north),
            Self::AlbersEqualArea {
                lat1,
                lat2,
                lat0,
                lon0,
                false_easting,
                false_northing,
            } => albers_inverse(x, y, lat1, lat2, lat0, lon0, false_easting, false_northing),
        }
    }
}

/// Transform a coordinate directly from `from` CRS to `to` CRS via WGS84.
pub fn transform(coord: [f64; 2], from: Crs, to: Crs) -> Result<[f64; 2], ProjError> {
    if from == to {
        return Ok(coord);
    }
    let wgs = from.inverse(coord)?;
    to.forward(wgs)
}

// ---------------------------------------------------------------------------
// High-precision Krüger 4th-order UTM (WGS84, < 1 mm round-trip accuracy)
// ---------------------------------------------------------------------------

const UTM_K0: f64 = 0.9996;
const UTM_FE: f64 = 500_000.0;
const UTM_FN_SOUTH: f64 = 10_000_000.0;

fn utm_forward(lon_deg: f64, lat_deg: f64, zone: u8, north: bool) -> Result<[f64; 2], ProjError> {
    if !(1..=60).contains(&zone) {
        return Err(ProjError::InvalidUtmZone(zone));
    }
    let n = WGS84_F / (2.0 - WGS84_F);
    let n2 = n * n;
    let n3 = n2 * n;
    let n4 = n3 * n;

    let a_bar = (WGS84_A / (1.0 + n)) * (1.0 + n2 / 4.0 + n4 / 64.0);
    let alpha = [
        0.5 * n - (2.0 / 3.0) * n2 + (5.0 / 16.0) * n3 + (41.0 / 180.0) * n4,
        (13.0 / 48.0) * n2 - (3.0 / 5.0) * n3 + (557.0 / 1440.0) * n4,
        (61.0 / 240.0) * n3 - (103.0 / 140.0) * n4,
        (49561.0 / 161280.0) * n4,
    ];

    let phi = lat_deg.to_radians();
    let lon0 = (f64::from(zone) * 6.0 - 183.0).to_radians();
    let dlon = lon_deg.to_radians() - lon0;

    let e = WGS84_E2.sqrt();
    let sin_phi = phi.sin();
    let t = (phi.tan().asinh() - e * (e * sin_phi).atanh()).sinh();
    let cos_dlon = dlon.cos();
    let xi_p = t.atan2(cos_dlon);
    let eta_p = (dlon.sin() / (t * t + cos_dlon * cos_dlon).sqrt()).asinh();

    let mut xi = xi_p;
    let mut eta = eta_p;
    for (j, &a_j) in alpha.iter().enumerate() {
        let k = 2.0 * (j + 1) as f64;
        xi += a_j * (k * xi_p).sin() * (k * eta_p).cosh();
        eta += a_j * (k * xi_p).cos() * (k * eta_p).sinh();
    }

    let easting = UTM_FE + UTM_K0 * a_bar * eta;
    let northing = (if north { 0.0 } else { UTM_FN_SOUTH }) + UTM_K0 * a_bar * xi;
    Ok([easting, northing])
}

fn utm_inverse(easting: f64, northing: f64, zone: u8, north: bool) -> Result<[f64; 2], ProjError> {
    if !(1..=60).contains(&zone) {
        return Err(ProjError::InvalidUtmZone(zone));
    }
    let n = WGS84_F / (2.0 - WGS84_F);
    let n2 = n * n;
    let n3 = n2 * n;
    let n4 = n3 * n;

    let a_bar = (WGS84_A / (1.0 + n)) * (1.0 + n2 / 4.0 + n4 / 64.0);
    let beta = [
        0.5 * n - (2.0 / 3.0) * n2 + (37.0 / 96.0) * n3 - (1.0 / 360.0) * n4,
        (1.0 / 48.0) * n2 + (1.0 / 15.0) * n3 - (437.0 / 1440.0) * n4,
        (17.0 / 480.0) * n3 - (37.0 / 840.0) * n4,
        (4397.0 / 161280.0) * n4,
    ];
    let delta = [
        2.0 * n - (2.0 / 3.0) * n2 - 2.0 * n3 + (116.0 / 45.0) * n4,
        (7.0 / 3.0) * n2 - (8.0 / 5.0) * n3 - (227.0 / 45.0) * n4,
        (56.0 / 15.0) * n3 - (136.0 / 35.0) * n4,
        (4279.0 / 630.0) * n4,
    ];

    let xi = (northing - if north { 0.0 } else { UTM_FN_SOUTH }) / (UTM_K0 * a_bar);
    let eta = (easting - UTM_FE) / (UTM_K0 * a_bar);

    let mut xi_p = xi;
    let mut eta_p = eta;
    for (j, &b_j) in beta.iter().enumerate() {
        let k = 2.0 * (j + 1) as f64;
        xi_p -= b_j * (k * xi).sin() * (k * eta).cosh();
        eta_p -= b_j * (k * xi).cos() * (k * eta).sinh();
    }

    let chi = (xi_p.sin() / eta_p.cosh()).asin();
    let mut phi = chi;
    for (j, &d_j) in delta.iter().enumerate() {
        let k = 2.0 * (j + 1) as f64;
        phi += d_j * (k * chi).sin();
    }
    let lon0 = f64::from(zone) * 6.0 - 183.0;
    let lon = lon0 + (eta_p.sinh() / xi_p.cos()).atan().to_degrees();
    Ok([lon, phi.to_degrees()])
}

// ---------------------------------------------------------------------------
// WGS84 Albers Equal Area Conic
// ---------------------------------------------------------------------------

fn albers_m(phi: f64) -> f64 {
    phi.cos() / (1.0 - WGS84_E2 * phi.sin().powi(2)).sqrt()
}

fn albers_q(phi: f64) -> f64 {
    let e = WGS84_E2.sqrt();
    let s = phi.sin();
    (1.0 - WGS84_E2)
        * (s / (1.0 - WGS84_E2 * s * s) - (1.0 / (2.0 * e)) * ((1.0 - e * s) / (1.0 + e * s)).ln())
}

#[allow(clippy::too_many_arguments)]
fn albers_forward(
    lon_deg: f64,
    lat_deg: f64,
    lat1_deg: f64,
    lat2_deg: f64,
    lat0_deg: f64,
    lon0_deg: f64,
    fe: f64,
    fn_: f64,
) -> Result<[f64; 2], ProjError> {
    let phi = lat_deg.to_radians();
    let phi1 = lat1_deg.to_radians();
    let phi2 = lat2_deg.to_radians();
    let phi0 = lat0_deg.to_radians();
    let m1 = albers_m(phi1);
    let m2 = albers_m(phi2);
    let q1 = albers_q(phi1);
    let q2 = albers_q(phi2);
    let q0 = albers_q(phi0);
    let q = albers_q(phi);

    let n = (m1 * m1 - m2 * m2) / (q2 - q1);
    let c = m1 * m1 + n * q1;
    let rho0 = WGS84_A * (c - n * q0).sqrt() / n;
    let rho = WGS84_A * (c - n * q).sqrt() / n;
    let theta = n * (lon_deg - lon0_deg).to_radians();

    let x = fe + rho * theta.sin();
    let y = fn_ + rho0 - rho * theta.cos();
    Ok([x, y])
}

#[allow(clippy::too_many_arguments)]
fn albers_inverse(
    x: f64,
    y: f64,
    lat1_deg: f64,
    lat2_deg: f64,
    lat0_deg: f64,
    lon0_deg: f64,
    fe: f64,
    fn_: f64,
) -> Result<[f64; 2], ProjError> {
    let phi1 = lat1_deg.to_radians();
    let phi2 = lat2_deg.to_radians();
    let phi0 = lat0_deg.to_radians();
    let m1 = albers_m(phi1);
    let m2 = albers_m(phi2);
    let q1 = albers_q(phi1);
    let q2 = albers_q(phi2);
    let q0 = albers_q(phi0);

    let n = (m1 * m1 - m2 * m2) / (q2 - q1);
    let c = m1 * m1 + n * q1;
    let rho0 = WGS84_A * (c - n * q0).sqrt() / n;

    let dx = x - fe;
    let dy = rho0 - (y - fn_);
    let rho = dx.hypot(dy);
    let theta = if n < 0.0 {
        (-dx).atan2(-dy)
    } else {
        dx.atan2(dy)
    };
    let q = (c - (rho * n / WGS84_A).powi(2)) / n;

    // Iterative authalic latitude inversion
    let e = WGS84_E2.sqrt();
    let mut phi = (q * 0.5).clamp(-1.0, 1.0).asin();
    for _ in 0..12 {
        let s = phi.sin();
        let one_minus_e2s2 = 1.0 - WGS84_E2 * s * s;
        let dphi = (one_minus_e2s2 * one_minus_e2s2 / (2.0 * phi.cos()))
            * (q / (1.0 - WGS84_E2) - s / one_minus_e2s2
                + (1.0 / (2.0 * e)) * ((1.0 - e * s) / (1.0 + e * s)).ln());
        phi += dphi;
        if dphi.abs() < 1e-12 {
            break;
        }
    }
    let lon = lon0_deg + (theta / n).to_degrees();
    Ok([lon, phi.to_degrees()])
}

// ---------------------------------------------------------------------------
// Slippy-Map XYZ & Quadkey Tile Math
// ---------------------------------------------------------------------------

/// A Web Mercator slippy-map tile coordinate (`z/x/y`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TileCoord {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl TileCoord {
    /// Convert a WGS84 `(lon, lat)` at zoom `z` (0..=24) into its slippy-map [`TileCoord`].
    pub fn from_lon_lat(lon: f64, lat: f64, z: u8) -> Self {
        let n = f64::from(1u32 << z.min(24));
        let lat_rad = lat
            .clamp(-WEB_MERCATOR_MAX_LAT, WEB_MERCATOR_MAX_LAT)
            .to_radians();
        let x = (((lon + 180.0) / 360.0) * n).floor().clamp(0.0, n - 1.0) as u32;
        let y = ((1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / PI) * 0.5 * n)
            .floor()
            .clamp(0.0, n - 1.0) as u32;
        Self { z, x, y }
    }

    /// Return the WGS84 bounding box `[west, south, east, north]` of this tile in degrees.
    pub fn bounds_wgs84(self) -> [f64; 4] {
        let n = f64::from(1u32 << self.z.min(24));
        let west = f64::from(self.x) / n * 360.0 - 180.0;
        let east = f64::from(self.x + 1) / n * 360.0 - 180.0;
        let north = (PI * (1.0 - 2.0 * f64::from(self.y) / n))
            .sinh()
            .atan()
            .to_degrees();
        let south = (PI * (1.0 - 2.0 * f64::from(self.y + 1) / n))
            .sinh()
            .atan()
            .to_degrees();
        [west, south, east, north]
    }

    /// Encode this tile as a Bing Maps quadkey string (`"0"`..`"3"` digits).
    pub fn to_quadkey(self) -> String {
        let mut qk = String::with_capacity(usize::from(self.z));
        for i in (1..=self.z).rev() {
            let mask = 1u32 << (i - 1);
            let mut digit = b'0';
            if (self.x & mask) != 0 {
                digit += 1;
            }
            if (self.y & mask) != 0 {
                digit += 2;
            }
            qk.push(digit as char);
        }
        qk
    }

    /// Decode a Bing Maps quadkey string into a [`TileCoord`].
    pub fn from_quadkey(qk: &str) -> Result<Self, ProjError> {
        let z = u8::try_from(qk.len()).map_err(|_| ProjError::InvalidQuadkey(qk.into()))?;
        let mut x = 0u32;
        let mut y = 0u32;
        for (idx, ch) in qk.bytes().enumerate() {
            let mask = 1u32 << (usize::from(z) - 1 - idx);
            match ch {
                b'0' => {}
                b'1' => x |= mask,
                b'2' => y |= mask,
                b'3' => {
                    x |= mask;
                    y |= mask;
                }
                _ => return Err(ProjError::InvalidQuadkey(qk.into())),
            }
        }
        Ok(Self { z, x, y })
    }
}

/// Enumerate all slippy-map tiles covering a WGS84 bounding box `[west, south, east, north]` at zoom `z`.
pub fn tiles_for_bbox(bbox: [f64; 4], z: u8) -> Vec<TileCoord> {
    let [west, south, east, north] = bbox;
    let nw = TileCoord::from_lon_lat(west, north, z);
    let se = TileCoord::from_lon_lat(east, south, z);
    let mut out = Vec::new();
    for x in nw.x..=se.x {
        for y in nw.y..=se.y {
            out.push(TileCoord { z, x, y });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_mercator_round_trips_sub_millimeter() {
        let austin = [-97.7431, 30.2672];
        let merc = Crs::WebMercator.forward(austin).unwrap();
        let back = Crs::WebMercator.inverse(merc).unwrap();
        assert!((back[0] - austin[0]).abs() < 1e-10);
        assert!((back[1] - austin[1]).abs() < 1e-10);
    }

    #[test]
    fn utm_kruger_round_trips_and_matches_austin_zone_14n() {
        let austin = [-97.7431, 30.2672];
        let utm = Crs::utm_for_lon_lat(austin[0], austin[1]).unwrap();
        assert_eq!(
            utm,
            Crs::Utm {
                zone: 14,
                north: true
            }
        );
        assert_eq!(utm.to_epsg(), Some(32614));

        let xy = utm.forward(austin).unwrap();
        // Austin TX in EPSG:32614 is ~620,900 E, 3,349,000 N
        assert!((xy[0] - 620_900.0).abs() < 500.0, "easting={}", xy[0]);
        assert!((xy[1] - 3_349_000.0).abs() < 500.0, "northing={}", xy[1]);

        let back = utm.inverse(xy).unwrap();
        assert!((back[0] - austin[0]).abs() < 1e-9);
        assert!((back[1] - austin[1]).abs() < 1e-9);
    }

    #[test]
    fn albers_conus_epsg_5070_round_trips_precisely() {
        let denver = [-104.9903, 39.7392];
        let albers = Crs::from_epsg(5070).unwrap();
        assert_eq!(albers.to_epsg(), Some(5070));
        let xy = albers.forward(denver).unwrap();
        let back = albers.inverse(xy).unwrap();
        assert!((back[0] - denver[0]).abs() < 1e-9);
        assert!((back[1] - denver[1]).abs() < 1e-9);
    }

    #[test]
    fn tile_coord_and_quadkey_round_trip() {
        let tile = TileCoord::from_lon_lat(-97.7431, 30.2672, 12);
        let qk = tile.to_quadkey();
        assert_eq!(qk.len(), 12);
        assert_eq!(TileCoord::from_quadkey(&qk).unwrap(), tile);

        let bounds = tile.bounds_wgs84();
        assert!(bounds[0] <= -97.7431 && -97.7431 <= bounds[2]);
        assert!(bounds[1] <= 30.2672 && 30.2672 <= bounds[3]);
    }
}
