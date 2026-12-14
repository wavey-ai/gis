//! Pure-Rust Mapbox Vector Tiles (MVT v2.1) and PMTiles v3 cloud-native tile archive
//! encoder/decoder. Zero `protoc` or C dependencies; native & WASM-ready.

pub mod mvt;
pub mod pmtiles;

pub use mvt::{
    MvtFeature, MvtLayer, MvtTile, MvtValue, decode_mvt, encode_mvt, feature_from_geometry,
};
pub use pmtiles::{
    PMTilesArchive, PMTilesBuilder, PMTilesHeader, TileCompression, TileType, hilbert_to_zxy,
    zxy_to_hilbert,
};

use thiserror::Error;

/// Error returned while encoding or decoding MVT or PMTiles payloads.
#[derive(Debug, Error)]
pub enum TileError {
    #[error("invalid protobuf wire format: {0}")]
    Wire(String),
    #[error("invalid PMTiles archive: {0}")]
    PmTiles(String),
    #[error("compression error: {0}")]
    Compression(String),
}
