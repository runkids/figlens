use super::*;
use std::fs::File;

#[test]
fn optimized_png_preserves_rgba_and_never_grows() {
    fn decoded(bytes: &[u8]) -> (u32, u32, Vec<[u8; 4]>) {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::ALPHA);
        let mut reader = decoder.read_info().unwrap();
        let mut data = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut data).unwrap();
        let channels = info.color_type.samples();
        let pixels = data[..info.buffer_size()]
            .chunks_exact(channels)
            .map(|p| match info.color_type {
                png::ColorType::Rgba => [p[0], p[1], p[2], p[3]],
                png::ColorType::Rgb => [p[0], p[1], p[2], 255],
                png::ColorType::GrayscaleAlpha => [p[0], p[0], p[0], p[1]],
                png::ColorType::Grayscale => [p[0], p[0], p[0], 255],
                png::ColorType::Indexed => unreachable!("palette expanded by decoder"),
            })
            .collect();
        (info.width, info.height, pixels)
    }
    for kind in 0..4 {
        let mut p = resvg::tiny_skia::Pixmap::new(64, 64).unwrap();
        let mut seed = 1u32;
        for (i, px) in p.pixels_mut().iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let [r, g, b, a] = match kind {
                0 => [30, 120, 180, 255],
                1 => [i as u8, i as u8, i as u8, 255],
                2 => [80, 140, 210, i as u8],
                _ => seed.to_le_bytes(),
            };
            *px = resvg::tiny_skia::ColorU8::from_rgba(r, g, b, a).premultiply();
        }
        let original = p.encode_png().unwrap();
        let optimized = encode_png(&p).unwrap();
        assert_eq!(decoded(&optimized), decoded(&original));
        assert!(optimized.len() <= original.len());
        if optimized.len() == original.len() {
            assert_eq!(optimized, original);
        }
        if kind == 0 {
            assert!(optimized.len() < original.len());
        }
    }
}

#[test]
fn png_optimization_stops_above_its_pixel_budget() {
    for width in [2048, 2049] {
        let mut p = resvg::tiny_skia::Pixmap::new(width, 2048).unwrap();
        p.fill(resvg::tiny_skia::Color::from_rgba8(30, 120, 180, 255));
        let original = p.encode_png().unwrap();
        let encoded = encode_png(&p).unwrap();
        if width == 2048 {
            assert!(encoded.len() < original.len());
        } else {
            assert_eq!(encoded, original);
        }
    }
}

#[test]
fn exported_definition_ids_are_disjoint_and_repeatable() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let images = |_: &str| None;
    let export = |id: &str| {
        let node = serde_json::json!({
            "id": id, "type": "FRAME", "clipsContent": true,
            "_r": { "size": { "x": 20, "y": 20 }, "m": [1,0,0,1,0,0],
                "fillPaints": [{ "type": "GRADIENT_LINEAR", "stops": [
                    { "position": 0, "color": { "r": 1, "g": 0, "b": 0, "a": 1 } },
                    { "position": 1, "color": { "r": 0, "g": 0, "b": 1, "a": 1 } }
                ] }]
            },
            "children": [{ "id": "1:2", "type": "RECTANGLE", "_r": {
                "size": { "x": 10, "y": 10 }, "m": [1,0,0,1,0,0],
                "fillPaints": [{ "type": "SOLID", "color": { "r": 1, "a": 1 } }]
            }}]
        });
        Svg::new(&tree, &images).document(&node, [0.0, 0.0, 20.0, 20.0], 1.0)
    };
    let mut seen = std::collections::HashSet::new();
    for node_id in [
        "217:23093",
        "217:23094",
        "I217:23093;1:2",
        "217-23093",
        "217_3a23093",
        "盾牌",
    ] {
        let svg = export(node_id);
        assert_eq!(svg, export(node_id));
        assert!(!svg.contains("data-node-id"));
        for group in svg.split("<g ").skip(1) {
            assert!(!group.split('>').next().unwrap().contains("id=\""));
        }
        let ids: Vec<_> = svg
            .split(" id=\"")
            .skip(1)
            .map(|part| part.split('"').next().unwrap())
            .collect();
        assert!(svg.contains("<linearGradient "));
        assert!(svg.contains("<clipPath "));
        for id in &ids {
            assert!(id.starts_with('n'));
            assert!(
                id.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            );
            assert!(seen.insert((*id).to_owned()), "duplicate definition: {id}");
            assert!(svg.contains(&format!("url(#{id})")));
        }
        for reference in svg.split("url(#").skip(1) {
            assert!(ids.contains(&reference.split(')').next().unwrap()));
        }
        let pixels = pixmap(&svg).unwrap();
        assert!(pixels.data().chunks_exact(4).any(|p| p[3] != 0));
    }
}

#[test]
fn diagnostics_preserve_drawn_stroke_warnings_and_other_sources() {
    use kiwi_schema::{Fields, Value};
    let mut bytes = Vec::new();
    for (command, x, y) in [(1u8, 0f32, 0f32), (2, 16., 0.), (2, 16., 4.), (2, 0., 4.)] {
        bytes.push(command);
        bytes.extend(x.to_le_bytes());
        bytes.extend(y.to_le_bytes());
    }
    bytes.push(0);
    let blob = Value::Object("Blob", Fields::from([("bytes", Value::Bytes(bytes))]));
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: vec![&blob].into(),
    };
    for geometry in [false, true] {
        // The third case: per-side weights with a zero strokeWeight, which count as stroked.
        for (weight, sides) in [(0, false), (2, false), (0, true)] {
            let mut node = serde_json::json!({"id":"1:1","type":"RECTANGLE","_r":{
                "fillPaints":[{"type":"GRADIENT_ANGULAR"}],
                "strokeWeight":weight,
                "strokePaints":[
                    {"type":"SOLID"},
                    {"type":"IMAGE","imageScaleMode":"FILL","paintFilter":{"exposure":0.2}},
                    {"type":"GRADIENT_LINEAR"},
                    {"type":"GRADIENT_ANGULAR","visible":false},
                    {"type":"GRADIENT_DIAMOND","opacity":0},
                    {"type":"GRADIENT_ANGULAR"},
                    {"type":"IMAGE","imageScaleMode":"TILE","paintFilter":{"contrast":0.2}}
                ],
                "effects":[{"type":"BACKGROUND_BLUR","radius":4}]
            }});
            if geometry {
                node["_r"]["strokeGeometry"] = serde_json::json!([{"commandsBlob":0}]);
            }
            if sides {
                node["individualStrokeWeights"] =
                    serde_json::json!({"top":0,"right":0,"bottom":2,"left":0});
            }
            let found = diagnostics(&tree, &node);
            let fields: Vec<_> = found.iter().map(|d| d["field"].as_str().unwrap()).collect();
            let mut expected = vec!["fillPaints[0].type"];
            if geometry && (weight > 0 || sides) {
                expected.extend([
                    "strokePaints[5].type",
                    "strokePaints[6].imageScaleMode",
                    "strokePaints[6].paintFilter.contrast",
                ]);
            }
            expected.push("effects[0]");
            assert_eq!(fields, expected);
        }
    }
}

#[test]
fn diagnostics_name_vector_layers_without_stored_outlines() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let mut node = serde_json::json!({"id":"1:1","type":"VECTOR","strokeWeight":1,"_r":{
        "fillPaints":[{"type":"SOLID"}],"strokePaints":[{"type":"SOLID"}],"strokeWeight":1
    }});
    let fields = |node: &Json| -> Vec<String> {
        diagnostics(&tree, node)
            .iter()
            .map(|d| d["field"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(fields(&node), ["fillGeometry", "strokeGeometry"]);
    // Both are drawn around the node's box, not skipped.
    assert!(
        diagnostics(&tree, &node)
            .iter()
            .all(|d| d["state"] == "approximate")
    );
    // A saved file's empty list means nothing to draw, not a missing outline.
    node["_r"]["fillGeometry"] = serde_json::json!([]);
    node["_r"]["strokeGeometry"] = serde_json::json!([]);
    assert!(fields(&node).is_empty());
    node["type"] = serde_json::json!("RECTANGLE");
    node["_r"]["fillGeometry"] = Json::Null;
    node["_r"]["strokeGeometry"] = Json::Null;
    assert!(fields(&node).is_empty(), "a box draws from its size");
}

#[test]
fn diagnostics_report_only_active_paint_fallbacks() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let mut node = serde_json::json!({"id":"1:1", "type":"RECTANGLE", "_r": {
        "fillPaints": [
            {"type":"IMAGE", "imageScaleMode":"TILE", "paintFilter":{"contrast":0.2,"exposure":0.2,"vibrance":0.2,"tint":0}},
            {"type":"GRADIENT_ANGULAR"},
            {"type":"GRADIENT_DIAMOND", "visible":false},
            {"type":"IMAGE", "opacity":0, "paintFilter":{"temperature":0.3}}
        ], "effects":[{"type":"BACKGROUND_BLUR","radius":4}, {"type":"BACKGROUND_BLUR","radius":0}]
    }});
    let found = diagnostics(&tree, &node);
    assert_eq!(found.len(), 4);
    assert_eq!(found[0]["state"], "approximate");
    assert_eq!(found[1]["field"], "fillPaints[0].paintFilter.contrast");
    assert_eq!(found[3]["feature"], "backgroundBlur");
    node["_r"]["fillGeometry"] = serde_json::json!([{"styleID":1}]);
    node["_r"]["vectorStyles"] = serde_json::json!([
        {"styleID":1,"fillPaints":[{"type":"SOLID"}]},
        {"styleID":2,"fillPaints":[{"type":"GRADIENT_DIAMOND"}]}
    ]);
    node["_r"]["effects"] = serde_json::json!([]);
    assert!(
        diagnostics(&tree, &node).is_empty(),
        "overridden and unused fills are not rendered"
    );
    node["type"] = serde_json::json!("TEXT");
    node["_r"]["characterStyleIDs"] = serde_json::json!([1, 1]);
    node["_r"]["glyphs"] = serde_json::json!([{"firstCharacter":0}, {"firstCharacter":1}]);
    node["_r"]["styleOverrideTable"] = node["_r"]["vectorStyles"].clone();
    assert!(diagnostics(&tree, &node).is_empty());
    node["_r"]["styleOverrideTable"][0]["fillPaints"][0]["type"] =
        serde_json::json!("GRADIENT_DIAMOND");
    assert_eq!(
        diagnostics(&tree, &node).len(),
        1,
        "one report per effective paint, not per glyph"
    );
    node["_r"]["truncationStartIndex"] = serde_json::json!(0);
    assert!(
        diagnostics(&tree, &node).is_empty(),
        "truncated glyph styles are unused"
    );
}

#[test]
fn preparation_selects_an_expanded_sublayer_and_only_loads_its_images() {
    use kiwi_schema::Value;
    use std::io::Write;

    let obj = |fields: Vec<(&'static str, Value<'static>)>| {
        Value::Object("Test", fields.into_iter().collect())
    };
    let paint = |hash: &'static str| {
        obj(vec![
            ("type", Value::Enum("PaintType", "IMAGE")),
            ("image", obj(vec![("hash", Value::String(hash.into()))])),
        ])
    };
    let main = obj(vec![("type", Value::Enum("NodeType", "FRAME"))]);
    let instance = obj(vec![
        ("type", Value::Enum("NodeType", "INSTANCE")),
        (
            "symbolData",
            obj(vec![(
                "symbolID",
                obj(vec![
                    ("sessionID", Value::UInt(2)),
                    ("localID", Value::UInt(1)),
                ]),
            )]),
        ),
    ]);
    let child = obj(vec![
        ("type", Value::Enum("NodeType", "RECTANGLE")),
        (
            "size",
            obj(vec![("x", Value::Float(10.0)), ("y", Value::Float(20.0))]),
        ),
        (
            "fillPaints",
            Value::Array(vec![paint("present"), paint("missing"), paint("present")]),
        ),
    ]);
    let sibling = obj(vec![
        ("type", Value::Enum("NodeType", "RECTANGLE")),
        ("fillPaints", Value::Array(vec![paint("unused")])),
    ]);
    let tree = Tree {
        nodes: HashMap::from([
            ("1:1".into(), &instance),
            ("2:1".into(), &main),
            ("2:2".into(), &child),
            ("2:3".into(), &sibling),
        ])
        .into(),
        children: HashMap::from([("2:1".into(), vec!["2:2".into(), "2:3".into()])]),
        blobs: Vec::new().into(),
    };
    let dir = crate::test_support::TestDir::new();
    let path = dir.join("input.fig");
    let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
    for hash in ["present", "unused"] {
        zip.start_file(
            format!("images/{hash}"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(hash.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let snapshot = std::fs::read(&path).unwrap();
    let staged = Prepared::from_snapshot(&tree, &snapshot, "I1:1;2:2").unwrap();
    let prepared = Prepared::new(&tree, &path, "I1:1;2:2").unwrap();
    assert_eq!(prepared.node()["id"], "I1:1;2:2");
    assert!(prepared.node()["_r"].is_object());
    assert_eq!(
        prepared.images,
        HashMap::from([("present".into(), b"present".to_vec())])
    );
    assert_eq!(staged.document, prepared.document);
    assert_eq!(staged.images, prepared.images);
    // A later source replacement must not change a generation's staged image paints.
    std::fs::write(&path, b"replaced source").unwrap();
    let staged_again = Prepared::from_snapshot(&tree, &snapshot, "I1:1;2:2").unwrap();
    assert_eq!(staged_again.images, prepared.images);
    let mut prefixed = b"saved local copy prefix".to_vec();
    prefixed.extend_from_slice(&snapshot);
    assert_eq!(
        Prepared::from_snapshot(&tree, &prefixed, "I1:1;2:2")
            .unwrap()
            .images,
        prepared.images
    );
    // Restore this owned fixture for the file-path error assertion below.
    std::fs::write(&path, &snapshot).unwrap();
    let pixels = pixmap(&prepared.export_svg(&tree, 2.0).unwrap()).unwrap();
    assert_eq!((pixels.width(), pixels.height()), (20, 40));
    assert_eq!(
        Prepared::new(&tree, &path, "I1:1;absent")
            .err()
            .unwrap()
            .to_string(),
        "node I1:1;absent not found in expanded instance 1:1; inspect 1:1 for available sublayer IDs"
    );
}

#[test]
fn pixel_budget_checks_raster_outputs_and_embedded_headers_before_decoding() {
    assert_eq!(
        checked_pixel_size(16384.0, 8192.0, "test").unwrap(),
        (16384, 8192)
    );
    assert_eq!(
        checked_pixel_size(65536.0, 2048.0, "test").unwrap(),
        (65536, 2048)
    );
    let error = checked_pixel_size(16384.0, 8193.0, "test").unwrap_err();
    assert!(
        error.contains("16384x8193") && error.contains("pixel limit"),
        "{error}"
    );
    for (width, height) in [
        (f64::NAN, 1.0),
        (1.0, f64::INFINITY),
        (f64::NEG_INFINITY, 1.0),
        (-1.0, 1.0),
        (u32::MAX as f64 + 1.0, 1.0),
        (1.0, u32::MAX as f64 + 1.0),
        (f64::MAX, f64::MAX),
    ] {
        assert!(
            checked_pixel_size(width, height, "test").is_err(),
            "{width}x{height}"
        );
    }
    // A product beyond u32 does not overflow into acceptance or a panic.
    let error = checked_pixel_size(u32::MAX as f64, u32::MAX as f64, "test").unwrap_err();
    assert!(error.contains("pixel limit"), "{error}");
    let error = checked_bundle_pixel_size(16384.0, 8193.0, "test").unwrap_err();
    assert!(
        error.contains("pixel limit")
            && error.contains("choose a smaller node or narrower scope")
            && !error.contains("scale")
            && !error.contains("maximum size"),
        "{error}"
    );
    for (width, height) in [(f64::NAN, 1.0), (1.0, f64::INFINITY), (-1.0, 1.0)] {
        assert!(
            checked_bundle_pixel_size(width, height, "test").is_err(),
            "{width}x{height}"
        );
    }

    let png_header = |width: u32, height: u32| {
        let mut png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png
    };
    assert!(check_source_image(&png_header(8192, 4096), &HashMap::new()).is_ok());
    let error = check_source_image(&png_header(8192, 4097), &HashMap::new()).unwrap_err();
    assert!(
        error.contains("8192x4097") && error.contains("pixel limit"),
        "{error}"
    );

    // The same bounded header check covers the other raster formats the renderer decodes.
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&10000u16.to_le_bytes());
    gif.extend_from_slice(&4000u16.to_le_bytes());
    gif.extend_from_slice(&[0u8; 4]);
    let error = check_source_image(&gif, &HashMap::new()).unwrap_err();
    assert!(
        error.contains("10000x4000") && error.contains("pixel limit"),
        "{error}"
    );
    let mut webp = vec![0u8; 30];
    webp[0..4].copy_from_slice(b"RIFF");
    webp[8..12].copy_from_slice(b"WEBP");
    webp[12..16].copy_from_slice(b"VP8X");
    webp[24..27].copy_from_slice(&8191u32.to_le_bytes()[..3]);
    webp[27..30].copy_from_slice(&4096u32.to_le_bytes()[..3]);
    let error = check_source_image(&webp, &HashMap::new()).unwrap_err();
    assert!(
        error.contains("8192x4097") && error.contains("pixel limit"),
        "{error}"
    );
    let mut jpeg = vec![0u8; 17];
    jpeg[0] = 0xff;
    jpeg[1] = 0xd8;
    jpeg[2] = 0xff;
    jpeg[3] = 0xe0;
    jpeg[4] = 0;
    jpeg[5] = 4;
    jpeg[8] = 0xff;
    jpeg[9] = 0xc0;
    jpeg[13..15].copy_from_slice(&65535u16.to_be_bytes());
    jpeg[15..17].copy_from_slice(&65535u16.to_be_bytes());
    let error = check_source_image(&jpeg, &HashMap::new()).unwrap_err();
    assert!(
        error.contains("65535x65535") && error.contains("pixel limit"),
        "{error}"
    );

    // Unreadable, zero-sized and unsupported headers are not budget failures.
    assert!(check_source_image(b"\x89PNG\r\n\x1a\n", &HashMap::new()).is_ok());
    assert!(check_source_image(&png_header(0, 4096), &HashMap::new()).is_ok());
    let mut bmp = vec![0u8; 54];
    bmp[0] = b'B';
    bmp[1] = b'M';
    bmp[18..22].copy_from_slice(&100_000i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&100_000i32.to_le_bytes());
    assert!(check_source_image(&bmp, &HashMap::new()).is_ok());

    // Raster output dimensions are checked before Pixmap allocation.
    let huge_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16385" height="8192"></svg>"#;
    let error = pixmap(huge_svg).unwrap_err();
    assert!(error.contains("pixel limit"), "{error}");

    // An embedded image with a readable over-budget header fails before resvg decodes it.
    let huge = png_header(8192, 4097);
    let data = base64(&huge);
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" href="data:image/png;base64,{data}"/></svg>"#
    );
    let error = pixmap(&svg).unwrap_err();
    assert!(
        error.contains("8192x4097") && error.contains("pixel limit"),
        "{error}"
    );

    // An unreadable image header is skipped without failing the raster output.
    let bad = base64(b"\x89PNG\r\n\x1a\n");
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" href="data:image/png;base64,{bad}"/></svg>"#
    );
    let skipped = pixmap(&svg).unwrap();
    assert_eq!((skipped.width(), skipped.height()), (10, 10));

    // A normal image still decodes and draws normally next to skipped images.
    let normal = png(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4" fill="red"/></svg>"#,
    )
    .unwrap();
    let normal = base64(&normal);
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" preserveAspectRatio="none" href="data:image/png;base64,{normal}"/></svg>"#
    );
    let rendered = pixmap(&svg).unwrap();
    let pixel = rendered.pixel(5, 5).unwrap();
    assert!(
        pixel.red() > 250 && pixel.green() < 5 && pixel.blue() < 5,
        "{pixel:?}"
    );

    // A real image, so that halving it to the 10 px it covers would work and hide its size.
    let mut huge = Vec::new();
    let mut encoder = png::Encoder::new(&mut huge, 8192, 4097);
    encoder.set_depth(png::BitDepth::One);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&vec![0; 1024 * 4097]).unwrap();
    writer.finish().unwrap();
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let frame = serde_json::json!({
        "id": "1:1", "type": "FRAME",
        "_r": {
            "size": { "x": 10, "y": 10 }, "m": [1,0,0,1,0,0],
            "fillPaints": [{ "type": "IMAGE", "image": { "hash": "huge" } }]
        }
    });
    let images = |_: &str| Some(huge.clone());
    for raster in [false, true] {
        let mut builder = Svg::new(&tree, &images);
        if raster {
            builder = builder.for_raster();
        }
        let svg = builder.document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
        let error = pixmap(&svg).unwrap_err();
        assert!(
            error.contains("8192x4097") && error.contains("pixel limit"),
            "raster {raster}: {error}"
        );
    }
}

#[test]
fn webp_frame_metadata_is_bounded_before_decoding_and_bad_headers_fall_back() {
    const TINY_WEBP: &[u8] = &[
        0x52, 0x49, 0x46, 0x46, 0x3c, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x20, 0x30, 0x00, 0x00, 0x00, 0xd0, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0x02, 0x00, 0x02, 0x00,
        0x02, 0x00, 0x34, 0x25, 0xa0, 0x02, 0x74, 0xba, 0x01, 0xf8, 0x00, 0x03, 0xb0, 0x00, 0xfe,
        0xf0, 0xc4, 0x0b, 0xff, 0x20, 0xb9, 0x61, 0x75, 0xc8, 0xd7, 0xff, 0x20, 0x3f, 0xe4, 0x07,
        0xfc, 0x80, 0xff, 0xf8, 0xf2, 0x00, 0x00, 0x00,
    ];
    let tiny_vp8 = &TINY_WEBP[20..];
    let chunk = |out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]| {
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() & 1 != 0 {
            out.push(0);
        }
    };
    let webp = |flags: u8, canvas: (u32, u32), chunks: &[(&[u8; 4], Vec<u8>)]| {
        let mut body = b"WEBP".to_vec();
        let mut vp8x = vec![0u8; 10];
        vp8x[0] = flags;
        vp8x[4..7].copy_from_slice(&(canvas.0 - 1).to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&(canvas.1 - 1).to_le_bytes()[..3]);
        chunk(&mut body, b"VP8X", &vp8x);
        for (fourcc, payload) in chunks {
            chunk(&mut body, fourcc, payload);
        }
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    };
    let vp8_header = |width: u16, height: u16| {
        let mut data = vec![0u8; 10];
        data[3..6].copy_from_slice(&[0x9d, 0x01, 0x2a]);
        data[6..8].copy_from_slice(&width.to_le_bytes());
        data[8..10].copy_from_slice(&height.to_le_bytes());
        data
    };
    let vp8l_header = |width: u32, height: u32| {
        let mut data = vec![0x2f];
        data.extend_from_slice(&((width - 1) | ((height - 1) << 14)).to_le_bytes());
        data
    };
    let anmf = |frame: (u32, u32), subchunks: &[(&[u8; 4], Vec<u8>)]| {
        let mut payload = vec![0u8; 16];
        payload[6..9].copy_from_slice(&(frame.0 - 1).to_le_bytes()[..3]);
        payload[9..12].copy_from_slice(&(frame.1 - 1).to_le_bytes()[..3]);
        for (fourcc, data) in subchunks {
            chunk(&mut payload, fourcc, data);
        }
        payload
    };
    // Build the SVG without rendering it: the precheck must stop over-budget embedded frame
    // metadata before resvg allocates anything.
    let check_embedded = |bytes: &[u8]| {
        let data = base64(bytes);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" href="data:image/webp;base64,{data}"/></svg>"#
        );
        let options = resvg::usvg::Options::default();
        let mut resolvers = resvg::usvg::Resolvers::default();
        resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
        let tree = resvg::usvg::Tree::from_str(&svg, &options, &resolvers).unwrap();
        check_drawn_images(tree.root(), &HashMap::new())
    };
    let check_all = |bytes: &[u8], dims: &str| {
        let error = check_source_image(bytes, &HashMap::new()).unwrap_err();
        assert!(
            error.contains(dims) && error.contains("pixel limit"),
            "{error}"
        );
        let error = check_embedded(bytes).unwrap_err();
        assert!(
            error.contains(dims) && error.contains("pixel limit"),
            "{error}"
        );
    };
    let normal = |bytes: &[u8]| {
        assert_eq!(image_header_size(bytes), Some((2, 2)));
        assert!(check_source_image(bytes, &HashMap::new()).is_ok());
        let data = base64(bytes);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" preserveAspectRatio="none" href="data:image/webp;base64,{data}"/></svg>"#
        );
        let rendered = pixmap(&svg).unwrap();
        let pixel = rendered.pixel(5, 5).unwrap();
        assert!(
            pixel.red() > 250 && pixel.green() < 5 && pixel.blue() < 5,
            "{pixel:?}"
        );
    };

    // Simple and extended static WebP images still decode normally.
    assert_eq!(image_header_size(TINY_WEBP), Some((2, 2)));
    assert!(check_source_image(TINY_WEBP, &HashMap::new()).is_ok());
    let normal_simple = {
        let data = base64(TINY_WEBP);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" preserveAspectRatio="none" href="data:image/webp;base64,{data}"/></svg>"#
        );
        pixmap(&svg).unwrap()
    };
    let pixel = normal_simple.pixel(5, 5).unwrap();
    assert!(
        pixel.red() > 250 && pixel.green() < 5 && pixel.blue() < 5,
        "{pixel:?}"
    );
    let normal_static = webp(0, (2, 2), &[(b"VP8 ", tiny_vp8.to_vec())]);
    normal(&normal_static);
    let mut huge_simple = TINY_WEBP.to_vec();
    huge_simple[26..28].copy_from_slice(&8192u16.to_le_bytes());
    huge_simple[28..30].copy_from_slice(&4097u16.to_le_bytes());
    check_all(&huge_simple, "8192x4097");

    // A small VP8X canvas hiding an over-budget static VP8/VP8L frame fails both checks
    // before any image decode or allocation.
    let huge_vp8 = webp(0, (2, 2), &[(b"VP8 ", vp8_header(8192, 4097))]);
    check_all(&huge_vp8, "8192x4097");
    let huge_vp8l = webp(0, (2, 2), &[(b"VP8L", vp8l_header(8192, 4097))]);
    check_all(&huge_vp8l, "8192x4097");

    // Animated WebP uses its canvas, first ANMF frame header and nested first-frame bitstream.
    let anim = vec![0u8; 6];
    let normal_animated = webp(
        0x02,
        (2, 2),
        &[
            (b"ANIM", anim.clone()),
            (b"ANMF", anmf((2, 2), &[(b"VP8 ", tiny_vp8.to_vec())])),
        ],
    );
    normal(&normal_animated);
    let huge_animated = webp(
        0x02,
        (2, 2),
        &[
            (b"ANIM", anim.clone()),
            (b"ANMF", anmf((2, 2), &[(b"VP8 ", vp8_header(8192, 4097))])),
        ],
    );
    check_all(&huge_animated, "8192x4097");
    let huge_animated_alpha = webp(
        0x12,
        (2, 2),
        &[
            (b"ANIM", anim.clone()),
            (
                b"ANMF",
                anmf(
                    (2, 2),
                    &[(b"ALPH", vec![0; 5]), (b"VP8 ", vp8_header(8192, 4097))],
                ),
            ),
        ],
    );
    check_all(&huge_animated_alpha, "8192x4097");
    let normal_animated_alpha = webp(
        0x12,
        (2, 2),
        &[
            (b"ANIM", anim.clone()),
            (
                b"ANMF",
                anmf(
                    (2, 2),
                    &[
                        (b"ALPH", vec![0, 255, 255, 255, 255]),
                        (b"VP8 ", tiny_vp8.to_vec()),
                    ],
                ),
            ),
        ],
    );
    normal(&normal_animated_alpha);
    // image-webp passes the payload after ALPH to Vp8Decoder without checking its fourcc, so
    // a differently named next chunk carrying a VP8 frame must be checked too.
    for tag in [b"VP8L", b"JUNK"] {
        let huge_after_alpha = webp(
            0x12,
            (2, 2),
            &[
                (b"ANIM", anim.clone()),
                (
                    b"ANMF",
                    anmf(
                        (2, 2),
                        &[(b"ALPH", vec![0; 5]), (tag, vp8_header(8192, 4097))],
                    ),
                ),
            ],
        );
        check_all(&huge_after_alpha, "8192x4097");
        let mut truncated = huge_after_alpha;
        truncated.truncate(truncated.len() - 6);
        assert!(check_source_image(&truncated, &HashMap::new()).is_ok());
        assert!(check_embedded(&truncated).is_ok());
    }

    // image-webp's ALPH size guard ignores the odd ALPH padding byte, so the decoder reads one
    // byte past a declared ANMF payload from the actual file stream. A 10-byte VP8 header split
    // across that boundary must still be checked; without the trailing byte the real EOF leaves
    // the header unreadable and falls back to the small canvas.
    let odd_alpha_frame = anmf(
        (2, 2),
        &[(b"ALPH", vec![0; 5]), (b"VP8 ", vp8_header(8192, 4097))],
    );
    assert_eq!(odd_alpha_frame.len(), 48);
    let spill_anmf = {
        let mut body = b"WEBP".to_vec();
        let mut vp8x = vec![0u8; 10];
        vp8x[0] = 0x12;
        vp8x[4..7].copy_from_slice(&1u32.to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&1u32.to_le_bytes()[..3]);
        chunk(&mut body, b"VP8X", &vp8x);
        chunk(&mut body, b"ANIM", &anim);
        body.extend_from_slice(b"ANMF");
        body.extend_from_slice(&((odd_alpha_frame.len() - 1) as u32).to_le_bytes());
        body.extend_from_slice(&odd_alpha_frame);
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    };
    check_all(&spill_anmf, "8192x4097");
    let spill_eof = &spill_anmf[..spill_anmf.len() - 1];
    assert_eq!(image_header_size(spill_eof), Some((2, 2)));
    assert!(check_source_image(spill_eof, &HashMap::new()).is_ok());
    assert!(check_embedded(spill_eof).is_ok());

    // A short ANMF frame followed by an unrelated top-level VP8 chunk must not read that
    // following block as the frame bitstream.
    let short_anmf_then_vp8 = webp(
        0x02,
        (2, 2),
        &[
            (b"ANIM", anim.clone()),
            (b"ANMF", anmf((2, 2), &[])),
            (b"VP8 ", vp8_header(8192, 4097)),
        ],
    );
    assert_eq!(image_header_size(&short_anmf_then_vp8), Some((2, 2)));
    assert!(check_source_image(&short_anmf_then_vp8, &HashMap::new()).is_ok());
    assert!(check_embedded(&short_anmf_then_vp8).is_ok());

    // A frame subchunk whose declared size extends past a short ANMF payload must be checked
    // only within the ANMF boundary; the following unrelated VP8 header cannot complete it.
    let short_vp8_in_anmf = {
        let mut payload = anmf((2, 2), &[]);
        let fake = vp8_header(8192, 4097);
        payload.extend_from_slice(b"VP8 ");
        payload.extend_from_slice(&10u32.to_le_bytes());
        payload.extend_from_slice(&fake[..8]);
        webp(
            0x02,
            (2, 2),
            &[(b"ANIM", anim.clone()), (b"ANMF", payload), (b"VP8 ", fake)],
        )
    };
    assert_eq!(image_header_size(&short_vp8_in_anmf), Some((2, 2)));
    assert!(check_source_image(&short_vp8_in_anmf, &HashMap::new()).is_ok());
    assert!(check_embedded(&short_vp8_in_anmf).is_ok());

    // A normal animated first frame still works when an unrelated top-level chunk follows it.
    let normal_animated_then_vp8 = webp(
        0x02,
        (2, 2),
        &[
            (b"ANIM", anim.clone()),
            (b"ANMF", anmf((2, 2), &[(b"VP8 ", tiny_vp8.to_vec())])),
            (b"VP8 ", vp8_header(8192, 4097)),
        ],
    );
    normal(&normal_animated_then_vp8);

    // A short VP8X declared chunk of 8 bytes is scanned from 20 + 8 = 28 by image-webp, even
    // though the 10-byte canvas header overlaps the next VP8 chunk header. The canvas stays
    // under the budget while the overlapping static VP8 frame is over it.
    let short_vp8x_overlap = {
        let mut bytes = vec![0u8; 28];
        bytes[0..4].copy_from_slice(b"RIFF");
        bytes[8..12].copy_from_slice(b"WEBP");
        bytes[12..16].copy_from_slice(b"VP8X");
        bytes[16..20].copy_from_slice(&8u32.to_le_bytes());
        bytes[24..27].copy_from_slice(&1u32.to_le_bytes()[..3]);
        bytes.extend_from_slice(b"VP8 ");
        bytes.extend_from_slice(&10u32.to_le_bytes());
        bytes.extend_from_slice(&vp8_header(8192, 4097));
        let riff_size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
        bytes
    };
    assert_eq!(image_header_size(&short_vp8x_overlap), Some((8192, 4097)));
    check_all(&short_vp8x_overlap, "8192x4097");
    let truncated_overlap = &short_vp8x_overlap[..short_vp8x_overlap.len() - 10];
    assert!(check_source_image(truncated_overlap, &HashMap::new()).is_ok());
    assert!(check_embedded(truncated_overlap).is_ok());

    // A readable frame header must agree with its canvas even when the VP8X canvas is
    // unreadable or the frame metadata is truncated: fall back without failing.
    assert_eq!(image_header_size(b"RIFF\0\0\0\0WEBP"), None);
    assert!(check_source_image(b"RIFF\0\0\0\0WEBP", &HashMap::new()).is_ok());
    let short_vp8x = &webp(0, (2, 2), &[])[..24];
    assert_eq!(image_header_size(short_vp8x), None);
    assert!(check_source_image(short_vp8x, &HashMap::new()).is_ok());
    let truncated_frame = webp(0, (2, 2), &[(b"VP8 ", vec![0; 8])]);
    assert_eq!(image_header_size(&truncated_frame), Some((2, 2)));
    assert!(check_source_image(&truncated_frame, &HashMap::new()).is_ok());
    let truncated_anmf = webp(
        0x02,
        (2, 2),
        &[(b"ANIM", vec![0; 6]), (b"ANMF", vec![0; 12])],
    );
    assert_eq!(image_header_size(&truncated_anmf), Some((2, 2)));
    assert!(check_source_image(&truncated_anmf, &HashMap::new()).is_ok());
}

#[test]
fn prepared_page_export_draws_backdrop_across_the_child_union() {
    use kiwi_schema::Value;
    let page = Value::Object(
        "Test",
        vec![
            ("backgroundEnabled", Value::Bool(true)),
            (
                "backgroundColor",
                Value::Object(
                    "Color",
                    vec![
                        ("r", Value::Float(1.0)),
                        ("g", Value::Float(0.0)),
                        ("b", Value::Float(0.0)),
                        ("a", Value::Float(1.0)),
                    ]
                    .into_iter()
                    .collect(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    );
    let tree = Tree {
        nodes: HashMap::from([("page".into(), &page)]).into(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let prepared = Prepared {
        document: serde_json::json!({ "document": {
            "id": "page", "type": "CANVAS", "children": [{
                "absoluteRenderBounds": { "x": 5, "y": 7, "width": 10, "height": 20 }
            }]
        }}),
        images: Default::default(),
    };
    let pixels = pixmap(&prepared.export_svg(&tree, 1.0).unwrap()).unwrap();
    assert_eq!((pixels.width(), pixels.height()), (10, 20));
    assert!(pixels.data().chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
}

#[test]
fn background_blur_draws_the_export_behind_the_node_blurred_and_cut_to_its_outline() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let box_ = |id: &str, x: f64, w: f64, effects: Json| {
        serde_json::json!({"id": id, "type": "RECTANGLE", "_r": {
            "m": [1, 0, 0, 1, x, 0], "size": {"x": w, "y": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 0.5}}],
            "effects": effects,
        }})
    };
    let blur = serde_json::json!([{"type": "BACKGROUND_BLUR", "radius": 4}]);
    let mut frame = serde_json::json!({"id": "1:1", "type": "FRAME", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 40, "y": 10}, "fillPaints": [],
        }, "children": [box_("1:2", 0.0, 40.0, Json::Null), box_("1:3", 10.0, 20.0, blur.clone()), box_("1:4", 20.0, 20.0, blur)]});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 40.0, 10.0], 1.0);
    // 1:3's backdrop, blurred with sigma = radius / 2, is cut to 1:3's outline.
    assert!(svg.contains("\"><path d=\"M10 0L30 0"));
    assert!(svg.contains("<feGaussianBlur stdDeviation=\"2\"/>"));
    assert_eq!(svg.matches("<feGaussianBlur").count(), 2);
    assert!(png(&svg).is_ok());
    frame["children"][1]["_r"]["effects"] = Json::Null;
    frame["children"][2]["_r"]["effects"] = Json::Null;
    let plain = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 40.0, 10.0], 1.0);
    assert!(
        !plain.contains("<use"),
        "exports without background blur are unchanged"
    );
}

#[test]
fn backdrops_leave_out_earlier_blurs_and_stop_at_the_blur_cap() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let chip = |i: usize| {
        serde_json::json!({"id": format!("1:{}", i + 2), "type": "RECTANGLE", "_r": {
            "m": [1, 0, 0, 1, i, 0], "size": {"x": 20, "y": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 0.5}}],
            "effects": [{"type": "BACKGROUND_BLUR", "radius": 4}],
        }})
    };
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 60, "y": 10}, "fillPaints": [],
        }, "children": (0..70).map(chip).collect::<Vec<_>>()});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 60.0, 10.0], 1.0);
    // Blurring each earlier blur again doubles the markup per sibling and exhausts the budget
    // well before the cap.
    assert_eq!(svg.matches("<feGaussianBlur").count(), MAX_BLURS);
    // The blurs past the cap are named, in drawing order.
    let (_, dropped) =
        Svg::new(&tree, &images).document_reporting(&frame, [0.0, 0.0, 60.0, 10.0], 1.0);
    let past: Vec<String> = (MAX_BLURS..70).map(|i| format!("1:{}", i + 2)).collect();
    assert_eq!(dropped, past);
}

#[test]
fn dropped_blur_warnings_name_each_node_once_and_count_those_past_the_cap() {
    let ids: Vec<String> = (0..25).chain(0..25).map(|i| format!("1:{i}")).collect();
    let warnings = dropped_blur_warnings(&ids);
    assert_eq!(warnings.len(), MAX_DROPPED_NAMED + 1);
    assert!(warnings[0].starts_with("Render skipped at node 1:0 (effects)"));
    assert!(warnings[MAX_DROPPED_NAMED].starts_with("Render skipped at 5 more nodes (effects)"));
}

#[test]
fn background_blurs_the_renderer_leaves_out_are_reported_as_skipped() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let mut node = serde_json::json!({"id": "1:1", "type": "RECTANGLE", "_r": {"effects": [
        {"type": "BACKGROUND_BLUR", "radius": 4}, {"type": "BACKGROUND_BLUR", "radius": 8},
    ]}});
    let states = |node: &Json| -> Vec<Json> {
        diagnostics(&tree, node)
            .iter()
            .map(|d| d["state"].clone())
            .collect()
    };
    assert_eq!(states(&node), ["approximate", "skipped"]);
    node["isMask"] = Json::Bool(true);
    assert_eq!(states(&node), ["skipped", "skipped"]);
}

#[test]
fn background_blur_replaces_a_translucent_backdrop_instead_of_covering_it() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let rect = |id: &str, g: f64, effects: Json| {
        serde_json::json!({"id": id, "type": "RECTANGLE", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 40, "y": 40},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": g, "b": g, "a": 0.5}}],
            "effects": effects,
        }})
    };
    let blur = serde_json::json!([{"type": "BACKGROUND_BLUR", "radius": 4}]);
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 40, "y": 40}, "fillPaints": [],
        }, "children": [rect("1:2", 0.0, Json::Null), rect("1:3", 1.0, blur)]});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 40.0, 40.0], 1.0);
    // Half-opaque white over the blurred half-opaque red: 0.75, not 0.875 from red twice.
    let alpha = pixmap(&svg).unwrap().pixel(20, 20).unwrap().alpha();
    assert!((190..=192).contains(&alpha), "{alpha}");
}

#[test]
fn a_nested_background_blur_replaces_its_parents_blur_too() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let glass = |id: &str, kind: &str, children: Json| {
        serde_json::json!({"id": id, "type": kind, "_r": {
                "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
                "effects": [{"type": "BACKGROUND_BLUR", "radius": 4}],
            }, "children": children})
    };
    let inner = glass("1:3", "RECTANGLE", Json::Null);
    let outer = glass("1:2", "FRAME", serde_json::json!([inner]));
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 0.5}}],
        }, "children": [outer]});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
    // Painting the inner blur over the outer one would give 0.75 alpha.
    let alpha = pixmap(&svg).unwrap().pixel(5, 5).unwrap().alpha();
    assert!((126..=130).contains(&alpha), "{alpha}");
}

#[test]
fn per_side_strokes_draw_with_a_zero_stroke_weight_from_geometry_or_the_box() {
    use kiwi_schema::{Fields, Value};
    // A 2px outside bottom stroke on a 16x10 box: Figma saves a 4px band centered on the edge.
    let mut bytes = Vec::new();
    for (command, x, y) in [(1u8, 0f32, 8f32), (2, 16., 8.), (2, 16., 12.), (2, 0., 12.)] {
        bytes.push(command);
        bytes.extend(x.to_le_bytes());
        bytes.extend(y.to_le_bytes());
    }
    bytes.push(0);
    let blob = Value::Object("Blob", Fields::from([("bytes", Value::Bytes(bytes))]));
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: vec![&blob].into(),
    };
    let images = |_: &str| None;
    let node = |align: &str, height: f64, bottom: f64| {
        serde_json::json!({"id": "1:1", "type": "FRAME",
            "individualStrokeWeights": {"top": 0, "right": 0, "bottom": bottom, "left": 0},
            "_r": {
                "m": [1, 0, 0, 1, 0, 0], "size": {"x": 16, "y": height},
                "strokeWeight": 0, "strokeAlign": align,
                "strokePaints": [{"type": "SOLID", "color": {"r": 0, "g": 0, "b": 1, "a": 1}}],
        }})
    };
    // Alpha down the middle column, one value per row.
    let column = |n: &Json, rows: i32| {
        let svg = Svg::new(&tree, &images).document(n, [0.0, 0.0, 16.0, rows as f64], 1.0);
        let pixels = pixmap(&svg).unwrap();
        (0..rows)
            .map(|y| pixels.pixel(8, y as u32).unwrap().alpha())
            .collect::<Vec<_>>()
    };
    for geometry in [false, true] {
        let mut n = node("OUTSIDE", 10.0, 2.0);
        if geometry {
            n["_r"]["strokeGeometry"] = serde_json::json!([{"commandsBlob": 0}]);
        }
        assert_eq!(base_bounds(&tree, &n), Some([0.0, 0.0, 16.0, 12.0]));
        let alpha = column(&n, 14);
        assert_eq!([alpha[1], alpha[9], alpha[11], alpha[13]], [0, 0, 255, 0]);
    }
    // Without geometry each alignment places the band; a weight past the box fills it.
    assert_eq!(column(&node("INSIDE", 4.0, 2.0), 4), [0, 0, 255, 255]);
    assert_eq!(column(&node("CENTER", 4.0, 2.0), 6), [0, 0, 0, 255, 255, 0]);
    assert_eq!(column(&node("INSIDE", 2.0, 3.0), 4), [255, 255, 0, 0]);
}

#[test]
fn an_open_path_draws_its_aligned_stroke_centered() {
    use kiwi_schema::Value as K;
    use std::collections::HashMap;
    let object =
        |fields: Vec<(&'static str, K<'static>)>| K::Object("Test", fields.into_iter().collect());
    // An outline through `points`, closed or not.
    let blob = |points: &[(f32, f32)], closed: bool| {
        let mut bytes = Vec::new();
        for (i, (x, y)) in points.iter().enumerate() {
            bytes.push(if i == 0 { 1 } else { 2 });
            bytes.extend(x.to_le_bytes());
            bytes.extend(y.to_le_bytes());
        }
        if closed {
            bytes.push(0);
        }
        object(vec![("bytes", K::Bytes(bytes))])
    };
    let geometry = |i: u32| K::Array(vec![object(vec![("commandsBlob", K::UInt(i))])]);
    let color = object(vec![
        ("r", K::Float(0.0)),
        ("g", K::Float(0.0)),
        ("b", K::Float(1.0)),
        ("a", K::Float(1.0)),
    ]);
    let paint = object(vec![
        ("type", K::Enum("PaintType", "SOLID")),
        ("color", color),
    ]);
    let vector = |align: &'static str, (x, y): (f32, f32), fill: u32, stroke: u32| {
        object(vec![
            ("type", K::Enum("NodeType", "VECTOR")),
            ("size", object(vec![("x", K::Float(x)), ("y", K::Float(y))])),
            ("strokeWeight", K::Float(4.0)),
            ("strokeAlign", K::Enum("StrokeAlign", align)),
            ("strokePaints", K::Array(vec![paint.clone()])),
            ("fillGeometry", geometry(fill)),
            ("strokeGeometry", geometry(stroke)),
        ])
    };
    let square = [(0., 0.), (16., 0.), (16., 16.), (0., 16.)];
    let blobs = [
        blob(&[(0., 0.), (16., 0.)], false),
        blob(&[(0., -2.), (16., -2.), (16., 2.), (0., 2.)], true),
        blob(&[(0., 0.), (16., 16.)], false),
        blob(
            &[(1.5, -1.5), (17.5, 14.5), (14.5, 17.5), (-1.5, 1.5)],
            true,
        ),
        blob(&square, true),
        blob(&[(0., -4.), (16., -4.), (16., 4.), (0., 4.)], true),
        blob(&[(0., 0.), (16., 0.), (16., 16.)], false),
        blob(
            &[
                (0., -2.),
                (18., -2.),
                (18., 16.),
                (14., 16.),
                (14., 2.),
                (0., 2.),
            ],
            true,
        ),
    ];
    let (line, diagonal, closed, bent) = (
        vector("INSIDE", (16., 0.), 0, 1),
        vector("INSIDE", (16., 16.), 2, 3),
        vector("INSIDE", (16., 16.), 4, 5),
        vector("OUTSIDE", (16., 16.), 6, 7),
    );
    let tree = Tree {
        nodes: HashMap::from([
            ("1:1".into(), &line),
            ("1:2".into(), &diagonal),
            ("1:3".into(), &closed),
            ("1:4".into(), &bent),
        ])
        .into(),
        children: HashMap::new(),
        blobs: blobs.iter().collect::<Vec<_>>().into(),
    };
    let images = |_: &str| None;
    let alpha = |id: &str, area: Rect, x: u32, y: u32| {
        let doc = crate::rest::render_nodes(&tree, id);
        let n = &doc["document"];
        let stored = if id == "1:4" { "OUTSIDE" } else { "INSIDE" };
        assert_eq!(n["strokeAlign"], stored, "REST keeps the stored value");
        assert_eq!(render_bounds(n), Some(area));
        let rest = &crate::rest::nodes(&tree, id)["document"]["absoluteRenderBounds"];
        assert_eq!(*rest, n["absoluteRenderBounds"]);
        let svg = Svg::new(&tree, &images).document(n, area, 1.0);
        pixmap(&svg).unwrap().pixel(x, y).unwrap().alpha()
    };
    let flat = [0.0, -2.0, 16.0, 2.0];
    assert!((0..4).all(|y| alpha("1:1", flat, 8, y) == 255));
    let slanted = [-1.5, -1.5, 17.5, 17.5];
    assert_eq!(alpha("1:2", slanted, 9, 9), 255);
    assert_eq!(alpha("1:2", slanted, 16, 2), 0);
    // The half of the stroke on the inner side of the bend is drawn too.
    assert_eq!(alpha("1:4", [0.0, -2.0, 18.0, 16.0], 8, 3), 255);
    // A closed path still keeps only the part of the stroke inside it.
    assert_eq!(alpha("1:3", [0.0, 0.0, 16.0, 4.0], 8, 1), 255);
}

#[test]
fn background_blur_continues_past_the_clipping_frame_edge() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let glass = serde_json::json!({"id": "1:2", "type": "RECTANGLE", "_r": {
        "m": [1, 0, 0, 1, 0, 0], "size": {"x": 40, "y": 10},
        "effects": [{"type": "BACKGROUND_BLUR", "radius": 8}],
    }});
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "clipsContent": true, "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 40, "y": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 1}}],
        }, "children": [glass]});
    let images = |_: &str| None;
    // A wider export area, as an effect margin gives: the frame's edge still bounds content.
    let svg = Svg::new(&tree, &images).document(&frame, [-10.0, -10.0, 50.0, 20.0], 1.0);
    let pixels = pixmap(&svg).unwrap();
    // Blurring past the edge into nothing would leave the frame's corner translucent.
    let alpha = pixels.pixel(11, 11).unwrap().alpha();
    assert!(alpha >= 250, "{alpha}");
}

#[test]
fn background_blur_tiles_the_backdrop_as_far_as_it_reads() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let glass = serde_json::json!({"id": "1:2", "type": "RECTANGLE", "_r": {
        "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
        "effects": [{"type": "BACKGROUND_BLUR", "radius": 16}],
    }});
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "clipsContent": true, "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 1}}],
        }, "children": [glass]});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 30.0, 30.0], 1.0);
    // Sigma 8 reads past one mirror image of a 10-unit frame.
    let alpha = pixmap(&svg).unwrap().pixel(5, 5).unwrap().alpha();
    assert!(alpha >= 250, "{alpha}");
}

#[test]
fn cuts_for_background_blurs_stop_at_their_cap() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let rect = |i: usize, effects: Json| {
        serde_json::json!({"id": format!("1:{}", i + 2), "type": "RECTANGLE", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 1}}],
            "effects": effects,
        }})
    };
    let mut kids: Vec<Json> = (0..MAX_CUTS + 100).map(|i| rect(i, Json::Null)).collect();
    kids.push(rect(
        MAX_CUTS + 100,
        serde_json::json!([{"type": "BACKGROUND_BLUR", "radius": 4}]),
    ));
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}, "fillPaints": [],
        }, "children": kids});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
    // Each cut redraws the outlines it cuts, so a crafted file must not multiply them.
    assert_eq!(svg.matches("<mask id=").count(), MAX_CUTS);
}

#[test]
fn invisible_background_blurs_neither_draw_nor_use_up_the_budget() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let rect = |i: usize, opacity: f64| {
        serde_json::json!({"id": format!("1:{}", i + 2), "type": "RECTANGLE", "opacity": opacity, "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 1}}],
            "effects": [{"type": "BACKGROUND_BLUR", "radius": 4}],
        }})
    };
    let mut kids: Vec<Json> = (0..70).map(|i| rect(i, 0.0)).collect();
    kids.push(rect(70, 1.0));
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}, "fillPaints": [],
        }, "children": kids});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
    assert_eq!(svg.matches("<feGaussianBlur").count(), 1);
    // A blurred shape without fills still paints its outline.
    let glass = serde_json::json!({"id": "1:2", "type": "RECTANGLE", "_r": {
        "m": [1, 0, 0, 1, 8, 0], "size": {"x": 10, "y": 10},
        "effects": [{"type": "BACKGROUND_BLUR", "radius": 4}],
    }});
    assert_eq!(base_bounds(&tree, &glass), Some([8.0, 0.0, 18.0, 10.0]));
}

#[test]
fn mask_content_draws_no_background_blur() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let fill = serde_json::json!([{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 1}}]);
    let rect = |id: &str, effects: Json| {
        serde_json::json!({"id": id, "type": "RECTANGLE", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}, "fillPaints": fill,
            "effects": effects,
        }})
    };
    let blur = serde_json::json!([{"type": "BACKGROUND_BLUR", "radius": 4}]);
    let mask = serde_json::json!({"id": "1:2", "type": "FRAME", "isMask": true, "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}, "fillPaints": [],
        }, "children": [rect("1:3", blur.clone())]});
    let frame = serde_json::json!({"id": "1:1", "type": "FRAME", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}, "fillPaints": fill,
        }, "children": [mask, rect("1:4", blur)]});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
    // Only 1:4's: masks are referenced by url(), so a blur inside one escapes blur-free
    // backdrops.
    assert_eq!(svg.matches("<feGaussianBlur").count(), 1);
}

#[test]
fn unknown_effect_types_are_reported_instead_of_drawn_as_blurs() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let node = serde_json::json!({"id": "1:1", "type": "RECTANGLE", "_r": {
        "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
        "fillPaints": [{"type": "SOLID", "color": {"r": 0, "g": 0, "b": 0, "a": 1}}],
        "effects": [{"type": "GLASS", "radius": 24}],
    }});
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&node, [0.0, 0.0, 10.0, 10.0], 1.0);
    // Drawn as a layer blur, a glass input bar vanished.
    assert!(!svg.contains("<filter"));
    let found = diagnostics(&tree, &node);
    assert_eq!(
        (&found[0]["feature"], &found[0]["field"], &found[0]["state"]),
        (
            &serde_json::json!("effect"),
            &serde_json::json!("effects[0].type"),
            &serde_json::json!("skipped")
        )
    );
}

#[test]
fn unknown_paint_types_are_reported_instead_of_silently_dropped() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    // A shader fill under a drawn solid, and a noise stroke drawn around the box (no stroke
    // outlines): only the shader and the noise are gaps.
    let node = serde_json::json!({"id": "1:1", "type": "RECTANGLE", "_r": {
        "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
        "fillPaints": [
            {"type": "SOLID", "color": {"r": 0, "g": 0, "b": 0, "a": 1}},
            {"type": "CUSTOM"},
        ],
        "strokePaints": [{"type": "NOISE"}],
        "strokeWeight": 2,
    }});
    let fields: Vec<_> = diagnostics(&tree, &node)
        .into_iter()
        .map(|d| (d["feature"].clone(), d["field"].clone(), d["state"].clone()))
        .collect();
    assert_eq!(
        fields,
        [
            ("fillPaints[1].type", "skipped"),
            ("strokePaints[0].type", "skipped")
        ]
        .map(|(f, s)| (
            serde_json::json!("paint"),
            serde_json::json!(f),
            serde_json::json!(s)
        ))
    );
}

#[test]
fn filter_covers_the_unclipped_content_plus_three_sigma() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let images = |_: &str| None;
    let mut svg = Svg::new(&tree, &images);
    // An ancestor clipped the render bounds to the right half; the blur still needs the left.
    let n = serde_json::json!({
        "absoluteRenderBounds": { "x": 50, "y": 0, "width": 50, "height": 50 },
        "_r": {
            "fb": { "x": 0, "y": 0, "width": 100, "height": 50 },
            "effects": [{ "type": "LAYER_BLUR", "radius": 20, "visible": true }],
        },
    });
    svg.effects(&n);
    assert!(
        svg.defs
            .contains("x=\"-30\" y=\"-30\" width=\"160\" height=\"110\""),
        "{}",
        svg.defs
    );
}

#[test]
fn a_hard_shadow_whose_offset_falls_between_pixels_is_drawn() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let images = |_: &str| None;
    // At half scale the shadow starts 2.5 px from the line, on either side of it.
    for (dy, area, rows) in [
        (5.0, [0.0, 0.0, 60.0, 6.0], 1..3),
        (-5.0, [0.0, -5.0, 60.0, 1.0], 0..2),
    ] {
        let line = serde_json::json!({ "id": "line", "type": "RECTANGLE", "_r": {
            "size": { "x": 60, "y": 1 }, "m": [1,0,0,1,0,0],
            "fb": { "x": 0, "y": 0, "width": 60, "height": 1 },
            "fillPaints": [{ "type": "SOLID", "color": { "r": 1, "g": 0, "b": 0, "a": 1 } }],
            "effects": [{ "type": "DROP_SHADOW", "visible": true, "radius": 0,
                "offset": { "x": 0, "y": dy }, "color": { "r": 0, "g": 0, "b": 0, "a": 1 } }] }});
        let svg = Svg::new(&tree, &images)
            .for_raster()
            .document(&line, area, 0.5);
        let pixels = pixmap(&svg).unwrap();
        let alpha = rows.map(|y| pixels.pixel(15, y).unwrap().alpha()).max();
        assert!(alpha > Some(100), "offset {dy}: {alpha:?}");
    }
}

#[test]
fn an_image_href_never_reads_a_file() {
    let file = std::env::temp_dir().join(format!("figlens-href-{}.png", std::process::id()));
    let mut image = resvg::tiny_skia::Pixmap::new(10, 10).unwrap();
    image.fill(resvg::tiny_skia::Color::BLACK);
    std::fs::write(&file, image.encode_png().unwrap()).unwrap();
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" href="{}"/></svg>"#,
        file.display()
    );
    let drawn = pixmap(&svg);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(drawn.unwrap().pixel(5, 5).unwrap().alpha(), 0);
}

#[test]
fn pure_blur_skips_shadow_intermediates_without_changing_pixels() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let images = |_: &str| None;
    for kind in ["LAYER_BLUR", "FOREGROUND_BLUR"] {
        for radius in [0.0, 1.0, 19.5] {
            let mut svg = Svg::new(&tree, &images).for_raster();
            let mut n = serde_json::json!({ "_r": {
                "fb": { "x": 10.25, "y": 10.75, "width": 30, "height": 20 },
                "effects": [{ "type": kind, "radius": radius, "visible": true }]
            }});
            let id = svg.effects(&n).unwrap();
            assert!(!svg.defs.contains("feColorMatrix"));
            assert!(!svg.defs.contains("feMerge"));
            assert!(svg.defs.contains("in=\"SourceGraphic\""));
            let mut vector = Svg::new(&tree, &images);
            vector.effects(&n);
            assert!(vector.defs.contains("result=\"hard\""));
            assert!(vector.defs.contains("<feMerge result=\"all\">"));
            assert!(vector.defs.contains("<feGaussianBlur in=\"all\""));
            for scale in [1, 2] {
                let document = |defs: &str| {
                    format!(
                        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 60 50\"><defs>{defs}</defs><g filter=\"url(#{id})\"><rect x=\"10.25\" y=\"10.75\" width=\"30\" height=\"20\" fill=\"#a54cfe\" opacity=\"0.53\"/></g></svg>",
                        60 * scale,
                        50 * scale
                    )
                };
                let pixels = pixmap(&document(&svg.defs)).unwrap();
                assert!(pixels.data().iter().any(|b| *b != 0));
                assert_eq!(
                    pixels.data(),
                    pixmap(&document(&vector.defs)).unwrap().data()
                );
            }
            for shadow in ["DROP_SHADOW", "INNER_SHADOW"] {
                n["_r"]["effects"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!({ "type": shadow, "radius": 4, "visible": true }));
                let mut mixed = Svg::new(&tree, &images).for_raster();
                mixed.effects(&n);
                assert!(mixed.defs.contains("result=\"hard\""));
                assert!(mixed.defs.contains("<feMerge result=\"all\">"));
                assert!(mixed.defs.contains("<feGaussianBlur in=\"all\""));
                n["_r"]["effects"].as_array_mut().unwrap().pop();
            }
        }
    }
}

#[test]
fn clipped_sprite_exports_keep_the_last_image_slice() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let mut sprite = resvg::tiny_skia::Pixmap::new(300, 100).unwrap();
    let colors = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
    for (i, pixel) in sprite.data_mut().chunks_exact_mut(4).enumerate() {
        pixel.copy_from_slice(&colors[(i % 300) / 100]);
    }
    for format in [
        crate::export::Format::Png,
        crate::export::Format::Jpg,
        crate::export::Format::Webp,
    ] {
        let bytes = crate::export::encode(&sprite, format, 95, None)
            .unwrap()
            .bytes;
        let images = |_: &str| Some(bytes.clone());
        for raster in [false, true] {
            for scale in [1.0, 3.0] {
                for (index, offset) in [4.48, 70.56, 136.64].into_iter().enumerate() {
                    let frame = serde_json::json!({
                        "id": "frame", "type": "FRAME", "clipsContent": true,
                        "_r": { "size": { "x": 56, "y": 56 }, "m": [1,0,0,1,0,0] },
                        "children": [{ "id": "image", "type": "RECTANGLE", "_r": {
                            "size": { "x": 196, "y": 64.96 }, "m": [1,0,0,1,-offset,-4.48],
                            "fillPaints": [{ "type": "IMAGE", "imageScaleMode": "FILL",
                                "image": { "hash": "sprite" } }]
                        }}]
                    });
                    let mut svg = Svg::new(&tree, &images);
                    if raster {
                        svg = svg.for_raster();
                    }
                    let pixels =
                        pixmap(&svg.document(&frame, [0.0, 0.0, 56.0, 56.0], scale)).unwrap();
                    let pixel = pixels
                        .pixel((50.0 * scale) as u32, (28.0 * scale) as u32)
                        .unwrap();
                    let expected = colors[index];
                    assert!(
                        pixel.alpha() > 250
                            && pixel.red().abs_diff(expected[0]) < 5
                            && pixel.green().abs_diff(expected[1]) < 5
                            && pixel.blue().abs_diff(expected[2]) < 5,
                        "sprite slice {index}, scale {scale}, raster {raster}, format {format:?}: {pixel:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_reused_image_is_embedded_once_per_mip_level() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    // 64x64: left half red, right half blue.
    let mut image = resvg::tiny_skia::Pixmap::new(64, 64).unwrap();
    for (i, pixel) in image.data_mut().chunks_exact_mut(4).enumerate() {
        pixel.copy_from_slice(if i % 64 < 32 {
            &[255, 0, 0, 255]
        } else {
            &[0, 0, 255, 255]
        });
    }
    let bytes = crate::export::encode(&image, crate::export::Format::Png, 95, None)
        .unwrap()
        .bytes;
    let images = |_: &str| Some(bytes.clone());
    let child = |id: &str, x: f64, w: f64, h: f64, mode: &str| {
        serde_json::json!({ "id": id, "type": "RECTANGLE", "_r": {
            "size": { "x": w, "y": h }, "m": [1,0,0,1,x,0],
            "fillPaints": [{ "type": "IMAGE", "imageScaleMode": mode, "image": { "hash": "a" } }]
        }})
    };
    // Two full-size fills and a FIT into a wide box; then two small fills, a deeper mip level.
    let frame = serde_json::json!({
        "id": "frame", "type": "FRAME", "_r": { "size": { "x": 300, "y": 64 }, "m": [1,0,0,1,0,0] },
        "children": [child("a", 0.0, 64.0, 64.0, "FILL"), child("b", 64.0, 64.0, 64.0, "FILL"),
            child("c", 128.0, 128.0, 64.0, "FIT"), child("d", 256.0, 8.0, 8.0, "FILL"),
            child("e", 264.0, 8.0, 8.0, "FILL")]
    });
    let area = [0.0, 0.0, 300.0, 64.0];
    let svg = Svg::new(&tree, &images).document(&frame, area, 1.0);
    assert_eq!(svg.matches("base64,").count(), 1);
    let raster = Svg::new(&tree, &images)
        .for_raster()
        .document(&frame, area, 1.0);
    assert_eq!(raster.matches("base64,").count(), 2);
    // FIT keeps the image square and centred: empty, red, blue, empty across the wide box.
    let pixels = pixmap(&svg).unwrap();
    let alpha = |x: u32| pixels.pixel(x, 32).unwrap().alpha();
    let red = |x: u32| pixels.pixel(x, 32).unwrap().red() > 250;
    assert_eq!((alpha(140), alpha(244)), (0, 0));
    assert!(red(176) && !red(208) && alpha(208) == 255);
}

#[test]
fn stretch_fills_leave_the_area_past_the_image_empty() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    // 10x20: top half red, bottom half blue.
    let mut image = resvg::tiny_skia::Pixmap::new(10, 20).unwrap();
    for (i, pixel) in image.data_mut().chunks_exact_mut(4).enumerate() {
        pixel.copy_from_slice(if i / 10 < 10 {
            &[255, 0, 0, 255]
        } else {
            &[0, 0, 255, 255]
        });
    }
    let bytes = crate::export::encode(&image, crate::export::Format::Png, 95, None)
        .unwrap()
        .bytes;
    let images = |_: &str| Some(bytes.clone());
    let stretch = |m00: f64, m02: f64, m11: f64, m12: f64| {
        serde_json::json!({ "type": "IMAGE", "imageScaleMode": "STRETCH",
                "image": { "hash": "stretch" },
                "transform": { "m00": m00, "m01": 0, "m02": m02, "m10": 0, "m11": m11, "m12": m12 } })
    };
    let (empty, red, blue) = (None, Some([255, 0, 0]), Some([0, 0, 255]));
    // (paint, child y offset in the 20 px wide clipping frame, frame height, [(x, y, expected)])
    let cases = [
        // v -0.25..1.25 over the 30 px node: empty 0..5, red 5..15, blue 15..25, empty 25..30.
        (
            stretch(1.0, 0.0, 1.5, -0.25),
            0.0,
            30.0,
            [
                (10.0, 2.0, empty),
                (10.0, 10.0, red),
                (10.0, 20.0, blue),
                (10.0, 28.0, empty),
            ],
        ),
        (
            stretch(1.0, 0.0, 1.5, -0.25),
            -10.0,
            20.0,
            [
                (10.0, 2.0, red),
                (10.0, 8.0, blue),
                (10.0, 12.0, blue),
                (10.0, 18.0, empty),
            ],
        ),
        // u -0.25..1.25 over the 20 px node: empty columns 0..3.3 and 16.7..20.
        (
            stretch(1.5, -0.25, 1.0, 0.0),
            0.0,
            30.0,
            [
                (1.0, 10.0, empty),
                (10.0, 10.0, red),
                (10.0, 20.0, blue),
                (19.0, 20.0, empty),
            ],
        ),
        // Shifted far right of the image: the node samples none of it.
        (
            stretch(1.0, 4.0, 1.0, 0.0),
            0.0,
            30.0,
            [
                (1.0, 2.0, empty),
                (10.0, 10.0, empty),
                (10.0, 20.0, empty),
                (19.0, 28.0, empty),
            ],
        ),
    ];
    // A skew whose sampled range is ~1000x1000 image units would need a ~400M px tile.
    let mut skewed = stretch(1.0, 0.0, 1000.0, 0.0);
    skewed["transform"]["m01"] = 1000.into();
    let node = serde_json::json!({ "id": "image", "type": "RECTANGLE", "_r": {
            "size": { "x": 20, "y": 30 }, "m": [1,0,0,1,0,0], "fillPaints": [skewed] }});
    let svg = Svg::new(&tree, &images).document(&node, [0.0, 0.0, 20.0, 30.0], 1.0);
    assert!(svg.contains("width=\"1\" height=\"1\""), "{svg}");
    for (paint, offset, height, probes) in cases {
        let frame = serde_json::json!({
            "id": "frame", "type": "FRAME", "clipsContent": true,
            "_r": { "size": { "x": 20, "y": height }, "m": [1,0,0,1,0,0] },
            "children": [{ "id": "image", "type": "RECTANGLE", "_r": {
                "size": { "x": 20, "y": 30 }, "m": [1,0,0,1,0,offset],
                "fillPaints": [paint.clone()] }}]
        });
        for raster in [false, true] {
            for scale in [1.0, 3.0] {
                let mut svg = Svg::new(&tree, &images);
                if raster {
                    svg = svg.for_raster();
                }
                let pixels =
                    pixmap(&svg.document(&frame, [0.0, 0.0, 20.0, height], scale)).unwrap();
                for (x, y, expected) in probes {
                    let pixel = pixels
                        .pixel((x * scale) as u32, (y * scale) as u32)
                        .unwrap();
                    let ok = match expected {
                        None => pixel.alpha() < 5,
                        Some([r, g, b]) => {
                            pixel.alpha() > 250
                                && pixel.red().abs_diff(r) < 5
                                && pixel.green().abs_diff(g) < 5
                                && pixel.blue().abs_diff(b) < 5
                        }
                    };
                    assert!(
                        ok,
                        "paint {paint}, offset {offset}, ({x}, {y}), scale {scale}, raster {raster}: {pixel:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_raised_saturation_makes_an_image_more_vivid() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let mut image = resvg::tiny_skia::Pixmap::new(10, 10).unwrap();
    for pixel in image.data_mut().chunks_exact_mut(4) {
        pixel.copy_from_slice(&[180, 140, 120, 255]);
    }
    let bytes = crate::export::encode(&image, crate::export::Format::Png, 95, None)
        .unwrap()
        .bytes;
    let images = |_: &str| Some(bytes.clone());
    let node = serde_json::json!({ "id": "image", "type": "RECTANGLE", "_r": {
            "size": { "x": 10, "y": 10 }, "m": [1,0,0,1,0,0],
            "fillPaints": [{ "type": "IMAGE", "imageScaleMode": "FILL",
                "image": { "hash": "h" }, "paintFilter": { "vibrance": 0.5 } }] }});
    let svg = Svg::new(&tree, &images).document(&node, [0.0, 0.0, 10.0, 10.0], 1.0);
    let pixel = pixmap(&svg).unwrap().pixel(5, 5).unwrap();
    // The source moved away from its linear luminance by 1.5.
    for (got, want) in [
        (pixel.red(), 193),
        (pixel.green(), 136),
        (pixel.blue(), 102),
    ] {
        assert!(got.abs_diff(want) <= 2, "{pixel:?}");
    }
}

#[test]
fn tile_fills_repeat_the_image_at_its_natural_size_from_the_node_origin() {
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    // 20x10: left half red, right half blue.
    let mut tile = resvg::tiny_skia::Pixmap::new(20, 10).unwrap();
    for (i, pixel) in tile.data_mut().chunks_exact_mut(4).enumerate() {
        pixel.copy_from_slice(if i % 20 < 10 {
            &[255, 0, 0, 255]
        } else {
            &[0, 0, 255, 255]
        });
    }
    let bytes = crate::export::encode(&tile, crate::export::Format::Png, 95, None)
        .unwrap()
        .bytes;
    let images = |_: &str| Some(bytes.clone());
    let (red, blue) = (true, false);
    // (paint fields, child x offset in the clipping frame, [(frame x, red?)])
    let cases = [
        (
            serde_json::json!({}),
            0.0,
            [(5.0, red), (15.0, blue), (25.0, red), (35.0, blue)],
        ),
        (
            serde_json::json!({"scale": 0.5}),
            0.0,
            [(2.0, red), (7.0, blue), (12.0, red), (17.0, blue)],
        ),
        (
            serde_json::json!({"originalImageWidth": 40, "originalImageHeight": 20}),
            0.0,
            [(15.0, red), (25.0, blue), (45.0, red), (5.0, red)],
        ),
        (
            serde_json::json!({}),
            -15.0,
            [(2.0, blue), (7.0, red), (12.0, red), (17.0, blue)],
        ),
        // A tile larger than the node keeps its period.
        (
            serde_json::json!({"scale": 10}),
            0.0,
            [(5.0, red), (25.0, red), (45.0, red), (49.0, red)],
        ),
        // No usable tile size falls back to FILL: 80 wide, so red then blue at the middle.
        (
            serde_json::json!({"scale": 0}),
            0.0,
            [(5.0, red), (35.0, red), (45.0, blue), (49.0, blue)],
        ),
    ];
    for (fields, offset, probes) in cases {
        let mut paint = serde_json::json!({ "type": "IMAGE", "imageScaleMode": "TILE",
                "image": { "hash": "tile" } });
        paint
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let frame = serde_json::json!({
            "id": "frame", "type": "FRAME", "clipsContent": true,
            "_r": { "size": { "x": 50, "y": 10 }, "m": [1,0,0,1,0,0] },
            "children": [{ "id": "image", "type": "RECTANGLE", "_r": {
                "size": { "x": 80, "y": 10 }, "m": [1,0,0,1,offset,0],
                "fillPaints": [paint.clone()] }}]
        });
        for raster in [false, true] {
            for scale in [1.0, 3.0] {
                let mut svg = Svg::new(&tree, &images);
                if raster {
                    svg = svg.for_raster();
                }
                let pixels = pixmap(&svg.document(&frame, [0.0, 0.0, 50.0, 10.0], scale)).unwrap();
                for (x, is_red) in probes {
                    let pixel = pixels
                        .pixel((x * scale) as u32, (5.0 * scale) as u32)
                        .unwrap();
                    assert!(
                        pixel.alpha() > 250
                            && (pixel.red() > 250) == is_red
                            && (pixel.blue() > 250) != is_red,
                        "{paint} offset {offset} x {x}, scale {scale}, raster {raster}: {pixel:?}"
                    );
                }
            }
        }
    }
    // Past MAX_TILE_PX² the pattern is cut to the node instead of holding the whole tile.
    let node = serde_json::json!({ "id": "image", "type": "RECTANGLE", "_r": {
            "size": { "x": 80, "y": 10 }, "m": [1,0,0,1,0,0],
            "fillPaints": [{ "type": "IMAGE", "imageScaleMode": "TILE", "scale": 1000,
                "image": { "hash": "tile" } }] }});
    let svg = Svg::new(&tree, &images).document(&node, [0.0, 0.0, 80.0, 10.0], 1.0);
    assert!(
        svg.contains("width=\"80\" height=\"10\" patternTransform"),
        "{svg}"
    );
}

#[test]
fn halving_averages_each_2x2_block() {
    let mut p = resvg::tiny_skia::Pixmap::new(2, 2).unwrap();
    for (i, px) in p.data_mut().chunks_mut(4).enumerate() {
        px.copy_from_slice(&[if i == 0 { 200 } else { 0 }, 0, 0, 255]);
    }
    assert_eq!(halve(&p).data(), &[50, 0, 0, 255]);
}

#[test]
fn sections_export_with_a_margin_and_pages_as_their_children() {
    let bounds = |x: f64| serde_json::json!({ "x": x, "y": 0, "width": 10, "height": 10 });
    let section = serde_json::json!({ "type": "SECTION", "absoluteRenderBounds": bounds(0.0) });
    let page = serde_json::json!({ "type": "CANVAS", "children": [
            { "absoluteRenderBounds": bounds(0.0) }, { "absoluteRenderBounds": bounds(30.0) } ] });
    assert_eq!(
        (export_area(&section), export_area(&page)),
        (
            Some([-40.0, -40.0, 50.0, 50.0]),
            Some([0.0, 0.0, 40.0, 10.0])
        )
    );
}

#[test]
fn decodes_move_cubic_and_close_commands() {
    let mut blob = vec![1u8];
    for v in [1.0f32, 2.0] {
        blob.extend(v.to_le_bytes());
    }
    blob.push(4);
    for v in [3.0f32, 4.0, 5.0, 6.0, 7.0, 8.0] {
        blob.extend(v.to_le_bytes());
    }
    blob.push(0);
    let v = |x, y| Vec2 { x, y };
    assert_eq!(
        commands(&blob),
        [
            Seg::M(v(1.0, 2.0)),
            Seg::C(v(3.0, 4.0), v(5.0, 6.0), v(7.0, 8.0)),
            Seg::Z
        ]
    );
}

#[test]
fn base64_pads_like_the_standard_alphabet() {
    assert_eq!(
        (base64(b"Man"), base64(b"Ma"), base64(b"M")),
        ("TWFu".into(), "TWE=".into(), "TQ==".into())
    );
}

#[test]
fn a_blended_layer_in_a_mask_or_a_clip_blends_with_what_is_behind() {
    use serde_json::json;
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let node = |kind: &str, color: Option<[f64; 3]>, extra: Json| {
        let fills = color
            .map(|[r, g, b]| json!([{"type": "SOLID", "color": {"r": r, "g": g, "b": b, "a": 1}}]));
        let mut n = json!({"id": "1:1", "type": kind, "blendMode": "PASS_THROUGH", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}, "fillPaints": fills,
        }});
        for (k, v) in extra.as_object().unwrap() {
            n[k] = v.clone();
        }
        n
    };
    let (red, green, blue) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    let mask = |kind: &str| {
        node(
            "RECTANGLE",
            Some([1.0; 3]),
            json!({"isMask": true, "maskType": kind}),
        )
    };
    let multiply = || node("RECTANGLE", Some(green), json!({"blendMode": "MULTIPLY"}));
    let group = |extra: Json, children: Vec<Json>| {
        let mut g = node("GROUP", None, extra);
        g["children"] = Json::Array(children);
        g
    };
    let draw = |children: Vec<Json>| {
        let mut all = vec![node("RECTANGLE", Some(red), json!({}))];
        all.extend(children);
        let frame = group(json!({"type": "FRAME"}), all);
        let images = |_: &str| None;
        let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
        let p = pixmap(&svg).unwrap().pixel(5, 5).unwrap();
        (svg, [p.red(), p.green(), p.blue(), p.alpha()])
    };
    let clip = || json!({"type": "FRAME", "clipsContent": true});
    let solid = || node("RECTANGLE", Some(blue), json!({}));
    let black = [0, 0, 0, 255];
    // Green multiplied with the red behind is black; blended with an empty group it stays green.
    for children in [
        vec![mask("ALPHA"), multiply()],
        vec![mask("LUMINANCE"), multiply()],
        vec![mask("ALPHA"), group(json!({}), vec![multiply()])],
        vec![group(clip(), vec![multiply()])],
        vec![group(
            clip(),
            vec![mask("ALPHA"), group(clip(), vec![multiply()])],
        )],
        // Two under one mask, each over what the one before it left.
        vec![mask("ALPHA"), multiply(), multiply()],
    ] {
        assert_eq!(draw(children).1, black);
    }
    // Under a half-transparent mask Figma draws half of the blended color.
    let mut half = mask("ALPHA");
    half["_r"]["fillPaints"][0]["opacity"] = json!(0.5);
    let [r, g, b, a] = draw(vec![half.clone(), multiply()]).1;
    assert!((127..=128).contains(&r) && [g, b, a] == [0, 0, 255]);
    // A background blur in the export shares each child's markup and cuts what it covers.
    let blur = json!({"id": "1:9", "type": "RECTANGLE", "_r": {
        "m": [1, 0, 0, 1, 0, 0], "size": {"x": 2, "y": 2}, "fb": {"x": 0, "y": 0, "width": 2, "height": 2},
        "effects": [{"type": "BACKGROUND_BLUR", "visible": true, "radius": 1}],
    }});
    assert_eq!(draw(vec![mask("ALPHA"), multiply(), blur.clone()]).1, black);
    assert_eq!(draw(vec![multiply(), blur.clone()]).1, black);
    assert_eq!(
        draw(vec![group(clip(), vec![multiply()]), blur.clone()]).1,
        black
    );
    let nested = group(clip(), vec![group(json!({}), vec![solid(), multiply()])]);
    assert_eq!(draw(vec![mask("ALPHA"), nested, blur.clone()]).1, black);
    // The drawing order holds: blue is over the blended layer, then under it.
    assert_eq!(
        draw(vec![mask("ALPHA"), multiply(), solid()]).1,
        [0, 0, 255, 255]
    );
    assert_eq!(draw(vec![mask("ALPHA"), solid(), multiply()]).1, black);
    // A container that isolates its layers keeps them to itself.
    let isolated = |children| group(json!({"blendMode": "NORMAL"}), children);
    for children in [
        vec![mask("ALPHA"), isolated(vec![multiply()])],
        vec![isolated(vec![mask("ALPHA"), multiply()])],
        vec![isolated(vec![group(clip(), vec![multiply()])])],
        vec![isolated(vec![multiply()])],
    ] {
        assert_eq!(draw(children).1, [0, 255, 0, 255]);
    }
    // Under a half-transparent mask a covered layer shows through only between pieces, and a
    // layer that cannot blend makes none: a mode the renderer lacks, or opacity 0.
    let yellow = || node("RECTANGLE", Some([1.0, 1.0, 0.0]), json!({}));
    for extra in [
        json!({"blendMode": "LINEAR_DODGE"}),
        json!({"blendMode": "LINEAR_BURN"}),
        json!({"blendMode": "MULTIPLY", "opacity": 0.0}),
    ] {
        let between = node("RECTANGLE", Some(green), extra);
        let [r, g, b, a] = draw(vec![half.clone(), solid(), between, yellow()]).1;
        assert!(r >= 254 && (127..=128).contains(&g) && [b, a] == [0, 255]);
    }
    // A mode drawn as Normal still keeps the layers in its container to itself.
    let dodge = json!({"blendMode": "LINEAR_DODGE"});
    let masked = vec![mask("ALPHA"), multiply()];
    for children in [masked, vec![multiply()]] {
        assert_eq!(
            draw(vec![group(dodge.clone(), children)]).1,
            [0, 255, 0, 255]
        );
    }
    // Only the first mask in such a frame has nothing to blend with: a later one is over blue,
    // whether or not another mask follows.
    let mut later = group(
        clip(),
        vec![mask("ALPHA"), solid(), half.clone(), multiply()],
    );
    later["blendMode"] = json!("NORMAL");
    let mut followed = later.clone();
    let children = followed["children"].as_array_mut().unwrap();
    children.push(mask("ALPHA"));
    for frame in [later, followed] {
        let [r, g, b, a] = draw(vec![frame]).1;
        assert!([r, g, a] == [0, 0, 255] && (127..=128).contains(&b));
    }
    // A clip or mask in a frame that isolates and has drawn nothing yet stays one group; with
    // a fill, the layer in it blends with that.
    for isolating in [json!({"blendMode": "NORMAL"}), json!({"opacity": 0.99})] {
        let mut frame = group(clip(), vec![solid(), multiply(), yellow()]);
        for (k, v) in isolating.as_object().unwrap() {
            frame[k] = v.clone();
        }
        let svg = draw(vec![frame.clone()]).0;
        assert_eq!(svg.matches("<g clip-path=").count(), 1);
        assert!(!svg.contains("isolation"));
        let mut inside = frame.clone();
        inside["clipsContent"] = json!(false);
        inside["children"] = json!([mask("ALPHA"), solid(), multiply(), yellow()]);
        assert_eq!(draw(vec![inside]).0.matches("<g mask=").count(), 1);
        frame["_r"]["fillPaints"] =
            json!([{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 1}}]);
        frame["children"] = json!([multiply()]);
        let [r, g, b, a] = draw(vec![frame]).1;
        assert!(r <= 3 && [g, b, a] == [0, 0, 255]);
    }
    // A frame's strokes stay above its blended layers when a mask further out takes it apart.
    let mut stroked = group(json!({"type": "FRAME"}), vec![multiply()]);
    stroked["_r"]["strokePaints"] =
        json!([{"type": "SOLID", "color": {"r": 0, "g": 0, "b": 1, "a": 1}}]);
    stroked["_r"]["strokeWeight"] = json!(20);
    assert_eq!(draw(vec![mask("ALPHA"), stroked]).1, [0, 0, 255, 255]);
    // What a blur has cut stays cut in the pieces a clip further out wraps.
    let mut glass = blur.clone();
    glass["_r"]["size"] = json!({"x": 10, "y": 10});
    glass["_r"]["fb"] = json!({"x": 0, "y": 0, "width": 10, "height": 10});
    let mut faint = multiply();
    faint["_r"]["fillPaints"][0]["opacity"] = json!(0.5);
    let images = |_: &str| None;
    let alpha = |outer: Json| {
        let frame = group(
            outer,
            vec![group(json!({}), vec![faint.clone(), glass.clone()])],
        );
        let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
        pixmap(&svg).unwrap().pixel(5, 5).unwrap().alpha()
    };
    for outer in [json!({}), clip()] {
        assert!((127..=128).contains(&alpha(outer)));
    }
    // Without a blended layer a mask stays one group.
    let (svg, _) = draw(vec![
        mask("ALPHA"),
        solid(),
        group(json!({}), vec![solid()]),
    ]);
    assert_eq!(svg.matches("<g mask=").count(), 1);
}

#[test]
fn many_blended_layers_in_nested_clips_still_render_beside_background_blurs() {
    use serde_json::json;
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Vec::new().into(),
    };
    let layer = |blend: &str, effects: Json| {
        json!({"id": "1:2", "type": "RECTANGLE", "blendMode": blend, "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}, "effects": effects,
            "fb": {"x": 0, "y": 0, "width": 10, "height": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": 0, "g": 1, "b": 0, "a": 0.5}}],
        }})
    };
    let frame = |children: Vec<Json>| {
        json!({"id": "1:1", "type": "FRAME", "blendMode": "PASS_THROUGH", "clipsContent": true,
            "_r": {"m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}}, "children": children})
    };
    let mut children = vec![layer("MULTIPLY", Json::Null); 320];
    for _ in 0..10 {
        children = vec![frame(children)];
    }
    let blur = json!([{"type": "BACKGROUND_BLUR", "radius": 4}]);
    children.extend(vec![layer("PASS_THROUGH", blur); 8]);
    let images = |_: &str| None;
    let svg = Svg::new(&tree, &images).document(&frame(children), [0.0, 0.0, 10.0, 10.0], 1.0);
    assert!(pixmap(&svg).is_ok());
}

#[test]
fn past_the_piece_limit_a_blended_layer_still_blends_inside_its_mask_or_clip() {
    use serde_json::json;
    let tree = Tree {
        nodes: Default::default(),
        children: Default::default(),
        blobs: Default::default(),
    };
    let node = |color: [f64; 3], extra: Json| {
        let mut n = json!({"id": "1:2", "type": "RECTANGLE", "blendMode": "PASS_THROUGH", "_r": {
            "m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10},
            "fb": {"x": 0, "y": 0, "width": 10, "height": 10},
            "fillPaints": [{"type": "SOLID", "color": {"r": color[0], "g": color[1], "b": color[2], "a": 1}}],
        }});
        for (k, v) in extra.as_object().unwrap() {
            n[k] = v.clone();
        }
        n
    };
    let group = |children: Vec<Json>, clips: bool| {
        json!({"id": "1:3", "type": "FRAME", "blendMode": "PASS_THROUGH", "clipsContent": clips,
            "_r": {"m": [1, 0, 0, 1, 0, 0], "size": {"x": 10, "y": 10}}, "children": children})
    };
    let multiply = |color| node(color, json!({"blendMode": "MULTIPLY"}));
    let many = |n| group(vec![multiply([0.0, 1.0, 0.0]); n], false);
    let mut blur = node([0.0; 3], json!({}));
    blur["_r"]["fillPaints"] = json!([]);
    blur["_r"]["effects"] = json!([{"type": "BACKGROUND_BLUR", "radius": 4}]);
    let draw = |children: Vec<Json>| {
        let mut frame = node([1.0, 0.0, 0.0], json!({"type": "FRAME"}));
        frame["children"] = json!(children);
        let images = |_: &str| None;
        let svg = Svg::new(&tree, &images).document(&frame, [0.0, 0.0, 10.0, 10.0], 1.0);
        let p = pixmap(&svg).unwrap().pixel(5, 5).unwrap();
        [p.red(), p.green(), p.blue()]
    };
    // Green over white over blue, all inside one mask or clip: black.
    let inside = |n| {
        vec![
            node([0.0, 0.0, 1.0], json!({})),
            multiply([1.0; 3]),
            many(n),
        ]
    };
    let mask = || node([1.0; 3], json!({"isMask": true}));
    for n in [MAX_PIECES, MAX_PIECES + 1] {
        let masked = [vec![blur.clone(), mask()], inside(n)].concat();
        assert_eq!(draw(masked), [0; 3], "mask, {n}");
        let clipped = vec![blur.clone(), group(inside(n), true)];
        assert_eq!(draw(clipped), [0; 3], "clip, {n}");
    }
    // At the limit a masked layer blends with what is behind the mask, past it as before the split.
    for (n, color) in [(MAX_PIECES, [0; 3]), (MAX_PIECES + 1, [0, 255, 0])] {
        assert_eq!(draw(vec![blur.clone(), mask(), many(n)]), color, "{n}");
    }
    // A Normal group past it still isolates its layers, and one inside a clip leaves the clip's
    // own layers apart.
    let mut normal = group(vec![many(MAX_PIECES + 1)], false);
    normal["blendMode"] = json!("NORMAL");
    assert_eq!(draw(vec![blur.clone(), normal.clone()]), [0, 255, 0]);
    normal["opacity"] = json!(0.0);
    let clipped = group(vec![normal, multiply([0.0, 1.0, 0.0])], true);
    assert_eq!(draw(vec![blur.clone(), clipped]), [0; 3]);
    // The limit is the export's, so an earlier group can use it up.
    let after = vec![blur.clone(), many(MAX_PIECES), group(inside(2), true)];
    assert_eq!(draw(after), [0; 3]);
}

#[test]
fn images_only_a_vector_region_or_a_text_range_paints_are_loaded() {
    let image = |hash: &str| serde_json::json!([{"type": "IMAGE", "image": {"hash": hash}}]);
    let document = serde_json::json!({"type": "FRAME", "children": [{
        "type": "VECTOR", "fills": [{"type": "IMAGE", "imageRef": "own"}],
        "_r": {
            "fillPaints": image("own"),
            "fillGeometry": [{"styleID": 1}, {"styleID": 3}],
            "vectorStyles": [
                {"styleID": 1, "fillPaints": image("region")},
                {"styleID": 1, "fillPaints": image("repeated")},
                {"styleID": 2, "fillPaints": image("unused")},
            ],
        },
    }, {
        "type": "TEXT", "styleOverrideTable": {"1": {"fills": []}},
        "_r": {
            "glyphs": [{"firstCharacter": 0}],
            "characterStyleIDs": [1],
            "styleOverrideTable": [
                {"styleID": 1, "fillPaints": image("range")},
                {"styleID": 1, "fillPaints": []},
                {"styleID": 2, "fillPaints": image("unused")},
            ],
        },
    }]});
    let mut refs = Vec::new();
    collect_refs(&document, &mut refs);
    refs.sort();
    assert_eq!(refs, ["own", "range", "region"]);
}

#[test]
fn a_nested_section_is_exported_over_the_style_paints_of_its_parents() {
    use kiwi_schema::Value as K;
    let object =
        |fields: Vec<(&'static str, K<'static>)>| K::Object("Test", fields.into_iter().collect());
    let id = |s, l| object(vec![("sessionID", K::UInt(s)), ("localID", K::UInt(l))]);
    let guid = |s, l| object(vec![("guid", id(s, l))]);
    let paints = |color: [f32; 3], bound: bool| {
        let [r, g, b] = color.map(K::Float);
        let color = object(vec![("r", r), ("g", g), ("b", b), ("a", K::Float(1.0))]);
        let mut paint = vec![("type", K::Enum("PaintType", "SOLID")), ("color", color)];
        if bound {
            let alias = object(vec![("alias", guid(8, 2))]);
            paint.push(("colorVar", object(vec![("value", alias)])));
        }
        K::Array(vec![object(paint)])
    };
    // The variable is red in mode 7:1 and green in 7:2, which only the outer section sets.
    let mode = |l, position: &'static str| {
        object(vec![
            ("id", id(7, l)),
            ("sortPosition", K::String(position.into())),
        ])
    };
    let set = object(vec![
        ("type", K::Enum("NodeType", "VARIABLE_SET")),
        (
            "variableSetModes",
            K::Array(vec![mode(1, "a"), mode(2, "b")]),
        ),
    ]);
    let value = |l, r, g| {
        let color = [("r", r), ("g", g), ("b", 0.0), ("a", 1.0)].map(|(k, v)| (k, K::Float(v)));
        let data = object(vec![
            ("dataType", K::Enum("VariableDataType", "COLOR")),
            ("value", object(vec![("colorValue", object(color.into()))])),
        ]);
        object(vec![("modeID", id(7, l)), ("variableData", data)])
    };
    let entries = K::Array(vec![value(1, 1.0, 0.0), value(2, 0.0, 1.0)]);
    let variable = object(vec![
        ("type", K::Enum("NodeType", "VARIABLE")),
        ("variableSetID", guid(8, 1)),
        ("variableDataValues", object(vec![("entries", entries)])),
    ]);
    let style = object(vec![
        ("styleType", K::Enum("StyleType", "FILL")),
        ("fillPaints", paints([1.0, 0.0, 0.0], true)),
    ]);
    let modes = object(vec![
        ("variableSetID", guid(8, 1)),
        ("variableModeID", id(7, 2)),
    ]);
    let section = |parent, more: Vec<(&'static str, K<'static>)>| {
        let mut fields = vec![
            ("type", K::Enum("NodeType", "SECTION")),
            ("parentIndex", parent),
        ];
        fields.extend(more);
        object(fields)
    };
    let outer = section(
        guid(0, 1),
        vec![
            ("fillPaints", paints([0.0, 0.0, 0.0], false)),
            ("styleIdForFill", guid(9, 1)),
            (
                "variableModeBySetMap",
                object(vec![("entries", K::Array(vec![modes]))]),
            ),
        ],
    );
    let inner = section(guid(1, 1), vec![]);
    let page = object(vec![("type", K::Enum("NodeType", "CANVAS"))]);
    let tree = Tree {
        nodes: HashMap::from([
            ("0:1".into(), &page),
            ("1:1".into(), &outer),
            ("1:2".into(), &inner),
            ("8:1".into(), &set),
            ("8:2".into(), &variable),
            ("9:1".into(), &style),
        ])
        .into(),
        children: HashMap::from([
            ("0:0".into(), vec!["0:1".into()]),
            (
                "0:1".into(),
                ["8:1", "8:2", "9:1", "1:1"].map(Into::into).into(),
            ),
            ("1:1".into(), vec!["1:2".into()]),
        ]),
        blobs: Vec::new().into(),
    };
    let mut document = crate::rest::render_nodes(&tree, "1:2");
    document["document"]["absoluteRenderBounds"] =
        serde_json::json!({ "x": 0, "y": 0, "width": 4, "height": 4 });
    let prepared = Prepared {
        document,
        images: Default::default(),
    };
    let pixels = pixmap(&prepared.export_svg(&tree, 1.0).unwrap()).unwrap();
    assert!(pixels.data().chunks_exact(4).all(|p| p == [0, 255, 0, 255]));
}
