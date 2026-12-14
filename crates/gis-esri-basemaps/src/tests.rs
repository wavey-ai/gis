use super::*;

fn captured_style(style: Readdressed) -> Value {
    let sources = style
        .sources
        .iter()
        .map(|source| {
            json!({
                "kind":source.kind.name(),
                "template":source.template,
                "max_zoom":source.max_zoom,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "style_json":serde_json::from_str::<Value>(&style.style_json).unwrap(),
        "sources":sources,
        "glyphs":style.glyphs,
        "sprites":style.sprites,
        "segment":style.segment,
    })
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn names(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(text).collect()
}

/// Pinned Python source 23c4dd776bbcb37bfc96a71736d4ce0adbbc725a.
#[test]
fn map_policy_matches_v3() {
    let cases = include_str!("../fixtures/v3.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let imagery = &cases[0];
    let glyph_style = readdress(text(&imagery["segment"]), &imagery["input"]).unwrap();
    assert!(cases.len() >= 45);
    for (index, case) in cases.iter().enumerate() {
        let actual = match text(&case["kind"]) {
            "readdress" => {
                let input = case["input"].clone();
                let result = readdress(text(&case["segment"]), &input)
                    .ok()
                    .map(captured_style);
                assert_eq!(input, case["input"]);
                json!(result)
            }
            "glyphs" => {
                let range = text(&case["range"]);
                let names = fonts(text(&case["stack"]), range);
                assert_eq!(json!(names), case["names"], "case {index}");
                json!(names.map(|names| {
                    names
                        .iter()
                        .map(|name| glyph_style.glyph_url(name, range))
                        .collect::<Vec<_>>()
                }))
            }
            "sprite" => json!(sprite(text(&case["name"])).map(|file| json!({
                "stem":file.stem,
                "upstream_suffix":file.upstream_suffix,
                "is_json":file.is_json,
            }))),
            "error" => json!(error_code(
                text(&case["media_type"]),
                text(&case["body"]).as_bytes()
            )),
            "item" => json!(public_item(text(&case["url"]))),
            "theme" => json!(org::theme(&case["input"])),
            "ground" => {
                match (org::ground(&case["input"]), case["expected"].as_f64()) {
                    (Some(actual), Some(expected)) => assert!((actual - expected).abs() < 1e-12),
                    (actual, expected) => assert_eq!(actual, expected, "case {index}"),
                }
                continue;
            }
            "compose" => {
                let stack = org::stack(&case["input"]).unwrap();
                assert_eq!(org::signature(&stack), text(&case["signature"]));
                assert_eq!(
                    json!(stack.iter().map(org::style_item_id).collect::<Vec<_>>()),
                    case["items"]
                );
                let documents = case["documents"].as_array().unwrap();
                let style = org::compose(&stack, documents).unwrap();
                assert_eq!(
                    captured_style(readdress(text(&case["name"]), &style).unwrap()),
                    case["readdressed"],
                    "case {index}",
                );
                let hybrid = case["name"] == "aerial";
                assert_eq!(org::hybrid_layers(&stack), hybrid);
                assert_eq!(org::jpeg_tiles(&documents[0]), hybrid);
                style
            }
            "stack" => json!(org::stack(&case["input"]).is_some().then_some("stack")),
            "catalog" => {
                let org = case["org"].is_array().then(|| names(&case["org"]));
                json!(styles_payload(
                    text(&case["key"]),
                    &case["public"],
                    org.as_deref(),
                    &names(&case["ready"]),
                    case.get("theme")
                ))
            }
            kind => panic!("unexpected captured case {kind}"),
        };
        assert_eq!(actual, case["expected"], "case {index} ({})", case["kind"]);
    }
}

#[test]
fn files_use_only_the_approved_style_and_bounded_coordinates() {
    let segment = tagged_segment("streets", "esri:arcgis/streets");
    assert_eq!(segment, "streets.dbffdd10");
    let style = readdress(
        &segment,
        &json!({"sources":{
            "roads":{"type":"vector","url":"https://vendor.arcgis.com/VectorTileServer"},
        }}),
    )
    .unwrap();
    assert_eq!(split_basemap(&segment), ("streets", Some("dbffdd10")));
    assert!(style.matches_segment(&segment));
    assert!(style.matches_segment("streets"));
    assert!(!style.matches_segment("streets.00000000"));
    assert!(!style.matches_segment("aerial"));
    assert_eq!(
        style.tile(0, 3, 2, 1),
        Some((
            SourceKind::Vector,
            "https://vendor.arcgis.com/VectorTileServer/tile/3/1/2.pbf".into(),
        ))
    );
    for tiles in [
        (16, 1 << 16, 0),
        (16, 0, 1 << 16),
        (17, 0, 0),
        (63, 0, 0),
        (-1, 0, 0),
        (3, 2, -1),
    ] {
        assert!(style.tile(0, tiles.0, tiles.1, tiles.2).is_none());
    }
    assert!(style.tile(1, 3, 1, 2).is_none());
    let body = style.style_for_key("demo-key");
    assert!(body.contains(&format!(
        "/api/map/tiles/esri/demo-key/{segment}/src/0/{{z}}/{{y}}/{{x}}"
    )));
    assert!(!body.contains(PREFIX));
}

#[test]
fn upstream_addresses_refuse_ambiguous_authorities() {
    let valid = "HTTPS://Tiles.ArcGIS.com/svc/tile/{z}/{y}/{x}?token=dummy#fragment";
    assert_eq!(
        esri_url(valid).unwrap(),
        "https://Tiles.ArcGIS.com/svc/tile/{z}/{y}/{x}"
    );
    for bad in [
        "https://tiles.arcgis.com@offsite.example/svc",
        "https://user@tiles.arcgis.com/svc",
        "https://arcgis.com/svc",
        "https://arcgis.com.offsite.example/svc",
        "https:///tiles.arcgis.com/svc",
        "http://tiles.arcgis.com/svc",
        "https://offsite.example\\tiles.arcgis.com/svc",
    ] {
        assert!(esri_url(bad).is_err(), "{bad}");
    }
}
