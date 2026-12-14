//! Translate the supported ArcGIS feature renderers into MapLibre paint and a legend.

use super::{text, truthy};
use serde_json::{Value, json};
use std::collections::HashSet;

const FALLBACK: &str = "#e5322d";
const MAX_CLASSES: usize = 64;

#[derive(Debug, Clone)]
pub struct Drawn {
    pub kind: &'static str,
    pub paint: Value,
    pub outline: Option<String>,
    pub outline_width: f64,
    pub outline_opacity: f64,
    pub fields: Vec<String>,
    pub legend: Vec<(String, String)>,
}

#[derive(Default)]
struct Symbol {
    color: Option<String>,
    opacity: Option<f64>,
    outline: Option<String>,
    outline_opacity: Option<f64>,
    outline_width: Option<f64>,
    width: Option<f64>,
    size: Option<f64>,
}

struct Class {
    limit: Value,
    symbol: Symbol,
    label: String,
}

fn number(value: &Value) -> Option<f64> {
    let value = match value {
        Value::String(value) => value.trim().parse().ok()?,
        Value::Bool(value) => f64::from(u8::from(*value)),
        _ => value.as_f64()?,
    };
    value.is_finite().then_some(value)
}

fn round(value: f64, scale: f64) -> f64 {
    (value * scale).round_ties_even() / scale
}

fn pixels(value: &Value, default: f64) -> f64 {
    number(value).map_or(default, |n| round(n.clamp(0.0, 64.0) * (4.0 / 3.0), 100.0))
}

fn rgba(value: &Value) -> Option<(String, f64)> {
    let rgba = value.as_array()?;
    let channel = |value: &Value| {
        let value = match value {
            Value::String(value) => value.trim().parse::<i64>().ok()? as f64,
            _ => number(value)?,
        };
        Some(value.clamp(0.0, 255.0) as u8)
    };
    let [r, g, b, rest @ ..] = rgba.as_slice() else {
        return None;
    };
    let (r, g, b) = (channel(r)?, channel(g)?, channel(b)?);
    let a = match rest.first() {
        Some(a) => f64::from(channel(a)?) / 255.0,
        None => 1.0,
    };
    Some((format!("#{r:02x}{g:02x}{b:02x}"), a))
}

fn hollow(style: &Value) -> bool {
    matches!(
        style.as_str(),
        Some("esriSFSNull" | "esriSLSNull" | "esriSMSNull")
    )
}

impl Symbol {
    fn from_value(symbol: &Value) -> Self {
        if !symbol.is_object() {
            return Self::default();
        }
        let color = rgba(&symbol["color"]).filter(|_| !hollow(&symbol["style"]));
        let outline = &symbol["outline"];
        let edge = outline.is_object() && !hollow(&outline["style"]);
        let edge_color = edge.then(|| rgba(&outline["color"])).flatten();
        let opacity = color.as_ref().map_or(0.0, |(_, opacity)| *opacity);
        let outline_opacity = edge_color.as_ref().map(|(_, opacity)| *opacity);
        let kind = symbol["type"].as_str();
        let size = if truthy(&symbol["size"]) {
            &symbol["size"]
        } else {
            &symbol["height"]
        };
        Self {
            color: color.map(|(color, _)| color),
            opacity: Some(opacity),
            outline: edge_color.map(|(color, _)| color),
            outline_opacity,
            outline_width: edge.then(|| pixels(&outline["width"], 0.75)),
            width: (kind == Some("esriSLS")).then(|| pixels(&symbol["width"], 1.5)),
            size: matches!(kind, Some("esriSMS" | "esriPMS")).then(|| pixels(size, 6.0)),
        }
    }

    fn swatch(&self, fallback: &str) -> String {
        self.color
            .as_deref()
            .or(self.outline.as_deref())
            .unwrap_or(fallback)
            .to_owned()
    }
}

fn unique_classes(renderer: &Value) -> Option<(Value, Vec<String>, Vec<Class>)> {
    renderer["field1"].as_str()?;
    let fields = ["field1", "field2", "field3"]
        .into_iter()
        .filter_map(|key| renderer[key].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let delimiter = label(&renderer["fieldDelimiter"], ",");
    let mut parts = vec![json!("concat")];
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            parts.push(json!(delimiter));
        }
        parts.push(json!(["to-string", ["get", field]]));
    }
    let expression = if fields.len() == 1 {
        parts.pop()?
    } else {
        json!(parts)
    };
    let mut seen = HashSet::new();
    let classes = entries(&renderer["uniqueValueInfos"])
        .filter_map(|entry| {
            let raw = entry.get("value").filter(|value| !value.is_null())?;
            let limit = text(raw);
            if !seen.insert(limit.clone()) {
                return None;
            }
            Some(Class {
                label: label(&entry["label"], &limit),
                limit: json!(limit),
                symbol: Symbol::from_value(&entry["symbol"]),
            })
        })
        .collect();
    Some((expression, fields, classes))
}

fn break_classes(renderer: &Value) -> Option<(Value, Vec<String>, Vec<Class>)> {
    let field = renderer["field"].as_str()?.to_owned();
    let mut fields = vec![field.clone()];
    let field_value = json!(["to-number", ["get", field], 0]);
    let expression = match renderer["normalizationField"].as_str() {
        Some(norm) if renderer["normalizationType"] == "esriNormalizeByField" => {
            fields.push(norm.to_owned());
            let divisor = json!(["to-number", ["get", norm], 0]);
            json!(["case", ["==", divisor, 0], 0, ["/", field_value, divisor]])
        }
        _ => field_value,
    };
    let mut classes = entries(&renderer["classBreakInfos"])
        .filter_map(|entry| {
            let raw = &entry["classMaxValue"];
            let number = raw.as_f64().filter(|value| value.is_finite())?;
            Some(Class {
                limit: json!(number),
                symbol: Symbol::from_value(&entry["symbol"]),
                label: label(&entry["label"], &format!("≤ {raw}")),
            })
        })
        .collect::<Vec<_>>();
    classes.sort_by(|a, b| class_max(a).total_cmp(&class_max(b)));
    classes.dedup_by(|a, b| class_max(a) == class_max(b));
    Some((expression, fields, classes))
}

fn entries(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten().take(MAX_CLASSES)
}

fn class_max(class: &Class) -> f64 {
    class
        .limit
        .as_f64()
        .expect("a class-break limit is numeric")
}

fn label(value: &Value, fallback: &str) -> String {
    if truthy(value) {
        text(value)
    } else {
        fallback.to_owned()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Classification {
    Unique,
    Breaks,
    Simple,
}

fn across_classes(
    mode: Classification,
    input: &Value,
    classes: &[Class],
    property: impl Fn(&Symbol) -> Option<Value>,
    base: Value,
    unmatched: Value,
) -> Value {
    let values = classes
        .iter()
        .map(|class| property(&class.symbol).unwrap_or_else(|| base.clone()))
        .collect::<Vec<_>>();
    let Some(first) = values.first() else {
        return base;
    };
    if values.iter().all(|value| value == first)
        && (mode != Classification::Unique || unmatched == *first)
    {
        return first.clone();
    }
    let mut parts = match mode {
        Classification::Unique => vec![json!("match"), input.clone()],
        Classification::Breaks => vec![json!("step"), input.clone(), first.clone()],
        Classification::Simple => return base,
    };
    if mode == Classification::Unique {
        for (class, value) in classes.iter().zip(values) {
            parts.push(class.limit.clone());
            parts.push(value);
        }
        parts.push(unmatched);
    } else {
        for (class, value) in classes.iter().zip(values.into_iter().skip(1)) {
            let limit = class_max(class);
            parts.push(json!(limit + (limit.abs() * 1e-9).max(1e-9)));
            parts.push(value);
        }
    }
    json!(parts)
}

fn scale_opacity(opacity: Value, scale: f64) -> Value {
    if scale >= 1.0 {
        opacity
    } else if let Some(opacity) = opacity.as_f64() {
        json!(round(opacity * scale, 1000.0))
    } else {
        json!(["*", opacity, scale])
    }
}

pub fn maplibre(geometry_type: &str, drawing_info: &Value) -> Drawn {
    let kind = match geometry_type {
        "esriGeometryPolygon" | "esriGeometryEnvelope" => "fill",
        "esriGeometryPolyline" => "line",
        _ => "circle",
    };
    let renderer = &drawing_info["renderer"];
    let scale = 1.0
        - number(&drawing_info["transparency"])
            .unwrap_or_default()
            .clamp(0.0, 100.0)
            / 100.0;
    let stated = if truthy(&renderer["defaultSymbol"]) {
        &renderer["defaultSymbol"]
    } else {
        &renderer["symbol"]
    };
    let classified = match renderer["type"].as_str() {
        Some("uniqueValue") => unique_classes(renderer)
            .map(|(value, fields, classes)| (Classification::Unique, value, fields, classes)),
        Some("classBreaks") => break_classes(renderer)
            .map(|(value, fields, classes)| (Classification::Breaks, value, fields, classes)),
        _ => None,
    };
    let (mode, input, fields, classes) =
        classified.unwrap_or((Classification::Simple, Value::Null, Vec::new(), Vec::new()));
    let default = Symbol::from_value(stated);
    let base = if stated.is_object() {
        &default
    } else {
        classes.first().map_or(&default, |class| &class.symbol)
    };
    let base_color = base.color.as_deref().unwrap_or(FALLBACK);
    let base_opacity = base.opacity.unwrap_or(1.0);
    let unmatched_opacity = if mode == Classification::Unique && !stated.is_object() {
        0.0
    } else {
        base_opacity
    };
    let color = across_classes(
        mode,
        &input,
        &classes,
        |s| s.color.as_ref().map(|v| json!(v)),
        json!(base_color),
        json!(base_color),
    );
    let opacity = if !stated.is_object() && classes.is_empty() {
        json!(if kind == "fill" { 0.35 } else { 1.0 })
    } else {
        across_classes(
            mode,
            &input,
            &classes,
            |s| s.opacity.map(|v| json!(v)),
            json!(base_opacity),
            json!(unmatched_opacity),
        )
    };
    let opacity = scale_opacity(opacity, scale);
    let paint = match kind {
        "fill" => json!({ "fill-color": color, "fill-opacity": opacity }),
        "line" => {
            let base = json!(base.width.unwrap_or(1.5));
            let width = across_classes(
                mode,
                &input,
                &classes,
                |s| s.width.map(|v| json!(v)),
                base.clone(),
                base,
            );
            json!({ "line-color": color, "line-opacity": opacity, "line-width": width })
        }
        _ => {
            let base = json!(base.size.unwrap_or(6.0));
            let size = across_classes(
                mode,
                &input,
                &classes,
                |s| s.size.map(|v| json!(v)),
                base.clone(),
                base,
            );
            let radius = size
                .as_f64()
                .map_or_else(|| json!(["/", size, 2]), |n| json!(round(n / 2.0, 100.0)));
            json!({ "circle-color": color, "circle-opacity": opacity, "circle-radius": radius,
                    "circle-stroke-color": "#ffffff", "circle-stroke-width": 1 })
        }
    };
    let legend = if classes.is_empty() {
        vec![(label(&renderer["label"], ""), base.swatch(base_color))]
    } else {
        classes
            .iter()
            .map(|class| (class.label.clone(), class.symbol.swatch(base_color)))
            .collect()
    };
    let (outline, outline_width, outline_opacity) = if kind == "fill" {
        (
            base.outline.clone(),
            base.outline_width.unwrap_or(0.75),
            round(base.outline_opacity.unwrap_or(1.0) * scale, 1000.0),
        )
    } else {
        (None, 0.0, 0.0)
    };
    Drawn {
        kind,
        paint,
        outline,
        outline_width,
        outline_opacity,
        fields,
        legend,
    }
}
