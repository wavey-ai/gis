//! Pure-Rust GeoJSON & WKT geometry and WGS84 geodesic operations engine.

pub mod geo_ops;
pub mod overlay;
pub mod spatial_index;

pub use geo_ops::{
    AreaResult, BBox, Coord, GeoOp, GeoOpResult, Geometry, LengthResult, PolygonData,
    geodesic_distance_m, run_geo_op,
};
pub use overlay::{BooleanOp, boolean_op, is_valid, make_valid};
pub use spatial_index::SpatialIndex;

use serde_json::{Value, json};
use thiserror::Error;

/// Error returned by geospatial parsing or geometry operations.
#[derive(Debug, Error)]
pub enum GeoError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("geospatial error: {0}")]
    Geo(String),
}

/// Typed JSON-schema tool specification for AI agent tool callers.
pub fn tool_spec() -> Value {
    json!({
        "name": "geo_ops",
        "description": "Perform pure-Rust geospatial geometry operations (GeoJSON & WKT): geodesic/planar area (sq m, sq ft, acres, hectares), length/perimeter, Vincenty/Haversine distance, centroid, bounding box, contains, intersects, overlaps, convex hull, positive/negative metric buffer, simplify, union_bbox, topological validation/repair, and exact polygon boolean ops.",
        "input_schema": {
            "type": "object",
            "required": ["op"],
            "properties": {
                "op": {
                    "type": "string",
                    "enum": [
                        "area", "length", "perimeter", "distance", "centroid",
                        "bounding_box", "contains", "intersects", "overlaps",
                        "convex_hull", "buffer", "simplify", "union_bbox",
                        "intersection_area", "union", "intersection",
                        "difference", "symmetric_difference", "make_valid", "is_valid"
                    ]
                },
                "geometry": { "description": "GeoJSON object or WKT string" },
                "a": { "description": "First GeoJSON object or WKT string (distance, intersects, overlaps, boolean ops)" },
                "b": { "description": "Second GeoJSON object or WKT string (distance, intersects, overlaps, boolean ops)" },
                "container": { "description": "Container GeoJSON object or WKT string (contains)" },
                "target": { "description": "Target GeoJSON object or WKT string (contains)" },
                "geometries": {
                    "type": "array",
                    "description": "List of GeoJSON objects or WKT strings (union_bbox)"
                },
                "distance_meters": { "type": "number", "description": "Buffer distance in meters (positive expands, negative erodes polygons)" },
                "segments": { "type": "integer", "default": 32 },
                "tolerance": { "type": "number" }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geo_ops_geojson_wkt_metrics_clipping_and_buffer() {
        // Two overlapping ~1km x 1km parcels near Austin, TX
        let p1 = Geometry::from_wkt(
            "POLYGON ((-97.750 30.260, -97.740 30.260, -97.740 30.270, -97.750 30.270, -97.750 30.260))",
        )
        .expect("wkt parse");
        let p2_json = json!({
            "type": "Polygon",
            "coordinates": [[
                [-97.745, 30.260],
                [-97.735, 30.260],
                [-97.735, 30.270],
                [-97.745, 30.270],
                [-97.745, 30.260]
            ]]
        });
        let p2 = Geometry::from_geojson(&p2_json).expect("geojson parse");

        // WKT & GeoJSON roundtrip
        let wkt = p1.to_wkt();
        assert_eq!(Geometry::from_wkt(&wkt).unwrap(), p1);
        assert_eq!(Geometry::from_geojson(&p2.to_geojson()).unwrap(), p2);

        // Area (0.01 deg x 0.01 deg at 30.265 deg lat is ~1.066 sq km ~ 263 acres)
        let a1 = p1.area();
        assert!(a1.acres > 240.0 && a1.acres < 285.0, "acres={}", a1.acres);

        // Exact 50% overlap area
        let inter = p1.intersection_area(&p2);
        let ratio = inter.sq_meters / a1.sq_meters;
        assert!((ratio - 0.5).abs() < 0.01, "overlap ratio={ratio}");

        // Containment, intersection, centroid, hull, buffer, simplify
        assert!(p1.contains(&Geometry::Point([-97.745, 30.265])));
        assert!(!p1.contains(&Geometry::Point([-97.736, 30.265])));
        assert!(p1.intersects(&p2));
        assert!(p1.overlaps(&p2));

        let c = p1.centroid().unwrap();
        assert!((c[0] - (-97.745)).abs() < 1e-6);
        assert!((c[1] - 30.265).abs() < 1e-6);

        let buf = Geometry::Point([-97.745, 30.265])
            .buffer(500.0, 64)
            .unwrap();
        let buf_area = buf.area();
        let expected_circle = std::f64::consts::PI * 500.0 * 500.0;
        assert!(
            ((buf_area.sq_meters - expected_circle) / expected_circle).abs() < 0.02,
            "buffered circle area {} vs {}",
            buf_area.sq_meters,
            expected_circle
        );

        let hull = p1.convex_hull().unwrap();
        assert!((hull.area().planar - a1.planar).abs() < 1e-9);

        let line = Geometry::LineString(vec![[0.0, 0.0], [1.0, 0.01], [2.0, 0.0]]);
        let simp = line.simplify(0.05);
        assert_eq!(simp, Geometry::LineString(vec![[0.0, 0.0], [2.0, 0.0]]));
    }

    #[test]
    fn tool_spec_has_geo_ops_name() {
        assert_eq!(tool_spec()["name"], "geo_ops");
    }
}
