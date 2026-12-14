//! Pure-Rust translator from ArcGIS FeatureServer `drawingInfo` renderers into
//! MapLibre GL paint expressions and legends.

mod style;

pub use style::{Drawn, maplibre};

use serde_json::Value;

pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => String::new(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        value => value.to_string(),
    }
}

pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn simple_polygon_renderer_produces_fill_paint_and_outline() {
        let drawing_info = json!({
            "transparency": 20,
            "renderer": {
                "type": "simple",
                "label": "Commercial",
                "symbol": {
                    "type": "esriSFS",
                    "color": [255, 0, 0, 128],
                    "outline": {
                        "color": [0, 0, 0, 255],
                        "width": 1.5
                    }
                }
            }
        });
        let drawn = maplibre("esriGeometryPolygon", &drawing_info);
        assert_eq!(drawn.kind, "fill");
        assert_eq!(drawn.paint["fill-color"], "#ff0000");
        assert_eq!(drawn.outline.as_deref(), Some("#000000"));
        assert_eq!(drawn.legend.len(), 1);
        assert_eq!(drawn.legend[0].0, "Commercial");
    }

    #[test]
    fn unique_value_renderer_tracks_fields_and_legend() {
        let drawing_info = json!({
            "renderer": {
                "type": "uniqueValue",
                "field1": "ZONE_CODE",
                "defaultSymbol": { "color": [128, 128, 128, 255] },
                "uniqueValueInfos": [
                    { "value": "C-1", "label": "Retail", "symbol": { "color": [0, 128, 255, 255] } },
                    { "value": "M-1", "label": "Industrial", "symbol": { "color": [128, 0, 255, 255] } }
                ]
            }
        });
        let drawn = maplibre("esriGeometryPolygon", &drawing_info);
        assert_eq!(drawn.kind, "fill");
        assert_eq!(drawn.fields, vec!["ZONE_CODE".to_string()]);
        assert_eq!(drawn.legend.len(), 2);
    }
}
