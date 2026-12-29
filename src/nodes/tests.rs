use super::*;
use crate::{Document, Tree, guid_key, rest};
use kiwi_schema::{Def, DefKind, Field, Fields, TYPE_BOOL, TYPE_FLOAT, TYPE_STRING, TYPE_UINT};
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
