//! Bounded preflight of the pinned Kiwi decoder's schema and value paths.

use std::ops::Range;

use crate::FigError;
use kiwi_schema::{
    ByteBuffer, DefKind, Field, Schema, TYPE_BOOL, TYPE_BYTE, TYPE_FLOAT, TYPE_INT, TYPE_INT64,
    TYPE_STRING, TYPE_UINT, TYPE_UINT64, Value,
};

pub(crate) const CANVAS_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const SCHEMA_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MESSAGE_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const IMAGE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const IMAGE_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const CHUNKS: usize = 1024;
const SCHEMA_ITEMS: usize = 262_144;

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub depth: usize,
    pub items: usize,
}

// Safety ceilings, not a calibration against representative large designs. The depth comes from a
// stack measurement: `wiki/value-depth.md`.
pub(crate) const VALUES: Limits = Limits {
    depth: 384,
    items: 16_777_216,
};

pub(crate) fn exceeded(kind: &str, limit: impl std::fmt::Display) -> FigError {
    FigError::new(
        crate::ErrorKind::ParseBudget,
        format!(
            "parse budget exceeded: {kind} (limit {limit}); use a smaller local copy or report this limit for review"
        ),
    )
}

struct Budget {
    remaining: usize,
    limit: usize,
    kind: &'static str,
}

impl Budget {
    fn new(limit: usize, kind: &'static str) -> Self {
        Self {
            remaining: limit,
            limit,
            kind,
        }
    }

    fn check(&self, count: usize) -> Result<(), FigError> {
        if count > self.remaining {
            return Err(exceeded(self.kind, self.limit));
        }
        Ok(())
    }

    fn spend(&mut self, count: usize) -> Result<(), FigError> {
        self.check(count)?;
        self.remaining -= count;
        Ok(())
    }
}

fn invalid_schema(_: ()) -> FigError {
    FigError::new(crate::ErrorKind::InvalidData, "invalid kiwi schema")
}

fn invalid_message(_: ()) -> FigError {
    FigError::new(
        crate::ErrorKind::InvalidData,
        "message does not match its schema",
    )
}

pub(crate) fn schema(bytes: &[u8]) -> Result<(), FigError> {
    schema_with_limit(bytes, SCHEMA_ITEMS)
}

fn schema_with_limit(bytes: &[u8], limit: usize) -> Result<(), FigError> {
    let mut bb = ByteBuffer::new(bytes);
    let mut budget = Budget::new(limit, "schema items");
    let definitions = bb.read_var_uint().map_err(invalid_schema)? as usize;
    budget.spend(definitions)?;
    for _ in 0..definitions {
        bb.read_string().map_err(invalid_schema)?;
        bb.read_byte().map_err(invalid_schema)?;
        let fields = bb.read_var_uint().map_err(invalid_schema)? as usize;
        budget.spend(fields)?;
        for _ in 0..fields {
            bb.read_string().map_err(invalid_schema)?;
            bb.read_var_int().map_err(invalid_schema)?;
            bb.read_bool().map_err(invalid_schema)?;
            bb.read_var_uint().map_err(invalid_schema)?;
        }
    }
    Ok(())
}

pub(crate) fn message(
    schema: &Schema,
    root: i32,
    bytes: &[u8],
    limits: Limits,
) -> Result<(), FigError> {
    let mut budget = Budget::new(limits.items, "decoded items");
    value(
        schema,
        root,
        &mut ByteBuffer::new(bytes),
        1,
        limits,
        &mut budget,
    )
}

fn enter(depth: usize, limits: Limits, budget: &mut Budget) -> Result<(), FigError> {
    if depth > limits.depth {
        return Err(exceeded("value depth", limits.depth));
    }
    budget.spend(1)
}

fn child_depth(depth: usize, limits: Limits) -> Result<usize, FigError> {
    if depth >= limits.depth {
        return Err(exceeded("value depth", limits.depth));
    }
    depth
        .checked_add(1)
        .ok_or_else(|| exceeded("value depth", limits.depth))
}

fn value(
    schema: &Schema,
    type_id: i32,
    bb: &mut ByteBuffer<'_>,
    depth: usize,
    limits: Limits,
    budget: &mut Budget,
) -> Result<(), FigError> {
    enter(depth, limits, budget)?;
    match type_id {
        TYPE_BOOL | TYPE_BYTE | TYPE_INT | TYPE_UINT | TYPE_FLOAT | TYPE_STRING | TYPE_INT64
        | TYPE_UINT64 => {
            // Only primitives: upstream composite skipping has no recursion budget.
            schema.skip(bb, type_id).map_err(invalid_message)?;
        }
        _ => {
            let def = schema
                .defs
                .get(type_id as usize)
                .ok_or_else(|| invalid_message(()))?;
            match def.kind {
                DefKind::Enum => {
                    let id = bb.read_var_uint().map_err(invalid_message)?;
                    let index = def
                        .field_value_to_index
                        .get(&id)
                        .ok_or_else(|| invalid_message(()))?;
                    def.fields.get(*index).ok_or_else(|| invalid_message(()))?;
                }
                DefKind::Struct => {
                    budget.check(def.fields.len())?;
                    for field in &def.fields {
                        field_value(
                            schema,
                            field,
                            bb,
                            child_depth(depth, limits)?,
                            limits,
                            budget,
                        )?;
                    }
                }
                DefKind::Message => loop {
                    let id = bb.read_var_uint().map_err(invalid_message)?;
                    if id == 0 {
                        break;
                    }
                    let index = def
                        .field_value_to_index
                        .get(&id)
                        .ok_or_else(|| invalid_message(()))?;
                    let field = def.fields.get(*index).ok_or_else(|| invalid_message(()))?;
                    field_value(
                        schema,
                        field,
                        bb,
                        child_depth(depth, limits)?,
                        limits,
                        budget,
                    )?;
                },
            }
        }
    }
    Ok(())
}

fn field_value(
    schema: &Schema,
    field: &Field,
    bb: &mut ByteBuffer<'_>,
    depth: usize,
    limits: Limits,
    budget: &mut Budget,
) -> Result<(), FigError> {
    if field.is_array {
        enter(depth, limits, budget)?;
        let len = bb.read_var_uint().map_err(invalid_message)? as usize;
        if field.type_id == TYPE_BYTE {
            if len as u64 > MESSAGE_BYTES {
                return Err(exceeded("byte array bytes", MESSAGE_BYTES));
            }
            bb.read_bytes(len).map_err(invalid_message)?;
            return Ok(());
        }
        budget.check(len)?;
        for _ in 0..len {
            value(
                schema,
                field.type_id,
                bb,
                child_depth(depth, limits)?,
                limits,
                budget,
            )?;
        }
        Ok(())
    } else {
        value(schema, field.type_id, bb, depth, limits, budget)
    }
}

/// Where one `nodeChanges` record is in the decompressed message, and what links it to the others.
/// A field that is absent or has another shape in the file's schema is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeEntry<'a> {
    /// The bytes of the record, its end marker included: `Value::decode` reads them as one node.
    pub bytes: Range<usize>,
    /// `sessionID` and `localID`; `None` also for Figma's `u32::MAX:u32::MAX`, as in `guid_key`.
    pub guid: Option<(u32, u32)>,
    pub parent: Option<(u32, u32)>,
    /// The order among the children of `parent`; empty when the file has none.
    pub position: Box<str>,
    pub node_type: Option<&'a str>,
    /// The published key of a component, style or variable.
    pub key: Option<Box<str>>,
    /// The record has a field of `FILE_WIDE`.
    pub file_wide: bool,
}

/// Fields that a reader of one node collects from every node of the file: a style is found by its
/// key, and dev statuses and annotation categories are lists in other nodes.
pub(crate) const FILE_WIDE: [&str; 3] = ["styleType", "handoffStatusMap", "annotationCategories"];

/// Where the nodes and the blobs of a message are. A record without an id is not in `nodes`: no
/// lookup can reach it, and a small crafted file can hold millions of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeIndex<'a> {
    pub nodes: Vec<NodeEntry<'a>>,
    /// The bytes of each entry of `blobs`, by its position in the message's list.
    pub blobs: Vec<Range<usize>>,
    pub(crate) node_type_id: i32,
    pub(crate) blob_type_id: i32,
}

/// Walks the message once under the budgets of [`message`] and accepts the same input, but keeps
/// the position and the links of each node, and the position of each blob, instead of building a value.
pub(crate) fn node_index<'a>(
    schema: &'a Schema,
    root: i32,
    bytes: &[u8],
    limits: Limits,
) -> Result<NodeIndex<'a>, FigError> {
    let mut index = NodeIndex::default();
    if !has_fields(schema, root) {
        return message(schema, root, bytes, limits).map(|()| index);
    }
    let mut budget = Budget::new(limits.items, "decoded items");
    let bb = &mut ByteBuffer::new(bytes);
    enter(1, limits, &mut budget)?;
    each_field(schema, root, bb, &mut budget, |field, bb, budget| {
        let depth = child_depth(1, limits)?;
        // A repeated field replaces the one before it, as in the decoder.
        let blobs = field.name == "blobs";
        match field.name.as_str() {
            "nodeChanges" => index.nodes.clear(),
            "blobs" => index.blobs.clear(),
            _ => return field_value(schema, field, bb, depth, limits, budget),
        }
        if !field.is_array || !has_fields(schema, field.type_id) {
            return field_value(schema, field, bb, depth, limits, budget);
        }
        match blobs {
            true => index.blob_type_id = field.type_id,
            false => index.node_type_id = field.type_id,
        }
        enter(depth, limits, budget)?;
        let len = bb.read_var_uint().map_err(invalid_message)? as usize;
        budget.check(len)?;
        for _ in 0..len {
            let depth = child_depth(depth, limits)?;
            if blobs {
                let start = bb.index();
                value(schema, field.type_id, bb, depth, limits, budget)?;
                index.blobs.push(start..bb.index());
                continue;
            }
            let entry = node_entry(schema, field.type_id, bb, depth, limits, budget)?;
            if entry.guid.is_some() {
                index.nodes.push(entry);
            }
        }
        Ok(())
    })?;
    Ok(index)
}

fn node_entry<'a>(
    schema: &'a Schema,
    type_id: i32,
    bb: &mut ByteBuffer<'_>,
    depth: usize,
    limits: Limits,
    budget: &mut Budget,
) -> Result<NodeEntry<'a>, FigError> {
    enter(depth, limits, budget)?;
    let start = bb.index();
    let mut entry = NodeEntry {
        bytes: start..start,
        guid: None,
        parent: None,
        position: Box::default(),
        node_type: None,
        key: None,
        file_wide: false,
    };
    each_field(schema, type_id, bb, budget, |field, bb, budget| {
        let at = bb.index();
        field_value(
            schema,
            field,
            bb,
            child_depth(depth, limits)?,
            limits,
            budget,
        )?;
        entry.file_wide |= FILE_WIDE.contains(&field.name.as_str());
        if !matches!(field.name.as_str(), "guid" | "parentIndex" | "type" | "key") {
            return Ok(());
        }
        // These bytes passed the budgets above, so the decoder can read them.
        let value = if field.is_array {
            None
        } else {
            let bytes = &bb.data()[at..bb.index()];
            Some(Value::decode(schema, field.type_id, bytes).map_err(invalid_message)?)
        };
        match field.name.as_str() {
            "guid" => entry.guid = value.as_ref().and_then(guid),
            "parentIndex" => {
                let get = |name| value.as_ref().and_then(|v| v.get(name));
                entry.parent = get("guid").and_then(guid);
                entry.position = get("position").map_or("", |p| p.as_string()).into();
            }
            "type" => {
                entry.node_type = match value {
                    Some(Value::Enum(_, name)) => Some(name),
                    _ => None,
                };
            }
            _ => {
                entry.key = match value {
                    Some(Value::String(key)) => Some(key.into()),
                    _ => None,
                };
            }
        }
        Ok(())
    })?;
    entry.bytes.end = bb.index();
    Ok(entry)
}

/// The same ids as `crate::guid_key`, as numbers.
fn guid(value: &Value) -> Option<(u32, u32)> {
    let (Value::UInt(session), Value::UInt(local)) =
        (value.get("sessionID")?, value.get("localID")?)
    else {
        return None;
    };
    Some((*session, *local)).filter(|id| *id != (u32::MAX, u32::MAX))
}

fn has_fields(schema: &Schema, type_id: i32) -> bool {
    usize::try_from(type_id)
        .ok()
        .and_then(|index| schema.defs.get(index))
        .is_some_and(|def| def.kind != DefKind::Enum)
}

/// Calls `visit` at the value of each field that is present; `visit` reads that value.
fn each_field<'a>(
    schema: &Schema,
    type_id: i32,
    bb: &mut ByteBuffer<'a>,
    budget: &mut Budget,
    mut visit: impl FnMut(&Field, &mut ByteBuffer<'a>, &mut Budget) -> Result<(), FigError>,
) -> Result<(), FigError> {
    let def = usize::try_from(type_id)
        .ok()
        .and_then(|index| schema.defs.get(index))
        .ok_or_else(|| invalid_message(()))?;
    match def.kind {
        DefKind::Enum => Err(invalid_message(())),
        DefKind::Struct => {
            budget.check(def.fields.len())?;
            def.fields
                .iter()
                .try_for_each(|field| visit(field, bb, budget))
        }
        DefKind::Message => loop {
            let id = bb.read_var_uint().map_err(invalid_message)?;
            if id == 0 {
                return Ok(());
            }
            let field = def
                .field_value_to_index
                .get(&id)
                .and_then(|index| def.fields.get(*index))
                .ok_or_else(|| invalid_message(()))?;
            visit(field, bb, budget)?;
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiwi_schema::Def;

    fn field(name: &str, type_id: i32, is_array: bool) -> Field {
        Field {
            name: name.into(),
            type_id,
            is_array,
            value: 1,
        }
    }

    #[test]
    fn finite_values_obey_depth_boundaries_and_reset_after_failure() {
        // Two distinct, acyclic definitions and one primitive; no cyclic-schema payload.
        let schema = Schema::new(vec![
            Def::new(
                "Message".into(),
                DefKind::Struct,
                vec![field("child", 1, false)],
            ),
            Def::new(
                "Child".into(),
                DefKind::Struct,
                vec![field("number", TYPE_UINT, false)],
            ),
        ]);
        for depth in [4, 3] {
            message(&schema, 0, &[7], Limits { depth, items: 3 }).unwrap();
        }
        let error = message(&schema, 0, &[7], Limits { depth: 2, items: 3 }).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("parse budget exceeded: value depth (limit 2)")
        );
        message(&schema, 0, &[7], Limits { depth: 3, items: 3 }).unwrap();
        assert!(Value::decode(&schema, 0, &[7]).is_ok());
    }

    #[test]
    fn the_default_depth_accepts_its_limit_and_refuses_one_more() {
        // Each message holds the next one, so a chain of N messages is N levels deep.
        let schema = Schema::new(vec![Def::new(
            "Level".into(),
            DefKind::Message,
            vec![field("child", 0, false)],
        )]);
        // A debug build takes over four times the stack of a release one, and for this shape, the
        // most costly one, that is more than a test thread has.
        let run = |levels: usize| {
            let mut bytes = vec![1; levels - 1];
            bytes.extend(vec![0; levels]);
            let accepted = message(&schema, 0, &bytes, VALUES).is_ok();
            accepted && Value::decode(&schema, 0, &bytes).is_ok()
        };
        let results = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(8 << 20)
                .spawn_scoped(scope, || [383, 384, 385].map(run))
                .unwrap()
                .join()
                .unwrap()
        });
        assert_eq!(VALUES.depth, 384);
        assert_eq!(results, [true, true, false]);
    }

    #[test]
    fn array_work_is_checked_before_elements_and_has_exact_boundaries() {
        let schema = Schema::new(vec![Def::new(
            "Message".into(),
            DefKind::Message,
            vec![field("values", TYPE_UINT, true)],
        )]);
        let bytes = [1, 3, 4, 5, 6, 0]; // root + array + three integers = five items
        for items in [6, 5] {
            message(&schema, 0, &bytes, Limits { depth: 3, items }).unwrap();
        }
        let limits = Limits { depth: 3, items: 4 };
        let error = message(&schema, 0, &bytes, limits).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("parse budget exceeded: decoded items (limit 4)")
        );
        // A small declared array over budget is rejected before reading its absent elements.
        assert_eq!(
            message(&schema, 0, &[1, 3], limits)
                .unwrap_err()
                .to_string(),
            error.to_string()
        );
        message(&schema, 0, &bytes, Limits { depth: 3, items: 5 }).unwrap();
        assert!(message(&schema, 0, &[1, 1, 4, 0], limits).is_ok());
    }

    #[test]
    fn byte_arrays_count_as_one_item_and_check_bytes_before_reading() {
        let schema = Schema::new(vec![Def::new(
            "Message".into(),
            DefKind::Message,
            vec![field("bytes", TYPE_BYTE, true)],
        )]);
        let limits = Limits { depth: 2, items: 2 };
        let bytes = [1, 3, 0, 127, 255, 0];
        message(&schema, 0, &bytes, limits).unwrap();
        let decoded = Value::decode(&schema, 0, &bytes).unwrap();
        assert_eq!(decoded.get("bytes"), Some(&Value::Bytes(vec![0, 127, 255])));
        assert_eq!(decoded.encode(&schema), bytes);
        message(&schema, 0, &[1, 0, 0], limits).unwrap();
        assert!(message(&schema, 0, &bytes, Limits { depth: 2, items: 1 }).is_err());
        assert!(message(&schema, 0, &bytes, Limits { depth: 1, items: 2 }).is_err());
        assert!(message(&schema, 0, &[1, 3, 0], limits).is_err());
        let mut declared = kiwi_schema::ByteBufferMut::new();
        declared.write_var_uint(1);
        declared.write_var_uint(MESSAGE_BYTES as u32 + 1);
        assert!(
            message(&schema, 0, &declared.data(), limits)
                .unwrap_err()
                .to_string()
                .contains("byte array bytes (limit 268435456)")
        );
        message(&schema, 0, &bytes, limits).unwrap();
    }

    #[test]
    fn schema_counts_definitions_and_fields_before_decoding_them() {
        let schema = Schema::new(vec![Def::new(
            "Message".into(),
            DefKind::Message,
            vec![field("value", TYPE_UINT, false)],
        )]);
        let bytes = schema.encode(); // one definition + one field
        for limit in [3, 2] {
            schema_with_limit(&bytes, limit).unwrap();
        }
        assert!(
            schema_with_limit(&bytes, 1)
                .unwrap_err()
                .to_string()
                .contains("schema items (limit 1)")
        );
        schema_with_limit(&bytes, 2).unwrap();
    }

    #[test]
    fn counters_do_not_overflow_and_empty_arrays_need_no_element_depth() {
        let mut budget = Budget::new(2, "test items");
        assert!(budget.spend(usize::MAX).is_err());
        budget.spend(2).unwrap();
        assert!(budget.spend(1).is_err());
        let schema = Schema::new(vec![Def::new(
            "Message".into(),
            DefKind::Message,
            vec![field("values", TYPE_UINT, true)],
        )]);
        message(&schema, 0, &[1, 0, 0], Limits { depth: 2, items: 2 }).unwrap();
    }

    /// Message { version, nodeChanges: [NodeChange { guid, parentIndex, type, key, name }] }
    fn node_schema() -> Schema {
        let message = |name: &str, fields: &[(&str, i32, bool)]| {
            let fields = fields
                .iter()
                .zip(1..)
                .map(|((name, type_id, is_array), value)| Field {
                    value,
                    ..field(name, *type_id, *is_array)
                });
            Def::new(name.into(), DefKind::Message, fields.collect())
        };
        Schema::new(vec![
            message(
                "Message",
                &[("version", TYPE_UINT, false), ("nodeChanges", 1, true)],
            ),
            message(
                "NodeChange",
                &[
                    ("guid", 2, false),
                    ("parentIndex", 3, false),
                    ("type", 4, false),
                    ("key", TYPE_STRING, false),
                    ("name", TYPE_STRING, false),
                ],
            ),
            Def::new(
                "GUID".into(),
                DefKind::Struct,
                vec![
                    field("sessionID", TYPE_UINT, false),
                    field("localID", TYPE_UINT, false),
                ],
            ),
            Def::new(
                "ParentIndex".into(),
                DefKind::Struct,
                vec![
                    field("guid", 2, false),
                    field("position", TYPE_STRING, false),
                ],
            ),
            Def::new(
                "NodeType".into(),
                DefKind::Enum,
                vec![Field {
                    value: 7,
                    ..field("FRAME", 0, false)
                }],
            ),
        ])
    }

    #[test]
    fn node_index_reads_links_and_accepts_what_the_preflight_accepts() {
        let schema = node_schema();
        let mut bytes = vec![1, 9, 2, 3];
        let first = bytes.len();
        // guid 1:300, parent 0:1 at "!", type FRAME, key "k", name "n"
        bytes.extend([
            1, 1, 0xac, 2, 2, 0, 1, b'!', 0, 3, 7, 4, b'k', 0, 5, b'n', 0, 0,
        ]);
        let second = bytes.len();
        // Two records without an id: no fields, and the guid that Figma writes for "none".
        bytes.push(0);
        bytes.extend([1, 255, 255, 255, 255, 15, 255, 255, 255, 255, 15, 0]);
        let end = bytes.len();
        bytes.push(0);

        let limits = Limits {
            depth: 6,
            items: 100,
        };
        let entry = |bytes: Range<usize>| NodeEntry {
            bytes,
            guid: None,
            parent: None,
            position: Box::default(),
            node_type: None,
            key: None,
            file_wide: false,
        };
        let nodes = node_index(&schema, 0, &bytes, limits).unwrap().nodes;
        assert_eq!(
            nodes,
            [NodeEntry {
                guid: Some((1, 300)),
                parent: Some((0, 1)),
                position: "!".into(),
                node_type: Some("FRAME"),
                key: Some("k".into()),
                ..entry(first..second)
            }]
        );

        // The same limit, the same truncation and the same error as the preflight.
        let same = |bytes: &[u8], limits| {
            let preflight = message(&schema, 0, bytes, limits).map_err(|e| e.to_string());
            let index = node_index(&schema, 0, bytes, limits).map_err(|e| e.to_string());
            assert_eq!(index.map(drop), preflight);
        };
        for items in 0..30 {
            same(&bytes, Limits { depth: 6, items });
        }
        for depth in 0..7 {
            same(&bytes, Limits { depth, items: 100 });
        }
        for len in 0..bytes.len() {
            same(&bytes[..len], limits);
        }

        // A declared length above the remaining items, with no elements after it.
        same(&[2, 5], Limits { depth: 6, items: 3 });

        // A repeated `nodeChanges` replaces the first one, as in the decoder.
        bytes.splice(end.., [2, 1, 1, 0, 5, 0, 0]);
        let nodes = node_index(&schema, 0, &bytes, limits).unwrap().nodes;
        let only = NodeEntry {
            guid: Some((0, 5)),
            ..entry(end + 2..end + 6)
        };
        assert_eq!(nodes, [only]);
        let decoded = Value::decode(&schema, 0, &bytes).unwrap();
        assert_eq!(decoded.get("nodeChanges").unwrap().len(), 1);
    }

    #[test]
    fn node_index_matches_the_decoder_on_repeated_and_unexpected_fields() {
        let check = |schema: &Schema, node: &[u8]| {
            let bytes = [&[2, 1], node, &[0, 0]].concat();
            let index = node_index(schema, 0, &bytes, VALUES).map_err(|e| e.to_string());
            let preflight = message(schema, 0, &bytes, VALUES).map_err(|e| e.to_string());
            assert_eq!(index.as_ref().map(drop), preflight.as_ref().map(drop));
            let entry = index.ok()?.nodes.pop()?;
            let decoded = Value::decode(schema, 0, &bytes).unwrap();
            let Some(Value::Array(nodes)) = decoded.get("nodeChanges") else {
                panic!("no nodeChanges");
            };
            assert_eq!(entry.guid, nodes[0].get("guid").and_then(guid));
            Some((
                entry.guid,
                entry.parent,
                entry.node_type.map(str::to_owned),
                entry.key,
            ))
        };
        let schema = node_schema();
        // The last guid and the last key win.
        assert_eq!(
            check(&schema, &[1, 1, 2, 4, b'a', 0, 1, 3, 4, 4, b'b', 0]),
            Some((Some((3, 4)), None, None, Some("b".into())))
        );
        // The enum has no value 8.
        assert_eq!(check(&schema, &[1, 1, 2, 3, 8]), None);

        // The same names with other types: the preflight accepts them, so the index does too.
        let mut odd = node_schema();
        for field in &mut odd.defs[1].fields {
            match field.name.as_str() {
                "parentIndex" | "type" => field.type_id = TYPE_BYTE,
                "key" => field.is_array = true,
                _ => {}
            }
        }
        assert_eq!(
            check(&odd, &[1, 1, 2, 2, 200, 3, 200, 4, 1, b'k', 0]),
            Some((Some((1, 2)), None, None, None))
        );
        // Without a guid of the right type the record has no id.
        odd.defs[1].fields[0].type_id = TYPE_BYTE;
        let index = node_index(&odd, 0, &[2, 1, 1, 200, 0, 0], VALUES).unwrap();
        assert!(index.nodes.is_empty());
        // A node that is a struct: its fields are checked against the budget before they are read.
        let mut odd = node_schema();
        odd.defs[1].kind = DefKind::Struct;
        odd.defs[1].fields = ["a", "b", "c"]
            .map(|name| field(name, TYPE_UINT, false))
            .into();
        for items in 0..10 {
            let limits = Limits { depth: 6, items };
            for bytes in [&[2, 1][..], &[2, 1, 7, 8, 9, 0]] {
                let index = node_index(&odd, 0, bytes, limits).map_err(|e| e.to_string());
                let preflight = message(&odd, 0, bytes, limits).map_err(|e| e.to_string());
                assert_eq!(index.map(drop), preflight, "{items} items, {bytes:?}");
            }
        }
        // `nodeChanges` that is one message and not a list.
        let mut odd = node_schema();
        odd.defs[0].fields[1].is_array = false;
        let one = [2, 1, 1, 2, 0, 0];
        assert!(message(&odd, 0, &one, VALUES).is_ok());
        assert!(node_index(&odd, 0, &one, VALUES).unwrap().nodes.is_empty());
        // `nodeChanges` that hold no nodes, and a message that is an enum.
        let mut odd = node_schema();
        odd.defs[0].fields[1].type_id = 4;
        assert!(
            node_index(&odd, 0, &[2, 1, 7, 0], VALUES)
                .unwrap()
                .nodes
                .is_empty()
        );
        assert!(node_index(&odd, 4, &[7], VALUES).unwrap().nodes.is_empty());
        assert!(node_index(&odd, 4, &[8], VALUES).is_err());
    }

    #[test]
    fn node_index_finds_blobs_and_file_wide_fields() {
        let mut schema = node_schema();
        schema.defs[0].fields[0] = Field {
            value: 1,
            ..field("blobs", 5, true)
        };
        schema.defs[1].fields[4].name = "styleType".into();
        schema.defs.push(Def::new(
            "Blob".into(),
            DefKind::Struct,
            vec![field("bytes", TYPE_BYTE, true)],
        ));
        // Two blobs, [8, 9] and [], and two nodes: one with only a guid and one with a style type.
        let bytes = [
            1, 2, 2, 8, 9, 0, 2, 2, 1, 0, 5, 0, 1, 0, 6, 5, b's', 0, 0, 0,
        ];
        let index = node_index(&schema, 0, &bytes, VALUES).unwrap();
        assert_eq!(index.blobs, [2..5, 5..6]);
        // Blobs keep the limits and the errors of the preflight too.
        let same = |bytes: &[u8], limits| {
            let preflight = message(&schema, 0, bytes, limits).map_err(|e| e.to_string());
            let index = node_index(&schema, 0, bytes, limits).map_err(|e| e.to_string());
            assert_eq!(index.map(drop), preflight);
        };
        for items in 0..20 {
            same(&bytes, Limits { depth: 6, items });
        }
        for depth in 0..6 {
            same(&bytes, Limits { depth, items: 100 });
        }
        for len in 0..bytes.len() {
            same(&bytes[..len], VALUES);
        }
        same(&[1, 5], Limits { depth: 6, items: 3 });
        let file_wide: Vec<_> = index.nodes.iter().map(|node| node.file_wide).collect();
        assert_eq!(file_wide, [false, true]);
        let blob = Value::decode(&schema, index.blob_type_id, &bytes[index.blobs[0].clone()]);
        assert_eq!(blob.unwrap().get("bytes"), Some(&Value::Bytes(vec![8, 9])));
        // A repeated list replaces the first one, and a list of bytes holds no blob.
        let twice = [1, 1, 1, 8, 1, 1, 0, 0];
        assert_eq!(
            node_index(&schema, 0, &twice, VALUES).unwrap().blobs,
            vec![Range { start: 6, end: 7 }]
        );
        schema.defs[0].fields[0].type_id = TYPE_BYTE;
        let index = node_index(&schema, 0, &[1, 1, 8, 0], VALUES).unwrap();
        assert!(index.blobs.is_empty());
    }
}
