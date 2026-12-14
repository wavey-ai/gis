# wavey-ai/gis

Pure-Rust GIS primitives with zero C/C++ dependencies (`GDAL`, `GEOS`, `PROJ`, or `libexpat` not required).

## Crates

- **`gis-ops`** (`crates/gis-ops`) — GeoJSON & WKT geometry engine with WGS84 geodesic and planar metrics (area in sq m / sq ft / acres / hectares, length, perimeter, Vincenty/Haversine distance, centroid, bounding box, contains, intersects, overlaps, convex hull, metric buffer, Douglas-Peucker simplify, union bbox, exact polygon intersection area).
- **`gis-esri-basemaps`** (`crates/gis-esri-basemaps`) — ArcGIS / Esri basemap catalog, organization URL validation, and overlay target parsing/allowlisting.
- **`gis-esri-style`** (`crates/gis-esri-style`) — Pure-Rust translator from ArcGIS FeatureServer `drawingInfo` renderers (simple, uniqueValue, classBreaks) into MapLibre GL paint expressions and legends.
- **`gis-kml`** (`crates/gis-kml`) — Memory-bounded (64 MiB) KML/KMZ parser with expat-compatible entity amplification guards and placemark/folder/overlay inventory.

## Build & Test

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```
