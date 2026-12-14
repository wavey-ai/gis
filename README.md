# wavey-ai/gis

Best-in-class pure-Rust GIS suite with **zero C/C++ dependencies** (`GDAL`, `GEOS`, `PROJ`, `Cairo`, or `protoc` not required). Native, edge, and WebAssembly-ready.

## Crates

| Crate | Purpose |
| :--- | :--- |
| **`gis-ops`** (`crates/gis-ops`) | GeoJSON & WKT geometry engine, 64-bit snap-rounded boolean polygon ops (`union`, `intersection`, `difference`, `symmetric_difference`, `intersection_area`) via `i_overlay`, topological validation & repair (`is_valid`, `make_valid`), WGS84 geodesic metrics, and bulk-loaded STR R-tree **`SpatialIndex`** (`query_bbox`, `nearest_planar`, `nearest_geodesic`, `spatial_join`). |
| **`gis-proj`** (`crates/gis-proj`) | Pure-Rust projections (`EPSG:4326` WGS84, `EPSG:3857` Web Mercator, 4th-order Krüger UTM `EPSG:32601..32760` with auto-zone selection, `EPSG:5070` CONUS Albers Equal Area) and slippy-map XYZ / Bing Quadkey tile math. |
| **`gis-tiles`** (`crates/gis-tiles`) | Spec-compliant **MVT v2.1** protobuf encoder/decoder (zero `protoc`) and **PMTiles v3** single-file cloud-native tile archive builder & reader (Hilbert-curve tile IDs, RLE directories, gzip). |
| **`gis-render`** (`crates/gis-render`) | Headless static map renderer producing anti-aliased **PNG** (`tiny-skia`) and crisp **SVG** directly from WGS84 geometries (zero Chromium / Cairo). |
| **`gis-kml`** (`crates/gis-kml`) | Memory-bounded (64 MiB) KML/KMZ parser with expat-compatible entity amplification guards, inventory summaries, and direct RFC 7946 GeoJSON `FeatureCollection` extraction (`to_geojson`). |
| **`gis-esri-basemaps`** (`crates/gis-esri-basemaps`) | ArcGIS / Esri basemap style rewriting, organization URL validation, and overlay target allowlisting. |
| **`gis-esri-style`** (`crates/gis-esri-style`) | ArcGIS FeatureServer `drawingInfo` renderer (`simple`, `uniqueValue`, `classBreaks`) → MapLibre GL paint expressions and legends. |
| **`gis-wasm`** (`crates/gis-wasm`) | WebAssembly (`wasm-bindgen`) bindings for browsers and Cloudflare Workers. |

## Where `wavey-ai/gis` Fits Alongside PostGIS

**PostGIS** is a server-side transactional spatial database (multi-GB persistent tables, GiST SQL joins, ACID writes, C `GEOS`/`GDAL`/`PROJ` inside PostgreSQL).

**`wavey-ai/gis`** is the **stateless, zero-C-dep spatial compute, rendering, and tile-delivery layer** that runs everywhere PostGIS cannot — and pairs cleanly with PostGIS when you do use it:

- **In-browser & Edge (WASM / Cloudflare Workers):** Instant parcel clipping, boolean union/difference, geodesic acreage, UTM projection, KML/KMZ import, and SVG map previews with zero server round-trips.
- **AI Agents & Serverless Workers:** Sub-millisecond spatial tool calls, headless PNG/SVG map snapshots for PDFs and vision models, and pre-ingest `make_valid` sanitization before writing dirty county GIS polygons into PostGIS.
- **Zero-Server Tile Publishing (`PMTiles` + `MVT` on S3/R2):** Replaces `PostGIS + pg_tileserv / Martin` for read-heavy static or nightly parcel/zoning layers via HTTP range requests at a fraction of the cost.
- **With PostGIS:** Use PostGIS as the system of record for transactional multi-user spatial SQL, and `wavey-ai/gis` at the edges (ingest validation, client-side editing, agent compute, headless rendering, and PMTiles publishing).

## Build & Test

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo check -p gis-wasm --target wasm32-unknown-unknown
```
