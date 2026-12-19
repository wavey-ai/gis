//! WebAssembly bindings for `wavey-ai/gis` (browsers and Cloudflare Workers).

use gis_ops::{GeoOp, Geometry, run_geo_op};
use gis_proj::{Crs, TileCoord, transform};
use gis_render::{LayerStyle, RenderLayer, RenderOptions, render_png, render_svg};
use gis_tiles::{TileEncodeOptions, build_vector_pmtiles};
use wasm_bindgen::prelude::*;

/// Run any typed [`GeoOp`] serialized as JSON and return the JSON result.
#[wasm_bindgen(js_name = runGeoOp)]
pub fn run_geo_op_json(op_json: &str) -> Result<String, JsValue> {
    let op: GeoOp = serde_json::from_str(op_json)
        .map_err(|e| JsValue::from_str(&format!("invalid GeoOp JSON: {e}")))?;
    let res = run_geo_op(&op).map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_json::to_string(&res).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Transform `[x, y]` between two EPSG codes (e.g. `4326`, `3857`, `5070`, `32601..32760`).
#[wasm_bindgen(js_name = transformEpsg)]
pub fn transform_epsg(x: f64, y: f64, from_epsg: u32, to_epsg: u32) -> Result<Vec<f64>, JsValue> {
    let from = Crs::from_epsg(from_epsg).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let to = Crs::from_epsg(to_epsg).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let [ox, oy] = transform([x, y], from, to).map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(vec![ox, oy])
}

/// Convert WGS84 `(lon, lat)` at zoom `z` into a Bing quadkey string.
#[wasm_bindgen(js_name = lonLatToQuadkey)]
pub fn lon_lat_to_quadkey(lon: f64, lat: f64, z: u8) -> String {
    TileCoord::from_lon_lat(lon, lat, z).to_quadkey()
}

/// Parse KML or KMZ bytes into an RFC 7946 GeoJSON FeatureCollection string.
#[wasm_bindgen(js_name = kmlToGeoJson)]
pub fn kml_to_geojson(bytes: &[u8]) -> Result<String, JsValue> {
    let fc = gis_kml::to_geojson(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_json::to_string(&fc).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Extract a structured JSON inventory (`{ summary, stats }`) from KML or KMZ bytes.
#[wasm_bindgen(js_name = kmlInventory)]
pub fn kml_inventory(bytes: &[u8]) -> Result<String, JsValue> {
    let (summary, stats) =
        gis_kml::inventory(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_json::to_string(&serde_json::json!({ "summary": summary, "stats": stats }))
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Render a GeoJSON geometry string into a self-contained SVG string (`width` x `height`).
#[wasm_bindgen(js_name = renderGeoJsonSvg)]
pub fn render_geojson_svg(geojson: &str, width: u32, height: u32) -> Result<String, JsValue> {
    let val: serde_json::Value = serde_json::from_str(geojson)
        .map_err(|e| JsValue::from_str(&format!("invalid GeoJSON: {e}")))?;
    let geom = Geometry::from_geojson(&val).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let layers = vec![RenderLayer {
        geometries: vec![geom],
        style: LayerStyle::default(),
    }];
    let opts = RenderOptions {
        width,
        height,
        ..RenderOptions::default()
    };
    render_svg(&layers, &opts).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Render a GeoJSON geometry string into anti-aliased RGBA PNG bytes (`width` x `height`).
#[wasm_bindgen(js_name = renderGeoJsonPng)]
pub fn render_geojson_png(geojson: &str, width: u32, height: u32) -> Result<Vec<u8>, JsValue> {
    let val: serde_json::Value = serde_json::from_str(geojson)
        .map_err(|e| JsValue::from_str(&format!("invalid GeoJSON: {e}")))?;
    let geom = Geometry::from_geojson(&val).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let layers = vec![RenderLayer {
        geometries: vec![geom],
        style: LayerStyle::default(),
    }];
    let opts = RenderOptions {
        width,
        height,
        ..RenderOptions::default()
    };
    render_png(&layers, &opts).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Compile a GeoJSON FeatureCollection string into a gzip-compressed PMTiles v3 byte archive.
#[wasm_bindgen(js_name = buildVectorPmTiles)]
pub fn build_vector_pmtiles_js(
    geojson: &str,
    layer_name: &str,
    min_zoom: u8,
    max_zoom: u8,
) -> Result<Vec<u8>, JsValue> {
    let val: serde_json::Value = serde_json::from_str(geojson)
        .map_err(|e| JsValue::from_str(&format!("invalid GeoJSON: {e}")))?;
    build_vector_pmtiles(
        &val,
        layer_name,
        min_zoom,
        max_zoom,
        TileEncodeOptions::default(),
    )
    .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quadkey_and_core_wasm_exports_compile_and_work() {
        let qk = lon_lat_to_quadkey(-97.7431, 30.2672, 12);
        assert_eq!(qk.len(), 12);
    }
}
