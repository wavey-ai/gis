//! Spec-compliant PMTiles v3 single-file cloud-native tile archive reader & writer.
//!
//! Implements the 127-byte PMTiles v3 header, Hilbert-curve tile IDs (`zxy_to_hilbert` /
//! `hilbert_to_zxy`), varint-encoded RLE directories, multi-level leaf directories,
//! content deduplication, geographic bounds metadata, and byte-range streaming readers
//! (in-memory slices, local files, or stateless helpers for async S3 / HTTP Range servers).

use crate::TileError;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use gis_proj::TileCoord;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

const PMTILES_MAGIC: &[u8; 7] = b"PMTiles";
const PMTILES_VERSION: u8 = 3;
/// Exact PMTiles v3 header size in bytes.
pub const HEADER_LEN: usize = 127;
/// Maximum compressed root directory size so header + root directory fit in a single 16 KiB Range fetch.
pub const MAX_ROOT_DIR_BYTES: usize = 16_384 - HEADER_LEN;
const MAX_LEAF_DEPTH: usize = 3;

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

/// A single entry in a PMTiles v3 root or leaf directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirEntry {
    pub tile_id: u64,
    pub offset: u64,
    pub length: u32,
    pub run_length: u32,
}

/// Result of searching a single PMTiles v3 directory for a Hilbert tile ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirLookup {
    /// Tile payload is at `header.tile_data_offset + offset` with byte length `length`.
    Found { offset: u64, length: u32 },
    /// Tile is indexed inside a leaf directory at `header.leaf_dirs_offset + offset` of byte length `length`.
    Leaf { offset: u64, length: u32 },
    /// Tile is absent from the archive.
    NotFound,
}

/// Stateless O(log N) lookup inside a decoded PMTiles directory.
/// Designed to power both synchronous [`PMTilesReader`] and async S3/HTTP Range servers.
pub fn lookup_entry(entries: &[DirEntry], tile_id: u64) -> DirLookup {
    let idx = entries.partition_point(|e| e.tile_id <= tile_id);
    if idx == 0 {
        return DirLookup::NotFound;
    }
    let entry = entries[idx - 1];
    if entry.run_length == 0 {
        DirLookup::Leaf {
            offset: entry.offset,
            length: entry.length,
        }
    } else if tile_id < entry.tile_id + u64::from(entry.run_length) {
        DirLookup::Found {
            offset: entry.offset,
            length: entry.length,
        }
    } else {
        DirLookup::NotFound
    }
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

/// Builder for producing a spec-compliant PMTiles v3 archive with content deduplication,
/// RLE directory merging, automatic leaf directories, per-tile compression, and exact bounds.
pub struct PMTilesBuilder {
    tile_type: TileType,
    tile_compression: TileCompression,
    metadata: serde_json::Value,
    tiles: BTreeMap<u64, Vec<u8>>,
    leaf_size: usize,
    max_root_bytes: usize,
}

impl PMTilesBuilder {
    pub fn new(tile_type: TileType) -> Self {
        let tile_compression = match tile_type {
            TileType::Mvt => TileCompression::Gzip,
            _ => TileCompression::None,
        };
        Self {
            tile_type,
            tile_compression,
            metadata: serde_json::json!({}),
            tiles: BTreeMap::new(),
            leaf_size: 4096,
            max_root_bytes: MAX_ROOT_DIR_BYTES,
        }
    }

    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }

    /// Set per-tile compression (`None` or `Gzip`; defaults to `Gzip` for MVT and `None` for rasters).
    pub fn with_tile_compression(mut self, compression: TileCompression) -> Self {
        self.tile_compression = compression;
        self
    }

    /// Configure target leaf-directory entry count (default `4096`) and root directory byte cap.
    pub fn with_leaf_policy(mut self, leaf_size: usize, max_root_bytes: usize) -> Self {
        self.leaf_size = leaf_size.max(1);
        self.max_root_bytes = max_root_bytes.max(16);
        self
    }

    /// Insert an uncompressed tile payload (raw MVT / PNG / JPEG / WebP bytes) at `coord`.
    pub fn insert(&mut self, coord: TileCoord, bytes: Vec<u8>) {
        self.tiles.insert(zxy_to_hilbert(coord), bytes);
    }

    /// Finalize into a complete PMTiles v3 byte archive.
    pub fn build(&self) -> Result<Vec<u8>, TileError> {
        let mut entries: Vec<DirEntry> = Vec::with_capacity(self.tiles.len());
        let mut tile_data = Vec::new();
        let mut dedup: HashMap<[u8; 32], (u64, u32)> = HashMap::new();
        let mut min_zoom = u8::MAX;
        let mut max_zoom = 0u8;
        let mut min_lon = 180.0_f64;
        let mut min_lat = 85.0_f64;
        let mut max_lon = -180.0_f64;
        let mut max_lat = -85.0_f64;
        let mut addressed_tiles_count = 0u64;

        for (&tile_id, raw_bytes) in &self.tiles {
            let coord = hilbert_to_zxy(tile_id);
            min_zoom = min_zoom.min(coord.z);
            max_zoom = max_zoom.max(coord.z);
            let tb = coord.bounds_wgs84();
            min_lon = min_lon.min(tb[0]);
            min_lat = min_lat.min(tb[1]);
            max_lon = max_lon.max(tb[2]);
            max_lat = max_lat.max(tb[3]);
            addressed_tiles_count += 1;

            let stored = match self.tile_compression {
                TileCompression::Gzip => gzip_compress(raw_bytes)?,
                TileCompression::None | TileCompression::Unknown => raw_bytes.clone(),
                other => {
                    return Err(TileError::Compression(format!(
                        "unsupported PMTiles write compression: {other:?}"
                    )));
                }
            };
            let digest: [u8; 32] = Sha256::digest(&stored).into();
            let (offset, length) = if let Some(&existing) = dedup.get(&digest) {
                existing
            } else {
                let off = tile_data.len() as u64;
                let len = stored.len() as u32;
                tile_data.extend_from_slice(&stored);
                dedup.insert(digest, (off, len));
                (off, len)
            };

            // RLE merge consecutive Hilbert IDs with identical payload
            if let Some(last) = entries.last_mut()
                && last.tile_id + u64::from(last.run_length) == tile_id
                && last.offset == offset
                && last.length == length
                && last.run_length < u32::MAX
            {
                last.run_length += 1;
                continue;
            }
            entries.push(DirEntry {
                tile_id,
                offset,
                length,
                run_length: 1,
            });
        }

        if self.tiles.is_empty() {
            min_zoom = 0;
            min_lon = -180.0;
            min_lat = -85.0;
            max_lon = 180.0;
            max_lat = 85.0;
        }

        let tile_entries_count = entries.len() as u64;
        let tile_contents_count = dedup.len() as u64;

        // Build root directory; split into leaf directories if compressed root exceeds max_root_bytes.
        let mut root_dir = gzip_compress(&encode_directory(&entries))?;
        let mut leaf_dirs = Vec::new();
        if root_dir.len() > self.max_root_bytes && entries.len() > 1 {
            let mut leaf_size = self.leaf_size;
            loop {
                leaf_dirs.clear();
                let mut root_entries = Vec::new();
                for chunk in entries.chunks(leaf_size) {
                    let leaf_bytes = gzip_compress(&encode_directory(chunk))?;
                    let leaf_off = leaf_dirs.len() as u64;
                    let leaf_len = leaf_bytes.len() as u32;
                    leaf_dirs.extend_from_slice(&leaf_bytes);
                    root_entries.push(DirEntry {
                        tile_id: chunk[0].tile_id,
                        offset: leaf_off,
                        length: leaf_len,
                        run_length: 0, // 0 denotes leaf directory pointer
                    });
                }
                root_dir = gzip_compress(&encode_directory(&root_entries))?;
                if root_dir.len() <= self.max_root_bytes || leaf_size >= entries.len() {
                    break;
                }
                leaf_size = (leaf_size * 2).min(entries.len());
            }
        }

        let meta_raw =
            serde_json::to_vec(&self.metadata).map_err(|e| TileError::PmTiles(e.to_string()))?;
        let metadata = gzip_compress(&meta_raw)?;

        let root_dir_offset = HEADER_LEN as u64;
        let root_dir_length = root_dir.len() as u64;
        let metadata_offset = root_dir_offset + root_dir_length;
        let metadata_length = metadata.len() as u64;
        let leaf_dirs_offset = metadata_offset + metadata_length;
        let leaf_dirs_length = leaf_dirs.len() as u64;
        let tile_data_offset = leaf_dirs_offset + leaf_dirs_length;
        let tile_data_length = tile_data.len() as u64;

        let to_e7 = |deg: f64| (deg.clamp(-180.0, 180.0) * 1e7).round() as i32;
        let center_lon = (min_lon + max_lon) * 0.5;
        let center_lat = (min_lat + max_lat) * 0.5;

        let header = PMTilesHeader {
            root_dir_offset,
            root_dir_length,
            metadata_offset,
            metadata_length,
            leaf_dirs_offset,
            leaf_dirs_length,
            tile_data_offset,
            tile_data_length,
            addressed_tiles_count,
            tile_entries_count,
            tile_contents_count,
            clustered: true,
            internal_compression: TileCompression::Gzip,
            tile_compression: self.tile_compression,
            tile_type: self.tile_type,
            min_zoom,
            max_zoom,
            min_lon_e7: to_e7(min_lon),
            min_lat_e7: to_e7(min_lat),
            max_lon_e7: to_e7(max_lon),
            max_lat_e7: to_e7(max_lat),
            center_zoom: min_zoom,
            center_lon_e7: to_e7(center_lon),
            center_lat_e7: to_e7(center_lat),
        };

        let mut archive = Vec::with_capacity(
            HEADER_LEN + root_dir.len() + metadata.len() + leaf_dirs.len() + tile_data.len(),
        );
        archive.extend_from_slice(&encode_header(&header));
        archive.extend_from_slice(&root_dir);
        archive.extend_from_slice(&metadata);
        archive.extend_from_slice(&leaf_dirs);
        archive.extend_from_slice(&tile_data);
        Ok(archive)
    }
}

/// Abstract byte-range source for reading PMTiles v3 archives from memory, disk, or network.
pub trait RangeReader {
    fn read_range(&self, offset: u64, length: u64) -> Result<Vec<u8>, TileError>;
}

/// In-memory byte-range reader over a `Vec<u8>`.
#[derive(Debug, Clone)]
pub struct SliceRangeReader {
    bytes: Vec<u8>,
}

impl SliceRangeReader {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }
}

impl RangeReader for SliceRangeReader {
    fn read_range(&self, offset: u64, length: u64) -> Result<Vec<u8>, TileError> {
        Ok(slice_range(&self.bytes, offset, length)?.to_vec())
    }
}

/// Local-file byte-range reader (seeks only the requested header/directory/tile ranges without
/// loading multi-GB archives into memory).
pub struct FileRangeReader {
    file: Mutex<File>,
}

impl FileRangeReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, TileError> {
        let file = File::open(path).map_err(|e| TileError::Io(e.to_string()))?;
        Ok(Self {
            file: Mutex::new(file),
        })
    }
}

impl RangeReader for FileRangeReader {
    fn read_range(&self, offset: u64, length: u64) -> Result<Vec<u8>, TileError> {
        let mut guard = self
            .file
            .lock()
            .map_err(|_| TileError::Io("file lock poisoned".into()))?;
        guard
            .seek(SeekFrom::Start(offset))
            .map_err(|e| TileError::Io(e.to_string()))?;
        let mut buf = vec![0u8; length as usize];
        guard
            .read_exact(&mut buf)
            .map_err(|e| TileError::Io(e.to_string()))?;
        Ok(buf)
    }
}

/// Streaming byte-range PMTiles v3 reader supporting root + multi-level leaf directories.
pub struct PMTilesReader<R: RangeReader> {
    reader: R,
    header: PMTilesHeader,
    root_entries: Vec<DirEntry>,
    metadata: serde_json::Value,
}

impl<R: RangeReader> PMTilesReader<R> {
    /// Open a PMTiles v3 archive by reading its 127-byte header, root directory, and metadata.
    pub fn open(reader: R) -> Result<Self, TileError> {
        let header_bytes = reader.read_range(0, HEADER_LEN as u64)?;
        let header = decode_header(&header_bytes)?;
        let root_slice = reader.read_range(header.root_dir_offset, header.root_dir_length)?;
        let root_entries = decode_directory_section(&root_slice, header.internal_compression)?;
        let meta_slice = reader.read_range(header.metadata_offset, header.metadata_length)?;
        let meta_raw = decompress_section(&meta_slice, header.internal_compression)?;
        let metadata = serde_json::from_slice(&meta_raw).unwrap_or(serde_json::json!({}));
        Ok(Self {
            reader,
            header,
            root_entries,
            metadata,
        })
    }

    pub fn header(&self) -> &PMTilesHeader {
        &self.header
    }

    pub fn metadata(&self) -> &serde_json::Value {
        &self.metadata
    }

    /// Look up raw (still compressed according to `header.tile_compression`) tile bytes for
    /// zero-recompression HTTP serving (`Content-Encoding: gzip`).
    pub fn get_tile_raw(
        &self,
        coord: TileCoord,
    ) -> Result<Option<(Vec<u8>, TileCompression)>, TileError> {
        let target = zxy_to_hilbert(coord);
        let mut current = std::borrow::Cow::Borrowed(self.root_entries.as_slice());

        for _ in 0..=MAX_LEAF_DEPTH {
            match lookup_entry(&current, target) {
                DirLookup::NotFound => return Ok(None),
                DirLookup::Found { offset, length } => {
                    let raw = self.reader.read_range(
                        self.header.tile_data_offset + offset,
                        u64::from(length),
                    )?;
                    return Ok(Some((raw, self.header.tile_compression)));
                }
                DirLookup::Leaf { offset, length } => {
                    let leaf_raw = self.reader.read_range(
                        self.header.leaf_dirs_offset + offset,
                        u64::from(length),
                    )?;
                    let leaf_entries =
                        decode_directory_section(&leaf_raw, self.header.internal_compression)?;
                    current = std::borrow::Cow::Owned(leaf_entries);
                }
            }
        }
        Err(TileError::PmTiles(
            "leaf directory nesting exceeded PMTiles v3 limit".into(),
        ))
    }

    /// Look up and decompress a tile payload by `(z, x, y)`.
    pub fn get_tile(&self, coord: TileCoord) -> Result<Option<Vec<u8>>, TileError> {
        let Some((raw, comp)) = self.get_tile_raw(coord)? else {
            return Ok(None);
        };
        Ok(Some(decompress_section(&raw, comp)?))
    }
}

/// Ergonomic in-memory PMTiles v3 archive reader (supports leaf directories & raw tile access).
pub struct PMTilesArchive {
    inner: PMTilesReader<SliceRangeReader>,
}

impl PMTilesArchive {
    /// Parse a PMTiles v3 archive from bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, TileError> {
        if bytes.len() < HEADER_LEN {
            return Err(TileError::PmTiles(
                "archive smaller than 127-byte header".into(),
            ));
        }
        let inner = PMTilesReader::open(SliceRangeReader::new(bytes))?;
        Ok(Self { inner })
    }

    pub fn header(&self) -> &PMTilesHeader {
        self.inner.header()
    }

    pub fn metadata(&self) -> &serde_json::Value {
        self.inner.metadata()
    }

    /// Look up a decompressed tile payload by `(z, x, y)` in O(log N) time.
    pub fn get_tile(&self, coord: TileCoord) -> Result<Option<Vec<u8>>, TileError> {
        self.inner.get_tile(coord)
    }

    /// Look up raw tile bytes alongside their stored compression encoding.
    pub fn get_tile_raw(
        &self,
        coord: TileCoord,
    ) -> Result<Option<(Vec<u8>, TileCompression)>, TileError> {
        self.inner.get_tile_raw(coord)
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

/// Decompress a PMTiles directory, metadata, or tile section.
pub fn decompress_section(data: &[u8], comp: TileCompression) -> Result<Vec<u8>, TileError> {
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

/// Decode a 127-byte PMTiles v3 header.
pub fn decode_header(buf: &[u8]) -> Result<PMTilesHeader, TileError> {
    if buf.len() < HEADER_LEN {
        return Err(TileError::PmTiles(
            "buffer smaller than 127-byte PMTiles v3 header".into(),
        ));
    }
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

/// Decompress and decode a PMTiles v3 root or leaf directory section.
pub fn decode_directory_section(
    compressed: &[u8],
    compression: TileCompression,
) -> Result<Vec<DirEntry>, TileError> {
    let raw = decompress_section(compressed, compression)?;
    decode_directory(&raw)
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
    fn pmtiles_v3_archive_round_trips_mvt_tiles_and_dedup_and_bounds() {
        let t1 = TileCoord::from_lon_lat(-97.7431, 30.2672, 12);
        let t2 = TileCoord::from_lon_lat(-95.3698, 29.7604, 12);
        let t3 = TileCoord {
            z: 12,
            x: t1.x + 1,
            y: t1.y,
        };
        let mut builder = PMTilesBuilder::new(TileType::Mvt)
            .with_metadata(serde_json::json!({ "name": "texas_parcels" }));
        builder.insert(t1, b"mvt-austin".to_vec());
        builder.insert(t2, b"mvt-houston".to_vec());
        builder.insert(t3, b"mvt-austin".to_vec()); // duplicate payload

        let bytes = builder.build().expect("build pmtiles");
        let archive = PMTilesArchive::from_bytes(bytes).expect("parse pmtiles");
        assert_eq!(archive.metadata()["name"], "texas_parcels");
        assert_eq!(archive.header().tile_type, TileType::Mvt);
        assert_eq!(archive.header().tile_compression, TileCompression::Gzip);
        assert_eq!(archive.header().addressed_tiles_count, 3);
        assert_eq!(archive.header().tile_contents_count, 2); // deduplicated!
        // Real Texas bounds, not world [-180, 180]
        assert!(archive.header().min_lon_e7 > -1_000_000_000);
        assert!(archive.header().max_lon_e7 < -900_000_000);
        assert_eq!(
            archive.get_tile(t1).unwrap().as_deref(),
            Some(b"mvt-austin".as_slice())
        );
        assert_eq!(
            archive.get_tile(t2).unwrap().as_deref(),
            Some(b"mvt-houston".as_slice())
        );
        assert_eq!(
            archive.get_tile(t3).unwrap().as_deref(),
            Some(b"mvt-austin".as_slice())
        );
        assert_eq!(
            archive.get_tile(TileCoord { z: 12, x: 0, y: 0 }).unwrap(),
            None
        );
    }

    #[test]
    fn pmtiles_v3_leaf_directories_and_file_range_reader() {
        // Force leaf directory creation with tiny max_root_bytes and leaf_size=4
        let mut builder = PMTilesBuilder::new(TileType::Mvt).with_leaf_policy(4, 32);
        let mut coords = Vec::new();
        for x in 0..8u32 {
            for y in 0..4u32 {
                let c = TileCoord { z: 6, x, y };
                coords.push(c);
                builder.insert(c, format!("tile-{x}-{y}").into_bytes());
            }
        }
        let bytes = builder.build().expect("build leaf pmtiles");
        let archive = PMTilesArchive::from_bytes(bytes.clone()).expect("open leaf pmtiles");
        assert!(
            archive.header().leaf_dirs_length > 0,
            "expected leaf directories to be written"
        );
        for c in &coords {
            let expected = format!("tile-{}-{}", c.x, c.y).into_bytes();
            assert_eq!(archive.get_tile(*c).unwrap(), Some(expected));
        }

        // Also verify streaming FileRangeReader without loading entire file
        let tmp = std::env::temp_dir().join(format!(
            "gis_tiles_leaf_test_{}.pmtiles",
            std::process::id()
        ));
        std::fs::write(&tmp, &bytes).unwrap();
        let file_reader = FileRangeReader::open(&tmp).unwrap();
        let stream_archive = PMTilesReader::open(file_reader).unwrap();
        for c in &coords {
            let expected = format!("tile-{}-{}", c.x, c.y).into_bytes();
            assert_eq!(stream_archive.get_tile(*c).unwrap(), Some(expected));
        }
        let _ = std::fs::remove_file(&tmp);
    }
}
