//! Zero-dependency bulk-loaded Sort-Tile-Recursive (STR) R-tree spatial index.
//!
//! Flat arena layout for cache locality, deterministic O(N log N) bulk loading,
//! O(log N + K) bounding-box queries, branch-and-bound k-nearest-neighbor search,
//! and dual-tree spatial joins.

use crate::geo_ops::{BBox, Coord, geodesic_distance_m};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

const NODE_CAPACITY: usize = 16;

#[derive(Debug, Clone)]
struct Node {
    bbox: BBox,
    /// If `is_leaf`, `children_start..children_end` indexes into `SpatialIndex::items`.
    /// Otherwise, it indexes into `SpatialIndex::nodes`.
    start: usize,
    end: usize,
    is_leaf: bool,
}

#[derive(Debug, Clone)]
struct Entry<T> {
    bbox: BBox,
    value: T,
}

/// Bulk-loaded STR R-tree indexing arbitrary items by their 2D [`BBox`].
#[derive(Debug, Clone)]
pub struct SpatialIndex<T> {
    items: Vec<Entry<T>>,
    nodes: Vec<Node>,
    root: Option<usize>,
}

impl<T> SpatialIndex<T> {
    /// Build an empty spatial index.
    pub fn empty() -> Self {
        Self {
            items: Vec::new(),
            nodes: Vec::new(),
            root: None,
        }
    }

    /// Number of indexed items.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the index contains no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Overall bounding box of all indexed items, if non-empty.
    pub fn bounds(&self) -> Option<BBox> {
        self.root.map(|idx| self.nodes[idx].bbox)
    }

    /// Bulk-load `(BBox, T)` pairs using Sort-Tile-Recursive (STR) packing.
    pub fn bulk_load(entries: Vec<(BBox, T)>) -> Self {
        if entries.is_empty() {
            return Self::empty();
        }
        let mut items: Vec<Entry<T>> = entries
            .into_iter()
            .map(|(bbox, value)| Entry { bbox, value })
            .collect();

        // STR leaf partitioning: sort by center X, split into sqrt(num_leaves) vertical slices,
        // sort each slice by center Y, then pack consecutive NODE_CAPACITY chunks into leaves.
        let n = items.len();
        let num_leaves = n.div_ceil(NODE_CAPACITY);
        let slices = (num_leaves as f64).sqrt().ceil().max(1.0) as usize;
        let slice_len = n.div_ceil(slices);

        items.sort_by(|a, b| center_x(a.bbox).total_cmp(&center_x(b.bbox)));
        for slice in items.chunks_mut(slice_len) {
            slice.sort_by(|a, b| center_y(a.bbox).total_cmp(&center_y(b.bbox)));
        }

        let mut nodes = Vec::with_capacity(num_leaves * 2);
        let mut level_start = 0;
        for chunk_start in (0..n).step_by(NODE_CAPACITY) {
            let chunk_end = (chunk_start + NODE_CAPACITY).min(n);
            let mut bbox = items[chunk_start].bbox;
            for item in &items[chunk_start + 1..chunk_end] {
                bbox = bbox.union(item.bbox);
            }
            nodes.push(Node {
                bbox,
                start: chunk_start,
                end: chunk_end,
                is_leaf: true,
            });
        }
        let mut level_end = nodes.len();

        // Build internal levels bottom-up until a single root node remains.
        while level_end - level_start > 1 {
            let next_start = nodes.len();
            for chunk_start in (level_start..level_end).step_by(NODE_CAPACITY) {
                let chunk_end = (chunk_start + NODE_CAPACITY).min(level_end);
                let mut bbox = nodes[chunk_start].bbox;
                for child in &nodes[chunk_start + 1..chunk_end] {
                    bbox = bbox.union(child.bbox);
                }
                nodes.push(Node {
                    bbox,
                    start: chunk_start,
                    end: chunk_end,
                    is_leaf: false,
                });
            }
            level_start = next_start;
            level_end = nodes.len();
        }

        Self {
            items,
            nodes,
            root: Some(level_start),
        }
    }

    /// Return references to all items whose bounding boxes intersect `query`.
    pub fn query_bbox(&self, query: BBox) -> Vec<&T> {
        let mut out = Vec::new();
        let Some(root) = self.root else {
            return out;
        };
        let mut stack = vec![root];
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx];
            if !node.bbox.intersects(query) {
                continue;
            }
            if node.is_leaf {
                for item in &self.items[node.start..node.end] {
                    if item.bbox.intersects(query) {
                        out.push(&item.value);
                    }
                }
            } else {
                for child in node.start..node.end {
                    stack.push(child);
                }
            }
        }
        out
    }

    /// Find up to `k` nearest items to `pt` using Euclidean distance to each item's bounding box.
    pub fn nearest_planar(&self, pt: Coord, k: usize) -> Vec<(&T, f64)> {
        self.nearest_with(pt, k, bbox_min_dist_planar)
    }

    /// Find up to `k` nearest items to `pt` using WGS84 geodesic distance (in meters) to each
    /// item's bounding box.
    pub fn nearest_geodesic(&self, pt: Coord, k: usize) -> Vec<(&T, f64)> {
        self.nearest_with(pt, k, bbox_min_dist_geodesic)
    }

    fn nearest_with<F>(&self, pt: Coord, k: usize, dist_fn: F) -> Vec<(&T, f64)>
    where
        F: Fn(Coord, BBox) -> f64,
    {
        if k == 0 {
            return Vec::new();
        }
        let Some(root) = self.root else {
            return Vec::new();
        };

        #[derive(Clone, Copy)]
        struct QueueItem {
            dist: f64,
            idx: usize,
            is_item: bool,
        }
        impl PartialEq for QueueItem {
            fn eq(&self, other: &Self) -> bool {
                self.dist == other.dist
            }
        }
        impl Eq for QueueItem {}
        impl PartialOrd for QueueItem {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for QueueItem {
            fn cmp(&self, other: &Self) -> Ordering {
                // Reverse for min-heap
                other.dist.total_cmp(&self.dist)
            }
        }

        let mut heap = BinaryHeap::new();
        heap.push(QueueItem {
            dist: dist_fn(pt, self.nodes[root].bbox),
            idx: root,
            is_item: false,
        });

        let mut results = Vec::with_capacity(k);
        while let Some(top) = heap.pop() {
            if top.is_item {
                results.push((&self.items[top.idx].value, top.dist));
                if results.len() == k {
                    break;
                }
            } else {
                let node = &self.nodes[top.idx];
                if node.is_leaf {
                    for (offset, item) in self.items[node.start..node.end].iter().enumerate() {
                        heap.push(QueueItem {
                            dist: dist_fn(pt, item.bbox),
                            idx: node.start + offset,
                            is_item: true,
                        });
                    }
                } else {
                    for (offset, child) in self.nodes[node.start..node.end].iter().enumerate() {
                        heap.push(QueueItem {
                            dist: dist_fn(pt, child.bbox),
                            idx: node.start + offset,
                            is_item: false,
                        });
                    }
                }
            }
        }
        results
    }

    /// Dual-tree spatial join: return all pairs `(&left, &right)` whose bounding boxes intersect.
    pub fn spatial_join<'a, U>(&'a self, other: &'a SpatialIndex<U>) -> Vec<(&'a T, &'a U)> {
        let mut pairs = Vec::new();
        let (Some(root_a), Some(root_b)) = (self.root, other.root) else {
            return pairs;
        };
        let mut stack = vec![(root_a, root_b)];
        while let Some((ia, ib)) = stack.pop() {
            let na = &self.nodes[ia];
            let nb = &other.nodes[ib];
            if !na.bbox.intersects(nb.bbox) {
                continue;
            }
            match (na.is_leaf, nb.is_leaf) {
                (true, true) => {
                    for a in &self.items[na.start..na.end] {
                        if !a.bbox.intersects(nb.bbox) {
                            continue;
                        }
                        for b in &other.items[nb.start..nb.end] {
                            if a.bbox.intersects(b.bbox) {
                                pairs.push((&a.value, &b.value));
                            }
                        }
                    }
                }
                (false, true) => {
                    for ca in na.start..na.end {
                        stack.push((ca, ib));
                    }
                }
                (true, false) => {
                    for cb in nb.start..nb.end {
                        stack.push((ia, cb));
                    }
                }
                (false, false) => {
                    for ca in na.start..na.end {
                        for cb in nb.start..nb.end {
                            stack.push((ca, cb));
                        }
                    }
                }
            }
        }
        pairs
    }
}

#[inline]
fn center_x(b: BBox) -> f64 {
    0.5 * (b.min_x + b.max_x)
}

#[inline]
fn center_y(b: BBox) -> f64 {
    0.5 * (b.min_y + b.max_y)
}

#[inline]
fn closest_point_on_bbox(pt: Coord, b: BBox) -> Coord {
    [pt[0].clamp(b.min_x, b.max_x), pt[1].clamp(b.min_y, b.max_y)]
}

#[inline]
fn bbox_min_dist_planar(pt: Coord, b: BBox) -> f64 {
    let c = closest_point_on_bbox(pt, b);
    (pt[0] - c[0]).hypot(pt[1] - c[1])
}

#[inline]
fn bbox_min_dist_geodesic(pt: Coord, b: BBox) -> f64 {
    let c = closest_point_on_bbox(pt, b);
    if c == pt {
        0.0
    } else {
        geodesic_distance_m(pt, c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_at(x: f64, y: f64, size: f64) -> BBox {
        BBox {
            min_x: x,
            min_y: y,
            max_x: x + size,
            max_y: y + size,
        }
    }

    #[test]
    fn str_rtree_bbox_query_matches_brute_force_on_2000_parcels() {
        let mut entries = Vec::with_capacity(2000);
        for i in 0..2000usize {
            let gx = (i % 50) as f64 * 0.01 - 97.9;
            let gy = (i / 50) as f64 * 0.01 + 30.1;
            entries.push((box_at(gx, gy, 0.008), i));
        }
        let query = BBox {
            min_x: -97.72,
            min_y: 30.22,
            max_x: -97.65,
            max_y: 30.29,
        };
        let mut expected: Vec<usize> = entries
            .iter()
            .filter(|(b, _)| b.intersects(query))
            .map(|(_, id)| *id)
            .collect();
        expected.sort_unstable();

        let index = SpatialIndex::bulk_load(entries);
        let mut actual: Vec<usize> = index.query_bbox(query).into_iter().copied().collect();
        actual.sort_unstable();
        assert_eq!(actual, expected);
        assert!(!actual.is_empty());
    }

    #[test]
    fn str_rtree_nearest_geodesic_and_spatial_join() {
        let parcels = vec![
            (box_at(-97.75, 30.26, 0.01), "austin_west"),
            (box_at(-97.74, 30.26, 0.01), "austin_central"),
            (box_at(-95.37, 29.76, 0.01), "houston"),
        ];
        let idx_a = SpatialIndex::bulk_load(parcels);
        let nearest = idx_a.nearest_geodesic([-97.745, 30.265], 2);
        assert_eq!(nearest.len(), 2);
        assert_eq!(nearest[0].1, 0.0); // inside austin_west/central

        let zones = vec![(box_at(-97.745, 30.262, 0.008), "CBD")];
        let idx_b = SpatialIndex::bulk_load(zones);
        let mut joined: Vec<(&str, &str)> = idx_a
            .spatial_join(&idx_b)
            .into_iter()
            .map(|(a, b)| (*a, *b))
            .collect();
        joined.sort_unstable();
        assert_eq!(
            joined,
            vec![("austin_central", "CBD"), ("austin_west", "CBD")]
        );
    }
}
