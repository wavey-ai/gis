//! Map an ArcGIS organization's portal and style documents to the basemap contract.

use crate::{StyleRefused, ascii_hex, credit, esri_url, hash_prefix, truthy};
use serde_json::{Map, Value, json};
use url::Url;

pub const GALLERY_MAX: usize = 25;
pub const DARK_LUMINANCE: f64 = 0.35;
pub const PORTAL_JSON_TYPES: &[&str] = &["application/json", "text/plain"];
pub const ITEMS_ROOT: &str = "https://www.arcgis.com/sharing/rest/content/items";
const MIN_CONTRAST: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerKind {
    Raster,
    Style,
}

impl LayerKind {
    fn name(self) -> &'static str {
        match self {
            Self::Raster => "raster",
            Self::Style => "style",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    pub kind: LayerKind,
    pub url: String,
}

/// Refuse the whole stack if any layer cannot be drawn from Esri hosts.
pub fn stack(base_map: &Value) -> Option<Vec<Layer>> {
    base_map["baseMapLayers"]
        .as_array()
        .filter(|layers| !layers.is_empty())?
        .iter()
        .map(|layer| {
            let (kind, field) = match layer["layerType"].as_str()? {
                "VectorTileLayer" => (LayerKind::Style, "styleUrl"),
                "ArcGISTiledMapServiceLayer" => (LayerKind::Raster, "url"),
                _ => return None,
            };
            let url = layer[field].as_str()?;
            esri_url(url).ok()?;
            Some(Layer {
                kind,
                url: url.to_owned(),
            })
        })
        .collect()
}

/// The cache signature depends on each layer's declared URL and its place in the stack.
pub fn signature(layers: &[Layer]) -> String {
    let joined = layers
        .iter()
        .map(|layer| format!("{}:{}", layer.kind.name(), layer.url))
        .collect::<Vec<_>>()
        .join("|");
    hash_prefix(&joined, 16)
}

pub fn valid_item_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(ascii_hex)
}

/// The corresponding portal item can establish whether a vector style belongs to this org.
pub fn style_item_id(layer: &Layer) -> Option<&str> {
    const MARKER: &str = "/content/items/";
    if layer.kind != LayerKind::Style {
        return None;
    }
    layer.url.match_indices(MARKER).find_map(|(index, _)| {
        let (id, _) = layer.url[index + MARKER.len()..].split_once('/')?;
        valid_item_id(id).then_some(id)
    })
}

pub fn hybrid_layers(layers: &[Layer]) -> bool {
    layers.split_first().is_some_and(|(bottom, above)| {
        bottom.kind == LayerKind::Raster && above.iter().any(|layer| layer.kind == LayerKind::Style)
    })
}

pub fn jpeg_tiles(service: &Value) -> bool {
    service["tileInfo"]["format"]
        .as_str()
        .is_some_and(|format| {
            format.eq_ignore_ascii_case("jpeg") || format.eq_ignore_ascii_case("jpg")
        })
}

pub fn luminance(colour: &str) -> Option<f64> {
    let hex = colour.strip_prefix('#')?;
    if !matches!(hex.len(), 3 | 6) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i| {
        let value = if hex.len() == 3 {
            u8::from_str_radix(&hex[i..i + 1], 16).ok()? * 17
        } else {
            u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?
        };
        let c = f64::from(value) / 255.0;
        Some(if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        })
    };
    Some(0.2126 * channel(0)? + 0.7152 * channel(1)? + 0.0722 * channel(2)?)
}

fn contrast(first: f64, second: f64) -> f64 {
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

/// Keep only hexadecimal theme colours whose text and accent meet the contrast threshold.
pub fn theme(portal_properties: &Value) -> Option<Value> {
    let shared = &portal_properties["sharedTheme"];
    let header = &shared["header"];
    let accent = header["background"].as_str()?;
    let accent_light = luminance(accent)?;
    if contrast(accent_light, 1.0) < MIN_CONTRAST {
        return None;
    }
    let on = header["text"]
        .as_str()
        .filter(|colour| {
            luminance(colour).is_some_and(|light| contrast(light, accent_light) >= MIN_CONTRAST)
        })
        .unwrap_or_else(|| {
            if contrast(1.0, accent_light) >= contrast(0.0, accent_light) {
                "#ffffff"
            } else {
                "#000000"
            }
        });
    let mut out = json!({"accent":accent,"accentText":on});
    if let Some(text) = shared["body"]["text"].as_str().filter(|colour| {
        luminance(colour).is_some_and(|light| contrast(light, 1.0) >= MIN_CONTRAST)
    }) {
        out["text"] = json!(text);
    }
    Some(out)
}

pub fn ground(style: &Value) -> Option<f64> {
    let background = style["layers"]
        .as_array()?
        .iter()
        .find(|layer| layer["type"] == "background")?;
    luminance(background["paint"]["background-color"].as_str()?)
}

const PATTERNS: &[&str] = &[
    "fill-pattern",
    "line-pattern",
    "background-pattern",
    "fill-extrusion-pattern",
];

fn prefix_image(value: &mut Value, sprite: &str) {
    if let Some(name) = value.as_str() {
        *value = json!(format!("{sprite}:{name}"));
    } else if value.is_array() {
        *value = json!(["concat", format!("{sprite}:"), ["to-string", value]]);
    }
}

fn absolute(base: &Url, address: &str) -> Result<String, StyleRefused> {
    let joined = base
        .join(address)
        .map_err(|_| StyleRefused("invalid relative style address"))?;
    // The URL parser escapes braces in the path. Keep explicit URL placeholders in the style.
    let mut address: String = joined.into();
    for placeholder in ["z", "x", "y", "fontstack", "range"] {
        address = address.replace(
            &format!("%7B{placeholder}%7D"),
            &format!("{{{placeholder}}}"),
        );
    }
    Ok(address)
}

/// Compose resolved vendor layer documents in stack order before [crate::readdress].
/// Each matching document is its vector style or the raster service's metadata.
pub fn compose(layers: &[Layer], documents: &[Value]) -> Result<Value, StyleRefused> {
    if layers.is_empty() || layers.len() != documents.len() {
        return Err(StyleRefused("the basemap stack needs a document per layer"));
    }
    let mut sources = Map::new();
    let mut composed = Vec::new();
    let mut sprites = Vec::new();
    let mut glyphs = None;
    for (i, (layer, document)) in layers.iter().zip(documents).enumerate() {
        let address = esri_url(&layer.url)?;
        if layer.kind == LayerKind::Raster {
            let name = format!("r{i}");
            sources.insert(name.clone(), json!({
                "type":"raster", "tiles":[format!("{}/tile/{{z}}/{{y}}/{{x}}", address.trim_end_matches('/'))],
                "maxzoom":19, "attribution":credit(&document["copyrightText"], &Value::Null),
            }));
            composed.push(json!({"id":format!("{i}:imagery"), "type":"raster", "source":name}));
            continue;
        }
        let document = document
            .as_object()
            .ok_or(StyleRefused("invalid vector style"))?;
        let base =
            Url::parse(&address).map_err(|_| StyleRefused("invalid vector style address"))?;
        let sprite_id = if let Some(sprite) = document.get("sprite").and_then(Value::as_str) {
            let id = if sprites.is_empty() {
                "default".to_owned()
            } else {
                format!("s{i}")
            };
            sprites.push(json!({"id":id,"url":absolute(&base, sprite)?}));
            Some(id)
        } else {
            None
        };
        if let Some(original) = document.get("sources").filter(|value| truthy(value)) {
            let original = original
                .as_object()
                .ok_or(StyleRefused("invalid vector style sources"))?;
            for (name, source) in original {
                let mut source = source
                    .as_object()
                    .cloned()
                    .ok_or(StyleRefused("invalid vector style source"))?;
                if let Some(url) = source.get("url").and_then(Value::as_str) {
                    source.insert("url".into(), json!(absolute(&base, url)?));
                }
                if let Some(tiles) = source.get_mut("tiles").and_then(Value::as_array_mut) {
                    for tile in tiles {
                        let url = tile
                            .as_str()
                            .ok_or(StyleRefused("invalid vector tile address"))?;
                        *tile = json!(absolute(&base, url)?);
                    }
                }
                sources.insert(format!("v{i}{name}"), Value::Object(source));
            }
        }
        if glyphs.is_none()
            && let Some(url) = document.get("glyphs").and_then(Value::as_str)
        {
            glyphs = Some(absolute(&base, url)?);
        }
        if let Some(original) = document.get("layers").and_then(Value::as_array) {
            for each in original.iter().filter_map(Value::as_object) {
                let mut each = each.clone();
                let name = each.get("id").and_then(Value::as_str).unwrap_or("None");
                each.insert("id".into(), json!(format!("{i}:{name}")));
                if let Some(name) = each.get("source").and_then(Value::as_str) {
                    each.insert("source".into(), json!(format!("v{i}{name}")));
                }
                if let Some(sprite) = sprite_id.as_deref().filter(|sprite| *sprite != "default") {
                    if let Some(icon) = each
                        .get_mut("layout")
                        .and_then(|layout| layout.get_mut("icon-image"))
                    {
                        prefix_image(icon, sprite);
                    }
                    if let Some(paint) = each.get_mut("paint").and_then(Value::as_object_mut) {
                        for property in PATTERNS {
                            if let Some(pattern) = paint.get_mut(*property) {
                                prefix_image(pattern, sprite);
                            }
                        }
                    }
                }
                composed.push(Value::Object(each));
            }
        }
    }
    let mut out = json!({"version":8,"sources":sources,"layers":composed});
    if !sprites.is_empty() {
        out["sprite"] = json!(sprites);
    }
    if let Some(glyphs) = glyphs {
        out["glyphs"] = json!(glyphs);
    }
    Ok(out)
}
