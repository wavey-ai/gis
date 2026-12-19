//! Memory-bounded KML/KMZ XML parser with expat-compatible entity amplification guards
//! and placemark/folder/overlay inventory extraction.

pub mod kml;

pub use kml::{GroundOverlay, KmlStats, XmlElement, ground_overlays, inventory, parse_tree, to_geojson};

use thiserror::Error;

/// Error returned while reading or parsing a KML/KMZ payload.
#[derive(Debug, Error)]
pub enum KmlError {
    #[error("{0}")]
    Safety(String),
}

pub type Result<T> = std::result::Result<T, KmlError>;

pub(crate) mod xml {
    use quick_xml::events::{BytesRef, BytesText};

    /// Text event content with XML 1.0 end-of-line normalization.
    pub fn text(event: &BytesText<'_>) -> String {
        event
            .xml10_content()
            .map(|text| text.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(event.as_ref()).into_owned())
    }

    /// A character reference or one of XML's five predefined entities.
    pub fn reference(event: &BytesRef<'_>) -> Option<String> {
        if let Ok(Some(character)) = event.resolve_char_ref() {
            return Some(character.to_string());
        }
        let name: &[u8] = &event[..];
        let resolved = match name {
            b"lt" => "<",
            b"gt" => ">",
            b"amp" => "&",
            b"apos" => "'",
            b"quot" => "\"",
            _ => return None,
        };
        Some(resolved.to_owned())
    }

    /// Decode raw XML bytes respecting UTF-8 / UTF-16 BOMs.
    pub fn decode(bytes: &[u8]) -> String {
        if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            return String::from_utf8_lossy(rest).into_owned();
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            return String::from_utf16_lossy(&units);
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            return String::from_utf16_lossy(&units);
        }
        String::from_utf8_lossy(bytes).into_owned()
    }
}

pub(crate) fn repr_str(value: &str) -> String {
    format!("{value:?}")
}
