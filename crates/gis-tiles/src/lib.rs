//! Pure-Rust Mapbox Vector Tiles (MVT v2.1) and PMTiles v3 cloud-native tile archive
//! encoder/decoder. Zero `protoc` or C dependencies; native & WASM-ready.

pub mod mvt;
pub mod pmtiles;

pub use mvt::{
    DEFAULT_EXTENT, MvtFeature, MvtGeomType, MvtLayer, MvtTile, MvtValue, TileEncodeOptions,
    build_vector_pmtiles, decode_mvt, encode_mvt, feature_from_geometry,
    feature_from_geometry_with_options, json_props_to_mvt,
};
pub use pmtiles::{
    DirEntry, DirLookup, FileRangeReader, HEADER_LEN, MAX_ROOT_DIR_BYTES, PMTilesArchive,
    PMTilesBuilder, PMTilesHeader, PMTilesReader, RangeReader, SliceRangeReader, TileCompression,
    TileType, decode_directory_section, decode_header, decompress_section, hilbert_to_zxy,
    lookup_entry, zxy_to_hilbert,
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
    #[error("io error: {0}")]
    Io(String),
}
