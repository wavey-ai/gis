//! Convert ArcGIS basemap styles and asset paths to a first-party map relay contract.

pub mod org;
pub mod overlays;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt};
use url::Url;

pub const MAX_ZOOM: i64 = 23;
pub const MAX_SOURCE_INDEX: usize = 15;
pub const POWERED_BY: &str = "Powered by Esri";
pub const PREFIX: &str = "@@esri-prefix@@";
pub const DEFAULT_BASEMAP: &str = "aerial";
pub const STYLES_SERVICE: &str =
    "https://basemapstyles-api.arcgis.com/arcgis/rest/services/styles/v2/styles";
pub const RASTER_TYPES: &[&str] = &["image/jpeg", "image/png"];
pub const VECTOR_TYPES: &[&str] = &[
    "application/octet-stream",
    "application/x-protobuf",
    "application/vnd.mapbox-vector-tile",
];
pub const JSON_TYPES: &[&str] = &["application/json"];
pub const PNG_TYPES: &[&str] = &["image/png"];

pub struct Basemap {
    pub id: &'static str,
    pub title: &'static str,
    pub style: &'static str,
}

pub const BASEMAPS: &[Basemap] = &[
    Basemap {
        id: "aerial",
        title: "Aerial",
        style: "arcgis/imagery",
    },
    Basemap {
        id: "streets",
        title: "Streets",
        style: "arcgis/streets",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Raster,
    Vector,
}

impl SourceKind {
    fn name(self) -> &'static str {
        match self {
            Self::Raster => "raster",
            Self::Vector => "vector",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub template: String,
    pub kind: SourceKind,
    pub max_zoom: i64,
}

impl Source {
    /// Return the URL named by the style for a valid tile at this source's zoom.
    pub fn tile(&self, z: i64, x: i64, y: i64) -> Option<String> {
        if z < 0 || z > self.max_zoom.min(MAX_ZOOM) || x < 0 || y < 0 {
            return None;
        }
        let limit = 1_i64 << z;
        (x < limit && y < limit).then(|| {
            self.template
                .replace("{z}", &z.to_string())
                .replace("{y}", &y.to_string())
                .replace("{x}", &x.to_string())
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readdressed {
    pub style_json: String,
    pub sources: Vec<Source>,
    pub glyphs: Option<String>,
    pub sprites: BTreeMap<String, String>,
    pub segment: String,
}

impl Readdressed {
    pub fn style_for_key(&self, key: &str) -> String {
        self.style_json.replace(PREFIX, &prefix(key))
    }

    pub fn matches_segment(&self, segment: &str) -> bool {
        let (requested, tag) = split_basemap(segment);
        let (name, _) = split_basemap(&self.segment);
        requested == name && tag.is_none_or(|_| self.segment == segment)
    }

    pub fn tile(&self, index: usize, z: i64, x: i64, y: i64) -> Option<(SourceKind, String)> {
        let source = self
            .sources
            .get(index)
            .filter(|_| index <= MAX_SOURCE_INDEX)?;
        Some((source.kind, source.tile(z, x, y)?))
    }

    pub fn glyph_url(&self, font: &str, range: &str) -> Option<String> {
        if !valid_font(font) || !valid_range(range) {
            return None;
        }
        Some(
            self.glyphs
                .as_ref()?
                .replace("{fontstack}", &font.replace(' ', "%20"))
                .replace("{range}", range),
        )
    }

    pub fn sprite_url(&self, file: &SpriteFile<'_>) -> Option<String> {
        Some(format!(
            "{}{}",
            self.sprites.get(file.stem)?,
            file.upstream_suffix
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StyleRefused(&'static str);

impl fmt::Display for StyleRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for StyleRefused {}

pub fn prefix(key: &str) -> String {
    format!("/api/map/tiles/esri/{key}")
}

pub fn split_basemap(segment: &str) -> (&str, Option<&str>) {
    let (name, tag) = segment.split_once('.').unwrap_or((segment, ""));
    (name, (!tag.is_empty()).then_some(tag))
}

pub fn tagged_segment(name: &str, signature: &str) -> String {
    format!("{name}.{}", hash_prefix(signature, 8))
}

fn hash_prefix(value: &str, length: usize) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))[..length].to_owned()
}

/// Validate the upstream authority and drop any query or fragment from a style address.
/// Preserve literal tile and glyph placeholders for the later path substitutions.
pub fn esri_url(raw: &str) -> Result<String, StyleRefused> {
    let error = || StyleRefused("not an HTTPS Esri address");
    let raw = raw.trim_matches(|ch: char| ch <= ' ');
    let (scheme, tail) = raw.split_once("://").ok_or_else(error)?;
    let tail = tail.split(['?', '#']).next().ok_or_else(error)?;
    if !scheme.eq_ignore_ascii_case("https")
        || tail.starts_with('/')
        || tail.chars().any(|ch| ch.is_ascii_control() || ch == '\\')
    {
        return Err(error());
    }
    let clean = format!("https://{tail}");
    let parsed = Url::parse(&clean).map_err(|_| error())?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || !parsed.host_str().is_some_and(|host| {
            host.ends_with(".arcgis.com") || host.ends_with(".arcgisonline.com")
        })
    {
        return Err(error());
    }
    Ok(clean)
}

fn style_url(value: &Value) -> Result<String, StyleRefused> {
    esri_url(
        value
            .as_str()
            .ok_or(StyleRefused("style address is not a string"))?,
    )
}

/// Replace the vendor's declared tile, glyph and sprite locations with paths on this origin.
pub fn readdress(segment: &str, style: &Value) -> Result<Readdressed, StyleRefused> {
    let mut out = style.clone();
    let object = out
        .as_object_mut()
        .ok_or(StyleRefused("style is not an object"))?;
    let base = format!("{PREFIX}/{segment}");
    let mut sources = Vec::new();
    let original = object
        .get_mut("sources")
        .and_then(Value::as_object_mut)
        .ok_or(StyleRefused("no sources: not a basemap style"))?;
    for source in original.values_mut() {
        let kind = match source["type"].as_str() {
            Some("raster") => SourceKind::Raster,
            Some("vector") => SourceKind::Vector,
            _ => return Err(StyleRefused("unsupported tile source type")),
        };
        let template = if truthy(&source["tiles"]) {
            let first = source["tiles"]
                .as_array()
                .and_then(|tiles| tiles.first())
                .ok_or(StyleRefused("invalid tile templates"))?;
            style_url(first)?
        } else {
            let service = style_url(&source["url"])?;
            let suffix = if kind == SourceKind::Vector {
                ".pbf"
            } else {
                ""
            };
            format!(
                "{}/tile/{{z}}/{{y}}/{{x}}{suffix}",
                service.trim_end_matches('/')
            )
        };
        let max_zoom = if truthy(&source["maxzoom"]) {
            int(&source["maxzoom"])
                .ok_or(StyleRefused("invalid tile source zoom"))?
                .min(MAX_ZOOM)
        } else if kind == SourceKind::Vector {
            16
        } else {
            MAX_ZOOM
        };
        let index = sources.len();
        sources.push(Source {
            template,
            kind,
            max_zoom,
        });
        let mut normalized = json!({
            "type":kind.name(),
            "tiles":[format!("{base}/src/{index}/{{z}}/{{y}}/{{x}}")],
            "maxzoom":max_zoom,
            "attribution":credit(&source["attribution"], &source["copyrightText"]),
        });
        if kind == SourceKind::Raster {
            normalized["tileSize"] = json!(256);
        }
        if !source["minzoom"].is_null() {
            normalized["minzoom"] = source["minzoom"].clone();
        }
        *source = normalized;
    }
    if sources.is_empty() {
        return Err(StyleRefused("no sources: not a basemap style"));
    }

    let glyphs = object
        .get("glyphs")
        .filter(|value| truthy(value))
        .map(style_url)
        .transpose()?;
    if let Some(glyphs) = &glyphs {
        if !glyphs.contains("{fontstack}") || !glyphs.contains("{range}") {
            return Err(StyleRefused(
                "glyphs URL without font and range placeholders",
            ));
        }
        object.insert(
            "glyphs".into(),
            json!(format!("{base}/fonts/{{fontstack}}/{{range}}.pbf")),
        );
    }

    let mut sprites = BTreeMap::new();
    if let Some(raw) = object.get("sprite").filter(|value| !value.is_null()) {
        let entries = match raw {
            Value::String(_) => vec![json!({"id":"default","url":raw})],
            Value::Array(entries) => entries.clone(),
            _ => return Err(StyleRefused("invalid sprite list")),
        };
        let mut listed = Vec::with_capacity(entries.len());
        for entry in entries {
            let id = entry["id"]
                .as_str()
                .filter(|id| valid_sprite_id(id))
                .ok_or(StyleRefused("invalid sprite id"))?;
            let stem = if id == "default" { "sprite" } else { id };
            sprites.insert(stem.to_owned(), style_url(&entry["url"])?);
            listed.push(json!({"id":id,"url":format!("{base}/sprite/{stem}")}));
        }
        object.insert("sprite".into(), Value::Array(listed));
    }

    if let Some(layers) = object.get_mut("layers").filter(|value| truthy(value)) {
        let layers = layers
            .as_array_mut()
            .ok_or(StyleRefused("invalid style layers"))?;
        for layer in layers {
            let layer = layer
                .as_object_mut()
                .ok_or(StyleRefused("invalid style layer"))?;
            sort_stops(layer);
        }
    }
    Ok(Readdressed {
        style_json: out.to_string(),
        sources,
        glyphs,
        sprites,
        segment: segment.to_owned(),
    })
}

fn sort_stops(layer: &mut Map<String, Value>) {
    for key in ["paint", "layout"] {
        let Some(properties) = layer.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        for property in properties.values_mut() {
            let Some(stops) = property.get_mut("stops").and_then(Value::as_array_mut) else {
                continue;
            };
            let zoom = |stop: &Value| {
                let pair = stop.as_array().filter(|pair| pair.len() == 2)?;
                pair[0]
                    .as_f64()
                    .or_else(|| pair[0].as_bool().map(|v| if v { 1.0 } else { 0.0 }))
            };
            let Some(mut order) = stops
                .iter()
                .enumerate()
                .map(|(i, stop)| zoom(stop).map(|z| (z, i)))
                .collect::<Option<Vec<_>>>()
            else {
                continue; // Property and zoom-and-property functions keep their original stops.
            };
            order.sort_by(|(a, ai), (b, bi)| {
                a.partial_cmp(b)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| bi.cmp(ai))
            });
            order.dedup_by(|(a, _), (b, _)| a == b);
            let sorted = order.iter().map(|(_, i)| stops[*i].clone()).collect();
            *stops = sorted;
        }
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(value) => Some(i64::from(*value)),
        Value::Number(value) => value.as_i64().or_else(|| value.as_f64().map(|v| v as i64)),
        Value::String(value) => value.trim().parse().ok(),
        _ => None,
    }
}

fn credit(first: &Value, second: &Value) -> String {
    let chosen = if truthy(first) { first } else { second };
    if !truthy(chosen) {
        return String::new();
    }
    match chosen {
        Value::String(value) => value.clone(),
        Value::Bool(value) => if *value { "True" } else { "False" }.to_owned(),
        _ => chosen.to_string(),
    }
}

fn valid_sprite_id(id: &str) -> bool {
    matches!(id.as_bytes().first(), Some(b'a'..=b'z'))
        && id.len() <= 16
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpriteFile<'a> {
    pub stem: &'a str,
    pub upstream_suffix: &'static str,
    pub is_json: bool,
}

pub fn sprite(name: &str) -> Option<SpriteFile<'_>> {
    for (suffix, upstream_suffix) in [
        ("-2x.json", "@2x.json"),
        ("-2x.png", "@2x.png"),
        (".json", ".json"),
        (".png", ".png"),
    ] {
        if let Some(stem) = name.strip_suffix(suffix) {
            return valid_sprite_id(stem).then_some(SpriteFile {
                stem,
                upstream_suffix,
                is_json: suffix.ends_with(".json"),
            });
        }
    }
    None
}

fn ascii_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

fn valid_font(stack: &str) -> bool {
    (1..=200).contains(&stack.len())
        && stack
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b',' | b'_' | b'-'))
}

fn valid_range(range: &str) -> bool {
    range.split_once('-').is_some_and(|(start, end)| {
        [start, end].iter().all(|number| {
            (1..=5).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit())
        })
    })
}

/// The font path can carry a literal stack or an x-prefixed hex encoding of its UTF-8.
/// ArcGIS serves one font per request, so return up to four entries in stack order.
pub fn fonts(stack: &str, range: &str) -> Option<Vec<String>> {
    let encoded = stack.strip_prefix('x').filter(|encoded| {
        (2..=400).contains(&encoded.len())
            && encoded.len() % 2 == 0
            && encoded.bytes().all(ascii_hex)
    });
    let decoded;
    let stack = if let Some(encoded) = encoded {
        let (pairs, _) = encoded.as_bytes().as_chunks::<2>();
        let bytes = pairs
            .iter()
            .map(|pair| {
                let nibble = |b: u8| {
                    if b.is_ascii_digit() {
                        b - b'0'
                    } else {
                        b - b'a' + 10
                    }
                };
                nibble(pair[0]) * 16 + nibble(pair[1])
            })
            .collect::<Vec<_>>();
        decoded = String::from_utf8(bytes).ok()?;
        &decoded
    } else {
        stack
    };
    if !valid_font(stack) || !valid_range(range) {
        return None;
    }
    Some(
        stack
            .split(',')
            .map(str::trim)
            .filter(|font| !font.is_empty())
            .take(4)
            .map(str::to_owned)
            .collect(),
    )
}

/// A short JSON Esri error is possible even when the upstream responds 200.
pub fn error_code(media_type: &str, body: &[u8]) -> Option<i64> {
    if !matches!(media_type, "application/json" | "text/plain") || body.len() > 4096 {
        return None;
    }
    let json: Value = serde_json::from_slice(body).ok()?;
    let error = json["error"].as_object()?;
    Some(
        error
            .get("code")
            .and_then(|code| code.as_i64().or_else(|| code.as_bool().map(i64::from)))
            .unwrap_or_default(),
    )
}

/// Key an untokened retry by the portal item root, limited to item resources.
pub fn public_item(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let (host, path) = lower.strip_prefix("https://")?.split_once('/')?;
    let (id, _) = path
        .strip_prefix("sharing/rest/content/items/")?
        .split_once('/')?;
    if host.is_empty() || !org::valid_item_id(id) {
        return None;
    }
    Some(format!("https://{host}/sharing/rest/content/items/{id}"))
}

/// The app catalog uses only ready styles and keeps public terrain when available.
pub fn styles_payload(
    key: &str,
    public: &Value,
    org_styles: Option<&[&str]>,
    ready: &[&str],
    theme: Option<&Value>,
) -> Option<Value> {
    let mut titles = BASEMAPS
        .iter()
        .map(|entry| (entry.id, entry.title))
        .collect::<Vec<_>>();
    if let Some(org_styles) = org_styles {
        titles.truncate(1);
        titles.extend(
            [("streets", "Map"), ("dark", "Dark")]
                .into_iter()
                .filter(|(id, _)| org_styles.contains(id)),
        );
    }
    let default = titles.iter().find(|(id, _)| ready.contains(id))?.0;
    let prefix = prefix(key);
    let mut styles: Map<String, Value> = titles.into_iter().filter(|(id, _)| ready.contains(id))
        .map(|(id, title)| (id.to_owned(), json!({
            "kind":"style", "title":title, "style":format!("{prefix}/style/{id}.json"), "attribution":POWERED_BY,
        }))).collect();
    if let Some(terrain) = public["styles"].get("terrain") {
        styles.insert("terrain".into(), terrain.clone());
    }
    let mut payload = json!({"default":default,"maplibre":public.get("maplibre")?,"provider":"esri","styles":styles});
    if org_styles.is_some()
        && let Some(theme) = theme.filter(|theme| truthy(theme))
    {
        payload["theme"] = theme.clone();
    }
    Some(payload)
}

#[cfg(test)]
mod tests;
