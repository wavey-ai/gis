//! Exact 64-bit snap-rounded 2D boolean polygon operations and geometry validation/repair
//! powered by `i_overlay`.

use crate::geo_ops::{Coord, Geometry, PolygonData};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;

/// Supported 2D boolean set operations on polygonal geometries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BooleanOp {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
}

impl BooleanOp {
    fn to_rule(self) -> OverlayRule {
        match self {
            Self::Union => OverlayRule::Union,
            Self::Intersection => OverlayRule::Intersect,
            Self::Difference => OverlayRule::Difference,
            Self::SymmetricDifference => OverlayRule::Xor,
        }
    }
}

/// Convert a ring to an open contour (`i_overlay` expects open contours without repeated closing vertex).
fn ring_to_open_contour(ring: &[Coord]) -> Vec<[f64; 2]> {
    let mut pts: Vec<[f64; 2]> = ring
        .iter()
        .copied()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .collect();
    if pts.len() >= 2 && pts.first() == pts.last() {
        pts.pop();
    }
    pts
}

/// Close a contour into a GeoJSON/WKT ring with the requested winding order
/// (`ccw = true` for exterior rings, `ccw = false` for holes per RFC 7946).
fn contour_to_closed_ring(contour: &[[f64; 2]], ccw: bool) -> Vec<Coord> {
    if contour.len() < 3 {
        return Vec::new();
    }
    let mut ring: Vec<Coord> = contour.to_vec();
    let signed = signed_area_2(&ring);
    if (ccw && signed < 0.0) || (!ccw && signed > 0.0) {
        ring.reverse();
    }
    if let Some(&first) = ring.first() {
        ring.push(first);
    }
    ring
}

fn signed_area_2(ring: &[Coord]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum
}

/// Convert a `Geometry` into `i_overlay` shapes (`Vec<Vec<Vec<[f64; 2]>>>`).
/// Exterior rings are oriented counter-clockwise and holes clockwise so `FillRule::NonZero`
/// treats holes as subtractive regardless of input winding order.
fn geometry_to_shapes(geom: &Geometry) -> Vec<Vec<Vec<[f64; 2]>>> {
    let polys = extract_polygons(geom);
    let mut shapes = Vec::with_capacity(polys.len());
    for poly in polys {
        let mut ext = ring_to_open_contour(&poly.exterior);
        if ext.len() < 3 {
            continue;
        }
        // Normalize exterior to CCW (positive signed area) for NonZero fill rule.
        if signed_area_2(&ext) < 0.0 {
            ext.reverse();
        }
        let mut contours = Vec::with_capacity(1 + poly.holes.len());
        contours.push(ext);
        for hole in &poly.holes {
            let mut h = ring_to_open_contour(hole);
            if h.len() < 3 {
                continue;
            }
            // Normalize holes to CW (negative signed area) so NonZero subtracts them.
            if signed_area_2(&h) > 0.0 {
                h.reverse();
            }
            contours.push(h);
        }
        shapes.push(contours);
    }
    shapes
}

fn extract_polygons(geom: &Geometry) -> Vec<PolygonData> {
    match geom {
        Geometry::Polygon { exterior, holes } => vec![PolygonData {
            exterior: exterior.clone(),
            holes: holes.clone(),
        }],
        Geometry::MultiPolygon(polys) => polys.clone(),
        Geometry::GeometryCollection(geoms) => geoms.iter().flat_map(extract_polygons).collect(),
        _ => Vec::new(),
    }
}

fn shapes_to_geometry(shapes: Vec<Vec<Vec<[f64; 2]>>>) -> Geometry {
    let mut polys: Vec<PolygonData> = Vec::with_capacity(shapes.len());
    for shape in shapes {
        let mut iter = shape.into_iter();
        let Some(ext_contour) = iter.next() else {
            continue;
        };
        let exterior = contour_to_closed_ring(&ext_contour, true);
        if exterior.len() < 4 {
            continue;
        }
        let holes: Vec<Vec<Coord>> = iter
            .map(|c| contour_to_closed_ring(&c, false))
            .filter(|r| r.len() >= 4)
            .collect();
        polys.push(PolygonData { exterior, holes });
    }
    match polys.len() {
        0 => Geometry::GeometryCollection(Vec::new()),
        1 => {
            let p = polys.pop().expect("len == 1");
            Geometry::Polygon {
                exterior: p.exterior,
                holes: p.holes,
            }
        }
        _ => Geometry::MultiPolygon(polys),
    }
}

/// Perform an exact 64-bit integer snap-rounded boolean operation on two polygonal geometries.
pub fn boolean_op(a: &Geometry, b: &Geometry, op: BooleanOp) -> Geometry {
    let subj = geometry_to_shapes(a);
    let clip = geometry_to_shapes(b);
    if subj.is_empty() && clip.is_empty() {
        return Geometry::GeometryCollection(Vec::new());
    }
    let result = subj.overlay_as::<i64>(&clip, op.to_rule(), FillRule::NonZero);
    shapes_to_geometry(result)
}

/// Repair a geometry into a valid RFC 7946 representation:
/// - Resolves self-intersections (bowties, figure-8s, overlapping rings) via `EvenOdd` / `NonZero`
///   snap-rounded overlay.
/// - Removes duplicate consecutive vertices, zero-area spikes, and unclosed rings.
/// - Normalizes exterior rings to CCW and hole rings to CW.
pub fn make_valid(geom: &Geometry) -> Geometry {
    match geom {
        Geometry::Point(c) => {
            if c[0].is_finite() && c[1].is_finite() {
                Geometry::Point(*c)
            } else {
                Geometry::GeometryCollection(Vec::new())
            }
        }
        Geometry::MultiPoint(pts) => {
            let clean: Vec<Coord> = pts
                .iter()
                .copied()
                .filter(|c| c[0].is_finite() && c[1].is_finite())
                .collect();
            Geometry::MultiPoint(clean)
        }
        Geometry::LineString(pts) => Geometry::LineString(dedup_line(pts)),
        Geometry::MultiLineString(lines) => {
            let clean: Vec<Vec<Coord>> = lines
                .iter()
                .map(|l| dedup_line(l))
                .filter(|l| l.len() >= 2)
                .collect();
            Geometry::MultiLineString(clean)
        }
        Geometry::Polygon { .. } | Geometry::MultiPolygon(_) => {
            // Use EvenOdd on raw contours so bowtie/figure-8 polygons split cleanly into
            // valid non-self-intersecting MultiPolygons instead of cancelling or keeping crossings.
            let shapes = raw_shapes_for_repair(geom);
            if shapes.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            let empty: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
            let repaired =
                shapes.overlay_as::<i64>(&empty, OverlayRule::Subject, FillRule::EvenOdd);
            shapes_to_geometry(repaired)
        }
        Geometry::GeometryCollection(geoms) => {
            Geometry::GeometryCollection(geoms.iter().map(make_valid).collect())
        }
    }
}

fn raw_shapes_for_repair(geom: &Geometry) -> Vec<Vec<Vec<[f64; 2]>>> {
    let polys = extract_polygons(geom);
    let mut shapes = Vec::with_capacity(polys.len());
    for poly in polys {
        let ext = ring_to_open_contour(&poly.exterior);
        if ext.len() < 3 {
            continue;
        }
        let mut contours = Vec::with_capacity(1 + poly.holes.len());
        contours.push(ext);
        for hole in &poly.holes {
            let h = ring_to_open_contour(hole);
            if h.len() >= 3 {
                contours.push(h);
            }
        }
        shapes.push(contours);
    }
    shapes
}

fn dedup_line(pts: &[Coord]) -> Vec<Coord> {
    let mut out: Vec<Coord> = Vec::with_capacity(pts.len());
    for &p in pts {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if out.last().copied() != Some(p) {
            out.push(p);
        }
    }
    out
}

/// Check whether a geometry is topologically valid:
/// - All coordinates are finite.
/// - Linear rings have at least 4 coordinates, are closed, have non-zero area, and have no
///   proper self-intersections.
/// - Polygon holes lie inside the exterior ring and do not overlap one another.
/// - MultiPolygon members are each valid and do not overlap in interior area.
pub fn is_valid(geom: &Geometry) -> bool {
    match geom {
        Geometry::Point(c) => c[0].is_finite() && c[1].is_finite(),
        Geometry::MultiPoint(pts) => pts.iter().all(|c| c[0].is_finite() && c[1].is_finite()),
        Geometry::LineString(pts) => {
            pts.len() >= 2 && pts.iter().all(|c| c[0].is_finite() && c[1].is_finite())
        }
        Geometry::MultiLineString(lines) => lines
            .iter()
            .all(|l| l.len() >= 2 && l.iter().all(|c| c[0].is_finite() && c[1].is_finite())),
        Geometry::Polygon { exterior, holes } => polygon_is_valid(exterior, holes),
        Geometry::MultiPolygon(polys) => {
            if polys.is_empty()
                || !polys
                    .iter()
                    .all(|p| polygon_is_valid(&p.exterior, &p.holes))
            {
                return false;
            }
            // Members of a MultiPolygon may touch at points/edges but must not overlap in area.
            for i in 0..polys.len() {
                let gi = Geometry::Polygon {
                    exterior: polys[i].exterior.clone(),
                    holes: polys[i].holes.clone(),
                };
                for p_j in &polys[(i + 1)..] {
                    let gj = Geometry::Polygon {
                        exterior: p_j.exterior.clone(),
                        holes: p_j.holes.clone(),
                    };
                    if boolean_op(&gi, &gj, BooleanOp::Intersection).area().planar > 1e-12 {
                        return false;
                    }
                }
            }
            true
        }
        Geometry::GeometryCollection(geoms) => geoms.iter().all(is_valid),
    }
}

fn polygon_is_valid(exterior: &[Coord], holes: &[Vec<Coord>]) -> bool {
    if !ring_is_valid(exterior) {
        return false;
    }
    if holes.is_empty() {
        return true;
    }
    let ext_geom = Geometry::Polygon {
        exterior: exterior.to_vec(),
        holes: Vec::new(),
    };
    let ext_area = ext_geom.area().planar;
    let mut hole_geoms = Vec::with_capacity(holes.len());
    for hole in holes {
        if !ring_is_valid(hole) {
            return false;
        }
        let h_geom = Geometry::Polygon {
            exterior: hole.clone(),
            holes: Vec::new(),
        };
        let h_area = h_geom.area().planar;
        // Hole must be strictly smaller than exterior and completely contained inside it.
        if h_area >= ext_area - 1e-12 {
            return false;
        }
        if boolean_op(&h_geom, &ext_geom, BooleanOp::Difference)
            .area()
            .planar
            > 1e-12
        {
            return false;
        }
        hole_geoms.push(h_geom);
    }
    // Holes must not overlap each other in interior area.
    for i in 0..hole_geoms.len() {
        for j in (i + 1)..hole_geoms.len() {
            if boolean_op(&hole_geoms[i], &hole_geoms[j], BooleanOp::Intersection)
                .area()
                .planar
                > 1e-12
            {
                return false;
            }
        }
    }
    true
}

/// Exact 64-bit snap-rounded metric buffer using `i_overlay`.
/// - Positive distance expands Points, MultiPoints, LineStrings, MultiLineStrings, Polygons (preserving/shrinking holes), MultiPolygons, and GeometryCollections.
/// - Negative distance erodes Polygons / MultiPolygons (and returns empty GeometryCollection for 0D/1D geometries).
pub(crate) fn buffer_metric(
    geom: &Geometry,
    distance_meters: f64,
    segments: usize,
    to_m: &dyn Fn(Coord) -> Coord,
    to_ll: &dyn Fn(Coord) -> Coord,
) -> Geometry {
    let segs = segments.clamp(8, 256);
    let r = distance_meters.abs();
    let empty: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();

    match geom {
        Geometry::Point(c) => {
            if distance_meters < 0.0 {
                return Geometry::GeometryCollection(Vec::new());
            }
            let p = to_m(*c);
            let ring = circle_contour(p, r, segs)
                .into_iter()
                .map(to_ll)
                .collect::<Vec<_>>();
            shapes_to_geometry(vec![vec![ring]])
        }
        Geometry::MultiPoint(pts) => {
            if distance_meters < 0.0 || pts.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            let circles: Vec<Vec<Vec<[f64; 2]>>> = pts
                .iter()
                .map(|&c| vec![circle_contour(to_m(c), r, segs)])
                .collect();
            let unioned = circles.overlay_as::<i64>(&empty, OverlayRule::Subject, FillRule::NonZero);
            shapes_to_geometry(map_shapes(unioned, to_ll))
        }
        Geometry::LineString(pts) => {
            if distance_meters < 0.0 || pts.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            let capsules = line_capsules(pts, r, segs, to_m);
            if capsules.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            let unioned =
                capsules.overlay_as::<i64>(&empty, OverlayRule::Subject, FillRule::NonZero);
            shapes_to_geometry(map_shapes(unioned, to_ll))
        }
        Geometry::MultiLineString(lines) => {
            if distance_meters < 0.0 || lines.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            let mut capsules = Vec::new();
            for line in lines {
                capsules.extend(line_capsules(line, r, segs, to_m));
            }
            if capsules.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            let unioned =
                capsules.overlay_as::<i64>(&empty, OverlayRule::Subject, FillRule::NonZero);
            shapes_to_geometry(map_shapes(unioned, to_ll))
        }
        Geometry::Polygon { .. } | Geometry::MultiPolygon(_) => {
            let polys = extract_polygons(geom);
            if polys.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            // Project polygons to meters and normalize winding (CCW exterior, CW holes)
            let mut subj_shapes: Vec<Vec<Vec<[f64; 2]>>> = Vec::with_capacity(polys.len());
            let mut capsules: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
            for poly in &polys {
                let mut ext: Vec<[f64; 2]> = ring_to_open_contour(&poly.exterior)
                    .into_iter()
                    .map(to_m)
                    .collect();
                if ext.len() < 3 {
                    continue;
                }
                if signed_area_2(&ext) < 0.0 {
                    ext.reverse();
                }
                push_ring_capsules(&ext, r, segs, &mut capsules);
                let mut contours = Vec::with_capacity(1 + poly.holes.len());
                contours.push(ext);
                for hole in &poly.holes {
                    let mut h: Vec<[f64; 2]> =
                        ring_to_open_contour(hole).into_iter().map(to_m).collect();
                    if h.len() < 3 {
                        continue;
                    }
                    if signed_area_2(&h) > 0.0 {
                        h.reverse();
                    }
                    push_ring_capsules(&h, r, segs, &mut capsules);
                    contours.push(h);
                }
                subj_shapes.push(contours);
            }
            if subj_shapes.is_empty() {
                return Geometry::GeometryCollection(Vec::new());
            }
            // First union all boundary capsules into a single clean winding-+1 band.
            let band = capsules.overlay_as::<i64>(&empty, OverlayRule::Subject, FillRule::NonZero);
            let rule = if distance_meters > 0.0 {
                OverlayRule::Union
            } else {
                OverlayRule::Difference
            };
            let result = subj_shapes.overlay_as::<i64>(&band, rule, FillRule::NonZero);
            shapes_to_geometry(map_shapes(result, to_ll))
        }
        Geometry::GeometryCollection(geoms) => {
            let mut acc: Option<Geometry> = None;
            for g in geoms {
                let buf = buffer_metric(g, distance_meters, segs, to_m, to_ll);
                if matches!(buf, Geometry::GeometryCollection(ref v) if v.is_empty()) {
                    continue;
                }
                acc = Some(match acc {
                    None => buf,
                    Some(prev) => boolean_op(&prev, &buf, BooleanOp::Union),
                });
            }
            acc.unwrap_or_else(|| Geometry::GeometryCollection(Vec::new()))
        }
    }
}

fn map_shapes(
    shapes: Vec<Vec<Vec<[f64; 2]>>>,
    f: &dyn Fn(Coord) -> Coord,
) -> Vec<Vec<Vec<[f64; 2]>>> {
    shapes
        .into_iter()
        .map(|shape| {
            shape
                .into_iter()
                .map(|contour| contour.into_iter().map(f).collect())
                .collect()
        })
        .collect()
}

fn circle_contour(center: [f64; 2], radius: f64, segments: usize) -> Vec<[f64; 2]> {
    let mut pts = Vec::with_capacity(segments);
    for i in 0..segments {
        let theta = 2.0 * std::f64::consts::PI * (i as f64) / (segments as f64);
        pts.push([
            center[0] + radius * theta.cos(),
            center[1] + radius * theta.sin(),
        ]);
    }
    pts
}

fn segment_capsule(a: [f64; 2], b: [f64; 2], radius: f64, segments: usize) -> Vec<[f64; 2]> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len < 1e-9 {
        return circle_contour(a, radius, segments);
    }
    let half_steps = (segments / 2).max(4);
    let base_angle = dy.atan2(dx);
    // Start at right normal (-PI/2 from edge direction) at b, sweep CCW +PI to left normal (+PI/2)
    let mut pts = Vec::with_capacity(2 * (half_steps + 1));
    for i in 0..=half_steps {
        let ang = base_angle - std::f64::consts::FRAC_PI_2
            + std::f64::consts::PI * (i as f64) / (half_steps as f64);
        pts.push([b[0] + radius * ang.cos(), b[1] + radius * ang.sin()]);
    }
    // At a, sweep CCW from left normal (+PI/2) to right normal (+3*PI/2)
    for i in 0..=half_steps {
        let ang = base_angle
            + std::f64::consts::FRAC_PI_2
            + std::f64::consts::PI * (i as f64) / (half_steps as f64);
        pts.push([a[0] + radius * ang.cos(), a[1] + radius * ang.sin()]);
    }
    pts
}

fn line_capsules(
    pts: &[Coord],
    radius: f64,
    segments: usize,
    to_m: &dyn Fn(Coord) -> Coord,
) -> Vec<Vec<Vec<[f64; 2]>>> {
    if pts.is_empty() {
        return Vec::new();
    }
    if pts.len() == 1 {
        return vec![vec![circle_contour(to_m(pts[0]), radius, segments)]];
    }
    let mpts: Vec<[f64; 2]> = pts.iter().copied().map(to_m).collect();
    let mut out = Vec::with_capacity(mpts.len().saturating_sub(1));
    for w in mpts.windows(2) {
        out.push(vec![segment_capsule(w[0], w[1], radius, segments)]);
    }
    out
}

fn push_ring_capsules(
    open_ring_m: &[[f64; 2]],
    radius: f64,
    segments: usize,
    out: &mut Vec<Vec<Vec<[f64; 2]>>>,
) {
    let n = open_ring_m.len();
    for i in 0..n {
        let a = open_ring_m[i];
        let b = open_ring_m[(i + 1) % n];
        out.push(vec![segment_capsule(a, b, radius, segments)]);
    }
}

fn ring_is_valid(ring: &[Coord]) -> bool {
    if ring.len() < 4 {
        return false;
    }
    if !ring.iter().all(|c| c[0].is_finite() && c[1].is_finite()) {
        return false;
    }
    if ring.first() != ring.last() {
        return false;
    }
    let open = &ring[..ring.len() - 1];
    if signed_area_2(open).abs() <= 1e-15 {
        return false;
    }
    // Check non-adjacent edge pairs for proper segment intersection (self-intersection).
    let n = open.len();
    for i in 0..n {
        let a1 = open[i];
        let a2 = open[(i + 1) % n];
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue; // adjacent across wrap-around
            }
            let b1 = open[j];
            let b2 = open[(j + 1) % n];
            if segments_properly_intersect(a1, a2, b1, b2) {
                return false;
            }
        }
    }
    true
}

fn orient2d(a: Coord, b: Coord, c: Coord) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn segments_properly_intersect(a1: Coord, a2: Coord, b1: Coord, b2: Coord) -> bool {
    let o1 = orient2d(a1, a2, b1);
    let o2 = orient2d(a1, a2, b2);
    let o3 = orient2d(b1, b2, a1);
    let o4 = orient2d(b1, b2, a2);
    (o1 * o2 < 0.0) && (o3 * o4 < 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Geometry {
        Geometry::Polygon {
            exterior: vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]],
            holes: Vec::new(),
        }
    }

    #[test]
    fn boolean_union_intersection_difference_xor_on_overlapping_squares() {
        let a = square(0.0, 0.0, 2.0, 2.0); // area = 4
        let b = square(1.0, 0.0, 3.0, 2.0); // area = 4, overlap = 2

        let u = boolean_op(&a, &b, BooleanOp::Union);
        assert!(
            (u.area().planar - 6.0).abs() < 1e-6,
            "union={}",
            u.area().planar
        );

        let inter = boolean_op(&a, &b, BooleanOp::Intersection);
        assert!(
            (inter.area().planar - 2.0).abs() < 1e-6,
            "inter={}",
            inter.area().planar
        );

        let diff = boolean_op(&a, &b, BooleanOp::Difference);
        assert!(
            (diff.area().planar - 2.0).abs() < 1e-6,
            "diff={}",
            diff.area().planar
        );

        let xor = boolean_op(&a, &b, BooleanOp::SymmetricDifference);
        assert!(
            (xor.area().planar - 4.0).abs() < 1e-6,
            "xor={}",
            xor.area().planar
        );
    }

    #[test]
    fn difference_creates_hole_when_inner_square_punched_out() {
        let outer = square(0.0, 0.0, 10.0, 10.0); // area = 100
        let hole = square(3.0, 3.0, 7.0, 7.0); // area = 16
        let donut = boolean_op(&outer, &hole, BooleanOp::Difference);
        assert!((donut.area().planar - 84.0).abs() < 1e-6);
        assert!(is_valid(&donut));
        assert!(donut.contains(&Geometry::Point([1.0, 1.0])));
        assert!(!donut.contains(&Geometry::Point([5.0, 5.0])));
    }

    #[test]
    fn make_valid_repairs_self_intersecting_bowtie_polygon() {
        // Bowtie / figure-8: (0,0) -> (2,2) -> (2,0) -> (0,2) -> (0,0)
        // Two triangles of area 1.0 each => total valid area = 2.0
        let bowtie = Geometry::Polygon {
            exterior: vec![[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0], [0.0, 0.0]],
            holes: Vec::new(),
        };
        assert!(!is_valid(&bowtie));
        let fixed = make_valid(&bowtie);
        assert!(is_valid(&fixed));
        assert!(
            (fixed.area().planar - 2.0).abs() < 1e-6,
            "repaired bowtie area={}",
            fixed.area().planar
        );
    }

    #[test]
    fn is_valid_rejects_hole_outside_and_overlapping_holes_and_multipolygon() {
        // Hole outside exterior
        let bad_hole = Geometry::Polygon {
            exterior: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]],
            holes: vec![vec![
                [12.0, 2.0],
                [14.0, 2.0],
                [14.0, 4.0],
                [12.0, 4.0],
                [12.0, 2.0],
            ]],
        };
        assert!(!is_valid(&bad_hole));

        // Overlapping holes inside exterior
        let overlap_holes = Geometry::Polygon {
            exterior: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]],
            holes: vec![
                vec![[2.0, 2.0], [6.0, 2.0], [6.0, 6.0], [2.0, 6.0], [2.0, 2.0]],
                vec![[4.0, 4.0], [8.0, 4.0], [8.0, 8.0], [4.0, 8.0], [4.0, 4.0]],
            ],
        };
        assert!(!is_valid(&overlap_holes));

        // Overlapping MultiPolygon members
        let overlap_mp = Geometry::MultiPolygon(vec![
            PolygonData {
                exterior: vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0], [0.0, 0.0]],
                holes: Vec::new(),
            },
            PolygonData {
                exterior: vec![[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.0, 2.0], [1.0, 0.0]],
                holes: Vec::new(),
            },
        ]);
        assert!(!is_valid(&overlap_mp));
    }

    #[test]
    fn buffer_corridor_negative_and_hole_preservation() {
        // L-shaped road (~1 km each leg) near Austin, TX; 50m buffer must NOT fill the inner corner
        let road = Geometry::LineString(vec![
            [-97.750, 30.260],
            [-97.740, 30.260],
            [-97.740, 30.270],
        ]);
        let corridor = road.buffer(50.0, 24).expect("corridor buffer");
        assert!(is_valid(&corridor));
        // Point on the road is inside
        assert!(corridor.contains(&Geometry::Point([-97.745, 30.260])));
        // Point in the concave interior (~500m away from both legs) must be OUTSIDE (not convex hull)
        assert!(!corridor.contains(&Geometry::Point([-97.746, 30.266])));

        // Square ~1km x 1km with ~400m x 400m hole; +50m buffer must preserve (shrunk) hole
        let donut = Geometry::Polygon {
            exterior: vec![
                [-97.750, 30.260],
                [-97.740, 30.260],
                [-97.740, 30.270],
                [-97.750, 30.270],
                [-97.750, 30.260],
            ],
            holes: vec![vec![
                [-97.747, 30.263],
                [-97.747, 30.267],
                [-97.743, 30.267],
                [-97.743, 30.263],
                [-97.747, 30.263],
            ]],
        };
        let expanded = donut.buffer(50.0, 24).expect("positive buffer");
        assert!(is_valid(&expanded));
        // Center of hole should still be outside the buffered donut
        assert!(!expanded.contains(&Geometry::Point([-97.745, 30.265])));
        // Expanded area > original area
        assert!(expanded.area().sq_meters > donut.area().sq_meters);

        // Negative buffer (erosion) on solid square shrinks area cleanly
        let solid = Geometry::Polygon {
            exterior: vec![
                [-97.750, 30.260],
                [-97.740, 30.260],
                [-97.740, 30.270],
                [-97.750, 30.270],
                [-97.750, 30.260],
            ],
            holes: Vec::new(),
        };
        let eroded = solid.buffer(-100.0, 24).expect("negative buffer");
        assert!(is_valid(&eroded));
        assert!(eroded.area().sq_meters < solid.area().sq_meters * 0.75);
        assert!(eroded.area().sq_meters > solid.area().sq_meters * 0.50);
    }
}
