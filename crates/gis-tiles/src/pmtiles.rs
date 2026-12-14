//! Spec-compliant PMTiles v3 single-file cloud-native tile archive reader & writer.
//!
//! Implements the 127-byte PMTiles v3 header, Hilbert-curve tile IDs (`zxy_to_hilbert` /
//! `hilbert_to_zxy`), varint-encoded RLE directories, and gzip compression.

use crate::TileError;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use gis_proj::TileCoord;
use std::collections::BTreeMap;
use std::io::{Read, Write};

const PMTILES_MAGIC: &[u8; 7] = b"PMTiles";
const PMTILES_VERSION: u8 = 3;
const HEADER_LEN: usize = 127;

/// Compression algorithm used for PMTiles internal sections or tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TileCompression {
    Unknown = 0,
    None = 1,
    Gzip = 2,
    Brotli = 3,
    Zstd = 4,
}

impl TileCompression {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::None,
            2 => Self::Gzip,
            3 => Self::Brotli,
            4 => Self::Zstd,
            _ => Self::Unknown,
        }
    }
}

/// Payload format stored in each PMTiles tile entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TileType {
    Unknown = 0,
    Mvt = 1,
    Png = 2,
    Jpeg = 3,
    Webp = 4,
    Avif = 5,
}

impl TileType {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Mvt,
            2 => Self::Png,
            3 => Self::Jpeg,
            4 => Self::Webp,
            5 => Self::Avif,
            _ => Self::Unknown,
        }
    }
}

/// Parsed 127-byte PMTiles v3 header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PMTilesHeader {
    pub root_dir_offset: u64,
    pub root_dir_length: u64,
    pub metadata_offset: u64,
    pub metadata_length: u64,
    pub leaf_dirs_offset: u64,
    pub leaf_dirs_length: u64,
    pub tile_data_offset: u64,
    pub tile_data_length: u64,
    pub addressed_tiles_count: u64,
    pub tile_entries_count: u64,
    pub tile_contents_count: u64,
    pub clustered: bool,
    pub internal_compression: TileCompression,
    pub tile_compression: TileCompression,
    pub tile_type: TileType,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub min_lon_e7: i32,
    pub min_lat_e7: i32,
    pub max_lon_e7: i32,
    pub max_lat_e7: i32,
    pub center_zoom: u8,
    pub center_lon_e7: i32,
    pub center_lat_e7: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirEntry {
    tile_id: u64,
    offset: u64,
    length: u32,
    run_length: u32,
}

/// Convert a `(z, x, y)` slippy-map coordinate into its PMTiles v3 Hilbert-curve tile ID.
pub fn zxy_to_hilbert(tile: TileCoord) -> u64 {
    let z = u64::from(tile.z);
    let base: u64 = (0..z).map(|i| 1u64 << (2 * i)).sum();
    let n = 1u64 << z;
    let mut rx: u64;
    let mut ry: u64;
    let mut d = 0u64;
    let mut x = u64::from(tile.x);
    let mut y = u64::from(tile.y);
    let mut s = n >> 1;
    while s > 0 {
        rx = u64::from((x & s) != 0);
        ry = u64::from((y & s) != 0);
        d += s * s * ((3 * rx) ^ ry);
        hilbert_rot(n, &mut x, &mut y, rx, ry);
        s >>= 1;
    }
    base + d
}

/// Convert a PMTiles v3 Hilbert-curve tile ID back into `(z, x, y)`.
pub fn hilbert_to_zxy(tile_id: u64) -> TileCoord {
    let mut z = 0u8;
    let mut acc = 0u64;
    loop {
        let count = 1u64 << (2 * u64::from(z));
        if tile_id < acc + count {
            break;
        }
        acc += count;
        z += 1;
    }
    let pos = tile_id - acc;
    let n = 1u64 << u64::from(z);
    let mut t = pos;
    let mut x = 0u64;
    let mut y = 0u64;
    let mut s = 1u64;
    while s < n {
        let rx = 1 & (t / 2);
        let ry = 1 & (t ^ rx);
        hilbert_rot(s, &mut x, &mut y, rx, ry);
        x += s * rx;
        y += s * ry;
        t /= 4;
        s <<= 1;
    }
    TileCoord {
        z,
        x: x as u32,
        y: y as u32,
    }
}

fn hilbert_rot(n: u64, x: &mut u64, y: &mut u64, rx: u64, ry: u64) {
    if ry == 0 {
        if rx == 1 {
            *x = n - 1 - *x;
            *y = n - 1 - *y;
        }
        std::mem::swap(x, y);
    }
}

/// In-memory builder for producing a spec-compliant PMTiles v3 archive.
pub struct PMTilesBuilder {
    tile_type: TileType,
    metadata: serde_json::Value,
    tiles: BTreeMap<u64, Vec<u8>>,
}

impl PMTilesBuilder {
    pub fn new(tile_type: TileType) -> Self {
        Self {
            tile_type,
            metadata: serde_json::json!({}),
            tiles: BTreeMap::new(),
        }
    }

    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }

    /// Insert a tile payload (raw MVT / PNG / WebP bytes) at `coord`.
    pub fn insert(&mut self, coord: TileCoord, bytes: Vec<u8>) {
        self.tiles.insert(zxy_to_hilbert(coord), bytes);
    }

    /// Finalize into a complete PMTiles v3 byte archive (gzip-compressed directory + metadata).
    pub fn build(&self) -> Result<Vec<u8>, TileError> {
        let mut entries = Vec::with_capacity(self.tiles.len());
        let mut tile_data = Vec::new();
        let mut min_zoom = u8::MAX;
        let mut max_zoom = 0u8;

        for (&tile_id, bytes) in &self.tiles {
            let coord = hilbert_to_zxy(tile_id);
            min_zoom = min_zoom.min(coord.z);
            max_zoom = max_zoom.max(coord.z);
            let offset = tile_data.len() as u64;
            tile_data.extend_from_slice(bytes);
            entries.push(DirEntry {
                tile_id,
                offset,
                length: bytes.len() as u32,
                run_length: 1,
            });
        }
        if self.tiles.is_empty() {
            min_zoom = 0;
        }

        let root_dir = gzip_compress(&encode_directory(&entries))?;
        let meta_raw =
            serde_json::to_vec(&self.metadata).map_err(|e| TileError::PmTiles(e.to_string()))?;
        let metadata = gzip_compress(&meta_raw)?;

        let root_dir_offset = HEADER_LEN as u64;
        let root_dir_length = root_dir.len() as u64;
        let metadata_offset = root_dir_offset + root_dir_length;
        let metadata_length = metadata.len() as u64;
        let leaf_dirs_offset = metadata_offset + metadata_length;
        let leaf_dirs_length = 0u64;
        let tile_data_offset = leaf_dirs_offset;
        let tile_data_length = tile_data.len() as u64;

        let header = PMTilesHeader {
            root_dir_offset,
            root_dir_length,
            metadata_offset,
            metadata_length,
            leaf_dirs_offset,
            leaf_dirs_length,
            tile_data_offset,
            tile_data_length,
            addressed_tiles_count: entries.len() as u64,
            tile_entries_count: entries.len() as u64,
            tile_contents_count: entries.len() as u64,
            clustered: true,
            internal_compression: TileCompression::Gzip,
            tile_compression: TileCompression::None,
            tile_type: self.tile_type,
            min_zoom,
            max_zoom,
            min_lon_e7: -1_800_000_000,
            min_lat_e7: -850_000_000,
            max_lon_e7: 1_800_000_000,
            max_lat_e7: 850_000_000,
            center_zoom: min_zoom,
            center_lon_e7: 0,
            center_lat_e7: 0,
        };

        let mut archive =
            Vec::with_capacity(HEADER_LEN + root_dir.len() + metadata.len() + tile_data.len());
        archive.extend_from_slice(&encode_header(&header));
        archive.extend_from_slice(&root_dir);
        archive.extend_from_slice(&metadata);
        archive.extend_from_slice(&tile_data);
        Ok(archive)
    }
}

/// Reader for an in-memory PMTiles v3 archive.
pub struct PMTilesArchive {
    header: PMTilesHeader,
    entries: Vec<DirEntry>,
    metadata: serde_json::Value,
    bytes: Vec<u8>,
}

impl PMTilesArchive {
    /// Parse a PMTiles v3 archive from bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, TileError> {
        if bytes.len() < HEADER_LEN {
            return Err(TileError::PmTiles(
                "archive smaller than 127-byte header".into(),
            ));
        }
        let header = decode_header(&bytes[..HEADER_LEN])?;
        let dir_slice = slice_range(&bytes, header.root_dir_offset, header.root_dir_length)?;
        let dir_raw = decompress_section(dir_slice, header.internal_compression)?;
        let entries = decode_directory(&dir_raw)?;

        let meta_slice = slice_range(&bytes, header.metadata_offset, header.metadata_length)?;
        let meta_raw = decompress_section(meta_slice, header.internal_compression)?;
        let metadata = serde_json::from_slice(&meta_raw).unwrap_or(serde_json::json!({}));

        Ok(Self {
            header,
            entries,
            metadata,
            bytes,
        })
    }

    pub fn header(&self) -> &PMTilesHeader {
        &self.header
    }

    pub fn metadata(&self) -> &serde_json::Value {
        &self.metadata
    }

    /// Look up a tile by `(z, x, y)` in O(log N) time via Hilbert-ID binary search.
    pub fn get_tile(&self, coord: TileCoord) -> Result<Option<Vec<u8>>, TileError> {
        let target = zxy_to_hilbert(coord);
        let idx = self.entries.partition_point(|e| e.tile_id <= target);
        if idx == 0 {
            return Ok(None);
        }
        let entry = self.entries[idx - 1];
        if entry.run_length > 0 && target < entry.tile_id + u64::from(entry.run_length) {
            let raw = slice_range(
                &self.bytes,
                self.header.tile_data_offset + entry.offset,
                u64::from(entry.length),
            )?;
            let data = decompress_section(raw, self.header.tile_compression)?;
            Ok(Some(data))
        } else {
            Ok(None)
        }
    }
}

fn slice_range(bytes: &[u8], offset: u64, len: u64) -> Result<&[u8], TileError> {
    let start = offset as usize;
    let end = start
        .checked_add(len as usize)
        .ok_or_else(|| TileError::PmTiles("section range overflow".into()))?;
    bytes
        .get(start..end)
        .ok_or_else(|| TileError::PmTiles("section out of bounds".into()))
}

fn gzip_compress(data: &[u8]) -> Result<Vec<u8>, TileError> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)
        .map_err(|e| TileError::Compression(e.to_string()))?;
    enc.finish()
        .map_err(|e| TileError::Compression(e.to_string()))
}

fn decompress_section(data: &[u8], comp: TileCompression) -> Result<Vec<u8>, TileError> {
    match comp {
        TileCompression::None | TileCompression::Unknown => Ok(data.to_vec()),
        TileCompression::Gzip => {
            let mut dec = GzDecoder::new(data);
            let mut out = Vec::new();
            dec.read_to_end(&mut out)
                .map_err(|e| TileError::Compression(e.to_string()))?;
            Ok(out)
        }
        other => Err(TileError::Compression(format!(
            "unsupported PMTiles compression: {other:?}"
        ))),
    }
}

fn encode_header(h: &PMTilesHeader) -> [u8; HEADER_LEN] {
    let mut buf = [0u8; HEADER_LEN];
    buf[0..7].copy_from_slice(PMTILES_MAGIC);
    buf[7] = PMTILES_VERSION;
    buf[8..16].copy_from_slice(&h.root_dir_offset.to_le_bytes());
    buf[16..24].copy_from_slice(&h.root_dir_length.to_le_bytes());
    buf[24..32].copy_from_slice(&h.metadata_offset.to_le_bytes());
    buf[32..40].copy_from_slice(&h.metadata_length.to_le_bytes());
    buf[40..48].copy_from_slice(&h.leaf_dirs_offset.to_le_bytes());
    buf[48..56].copy_from_slice(&h.leaf_dirs_length.to_le_bytes());
    buf[56..64].copy_from_slice(&h.tile_data_offset.to_le_bytes());
    buf[64..72].copy_from_slice(&h.tile_data_length.to_le_bytes());
    buf[72..80].copy_from_slice(&h.addressed_tiles_count.to_le_bytes());
    buf[80..88].copy_from_slice(&h.tile_entries_count.to_le_bytes());
    buf[88..96].copy_from_slice(&h.tile_contents_count.to_le_bytes());
    buf[96] = u8::from(h.clustered);
    buf[97] = h.internal_compression as u8;
    buf[98] = h.tile_compression as u8;
    buf[99] = h.tile_type as u8;
    buf[100] = h.min_zoom;
    buf[101] = h.max_zoom;
    buf[102..106].copy_from_slice(&h.min_lon_e7.to_le_bytes());
    buf[106..110].copy_from_slice(&h.min_lat_e7.to_le_bytes());
    buf[110..114].copy_from_slice(&h.max_lon_e7.to_le_bytes());
    buf[114..118].copy_from_slice(&h.max_lat_e7.to_le_bytes());
    buf[118] = h.center_zoom;
    buf[119..123].copy_from_slice(&h.center_lon_e7.to_le_bytes());
    buf[123..127].copy_from_slice(&h.center_lat_e7.to_le_bytes());
    buf
}

fn decode_header(buf: &[u8]) -> Result<PMTilesHeader, TileError> {
    if &buf[0..7] != PMTILES_MAGIC || buf[7] != PMTILES_VERSION {
        return Err(TileError::PmTiles(
            "invalid PMTiles v3 magic/version".into(),
        ));
    }
    let u64_at = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
    let i32_at = |o: usize| i32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
    Ok(PMTilesHeader {
        root_dir_offset: u64_at(8),
        root_dir_length: u64_at(16),
        metadata_offset: u64_at(24),
        metadata_length: u64_at(32),
        leaf_dirs_offset: u64_at(40),
        leaf_dirs_length: u64_at(48),
        tile_data_offset: u64_at(56),
        tile_data_length: u64_at(64),
        addressed_tiles_count: u64_at(72),
        tile_entries_count: u64_at(80),
        tile_contents_count: u64_at(88),
        clustered: buf[96] == 1,
        internal_compression: TileCompression::from_u8(buf[97]),
        tile_compression: TileCompression::from_u8(buf[98]),
        tile_type: TileType::from_u8(buf[99]),
        min_zoom: buf[100],
        max_zoom: buf[101],
        min_lon_e7: i32_at(102),
        min_lat_e7: i32_at(106),
        max_lon_e7: i32_at(110),
        max_lat_e7: i32_at(114),
        center_zoom: buf[118],
        center_lon_e7: i32_at(119),
        center_lat_e7: i32_at(123),
    })
}

fn encode_directory(entries: &[DirEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    write_uvarint(&mut out, entries.len() as u64);
    let mut last_id = 0u64;
    for e in entries {
        write_uvarint(&mut out, e.tile_id - last_id);
        last_id = e.tile_id;
    }
    for e in entries {
        write_uvarint(&mut out, u64::from(e.run_length));
    }
    for e in entries {
        write_uvarint(&mut out, u64::from(e.length));
    }
    for (i, e) in entries.iter().enumerate() {
        if i > 0 && e.offset == entries[i - 1].offset + u64::from(entries[i - 1].length) {
            write_uvarint(&mut out, 0);
        } else {
            write_uvarint(&mut out, e.offset + 1);
        }
    }
    out
}

fn decode_directory(mut data: &[u8]) -> Result<Vec<DirEntry>, TileError> {
    let count = read_uvarint(&mut data)? as usize;
    let mut entries = vec![
        DirEntry {
            tile_id: 0,
            offset: 0,
            length: 0,
            run_length: 0,
        };
        count
    ];
    let mut last_id = 0u64;
    for e in &mut entries {
        last_id += read_uvarint(&mut data)?;
        e.tile_id = last_id;
    }
    for e in &mut entries {
        e.run_length = read_uvarint(&mut data)? as u32;
    }
    for e in &mut entries {
        e.length = read_uvarint(&mut data)? as u32;
    }
    for i in 0..count {
        let tmp = read_uvarint(&mut data)?;
        if tmp == 0 && i > 0 {
            entries[i].offset = entries[i - 1].offset + u64::from(entries[i - 1].length);
        } else {
            entries[i].offset = tmp.saturating_sub(1);
        }
    }
    Ok(entries)
}

fn write_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn read_uvarint(data: &mut &[u8]) -> Result<u64, TileError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let Some((&b, rest)) = data.split_first() else {
            return Err(TileError::PmTiles(
                "unexpected EOF in directory varint".into(),
            ));
        };
        *data = rest;
        result |= u64::from(b & 0x7F) << shift;
        if b < 0x80 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(TileError::PmTiles("directory varint overflow".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hilbert_zxy_round_trips_across_zooms() {
        for tile in [
            TileCoord { z: 0, x: 0, y: 0 },
            TileCoord { z: 1, x: 1, y: 0 },
            TileCoord { z: 5, x: 12, y: 19 },
            TileCoord::from_lon_lat(-97.7431, 30.2672, 14),
        ] {
            let id = zxy_to_hilbert(tile);
            assert_eq!(hilbert_to_zxy(id), tile);
        }
    }

    #[test]
    fn pmtiles_v3_archive_round_trips_mvt_tiles() {
        let t1 = TileCoord::from_lon_lat(-97.7431, 30.2672, 12);
        let t2 = TileCoord::from_lon_lat(-95.3698, 29.7604, 12);
        let mut builder = PMTilesBuilder::new(TileType::Mvt)
            .with_metadata(serde_json::json!({ "name": "texas_parcels" }));
        builder.insert(t1, b"mvt-austin".to_vec());
        builder.insert(t2, b"mvt-houston".to_vec());

        let bytes = builder.build().expect("build pmtiles");
        let archive = PMTilesArchive::from_bytes(bytes).expect("parse pmtiles");
        assert_eq!(archive.metadata()["name"], "texas_parcels");
        assert_eq!(archive.header().tile_type, TileType::Mvt);
        assert_eq!(
            archive.get_tile(t1).unwrap().as_deref(),
            Some(b"mvt-austin".as_slice())
        );
        assert_eq!(
            archive.get_tile(t2).unwrap().as_deref(),
            Some(b"mvt-houston".as_slice())
        );
        assert_eq!(
            archive.get_tile(TileCoord { z: 12, x: 0, y: 0 }).unwrap(),
            None
        );
    }
}
