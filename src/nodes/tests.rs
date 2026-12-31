use super::*;
use crate::{Document, Tree, guid_key, rest};
use kiwi_schema::{
    Def, DefKind, Field, Fields, TYPE_BOOL, TYPE_BYTE, TYPE_FLOAT, TYPE_STRING, TYPE_UINT,
};
use std::path::Path;

type V = Value<'static>;

fn obj<const N: usize>(name: &'static str, fields: [(&'static str, V); N]) -> V {
    Value::Object(name, Fields::from(fields))
}

fn text(value: &str) -> V {
    Value::String(value.into())
}

fn guid(session: u32, local: u32) -> V {
    let id = [session, local].map(Value::UInt);
    let [session, local] = id;
    obj("GUID", [("sessionID", session), ("localID", local)])
}

fn node<const N: usize>(
    id: (u32, u32),
    parent: Option<(u32, u32)>,
    kind: &'static str,
    extra: [(&'static str, V); N],
) -> V {
    let mut fields = Fields::from([
        ("guid", guid(id.0, id.1)),
        ("type", Value::Enum("NodeType", kind)),
        ("name", text(&format!("{kind} {}", id.1))),
    ]);
    if let Some((s, l)) = parent {
        // Later ids come first, so the order needs the position and not the record.
        let position = text(&format!("{:010}", u32::MAX - id.1));
        let parent = [("guid", guid(s, l)), ("position", position)];
        fields.insert("parentIndex", obj("ParentIndex", parent));
    }
    fields.extend(extra);
    Value::Object("NodeChange", fields)
}

fn solid<const N: usize>(red: f32, extra: [(&'static str, V); N]) -> V {
    let [r, g, b, a] = [red, 0.0, 0.0, 1.0].map(Value::Float);
    let mut fields = Fields::from([
        ("type", Value::Enum("PaintType", "SOLID")),
        (
            "color",
            obj("Color", [("r", r), ("g", g), ("b", b), ("a", a)]),
        ),
    ]);
    fields.extend(extra);
    Value::Array(vec![Value::Object("Paint", fields)])
}

/// The definitions that `value` uses, each one a kiwi message with the fields it was seen with.
fn define(value: &V, defs: &mut Vec<Def>) -> (i32, bool) {
    let mut named = |name: &str, kind| match defs.iter().position(|def| def.name == name) {
        Some(at) => at,
        None => {
            defs.push(Def::new(name.into(), kind, Vec::new()));
            defs.len() - 1
        }
    };
    let add = |def: &mut Def, name: &str, type_id, is_array| {
        if def.fields.iter().all(|field| field.name != name) {
            let old = std::mem::replace(def, Def::new(String::new(), DefKind::Enum, vec![]));
            let mut fields = old.fields;
            fields.push(Field {
                name: name.into(),
                type_id,
                is_array,
                value: fields.len() as u32 + 1,
            });
            *def = Def::new(old.name, old.kind, fields);
        }
    };
    match value {
        Value::Bool(_) => (TYPE_BOOL, false),
        Value::UInt(_) => (TYPE_UINT, false),
        Value::Float(_) => (TYPE_FLOAT, false),
        Value::String(_) => (TYPE_STRING, false),
        Value::Bytes(_) => (TYPE_BYTE, true),
        Value::Enum(name, variant) => {
            let at = named(name, DefKind::Enum);
            add(&mut defs[at], variant, 0, false);
            (at as i32, false)
        }
        Value::Object(name, fields) => {
            let at = named(name, DefKind::Message);
            for (field, value) in fields {
                let (type_id, is_array) = define(value, defs);
                add(&mut defs[at], field, type_id, is_array);
            }
            (at as i32, false)
        }
        Value::Array(items) => {
            let types: Vec<_> = items.iter().map(|item| define(item, defs).0).collect();
            (types[0], true)
        }
        other => unreachable!("not used here: {other:?}"),
    }
}

fn document(message: &V) -> Document {
    let mut defs = Vec::new();
    define(message, &mut defs);
    let schema = Schema::new(defs);
    Document {
        version: 0,
        message: message.encode(&schema),
        schema,
    }
}

/// The JSON that `nodes` prints for `id`, plain and compact, or its errors.
fn json(tree: &Tree, id: &str) -> [String; 2] {
    [
        rest::resolve_nodes(tree, id),
        rest::resolve_compact_nodes(tree, id, false, None),
    ]
    .map(|reply| match reply {
        Ok(json) => json.to_string(),
        Err(error) => error.to_string(),
    })
}

/// Every id of `document`, and each of `more`, reads the same in a lazy tree of its own: what one
/// id decodes cannot hide what another one failed to read.
fn assert_same(document: &Document, more: &[&str]) {
    let message = document.message().unwrap();
    let eager = Tree::new(&message);
    for id in eager
        .nodes
        .keys()
        .map(String::as_str)
        .chain(more.iter().copied())
    {
        let source = document.lazy_nodes().unwrap();
        assert_eq!(json(&Tree::lazy(&source), id), json(&eager, id), "{id}");
    }
}

/// A file where a node takes something from every kind of place outside its own subtree.
fn linked_document() -> Document {
    let style = |version: &str| {
        let asset = obj(
            "AssetRef",
            [("key", text("style-key")), ("version", text(version))],
        );
        obj("StyleId", [("assetRef", asset)])
    };
    let variable = || {
        let alias = obj("VariableId", [("guid", guid(4, 2))]);
        obj(
            "VariableData",
            [
                ("dataType", Value::Enum("VariableDataType", "ALIAS")),
                ("value", obj("VariableAnyValue", [("alias", alias)])),
            ],
        )
    };
    let color = |red| {
        let [r, g, b, a] = [red, 0.0, 0.0, 1.0].map(Value::Float);
        let color = obj("Color", [("r", r), ("g", g), ("b", b), ("a", a)]);
        obj(
            "VariableData",
            [
                ("dataType", Value::Enum("VariableDataType", "COLOR")),
                ("value", obj("VariableAnyValue", [("colorValue", color)])),
            ],
        )
    };
    let list = |name, items| obj(name, [("items", Value::Array(items))]);
    let entries = |name, items| obj(name, [("entries", Value::Array(items))]);
    let page = Some((0, 1));
    let nodes = vec![
        // Records without an id. They come first, so the positions of the others move.
        node((u32::MAX, u32::MAX), page, "FRAME", []),
        obj("NodeChange", [("name", text("no id"))]),
        node(
            (0, 0),
            None,
            "DOCUMENT",
            [(
                "annotationCategories",
                list(
                    "AnnotationCategories",
                    vec![obj(
                        "AnnotationCategory",
                        [
                            ("id", guid(7, 7)),
                            ("preset", Value::Enum("AnnotationPreset", "DEVELOPMENT")),
                        ],
                    )],
                ),
            )],
        ),
        node(
            (0, 1),
            Some((0, 0)),
            "CANVAS",
            [(
                "handoffStatusMap",
                entries(
                    "HandoffStatusMap",
                    vec![obj(
                        "HandoffStatusEntry",
                        [
                            ("guid", guid(1, 1)),
                            (
                                "handoffStatus",
                                obj("HandoffStatus", [("status", text("BUILD"))]),
                            ),
                        ],
                    )],
                ),
            )],
        ),
        // The first record of a repeated id: the last one is the node.
        node((1, 1), Some((4, 4)), "TEXT", []),
        node(
            (1, 1),
            page,
            "FRAME",
            [
                ("styleIdForFill", style("2")),
                (
                    "annotations",
                    Value::Array(vec![obj(
                        "Annotation",
                        [("label", text("<p>Note</p>")), ("categoryId", guid(7, 7))],
                    )]),
                ),
            ],
        ),
        node(
            (1, 2),
            Some((1, 1)),
            "RECTANGLE",
            [("fillPaints", solid(1.0, []))],
        ),
        node(
            (1, 3),
            Some((1, 1)),
            "INSTANCE",
            [("symbolData", obj("SymbolData", [("symbolID", guid(3, 1))]))],
        ),
        // A style of a library, in two versions.
        node(
            (2, 2),
            page,
            "RECTANGLE",
            [
                ("styleType", Value::Enum("StyleType", "FILL")),
                ("key", text("style-key")),
                ("version", text("2")),
                ("fillPaints", solid(0.5, [])),
            ],
        ),
        node(
            (2, 1),
            page,
            "RECTANGLE",
            [
                ("styleType", Value::Enum("StyleType", "FILL")),
                ("key", text("style-key")),
                ("version", text("1")),
                ("fillPaints", solid(0.25, [])),
            ],
        ),
        node((3, 1), page, "SYMBOL", []),
        node(
            (3, 2),
            Some((3, 1)),
            "RECTANGLE",
            [("fillPaints", solid(0.0, [("colorVar", variable())]))],
        ),
        node((3, 3), Some((3, 1)), "RECTANGLE", []),
        node(
            (4, 1),
            page,
            "VARIABLE_SET",
            [(
                "variableSetModes",
                Value::Array(vec![obj(
                    "VariableSetMode",
                    [
                        ("id", guid(5, 0)),
                        ("name", text("Light")),
                        ("sortPosition", text("a")),
                    ],
                )]),
            )],
        ),
        node(
            (4, 2),
            page,
            "VARIABLE",
            [
                (
                    "variableSetID",
                    obj("VariableSetId", [("guid", guid(4, 1))]),
                ),
                (
                    "variableResolvedType",
                    Value::Enum("VariableResolvedDataType", "COLOR"),
                ),
                (
                    "variableDataValues",
                    entries(
                        "VariableDataValues",
                        vec![obj(
                            "VariableDataValuesEntry",
                            [("modeID", guid(5, 0)), ("variableData", color(0.75))],
                        )],
                    ),
                ),
            ],
        ),
        // The last record of this id has no parent, so the page does not list it.
        node((6, 1), page, "FRAME", []),
        node((6, 1), None, "FRAME", []),
        // A loop, and what hangs under it.
        node((8, 1), Some((8, 2)), "FRAME", []),
        node((8, 2), Some((8, 1)), "FRAME", []),
        node((8, 3), Some((8, 1)), "FRAME", []),
    ];
    document(&obj("Message", [("nodeChanges", Value::Array(nodes))]))
}

#[test]
fn a_lazy_tree_reads_what_a_node_takes_from_the_rest_of_the_file() {
    let document = linked_document();
    // The file has what the test is about, and `nodes` shows it.
    let source = document.lazy_nodes().unwrap();
    let tree = Tree::lazy(&source);
    let frame = rest::resolve_nodes(&tree, "1:1").unwrap();
    let node = &frame["document"];
    assert_eq!(node["devStatus"]["type"], "READY_FOR_DEV");
    assert_eq!(
        node["styles"]["fill"], "2:2",
        "the version that the node names"
    );
    assert_eq!(frame["annotationCategories"]["7:7"]["label"], "Development");
    let ids: Vec<_> = node["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| &n["id"])
        .collect();
    assert_eq!(ids, ["1:3", "1:2"]);
    assert_eq!(node["children"][0]["children"][1]["id"], "I1:3;3:2");
    // Figlens resolves the color of a variable inside an instance.
    let fill = &node["children"][0]["children"][1]["fills"][0];
    assert_eq!(fill["color"]["r"], 0.75, "the value of the variable");
    assert_eq!(fill["boundVariables"]["color"]["id"], "VariableID:4:2");
    assert!(!tree.nodes.contains_key("8:1") && !tree.nodes.contains_key("8:3"));

    assert!(tree.nodes.contains_key("6:1") && !tree.children["0:1"].contains(&"6:1".to_owned()));
    let message = document.message().unwrap();
    assert_eq!(tree.children, Tree::new(&message).children);

    assert_same(&document, &["I1:3;3:2", "I1:3;9:9", "8:1", "9:9"]);
}

#[test]
fn a_lazy_tree_decodes_only_what_the_node_needs() {
    let document = linked_document();
    let source = document.lazy_nodes().unwrap();
    rest::resolve_nodes(&Tree::lazy(&source), "3:1").unwrap();
    let mut decoded: Vec<_> = (source.index.nodes.iter().zip(&source.nodes))
        .filter(|(_, value)| value.get().is_some())
        .filter_map(|(entry, _)| entry.guid)
        .collect();
    decoded.sort();
    // The component and its two layers, the file-wide records (document, page and both copies of
    // the style) and the variables. Not the frame, its layers or the instance.
    assert_eq!(
        decoded,
        [
            (0, 0),
            (0, 1),
            (2, 1),
            (2, 2),
            (3, 1),
            (3, 2),
            (3, 3),
            (4, 1),
            (4, 2)
        ]
    );
}

#[test]
fn a_lazy_tree_reads_as_the_decoded_one() {
    let document = Document::open(Path::new("examples/first-success/design.fig")).unwrap();
    let message = document.message().unwrap();
    let eager = Tree::new(&message);
    let source = document.lazy_nodes().unwrap();
    let lazy = Tree::lazy(&source);
    assert_eq!(lazy.children, eager.children);
    assert_eq!(lazy.nodes.len(), eager.nodes.len());
    assert!(lazy.nodes.get("999:999").is_none() && !lazy.nodes.contains_key("999:999"));
    for id in eager.nodes.keys() {
        assert!(lazy.nodes.contains_key(id));
        assert_eq!(lazy.nodes.kind(id), eager.nodes.kind(id));
    }
    assert_eq!(
        source.decoded(),
        (0, 0),
        "links and types need no decoded node"
    );

    for (id, node) in message_nodes(&message) {
        assert_eq!(**lazy.nodes.get(&id).unwrap(), *node);
        assert!(
            std::ptr::eq(lazy.nodes[&id], lazy.nodes[&id]),
            "decoded once"
        );
    }
    assert_eq!(source.decoded().0, eager.nodes.len());
    let mut blobs = 0;
    while let Some(blob) = eager.blob(blobs) {
        assert_eq!(lazy.blob(blobs), Some(blob));
        blobs += 1;
    }
    assert!(blobs > 0 && lazy.blob(blobs).is_none());

    assert_same(&document, &[]);
}

fn message_nodes<'a>(message: &'a Value<'a>) -> impl Iterator<Item = (String, &'a Value<'a>)> {
    let nodes = match message.get("nodeChanges") {
        Some(Value::Array(nodes)) => nodes.as_slice(),
        _ => &[],
    };
    nodes
        .iter()
        .filter_map(|node| Some((guid_key(node.get("guid")?)?, node)))
}

pub(crate) fn png(red: u8) -> Vec<u8> {
    let mut image = resvg::tiny_skia::Pixmap::new(2, 2).unwrap();
    image.fill(resvg::tiny_skia::Color::from_rgba8(red, 0, 0, 255));
    image.encode_png().unwrap()
}

/// A file with the field names of 2022: text layouts in `textData`, style links as bare guids,
/// images among the blobs. After `spare` unused blobs come a glyph, a full image and the reduced
/// copy of another.
pub(crate) fn old_document(spare: u32) -> Document {
    let layout = |characters| {
        let position = obj(
            "Vector",
            [("x", Value::Float(3.0)), ("y", Value::Float(9.0))],
        );
        let glyph = obj(
            "Glyph",
            [
                ("commandsBlob", Value::UInt(spare)),
                ("fontSize", Value::Float(10.0)),
                ("position", position),
            ],
        );
        let font = obj("FontMetaData", [("fontLineHeight", Value::Float(1.5))]);
        obj(
            "TextData",
            [
                ("characters", text(characters)),
                ("fontMetaData", Value::Array(vec![font])),
                ("glyphs", Value::Array(vec![glyph])),
            ],
        )
    };
    let image = |hash, blob| {
        obj(
            "Image",
            [
                ("hash", Value::Bytes(vec![hash; 20])),
                ("dataBlob", Value::UInt(spare + blob)),
            ],
        )
    };
    let paint = |extra: &[(&'static str, V)]| {
        let mut fields = Fields::from([
            ("type", Value::Enum("PaintType", "IMAGE")),
            ("imageScaleMode", Value::Enum("ImageScaleMode", "FILL")),
        ]);
        fields.extend(extra.iter().cloned());
        Value::Array(vec![Value::Object("Paint", fields)])
    };
    let size = || {
        obj(
            "Vector",
            [("x", Value::Float(20.0)), ("y", Value::Float(20.0))],
        )
    };
    let percent = obj(
        "Number",
        [
            ("value", Value::Float(100.0)),
            ("units", Value::Enum("NumberUnits", "PERCENT")),
        ],
    );
    let page = Some((0, 1));
    let path = obj("GUIDPath", [("guids", Value::Array(vec![guid(3, 2)]))]);
    let derived = obj(
        "NodeChange",
        [("guidPath", path), ("textData", layout("Swapped"))],
    );
    let nodes = vec![
        node((0, 0), None, "DOCUMENT", []),
        node((0, 1), Some((0, 0)), "CANVAS", []),
        node((1, 1), page, "FRAME", [("size", size())]),
        node(
            (1, 2),
            Some((1, 1)),
            "TEXT",
            [
                ("size", size()),
                ("fontSize", Value::Float(10.0)),
                ("lineHeight", percent),
                ("textData", layout("Title")),
                ("fillPaints", solid(1.0, [])),
                ("inheritFillStyleID", guid(2, 1)),
            ],
        ),
        node(
            (1, 3),
            Some((1, 1)),
            "RECTANGLE",
            [
                ("size", size()),
                (
                    "fillPaints",
                    paint(&[
                        ("image", image(0xaa, 1)),
                        ("imageThumbnail", image(0xaa, 2)),
                    ]),
                ),
            ],
        ),
        node(
            (1, 4),
            Some((1, 1)),
            "RECTANGLE",
            [
                ("size", size()),
                ("fillPaints", paint(&[("imageThumbnail", image(0xbb, 2))])),
            ],
        ),
        node(
            (1, 5),
            Some((1, 1)),
            "INSTANCE",
            [
                ("size", size()),
                ("symbolData", obj("SymbolData", [("symbolID", guid(3, 1))])),
                ("derivedSymbolData", Value::Array(vec![derived])),
            ],
        ),
        node(
            (2, 1),
            page,
            "RECTANGLE",
            [
                ("styleType", Value::Enum("StyleType", "FILL")),
                ("fillPaints", solid(0.5, [])),
            ],
        ),
        node((3, 1), page, "SYMBOL", [("size", size())]),
        node(
            (3, 2),
            Some((3, 1)),
            "TEXT",
            [
                ("size", size()),
                ("textData", layout("Main")),
                ("fillPaints", solid(0.0, [])),
            ],
        ),
    ];
    let glyph = [[0.0_f32, 0.0], [1.0, 0.0], [1.0, 1.0]]
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            let point = p.iter().flat_map(|v| v.to_le_bytes());
            std::iter::once(if i == 0 { 1 } else { 2 }).chain(point)
        })
        .collect();
    let blobs = (0..spare)
        .map(|_| vec![9])
        .chain([glyph, png(10), png(200)])
        .map(|bytes| obj("Blob", [("bytes", Value::Bytes(bytes))]))
        .collect();
    document(&obj(
        "Message",
        [
            ("nodeChanges", Value::Array(nodes)),
            ("blobs", Value::Array(blobs)),
        ],
    ))
}

/// The bytes of `document` as Figma saved them before it used zip.
pub(crate) fn bare(document: &Document) -> Vec<u8> {
    use std::io::Write;
    let mut file = b"fig-kiwi".to_vec();
    file.extend(10_u32.to_le_bytes());
    for chunk in [&document.schema.encode(), &document.message, &png(0)] {
        let mut deflate = flate2::write::DeflateEncoder::new(Vec::new(), Default::default());
        deflate.write_all(chunk).unwrap();
        let chunk = deflate.finish().unwrap();
        file.extend((chunk.len() as u32).to_le_bytes());
        file.extend(chunk);
    }
    file
}

#[test]
fn the_field_names_of_an_old_file_read_as_the_current_ones() {
    let document = old_document(0);
    let message = document.message().unwrap();
    let tree = Tree::new(&message);
    assert!(crate::legacy::is_old(&document.schema));
    assert!(!crate::legacy::is_old(&linked_document().schema));
    let title = rest::resolve_nodes(&tree, "1:2").unwrap()["document"].take();
    assert_eq!(title["characters"], "Title");
    assert_eq!(title["styles"]["fill"], "2:1");
    // 100 % of the line height that the saved layout has for the font.
    assert_eq!(title["style"]["lineHeightPx"], 15.0);
    let swapped = rest::resolve_nodes(&tree, "I1:5;3:2").unwrap()["document"].take();
    assert_eq!(swapped["characters"], "Swapped");
    assert_same(&document, &["I1:5;3:2"]);
}

#[test]
fn a_file_saved_without_zip_renders_its_text_and_images() {
    let bytes = bare(&old_document(0));
    let dir = crate::test_support::TestDir::new();
    let path = dir.join("old.fig");
    std::fs::write(&path, &bytes).unwrap();
    let document = Document::open(&path).unwrap();
    let message = document.message().unwrap();
    let tree = Tree::new(&message);

    let prepared = crate::render::Prepared::new(&tree, &path, "1:1").unwrap();
    let svg = prepared.export_svg(&tree, 1.0).unwrap();
    // One outline for the text of the frame and one for that of the instance.
    assert_eq!(
        svg.matches("L10 0L10 -10").count() + svg.matches("L13 9L13 -1").count(),
        2,
        "{svg}"
    );
    assert_eq!(prepared.images[&"aa".repeat(20)], png(10), "the full image");
    assert_eq!(prepared.images[&"bb".repeat(20)], png(200));
    assert_eq!(svg.matches("data:image/png").count(), 2);

    let snapshot = Document::from_bytes(&bytes, "old.fig").unwrap();
    let message = snapshot.message().unwrap();
    let tree = Tree::new(&message);
    let prepared = crate::render::Prepared::from_snapshot(&tree, &bytes, "1:1").unwrap();
    assert_eq!(prepared.images.len(), 2);

    let error = Document::from_bytes(&bytes[..bytes.len() - 1], "cut.fig").err();
    assert!(error.unwrap().to_string().contains("past the end"));
}

#[test]
fn an_image_stored_only_as_a_reduced_copy_is_reported() {
    let document = old_document(0);
    let message = document.message().unwrap();
    let tree = Tree::new(&message);
    let reduced = |id| {
        let node = rest::resolve_render_nodes(&tree, id).unwrap()["document"].take();
        let warnings = crate::render::diagnostics(&tree, &node);
        warnings.iter().any(|w| w["feature"] == "imageResolution")
    };
    assert!(reduced("1:4"));
    assert!(!reduced("1:3"), "it has the full image");

    let dir = crate::test_support::TestDir::new();
    let path = dir.join("old.fig");
    std::fs::write(&path, bare(&document)).unwrap();
    let node = rest::resolve_render_nodes(&tree, "1:1").unwrap()["document"].take();
    let found = crate::images::inspect(&tree, &path, &node).unwrap();
    let items = found["items"].as_array().unwrap();
    let marks: Vec<_> = items
        .iter()
        .map(|item| (item["nodeId"].as_str().unwrap(), &item["reducedCopy"]))
        .collect();
    assert_eq!(
        marks,
        [("1:4", &true.into()), ("1:3", &serde_json::Value::Null)]
    );
}

#[test]
fn two_saves_of_an_old_file_differ_only_in_what_changed() {
    let dir = crate::test_support::TestDir::new();
    let [one, two] = [0, 3].map(|spare| {
        let path = dir.join(&format!("{spare}.fig"));
        std::fs::write(&path, bare(&old_document(spare))).unwrap();
        path
    });
    let request = crate::search::diff::Request {
        node: "0:0".into(),
        limit: 20,
        cursor: None,
    };
    let reply = crate::search::diff::diff(&one, &two, &request).unwrap();
    // The blobs moved, and nothing that a reader sees did.
    assert_eq!(reply["frames"], serde_json::json!([]), "{reply}");
}

/// A frame with an action that sets a variable to `((1 + 1) + 1) + ...`, and a plain frame.
fn expression_document(nested: usize) -> Document {
    let data = |value: V| obj("VariableData", [("value", value)]);
    let one = || data(obj("VariableAnyValue", [("floatValue", Value::Float(1.0))]));
    let mut sum = one();
    for _ in 0..nested {
        let expression = obj(
            "Expression",
            [
                (
                    "expressionFunction",
                    Value::Enum("ExpressionFunction", "ADDITION"),
                ),
                ("expressionArguments", Value::Array(vec![sum, one()])),
            ],
        );
        sum = data(obj("VariableAnyValue", [("expressionValue", expression)]));
    }
    let action = obj(
        "PrototypeAction",
        [
            (
                "connectionType",
                Value::Enum("ConnectionType", "SET_VARIABLE"),
            ),
            ("targetVariableData", sum),
        ],
    );
    let interaction = obj(
        "PrototypeInteraction",
        [("actions", Value::Array(vec![action]))],
    );
    document(&obj(
        "Message",
        [(
            "nodeChanges",
            Value::Array(vec![
                node((0, 0), None, "DOCUMENT", []),
                node((0, 1), Some((0, 0)), "CANVAS", []),
                node(
                    (0, 2),
                    Some((0, 1)),
                    "FRAME",
                    [("prototypeInteractions", Value::Array(vec![interaction]))],
                ),
                node(
                    (0, 3),
                    Some((0, 1)),
                    "FRAME",
                    [("fillPaints", solid(1.0, []))],
                ),
            ]),
        )],
    ))
}

/// Each expression takes four levels of the value, and the shell around it takes ten.
#[test]
fn a_long_prototype_expression_does_not_hide_the_file() {
    // A debug build on arm64 needs about 1.8 MiB for the deepest one, close to all of a test
    // thread's 2 MiB, and an overflow aborts the whole test run.
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let short = expression_document(1);
            let message = short.message().unwrap();
            let expected = json(&Tree::new(&message), "0:3");
            // 87 is the deepest one that a report of a real design gives, and 93 the deepest
            // accepted.
            for nested in [13, 14, 87, 93] {
                let document = expression_document(nested);
                assert_same(&document, &[]);
                let message = document.message().unwrap();
                assert_eq!(json(&Tree::new(&message), "0:3"), expected, "{nested}");
            }
            let deep = expression_document(94);
            for error in [
                deep.message().err().unwrap().to_string(),
                deep.lazy_nodes().err().unwrap().to_string(),
            ] {
                assert!(
                    error.starts_with("parse budget exceeded: value depth (limit 384)"),
                    "{error}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
