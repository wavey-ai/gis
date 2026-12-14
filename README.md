# wavey-ai/gis

Best-in-class pure-Rust GIS primitives with **zero C/C++ dependencies** (`GDAL`, `GEOS`, `PROJ`, or `libexpat` not required). Native & WASM-ready.

## Crates

- **`gis-ops`** (`crates/gis-ops`) — GeoJSON & WKT geometry engine with:
  - Exact 64-bit integer snap-rounded 2D boolean polygon ops (`union`, `intersection`, `difference`, `symmetric_difference`, `intersection_area`) powered by `i_overlay`.
  - Topological validation & repair (`is_valid`, `make_valid` — fixes self-intersections, bowties, unclosed rings, and winding order).
  - WGS84 geodesic & planar metrics (area in sq m / sq ft / acres / hectares, length, perimeter, Vincenty/Haversine distance, centroid, bounding box, contains, intersects, overlaps, convex hull, metric buffer, Douglas-Peucker simplify).
  - Bulk-loaded Sort-Tile-Recursive (STR) R-tree **`SpatialIndex`** (O(log N + K) bbox queries, planar & geodesic k-nearest neighbors, dual-tree spatial joins).
- **`gis-proj`** (`crates/gis-proj`) — Pure-Rust projections & tile math (`EPSG:4326` WGS84, `EPSG:3857` Web Mercator, 4th-order Krüger UTM `EPSG:32601..32760` with auto-zone selection, `EPSG:5070` Albers Equal Area Conic, slippy-map XYZ & Bing Quadkey tile math).
- **`gis-kml`** (`crates/gis-kml`) — Memory-bounded (64 MiB) KML/KMZ parser with expat-compatible entity amplification guards, inventory summaries, and direct RFC 7946 GeoJSON `FeatureCollection` extraction (`to_geojson`).
- **`gis-esri-basemaps`** (`crates/gis-esri-basemaps`) — ArcGIS / Esri basemap style rewriting, organization URL validation, and overlay target parsing/allowlisting.
- **`gis-esri-style`** (`crates/gis-esri-style`) — Pure-Rust translator from ArcGIS FeatureServer `drawingInfo` renderers (`simple`, `uniqueValue`, `classBreaks`) into MapLibre GL paint expressions and legends.

## Build & Test

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```
