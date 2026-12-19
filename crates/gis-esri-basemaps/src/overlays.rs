//! ArcGIS service addresses shared by map validation, ref signing, and the vendor relay.

use url::Host;

pub const URL_RULE: &str = "the https URL of an ArcGIS MapServer (or one of its layers: …/MapServer/7), an ImageServer, or one feature layer (…/FeatureServer/0)";
const MAX_URL: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Map,
    Image,
    Feature,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayTarget {
    canonical: String,
    service_url: String,
    kind: Kind,
    layer: Option<u32>,
}

impl OverlayTarget {
    /// Keep the checked path as written. In particular, inspect dot segments before any
    /// URL parser can normalize them.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 4 * MAX_URL || raw.chars().count() > MAX_URL {
            return None;
        }
        let (scheme, rest) = raw.trim().split_once("://")?;
        if !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        if authority.contains(['@', '%', '\\']) {
            return None;
        }
        let host = match authority.rsplit_once(':') {
            Some((host, port))
                if port.is_empty()
                    || (port.bytes().all(|byte| byte.is_ascii_digit())
                        && port.parse::<u16>() == Ok(443)) =>
            {
                host
            }
            Some(_) => return None,
            None => authority,
        }
        .to_lowercase();
        let domain = host.trim_end_matches('.');
        if !domain.contains('.')
            || [".local", ".internal", ".localhost"]
                .iter()
                .any(|suffix| domain.ends_with(suffix))
            || !matches!(Host::parse(&host), Ok(Host::Domain(_)))
        {
            return None;
        }
        let path = rest[end..].split(['?', '#']).next()?.trim_end_matches('/');
        if path.contains(['%', '\\'])
            || path.chars().any(char::is_control)
            || path.split('/').any(|segment| matches!(segment, "." | ".."))
        {
            return None;
        }
        let (parent, last) = path.rsplit_once('/')?;
        let (service_path, kind_segment, layer) =
            if (1..=5).contains(&last.len()) && last.bytes().all(|byte| byte.is_ascii_digit()) {
                (parent, parent.rsplit_once('/')?.1, Some(last.parse().ok()?))
            } else {
                (path, last, None)
            };
        let kind = match kind_segment.to_ascii_lowercase().as_str() {
            "mapserver" => Kind::Map,
            "imageserver" => Kind::Image,
            "featureserver" if layer.is_some() => Kind::Feature,
            _ => return None,
        };
        let (service_name, _) = service_path.rsplit_once('/')?;
        let prefix = "/rest/services/";
        let name_path = service_name.to_ascii_lowercase();
        if !name_path.match_indices(prefix).any(|(start, _)| {
            let mut names = name_path[start + prefix.len()..].split('/');
            start > 0 && names.clone().count() <= 4 && names.all(|name| !name.is_empty())
        }) {
            return None;
        }
        Some(Self {
            canonical: format!("https://{host}{path}"),
            service_url: format!("https://{host}{service_path}"),
            kind,
            layer,
        })
    }

    pub fn canonical(&self) -> &str {
        &self.canonical
    }

    pub fn service_url(&self) -> &str {
        &self.service_url
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn layer(&self) -> Option<u32> {
        self.layer
    }
}

pub fn canonical(raw: &str) -> Option<String> {
    OverlayTarget::parse(raw).map(|target| target.canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_map_image_and_feature_layer_urls() {
        let map = OverlayTarget::parse(
            "https://services.arcgis.com/org/arcgis/rest/services/Parcels/MapServer/",
        )
        .expect("map server");
        assert_eq!(map.kind(), Kind::Map);
        assert_eq!(map.layer(), None);
        assert_eq!(
            map.canonical(),
            "https://services.arcgis.com/org/arcgis/rest/services/Parcels/MapServer"
        );

        let sub = OverlayTarget::parse(
            "https://gis.county.gov/arcgis/rest/services/Planning/Zoning/MapServer/7?f=json",
        )
        .expect("map sublayer");
        assert_eq!(sub.kind(), Kind::Map);
        assert_eq!(sub.layer(), Some(7));
        assert_eq!(
            sub.service_url(),
            "https://gis.county.gov/arcgis/rest/services/Planning/Zoning/MapServer"
        );

        let img = OverlayTarget::parse(
            "https://imagery.example.com:443/server/rest/services/Aerial2025/ImageServer",
        )
        .expect("image server");
        assert_eq!(img.kind(), Kind::Image);

        let feat = OverlayTarget::parse(
            "https://services1.arcgis.com/abc/arcgis/rest/services/Comps/FeatureServer/0",
        )
        .expect("feature layer");
        assert_eq!(feat.kind(), Kind::Feature);
        assert_eq!(feat.layer(), Some(0));
    }

    #[test]
    fn rejects_ssrf_traversal_and_malformed_overlay_urls() {
        let bad = [
            "http://services.arcgis.com/org/arcgis/rest/services/Parcels/MapServer",
            "https://127.0.0.1/arcgis/rest/services/Parcels/MapServer",
            "https://gis.internal/arcgis/rest/services/Parcels/MapServer",
            "https://gis.local/arcgis/rest/services/Parcels/MapServer",
            "https://user@services.arcgis.com/org/arcgis/rest/services/Parcels/MapServer",
            "https://services.arcgis.com:8443/org/arcgis/rest/services/Parcels/MapServer",
            "https://services.arcgis.com/org/arcgis/rest/services/../admin/MapServer",
            "https://services.arcgis.com/org/arcgis/rest/services/Parcels%2f..%2f/MapServer",
            "https://services.arcgis.com/org/arcgis/rest/services/Comps/FeatureServer", // missing layer index
            "https://services.arcgis.com/org/arcgis/rest/services/Parcels/GPServer/0",
        ];
        for url in bad {
            assert!(
                OverlayTarget::parse(url).is_none(),
                "expected rejection for {url}"
            );
        }
    }
}
