//! KML/KMZ inventory lines for the document card (`kml_inventory`).

use crate::{KmlError, Result, repr_str, xml};
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::LazyLock;

/// Structured counts extracted from a KML/KMZ document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KmlStats {
    pub placemarks: usize,
    pub folders: usize,
    pub ground_overlays: usize,
    pub points: usize,
    pub linestrings: usize,
    pub polygons: usize,
}

const MAX_KML_BYTES: u64 = 64 * 1024 * 1024;

/// A minimal ElementTree node: local tag name, leading text, children.
#[derive(Debug, Default)]
pub struct XmlElement {
    pub local: String,
    pub text: Option<String>,
    pub children: Vec<XmlElement>,
}

impl XmlElement {
    /// `element.iter()`: this element and all descendants, depth first.
    pub fn iter(&self) -> Vec<&XmlElement> {
        let mut out = vec![self];
        for child in &self.children {
            out.extend(child.iter());
        }
        out
    }
}

/// `ET.fromstring(data)` reduced to the tree shape the inventory needs. Errors carry expat's
/// message and `line L, column C` (column in characters, from 0), as `ET.ParseError` does.
pub fn parse_tree(text: &str) -> std::result::Result<XmlElement, String> {
    let mut builder = Builder {
        source: text,
        stack: Vec::new(),
        root: None,
        entities: HashMap::new(),
        external_dtd: false,
        expanding: Vec::new(),
        expanded: 0,
    };
    builder.run(text, None)?;
    if !builder.stack.is_empty() || builder.root.is_none() {
        return Err(builder.fail("no element found", text.len()));
    }
    Ok(builder.root.expect("checked above"))
}

enum Entity {
    Internal(String),
    External,
}

struct Open {
    element: XmlElement,
    qname: Vec<u8>,
    prefixes: Vec<Vec<u8>>,
}

struct Builder<'a> {
    source: &'a str,
    stack: Vec<Open>,
    root: Option<XmlElement>,
    /// General entities declared in the internal DTD subset; the first declaration wins.
    entities: HashMap<String, Entity>,
    /// A DOCTYPE with an external ID: expat defers unknown entities to ElementTree, which
    /// names them (`undefined entity &e;`).
    external_dtd: bool,
    expanding: Vec<String>,
    expanded: usize,
}

static ENTITY_DECL: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"<!ENTITY\s+([^\s%"'>]+)\s+(?:"([^"]*)"|'([^']*)'|(SYSTEM|PUBLIC)\b)"#)
        .expect("static regex")
});
static EXTERNAL_ID: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"^\s*[^\s\[>]+\s+(SYSTEM|PUBLIC)\b"#).expect("static regex")
});
static CHAR_REF: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"&#(x[0-9a-fA-F]+|[0-9]+);").expect("static regex"));

/// expat's amplification guard: past 8 MiB of expansion, at most 100× the input.
const AMPLIFICATION_THRESHOLD: usize = 8 * 1024 * 1024;
const AMPLIFICATION_FACTOR: usize = 100;

fn char_ref(body: &str) -> Option<char> {
    let code = match body.strip_prefix('x') {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => body.parse().ok()?,
    };
    let character = char::from_u32(code)?;
    (matches!(code, 0x9 | 0xA | 0xD) || code >= 0x20 && !matches!(code, 0xFFFE | 0xFFFF))
        .then_some(character)
}

fn is_name(name: &[u8]) -> bool {
    let start =
        |byte: u8| byte.is_ascii_alphabetic() || byte == b'_' || byte == b':' || byte >= 0x80;
    name.first().is_some_and(|&byte| start(byte))
        && name
            .iter()
            .all(|&byte| start(byte) || byte.is_ascii_digit() || byte == b'-' || byte == b'.')
}

impl Builder<'_> {
    fn fail(&self, message: &str, offset: usize) -> String {
        let mut offset = offset.min(self.source.len());
        while !self.source.is_char_boundary(offset) {
            offset -= 1;
        }
        let before = &self.source[..offset];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or("").chars().count();
        format!("{message}: line {line}, column {column}")
    }

    fn add_text(&mut self, text: &str) {
        if let Some(open) = self.stack.last_mut()
            && open.element.children.is_empty()
        {
            open.element
                .text
                .get_or_insert_with(String::new)
                .push_str(text);
        }
    }

    /// Markup outside the document element: expat's prolog / epilog errors.
    fn outside(&self, at: usize) -> String {
        if self.root.is_some() {
            self.fail("junk after document element", at)
        } else {
            self.fail("not well-formed (invalid token)", at)
        }
    }

    /// Parse `text` as content. `base` is the offset of the entity reference being expanded:
    /// errors inside a replacement text are reported there.
    fn run(&mut self, text: &str, base: Option<usize>) -> std::result::Result<(), String> {
        let depth = self.stack.len();
        let mut reader = quick_xml::Reader::from_str(text);
        reader.config_mut().check_end_names = false;
        loop {
            let before = reader.buffer_position() as usize;
            let at = |offset: usize| base.unwrap_or(offset);
            let event = match reader.read_event() {
                Ok(event) => event,
                Err(quick_xml::Error::Syntax(error)) => {
                    use quick_xml::errors::SyntaxError;
                    return Err(match error {
                        SyntaxError::UnclosedCData => {
                            self.fail("unclosed CDATA section", at(text.len()))
                        }
                        SyntaxError::InvalidBangMarkup => {
                            self.fail("not well-formed (invalid token)", at(before))
                        }
                        _ => self.fail("unclosed token", at(before)),
                    });
                }
                Err(_) => {
                    return Err(self.fail(
                        "not well-formed (invalid token)",
                        at(reader.error_position() as usize),
                    ));
                }
            };
            match event {
                Event::Start(ref start) | Event::Empty(ref start) => {
                    if self.stack.is_empty() && base.is_none() && self.root.is_some() {
                        return Err(self.fail("junk after document element", before));
                    }
                    let qname = start.name().as_ref().to_vec();
                    if !is_name(&qname) {
                        return Err(self.fail("not well-formed (invalid token)", at(before + 1)));
                    }
                    let mut prefixes = Vec::new();
                    let mut attribute_prefixes = Vec::new();
                    for attribute in start.attributes().with_checks(true) {
                        let attribute = attribute.map_err(|error| {
                            use quick_xml::events::attributes::AttrError;
                            match error {
                                AttrError::Duplicated(offset, _) => {
                                    self.fail("duplicate attribute", at(before + 1 + offset))
                                }
                                _ => self.fail("not well-formed (invalid token)", at(before + 1)),
                            }
                        })?;
                        let key = attribute.key.as_ref();
                        if let Some(prefix) = key.strip_prefix(b"xmlns:") {
                            prefixes.push(prefix.to_vec());
                        } else if let Some(prefix) = attribute.key.prefix()
                            && key != b"xmlns"
                        {
                            attribute_prefixes.push(prefix.as_ref().to_vec());
                        }
                    }
                    let bound = |prefix: &[u8]| {
                        prefix == b"xml"
                            || prefixes.iter().any(|known| known == prefix)
                            || self
                                .stack
                                .iter()
                                .any(|open| open.prefixes.iter().any(|known| known == prefix))
                    };
                    let element_prefix =
                        start.name().prefix().map(|prefix| prefix.as_ref().to_vec());
                    if element_prefix
                        .iter()
                        .chain(&attribute_prefixes)
                        .any(|prefix| !bound(prefix))
                    {
                        return Err(self.fail("unbound prefix", at(before)));
                    }
                    let open = Open {
                        element: XmlElement {
                            local: String::from_utf8_lossy(start.local_name().as_ref())
                                .into_owned(),
                            ..XmlElement::default()
                        },
                        qname,
                        prefixes,
                    };
                    if matches!(event, Event::Empty(_)) {
                        self.close(open.element);
                    } else {
                        self.stack.push(open);
                    }
                }
                Event::End(end) => {
                    if self.stack.len() <= depth {
                        return Err(match base {
                            Some(base) => self.fail("asynchronous entity", base),
                            None => self.outside(before),
                        });
                    }
                    let open = self.stack.last().expect("checked above");
                    if open.qname != end.name().as_ref() {
                        // expat points at the name after `</`.
                        return Err(self.fail("mismatched tag", at(before + 2)));
                    }
                    let open = self.stack.pop().expect("checked above");
                    self.close(open.element);
                }
                Event::Text(raw) => {
                    let decoded = xml::text(&raw);
                    if self.stack.is_empty() {
                        if let Some(skip) = decoded.find(|c: char| !c.is_ascii_whitespace()) {
                            let offset = before + skip;
                            if self.root.is_some() {
                                return Err(self.fail("junk after document element", at(offset)));
                            }
                            // expat reports the end of the unexpected name token.
                            let token = decoded[skip..]
                                .find(['<', ' ', '\t', '\r', '\n'])
                                .unwrap_or(decoded.len() - skip);
                            return Err(
                                self.fail("not well-formed (invalid token)", at(offset + token))
                            );
                        }
                    } else {
                        if let Some(index) = decoded.find("]]>") {
                            return Err(self
                                .fail("not well-formed (invalid token)", at(before + index + 2)));
                        }
                        self.add_text(&decoded);
                    }
                }
                Event::GeneralRef(reference) => {
                    if self.stack.is_empty() {
                        return Err(self.outside(at(before)));
                    }
                    let name = String::from_utf8_lossy(reference.as_ref()).into_owned();
                    if let Some(body) = name.strip_prefix('#') {
                        let character = char_ref(body).ok_or_else(|| {
                            self.fail("reference to invalid character number", at(before))
                        })?;
                        self.add_text(character.encode_utf8(&mut [0; 4]));
                        continue;
                    }
                    if let Some(predefined) = xml::reference(&reference) {
                        self.add_text(&predefined);
                        continue;
                    }
                    match self.entities.get(&name) {
                        Some(Entity::Internal(value)) => {
                            if self.expanding.contains(&name) {
                                return Err(self.fail("recursive entity reference", at(before)));
                            }
                            self.expanded += value.len();
                            if self.expanded > AMPLIFICATION_THRESHOLD
                                && self.expanded > self.source.len() * AMPLIFICATION_FACTOR
                            {
                                return Err(self.fail(
                                    "limit on input amplification factor (from DTD and entities) breached",
                                    at(before),
                                ));
                            }
                            let value = value.clone();
                            self.expanding.push(name);
                            self.run(&value, Some(at(before)))?;
                            self.expanding.pop();
                        }
                        Some(Entity::External) => {
                            return Err(
                                self.fail(&format!("undefined entity &{name};"), at(before))
                            );
                        }
                        None if self.external_dtd => {
                            return Err(
                                self.fail(&format!("undefined entity &{name};"), at(before))
                            );
                        }
                        None => return Err(self.fail("undefined entity", at(before))),
                    }
                }
                Event::CData(data) => {
                    if self.stack.is_empty() {
                        return Err(self.outside(at(before)));
                    }
                    self.add_text(&String::from_utf8_lossy(data.as_ref()));
                }
                Event::DocType(doctype) => {
                    if base.is_some() || !self.stack.is_empty() {
                        return Err(self.fail("not well-formed (invalid token)", at(before + 2)));
                    }
                    if self.root.is_some() {
                        return Err(self.fail("junk after document element", before));
                    }
                    let body = String::from_utf8_lossy(doctype.as_ref()).into_owned();
                    self.external_dtd = EXTERNAL_ID.is_match(&body);
                    for declaration in ENTITY_DECL.captures_iter(&body) {
                        let entity = match declaration.get(2).or_else(|| declaration.get(3)) {
                            // Character references in a literal are replaced at declaration.
                            Some(value) => Entity::Internal(
                                CHAR_REF
                                    .replace_all(value.as_str(), |found: &regex::Captures<'_>| {
                                        char_ref(&found[1]).map(String::from).unwrap_or_default()
                                    })
                                    .into_owned(),
                            ),
                            None => Entity::External,
                        };
                        self.entities
                            .entry(declaration[1].to_owned())
                            .or_insert(entity);
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if let Some(base) = base
            && self.stack.len() != depth
        {
            return Err(self.fail("asynchronous entity", base));
        }
        Ok(())
    }

    fn close(&mut self, element: XmlElement) {
        match self.stack.last_mut() {
            Some(parent) => parent.element.children.push(element),
            None => self.root = Some(element),
        }
    }
}

fn name_of(element: &XmlElement) -> String {
    element
        .children
        .iter()
        .find(|child| child.local == "name")
        .map(|child| child.text.as_deref().unwrap_or("").trim().to_owned())
        .unwrap_or_default()
}

fn kml_bytes(data: &[u8]) -> Result<Vec<u8>> {
    if !data.starts_with(b"PK") {
        return Ok(data.to_vec());
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(data))
        .map_err(|_| KmlError::Safety("File is not a zip file".into()))?;
    let mut names: Vec<String> = archive
        .file_names()
        .filter(|name| name.to_lowercase().ends_with(".kml"))
        .map(str::to_owned)
        .collect();
    names.sort_by(|left, right| {
        let key = |name: &String| (!name.to_lowercase().ends_with("doc.kml"), name.clone());
        key(left).cmp(&key(right))
    });
    let Some(first) = names.first() else {
        return Err(KmlError::Safety("KMZ holds no .kml document".into()));
    };
    let mut entry = archive
        .by_name(first)
        .map_err(|_| KmlError::Safety("File is not a zip file".into()))?;
    if entry.size() > MAX_KML_BYTES {
        return Err(KmlError::Safety(format!(
            "KML inside the KMZ is {} MB; the cap is {} MB",
            entry.size() >> 20,
            MAX_KML_BYTES >> 20
        )));
    }
    let mut body = Vec::new();
    (&mut entry)
        .take(MAX_KML_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|error| KmlError::Safety(error.to_string()))?;
    Ok(body)
}

/// Extract a human-readable inventory summary and structured counts from KML or KMZ bytes.
pub fn inventory(data: &[u8]) -> Result<(String, KmlStats)> {
    let body = kml_bytes(data)?;
    let root = parse_tree(&xml::decode(&body)).map_err(KmlError::Safety)?;
    let all = root.iter();
    let placemarks: Vec<&XmlElement> = all
        .iter()
        .copied()
        .filter(|element| element.local == "Placemark")
        .collect();
    let (mut points, mut lines, mut polygons) = (0_usize, 0_usize, 0_usize);
    for placemark in &placemarks {
        for element in placemark.iter() {
            match element.local.as_str() {
                "Point" => points += 1,
                "LineString" => lines += 1,
                "Polygon" => polygons += 1,
                _ => {}
            }
        }
    }
    let folders: Vec<(String, usize)> = all
        .iter()
        .filter(|element| element.local == "Folder")
        .map(|folder| {
            let name = name_of(folder);
            (
                if name.is_empty() {
                    "(unnamed)".to_owned()
                } else {
                    name
                },
                folder
                    .iter()
                    .into_iter()
                    .filter(|element| element.local == "Placemark")
                    .count(),
            )
        })
        .collect();
    let overlays = all
        .iter()
        .filter(|element| element.local == "GroundOverlay")
        .count();
    let mut out = vec![format!(
        "KML/KMZ document: {} placemarks ({points} points, {lines} lines, {polygons} polygons), {} folders, {overlays} image overlays.",
        placemarks.len(),
        folders.len()
    )];
    for (name, count) in folders.iter().take(20) {
        out.push(format!("Folder {}: {count} placemarks", repr_str(name)));
    }
    for placemark in placemarks.iter().take(30) {
        let name = name_of(placemark);
        out.push(format!(
            "Placemark: {}",
            if name.is_empty() { "(unnamed)" } else { &name }
        ));
    }
    let stats = KmlStats {
        placemarks: placemarks.len(),
        folders: folders.len(),
        ground_overlays: overlays,
        points,
        linestrings: lines,
        polygons,
    };
    Ok((out.join("\n"), stats))
}

/// Parse KML or KMZ bytes directly into an RFC 7946 GeoJSON `FeatureCollection`
/// containing all Placemarks (`Point`, `LineString`, `Polygon` with outer/inner rings,
/// and `MultiGeometry`).
pub fn to_geojson(data: &[u8]) -> Result<serde_json::Value> {
    let body = kml_bytes(data)?;
    let root = parse_tree(&xml::decode(&body)).map_err(KmlError::Safety)?;
    let mut features = Vec::new();
    for element in root.iter() {
        if element.local != "Placemark" {
            continue;
        }
        let Some(geometry) = extract_placemark_geometry(element) else {
            continue;
        };
        let mut props = serde_json::Map::new();
        let name = name_of(element);
        if !name.is_empty() {
            props.insert("name".into(), serde_json::Value::String(name));
        }
        if let Some(desc) = element
            .children
            .iter()
            .find(|c| c.local == "description")
            .and_then(|c| c.text.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            props.insert(
                "description".into(),
                serde_json::Value::String(desc.to_owned()),
            );
        }
        features.push(serde_json::json!({
            "type": "Feature",
            "properties": props,
            "geometry": geometry,
        }));
    }
    Ok(serde_json::json!({
        "type": "FeatureCollection",
        "features": features,
    }))
}

fn parse_kml_coords(text: &str) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        let mut parts = token.split(',');
        let Some(lon) = parts.next().and_then(|s| s.parse::<f64>().ok()) else {
            continue;
        };
        let Some(lat) = parts.next().and_then(|s| s.parse::<f64>().ok()) else {
            continue;
        };
        if lon.is_finite() && lat.is_finite() {
            out.push([lon, lat]);
        }
    }
    out
}

fn first_coordinates(element: &XmlElement) -> Vec<[f64; 2]> {
    for node in element.iter() {
        if node.local == "coordinates"
            && let Some(text) = node.text.as_deref()
        {
            return parse_kml_coords(text);
        }
    }
    Vec::new()
}

fn extract_geometry(element: &XmlElement) -> Option<serde_json::Value> {
    match element.local.as_str() {
        "Point" => {
            let coords = first_coordinates(element);
            let pt = *coords.first()?;
            Some(serde_json::json!({ "type": "Point", "coordinates": pt }))
        }
        "LineString" => {
            let coords = first_coordinates(element);
            if coords.len() < 2 {
                return None;
            }
            Some(serde_json::json!({ "type": "LineString", "coordinates": coords }))
        }
        "Polygon" => {
            let mut rings = Vec::new();
            for child in &element.children {
                if child.local == "outerBoundaryIs" {
                    let mut ring = first_coordinates(child);
                    if ring.len() >= 3 {
                        if ring.first() != ring.last() {
                            ring.push(ring[0]);
                        }
                        rings.push(ring);
                    }
                }
            }
            if rings.is_empty() {
                return None;
            }
            for child in &element.children {
                if child.local == "innerBoundaryIs" {
                    let mut ring = first_coordinates(child);
                    if ring.len() >= 3 {
                        if ring.first() != ring.last() {
                            ring.push(ring[0]);
                        }
                        rings.push(ring);
                    }
                }
            }
            Some(serde_json::json!({ "type": "Polygon", "coordinates": rings }))
        }
        "MultiGeometry" => {
            let geoms: Vec<serde_json::Value> = element
                .children
                .iter()
                .filter_map(extract_geometry)
                .collect();
            if geoms.is_empty() {
                return None;
            }
            Some(serde_json::json!({ "type": "GeometryCollection", "geometries": geoms }))
        }
        _ => None,
    }
}

fn extract_placemark_geometry(placemark: &XmlElement) -> Option<serde_json::Value> {
    placemark.children.iter().find_map(extract_geometry)
}

#[cfg(test)]
mod expat_tests {
    use super::parse_tree;

    /// `ET.fromstring` messages recorded from CPython 3.12's expat.
    #[test]
    fn errors_match_expat() {
        let cases = [
            ("", "no element found: line 1, column 0"),
            ("   ", "no element found: line 1, column 3"),
            ("<a>\n<b>", "no element found: line 2, column 3"),
            ("<a><b></a>", "mismatched tag: line 1, column 8"),
            ("<a>\n  <b></a>", "mismatched tag: line 2, column 7"),
            ("<a>\u{e9}\u{e9}</b>", "mismatched tag: line 1, column 7"),
            (
                "<a></a><b/>",
                "junk after document element: line 1, column 7",
            ),
            (
                "<a>x</a>  y",
                "junk after document element: line 1, column 10",
            ),
            (
                "<a/><!DOCTYPE b>",
                "junk after document element: line 1, column 4",
            ),
            (
                "junk<a/>",
                "not well-formed (invalid token): line 1, column 4",
            ),
            (
                "  junk<a/>",
                "not well-formed (invalid token): line 1, column 6",
            ),
            ("<1a/>", "not well-formed (invalid token): line 1, column 1"),
            (
                "<a>]]></a>",
                "not well-formed (invalid token): line 1, column 5",
            ),
            ("<a>&foo;</a>", "undefined entity: line 1, column 3"),
            (
                "<a>&#0;</a>",
                "reference to invalid character number: line 1, column 3",
            ),
            (
                "<a>&#x1;</a>",
                "reference to invalid character number: line 1, column 3",
            ),
            (
                "<a b=\"1\" b=\"2\"/>",
                "duplicate attribute: line 1, column 9",
            ),
            ("<a:b/>", "unbound prefix: line 1, column 0"),
            ("<a><b", "unclosed token: line 1, column 3"),
            ("<a><!-- x", "unclosed token: line 1, column 3"),
            ("<a><![CDATA[x", "unclosed CDATA section: line 1, column 13"),
            (
                "<!DOCTYPE a [<!ENTITY e SYSTEM \"http://x\">]><a>&e;</a>",
                "undefined entity &e;: line 1, column 47",
            ),
            (
                "<!DOCTYPE a SYSTEM \"x.dtd\"><a>&e;</a>",
                "undefined entity &e;: line 1, column 30",
            ),
            (
                "<!DOCTYPE a [<!ENTITY e \"&e;\">]><a>&e;</a>",
                "recursive entity reference: line 1, column 35",
            ),
            (
                "<!DOCTYPE a [<!ENTITY e \"<b>\">]><a>&e;</b></a>",
                "asynchronous entity: line 1, column 35",
            ),
        ];
        let mut failures = Vec::new();
        for (input, expected) in cases {
            match parse_tree(input) {
                Err(message) if message == expected => {}
                other => failures.push(format!("{input:?}: {other:?} (expected {expected:?})")),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn internal_entities_expand() {
        let root =
            parse_tree("<!DOCTYPE a [<!ENTITY e \"x&f;y\"><!ENTITY f \"F\">]><a>&e;</a>").unwrap();
        assert_eq!(root.text.as_deref(), Some("xFy"));
        let root = parse_tree("<!DOCTYPE a [<!ENTITY e \"<b>in</b>\">]><a>&e;</a>").unwrap();
        assert_eq!(
            (root.text.as_deref(), root.children[0].local.as_str()),
            (None, "b")
        );
        let root = parse_tree("<!DOCTYPE a [<!ENTITY e \"&#60;b/>\">]><a>&e;</a>").unwrap();
        assert_eq!(root.children[0].local, "b");
        let root =
            parse_tree("<!DOCTYPE a [<!ENTITY e \"v\"><!ENTITY e \"w\">]><a>&e;</a>").unwrap();
        assert_eq!(root.text.as_deref(), Some("v"));
    }

    #[test]
    fn to_geojson_extracts_points_and_polygons_with_holes() {
        let kml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <kml xmlns="http://www.opengis.net/kml/2.2">
          <Document>
            <Placemark>
              <name>Site Pin</name>
              <Point><coordinates>-97.7431,30.2672,0</coordinates></Point>
            </Placemark>
            <Placemark>
              <name>Parcel A</name>
              <description>Downtown tract</description>
              <Polygon>
                <outerBoundaryIs><LinearRing><coordinates>
                  -97.75,30.26,0 -97.74,30.26,0 -97.74,30.27,0 -97.75,30.27,0
                </coordinates></LinearRing></outerBoundaryIs>
                <innerBoundaryIs><LinearRing><coordinates>
                  -97.747,30.263,0 -97.743,30.263,0 -97.743,30.267,0 -97.747,30.267,0
                </coordinates></LinearRing></innerBoundaryIs>
              </Polygon>
            </Placemark>
          </Document>
        </kml>"#;
        let fc = super::to_geojson(kml).expect("to_geojson");
        assert_eq!(fc["type"], "FeatureCollection");
        let features = fc["features"].as_array().unwrap();
        assert_eq!(features.len(), 2);
        assert_eq!(features[0]["properties"]["name"], "Site Pin");
        assert_eq!(features[0]["geometry"]["type"], "Point");
        assert_eq!(features[1]["properties"]["name"], "Parcel A");
        assert_eq!(features[1]["properties"]["description"], "Downtown tract");
        assert_eq!(features[1]["geometry"]["type"], "Polygon");
        assert_eq!(
            features[1]["geometry"]["coordinates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}
