//! `design/variables.json` as the plugin writes it: every variable a frame's nodes bind
//! (and the variables those alias), their collections, and the ids the file cannot resolve.

use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::expand::heap_bytes;
use crate::rest::{
    LIMITS, Limits, Vars, alias, extended, guid, ref_id, set_id, variable_order,
    variables_within as file_variables,
};
use crate::search::json_bytes;
use crate::{ErrorKind, FigError, Tree};

/// Variables referenced by the REST `document` (or, without one, every local variable).
pub fn variables(tree: &Tree, document: Option<&Json>) -> Result<Json, FigError> {
    variables_within(tree, document, LIMITS)
}

fn variables_within(
    tree: &Tree,
    document: Option<&Json>,
    limits: Limits,
) -> Result<Json, FigError> {
    // The document stays in memory while its variables are listed.
    let mut held = document.map_or(0, heap_bytes);
    let vars = file_variables(tree, &mut held, limits)?;
    let mut ids: Vec<String> = Vec::new();
    match document {
        Some(doc) => aliases(doc, &mut ids),
        None => {
            // Local variables are the ones without a library key.
            let mut local: Vec<&Json> = vars
                .values()
                .flatten()
                .filter(|v| v["type"] == "VARIABLE" && !v["key"].is_string())
                .collect();
            sort_by_position(&mut local);
            let own = |v: &&Json| guid(&v["guid"]).map(|g| format!("VariableID:{g}"));
            ids.extend(local.iter().filter_map(own));
        }
    }
    resolve(&vars, ids, held, limits)
}

/// Every variable of collection `id`, local or a library's copies cached in the file, in
/// collection order, plus the variables they alias.
pub fn in_collection(tree: &Tree, id: &str) -> Result<Json, FigError> {
    in_collection_within(tree, id, LIMITS)
}

fn in_collection_within(tree: &Tree, id: &str, limits: Limits) -> Result<Json, FigError> {
    let mut held = 0;
    let vars = file_variables(tree, &mut held, limits)?;
    let mut members: Vec<&Json> = vars
        .values()
        .flatten()
        .filter(|v| {
            v["type"] == "VARIABLE" && collection_id(&v["variableSetID"]).as_deref() == Some(id)
        })
        .collect();
    sort_by_position(&mut members);
    // A cached copy is bound by its library key and version, as `resolve` reads it back.
    let own = |v: &&Json| match (v["key"].as_str(), v["version"].as_str()) {
        (Some(key), Some(version)) => Some(format!("VariableID:{key}/{version}")),
        _ => guid(&v["guid"]).map(|g| format!("VariableID:{g}")),
    };
    let ids = members.iter().filter_map(own).collect();
    resolve(&vars, ids, held, limits)
}

/// Sorts by `sortPosition`, which repeats between collections, then by id: `Vars` has no order
/// of its own.
fn sort_by_position(list: &mut [&Json]) {
    list.sort_by_cached_key(|v| {
        (
            v["sortPosition"].as_str().unwrap_or("").to_owned(),
            variable_order(&guid(&v["guid"]).unwrap_or_default()),
        )
    });
}

/// What `rest::copies` lists first for a reference, among the nodes `new` keeps, without
/// ordering the copies again for each one: a key can name as many as the file has nodes.
struct Copies<'v> {
    by_version: HashMap<(&'v str, &'v Json), &'v Json>,
    first: HashMap<&'v str, &'v Json>,
}

impl<'v> Copies<'v> {
    fn new(vars: &'v Vars, keep: fn(&Json) -> bool) -> Copies<'v> {
        let (mut by_version, mut first) = (HashMap::new(), HashMap::new());
        for (id, list) in vars.iter() {
            for v in list.iter().filter(|v| keep(v)) {
                by_version.entry((id.as_str(), &v["version"])).or_insert(v);
                first.entry(id.as_str()).or_insert(v);
            }
        }
        Copies { by_version, first }
    }

    fn copy(&self, reference: &Json) -> Option<&'v Json> {
        let id = ref_id(reference)?;
        let version = &reference["assetRef"]["version"];
        let exact = self.by_version.get(&(id.as_str(), version));
        exact.or_else(|| self.first.get(id.as_str())).copied()
    }
}

/// The file's own variables fit, so a node that uses few of them can still list those.
fn listing_too_large(kind: &str, limit: usize) -> FigError {
    FigError::new(
        ErrorKind::ParseBudget,
        format!(
            "parse budget exceeded: {kind} (limit {limit}); list the variables of a smaller node, use a smaller local copy, or report this limit for review"
        ),
    )
}

fn listing_held_too_large(limit: usize) -> FigError {
    listing_too_large("estimated memory of the listed variables", limit)
}

/// The snapshots of `ids` and of every variable they alias, their collections, and the ids
/// the file cannot resolve. Ids of other library versions can all name one variable, and its
/// copies count on top of what is `held`.
fn resolve(
    vars: &Vars,
    mut ids: Vec<String>,
    mut held: usize,
    limits: Limits,
) -> Result<Json, FigError> {
    let (mut found, mut missing, mut collections) = (Vec::new(), Vec::new(), Vec::new());
    let (mut listed, mut listed_ids) = (HashMap::new(), HashSet::new());
    let (mut seen, mut sets) = (HashSet::new(), HashSet::new());
    ids.retain(|id| seen.insert(id.clone()));
    let mut values = 0;
    let variables = Copies::new(vars, |v| v["type"] == "VARIABLE");
    let any = Copies::new(vars, |_| true);
    // Aliases can point at further aliases, so the list grows while it is read.
    let mut i = 0;
    while i < ids.len() {
        let id = ids[i].clone();
        i += 1;
        let v = reference(&id).and_then(|r| variables.copy(&r));
        values += v.map_or(0, |v| entries(v).len());
        if values > limits.mode_values {
            let kind = "mode values of the listed variables";
            return Err(listing_too_large(kind, limits.mode_values));
        }
        // `ids`, `seen` and the output each keep the id.
        held += 3 * (size_of::<String>() + id.len());
        if held > limits.held {
            return Err(listing_held_too_large(limits.held));
        }
        let Some(v) = v else {
            missing.push(json!(id));
            continue;
        };
        let snapshot = snapshot(&id, v);
        walk_aliases(&snapshot["valuesByMode"], &mut ids, &mut seen);
        let set = &v["variableSetID"];
        let collection_id = collection_id(set);
        // Without its collection a variable has no modes, so the plugin counts it as unresolved.
        let Some(set_node) = any.copy(set) else {
            missing.push(json!(id));
            continue;
        };
        if listed_ids.insert(collection_id.clone()) || collection_id.is_none() {
            let collection = collection(collection_id.as_deref().unwrap_or(""), set_node);
            held += listed_bytes(&collection);
            collections.push(collection);
        }
        // Once for each set named: its key can be long, and many variables name it.
        if let (Some(named), Some(id)) = (ref_id(set), collection_id)
            && sets.insert((named, id.clone()))
            && let Some(set) = set_id(vars, set)
        {
            listed.entry(set).or_insert(id);
        }
        held += listed_bytes(&snapshot);
        found.push(snapshot);
    }
    let extensions = extensions(vars, &listed, held, limits)?;
    let mut out =
        json!({ "variables": found, "collections": collections, "missingVariables": missing });
    if !extensions.is_empty() {
        out["_figlens"] = json!({ "extendedCollections": extensions, "reason": "These collections extend a listed one; their own values are not read, so the values here are those of the collection they extend." });
    }
    Ok(out)
}

/// The memory of a listed value, or its JSON text when that is larger, as escapes can make it.
fn listed_bytes(v: &Json) -> usize {
    heap_bytes(v).max(json_bytes(v))
}

/// The collections of the file that extend one in `listed` (set id → REST id), directly or
/// through another, by id. Each repeats the id it extends, on top of what is `held`.
fn extensions(
    vars: &Vars,
    listed: &HashMap<String, String>,
    mut held: usize,
    limits: Limits,
) -> Result<Vec<Json>, FigError> {
    // What the last listed id added.
    if held > limits.held {
        return Err(listing_held_too_large(limits.held));
    }
    let mut out = BTreeMap::new();
    for (key, chain) in &vars.extends {
        if !chain.iter().any(|s| listed.contains_key(s)) {
            continue;
        }
        // A keyed set is in `vars` twice, under its guid and its key; its id is the same.
        for set in &vars[key] {
            let own = match (set["key"].as_str(), set["version"].as_str()) {
                (Some(key), Some(version)) => {
                    json!({ "assetRef": { "key": key, "version": version } })
                }
                _ => json!({ "guid": set["guid"] }),
            };
            let (Some(id), Some(parent)) = (collection_id(&own), extended(set)) else {
                continue;
            };
            let direct = listed.get(&chain[0]).cloned();
            let direct = direct.or_else(|| collection_id(parent));
            let entry = json!({ "id": id, "name": set["name"], "parentCollectionId": direct });
            // Copies of one set have one id, and only the last is kept.
            let id_bytes = id.len();
            held += id_bytes + heap_bytes(&entry);
            if let Some(replaced) = out.insert(id, entry) {
                held -= id_bytes + heap_bytes(&replaced);
            }
            if held > limits.held {
                return Err(listing_held_too_large(limits.held));
            }
        }
    }
    // Reading the text of each copy above would take long when there are many.
    for entry in out.values() {
        held += listed_bytes(entry) - heap_bytes(entry);
        if held > limits.held {
            return Err(listing_held_too_large(limits.held));
        }
    }
    Ok(out.into_values().collect())
}

/// One line per variable, collection or unresolved id that differs from a plugin `variables.json`.
pub fn diff(ours: &Json, plugin: &Json) -> Vec<String> {
    let mut lines = Vec::new();
    for list in ["variables", "collections"] {
        let by_id = |v: &Json| -> BTreeMap<String, Json> {
            v[list]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| Some((x["id"].as_str()?.to_owned(), crate::compare::normalized(x))))
                .collect()
        };
        let (a, b) = (by_id(ours), by_id(plugin));
        for id in a
            .keys()
            .chain(b.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            match (a.get(id), b.get(id)) {
                (Some(_), None) => lines.push(format!("extra {id}")),
                (None, Some(_)) => lines.push(format!("missing {id}")),
                (Some(x), Some(y)) => {
                    for (k, theirs) in y.as_object().into_iter().flatten() {
                        // Local keys are not in the .fig.
                        if x[k] != *theirs && !(k == "key" && x[k].is_null()) {
                            lines.push(format!("{id} {k} ours={} plugin={theirs}", x[k]));
                        }
                    }
                }
                (None, None) => {}
            }
        }
    }
    let set = |v: &Json| -> std::collections::BTreeSet<String> {
        v["missingVariables"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    };
    // Older captures leave out missingVariables when it is empty.
    if plugin["missingVariables"].is_array() && set(ours) != set(plugin) {
        lines.push(format!(
            "missingVariables ours={:?} plugin={:?}",
            set(ours),
            set(plugin)
        ));
    }
    lines
}

/// Every `VARIABLE_ALIAS` id under `v`, once each, appended to `ids` in first-seen order.
pub(crate) fn aliases(v: &Json, ids: &mut Vec<String>) {
    // A set keeps thousands of distinct aliases linear.
    let mut seen: HashSet<String> = ids.iter().cloned().collect();
    walk_aliases(v, ids, &mut seen);
}

fn walk_aliases(v: &Json, ids: &mut Vec<String>, seen: &mut HashSet<String>) {
    match v {
        Json::Array(a) => a.iter().for_each(|x| walk_aliases(x, ids, seen)),
        Json::Object(o) => {
            if o.get("type").and_then(Json::as_str) == Some("VARIABLE_ALIAS")
                && let Some(id) = o.get("id").and_then(Json::as_str)
                && seen.insert(id.to_owned())
            {
                ids.push(id.to_owned());
            }
            o.values().for_each(|x| walk_aliases(x, ids, seen));
        }
        _ => {}
    }
}

/// The kiwi reference of a REST variable id: `VariableID:<guid>` or `VariableID:<key>/<version>`.
pub(crate) fn reference(id: &str) -> Option<Json> {
    let id = id.strip_prefix("VariableID:")?;
    Some(match id.split_once('/') {
        Some((key, version)) => json!({ "assetRef": { "key": key, "version": version } }),
        None => {
            let (s, l) = id.split_once(':')?;
            json!({ "guid": { "sessionID": s.parse::<u64>().ok()?, "localID": l.parse::<u64>().ok()? } })
        }
    })
}

fn collection_id(set: &Json) -> Option<String> {
    let lib = &set["assetRef"];
    match (lib["key"].as_str(), lib["version"].as_str()) {
        (Some(key), Some(version)) => Some(format!("VariableCollectionId:{key}/{version}")),
        _ => guid(&set["guid"]).map(|g| format!("VariableCollectionId:{g}")),
    }
}

/// A kiwi variable's stored value of each mode.
fn entries(v: &Json) -> &[Json] {
    let entries = v["variableDataValues"]["entries"].as_array();
    entries.map_or(&[], Vec::as_slice)
}

fn snapshot(id: &str, v: &Json) -> Json {
    let values: serde_json::Map<String, Json> = entries(v)
        .iter()
        .filter_map(|e| Some((guid(&e["modeID"])?, value(&e["variableData"]))))
        .collect();
    let mut out = json!({
        "id": id,
        "name": v["name"],
        "resolvedType": v["variableResolvedType"],
        "variableCollectionId": collection_id(&v["variableSetID"]),
        "valuesByMode": values,
        "scopes": scopes(v.get("variableScopes")),
        "codeSyntax": code_syntax(&v["codeSyntax"]),
    });
    // A local variable's key is assigned by Figma's servers and is not in the .fig.
    if v["key"].is_string() {
        out["key"] = v["key"].clone();
    }
    out
}

/// Kiwi scope names, renamed where the plugin API differs; kiwi leaves out the default scope.
fn scopes(kiwi: Option<&Json>) -> Json {
    let Some(list) = kiwi.and_then(Json::as_array) else {
        return json!(["ALL_SCOPES"]);
    };
    list.iter()
        .map(|s| match s.as_str() {
            Some("STROKE") => json!("STROKE_COLOR"),
            Some("FONT_STYLE") => json!("FONT_WEIGHT"),
            _ => s.clone(),
        })
        .collect()
}

fn value(d: &Json) -> Json {
    let v = &d["value"];
    match d["dataType"].as_str().unwrap_or("") {
        "COLOR" => v["colorValue"].clone(),
        "FLOAT" => v["floatValue"].clone(),
        "STRING" => v["textValue"].clone(),
        "BOOLEAN" => v["boolValue"].clone(),
        "ALIAS" => alias(d).unwrap_or(Json::Null),
        _ => Json::Null,
    }
}

/// Kiwi `{entries: [{platform, value}]}` → REST `{WEB: ..., ANDROID: ..., iOS: ...}`.
fn code_syntax(c: &Json) -> Json {
    c["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e["platform"].as_str()?.to_owned(), e["value"].clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn collection(id: &str, set: &Json) -> Json {
    let mut modes: Vec<&Json> = set["variableSetModes"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    modes.sort_by_key(|m| m["sortPosition"].as_str().unwrap_or("").to_owned());
    let modes: Vec<Json> = modes
        .iter()
        .map(|m| json!({ "name": m["name"], "modeId": guid(&m["id"]) }))
        .collect();
    let mut out = json!({
        "id": id,
        "name": set["name"],
        "defaultModeId": modes.first().map_or(Json::Null, |m| m["modeId"].clone()),
        "modes": modes,
    });
    if set["key"].is_string() {
        out["key"] = set["key"].clone();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_each_alias_once() {
        let doc = json!({ "fills": [{ "boundVariables": { "color": { "type": "VARIABLE_ALIAS", "id": "VariableID:6:2" } } }],
                          "children": [{ "boundVariables": { "fills": [
                              { "type": "VARIABLE_ALIAS", "id": "VariableID:k/1:2" },
                              { "type": "VARIABLE_ALIAS", "id": "VariableID:6:2" } ] } }] });
        let mut ids = Vec::new();
        aliases(&doc, &mut ids);
        ids.sort();
        assert_eq!(ids, ["VariableID:6:2", "VariableID:k/1:2"]);
    }

    #[test]
    fn aliases_keep_first_seen_order_after_ids_already_collected() {
        let alias = |id: &str| json!({ "type": "VARIABLE_ALIAS", "id": id });
        let doc = json!([
            alias("VariableID:1:3"),
            alias("VariableID:1:1"),
            alias("VariableID:1:2"),
            alias("VariableID:1:3")
        ]);
        let mut ids = vec!["VariableID:1:2".to_owned()];
        aliases(&doc, &mut ids);
        assert_eq!(ids, ["VariableID:1:2", "VariableID:1:3", "VariableID:1:1"]);
    }

    #[test]
    fn a_library_collection_exports_from_its_cached_copies() {
        use kiwi_schema::Value as K;
        let obj = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let s = |v: &'static str| K::String(v.into());
        let mode = || obj(vec![("sessionID", K::UInt(1)), ("localID", K::UInt(2))]);
        let set = obj(vec![
            ("type", K::Enum("NodeType", "VARIABLE_SET")),
            ("name", s("Brand")),
            ("key", s("sk")),
            (
                "variableSetModes",
                K::Array(vec![obj(vec![("id", mode()), ("name", s("Light"))])]),
            ),
        ]);
        let color = obj(vec![
            ("r", K::Float(1.0)),
            ("g", K::Float(0.0)),
            ("b", K::Float(0.0)),
            ("a", K::Float(1.0)),
        ]);
        let variable = obj(vec![
            ("type", K::Enum("NodeType", "VARIABLE")),
            ("name", s("color/text/brand")),
            ("key", s("vk")),
            ("version", s("3:4")),
            (
                "variableSetID",
                obj(vec![(
                    "assetRef",
                    obj(vec![("key", s("sk")), ("version", s("9:9"))]),
                )]),
            ),
            (
                "variableResolvedType",
                K::Enum("VariableResolvedDataType", "COLOR"),
            ),
            (
                "variableDataValues",
                obj(vec![(
                    "entries",
                    K::Array(vec![obj(vec![
                        ("modeID", mode()),
                        (
                            "variableData",
                            obj(vec![
                                ("dataType", K::Enum("VariableDataType", "COLOR")),
                                ("value", obj(vec![("colorValue", color)])),
                            ]),
                        ),
                    ])]),
                )]),
            ),
        ]);
        let page = obj(vec![("type", K::Enum("NodeType", "CANVAS"))]);
        let tree = Tree {
            nodes: HashMap::from([
                ("0:1".into(), &page),
                ("1:1".into(), &set),
                ("1:2".into(), &variable),
            ])
            .into(),
            children: HashMap::from([
                ("0:0".into(), vec!["0:1".into()]),
                ("0:1".into(), vec!["1:1".into(), "1:2".into()]),
            ]),
            blobs: Vec::new().into(),
        };
        let id = "VariableCollectionId:sk/9:9";
        assert_eq!(variables(&tree, None).unwrap()["collections"], json!([]));
        let snapshot = in_collection(&tree, id).unwrap();
        assert_eq!(snapshot["variables"][0]["id"], "VariableID:vk/3:4");
        let tokens = crate::tokens::convert(&snapshot, id, "1:2").unwrap();
        assert_eq!(tokens["color"]["text"]["brand"]["$type"], "color");
    }

    #[test]
    fn variables_sharing_a_position_are_listed_by_id() {
        use kiwi_schema::Value as K;
        let obj = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let guid = |local| obj(vec![("sessionID", K::UInt(1)), ("localID", K::UInt(local))]);
        let node = |kind, local, rest: Vec<(&'static str, K<'static>)>| {
            let mut fields = vec![("type", K::Enum("NodeType", kind)), ("guid", guid(local))];
            fields.extend(rest);
            obj(fields)
        };
        // Two collections, each with a variable at `a`, `b` and so on; ids run against the
        // positions, and 1:9 and 1:10 differ as numbers and as text.
        let mut nodes = vec![
            node("VARIABLE_SET", 1, vec![]),
            node("VARIABLE_SET", 2, vec![]),
        ];
        for (local, set, position) in [
            (10, 1, "a"),
            (9, 2, "a"),
            (8, 1, "b"),
            (7, 2, "b"),
            (6, 1, "c"),
            (5, 1, "c"),
        ] {
            nodes.push(node(
                "VARIABLE",
                local,
                vec![
                    ("variableSetID", obj(vec![("guid", guid(set))])),
                    ("sortPosition", K::String(position.into())),
                ],
            ));
        }
        let page = obj(vec![("type", K::Enum("NodeType", "CANVAS"))]);
        let id = |n: &K| crate::guid_key(n.get("guid").unwrap()).unwrap();
        let mut tree = Tree {
            nodes: nodes
                .iter()
                .map(|n| (id(n), n))
                .collect::<HashMap<_, _>>()
                .into(),
            children: [
                ("0:0".into(), vec!["0:1".into()]),
                ("0:1".into(), nodes.iter().map(id).collect()),
            ]
            .into(),
            blobs: Vec::new().into(),
        };
        tree.nodes.insert("0:1".into(), &page);
        let ids = |snapshot: Json| -> Vec<String> {
            snapshot["variables"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["id"].as_str().unwrap()["VariableID:".len()..].to_owned())
                .collect()
        };
        // Each call builds its own hash map, so an order left to the map shows up here.
        for _ in 0..20 {
            assert_eq!(
                ids(variables(&tree, None).unwrap()),
                ["1:9", "1:10", "1:7", "1:8", "1:5", "1:6"]
            );
            assert_eq!(
                ids(in_collection(&tree, "VariableCollectionId:1:1").unwrap()),
                ["1:10", "1:8", "1:5", "1:6"]
            );
        }
    }

    /// A file with one page holding `nodes`, whose guids are 1:1, 1:2 and so on.
    fn with_page<T>(nodes: &[kiwi_schema::Value<'static>], read: impl FnOnce(&Tree) -> T) -> T {
        let page = node("CANVAS", 0, vec![]);
        let ids: Vec<String> = (1..=nodes.len()).map(|i| format!("1:{i}")).collect();
        let mut stored: HashMap<_, _> = ids.iter().cloned().zip(nodes).collect();
        stored.insert("0:1".into(), &page);
        read(&Tree {
            nodes: stored.into(),
            children: [("0:0".into(), vec!["0:1".into()]), ("0:1".into(), ids)].into(),
            blobs: Vec::new().into(),
        })
    }

    fn object(
        fields: Vec<(&'static str, kiwi_schema::Value<'static>)>,
    ) -> kiwi_schema::Value<'static> {
        kiwi_schema::Value::Object("Test", fields.into_iter().collect())
    }

    fn local(l: u32) -> kiwi_schema::Value<'static> {
        use kiwi_schema::Value as K;
        object(vec![("sessionID", K::UInt(1)), ("localID", K::UInt(l))])
    }

    fn text(v: &str) -> kiwi_schema::Value<'static> {
        kiwi_schema::Value::String(v.to_owned())
    }

    fn node(
        kind: &'static str,
        l: u32,
        more: Vec<(&'static str, kiwi_schema::Value<'static>)>,
    ) -> kiwi_schema::Value<'static> {
        let mut fields = vec![
            ("type", kiwi_schema::Value::Enum("NodeType", kind)),
            ("guid", local(l)),
        ];
        fields.extend(more);
        object(fields)
    }

    /// A variable of set 1:1 with one value per mode.
    fn variable(
        l: u32,
        values: Vec<(&'static str, kiwi_schema::Value<'static>)>,
        more: Vec<(&'static str, kiwi_schema::Value<'static>)>,
    ) -> kiwi_schema::Value<'static> {
        use kiwi_schema::Value as K;
        let entry = |(i, (kind, value)): (usize, (&'static str, K<'static>))| {
            let field = if kind == "ALIAS" {
                "alias"
            } else {
                "textValue"
            };
            let data = vec![
                ("dataType", K::Enum("DataType", kind)),
                ("value", object(vec![(field, value)])),
            ];
            object(vec![
                ("modeID", local(i as u32 + 100)),
                ("variableData", object(data)),
            ])
        };
        let entries = K::Array(values.into_iter().enumerate().map(entry).collect());
        let mut fields = vec![
            ("variableSetID", object(vec![("guid", local(1))])),
            ("variableDataValues", object(vec![("entries", entries)])),
        ];
        fields.extend(more);
        node("VARIABLE", l, fields)
    }

    fn library(version: &str) -> kiwi_schema::Value<'static> {
        object(vec![(
            "assetRef",
            object(vec![("key", text("k")), ("version", text(version))]),
        )])
    }

    fn keyed(version: &str) -> Vec<(&'static str, kiwi_schema::Value<'static>)> {
        vec![("key", text("k")), ("version", text(version))]
    }

    #[test]
    fn a_library_id_names_the_copy_of_its_version_or_else_the_first() {
        let set = |l, version| {
            let mut fields = keyed(version);
            fields.push(("name", text(version)));
            node("VARIABLE_SET", l, fields)
        };
        let named = |l, name: &str, version| {
            let mut fields = keyed(version);
            fields.push(("name", text(name)));
            variable(l, vec![], fields)
        };
        let aliases = ["9:2", "9:7", "9:1"].map(|v| ("ALIAS", library(v)));
        let nodes = [
            set(1, "8:8"),
            // A set can carry the key too; a variable id never names it.
            set(2, "9:2"),
            named(3, "first", "9:1"),
            named(4, "second", "9:2"),
            named(5, "again", "9:2"),
            variable(6, aliases.into(), vec![]),
        ];
        with_page(&nodes, |tree| {
            let found = variables(tree, None).unwrap();
            let names: Vec<_> = found["variables"].as_array().unwrap()[1..]
                .iter()
                .map(|v| (v["id"].as_str().unwrap(), v["name"].as_str().unwrap()))
                .collect();
            let expected = [
                ("VariableID:k/9:2", "second"),
                ("VariableID:k/9:7", "first"),
                ("VariableID:k/9:1", "first"),
            ];
            assert_eq!(names, expected);
            assert_eq!(found["collections"].as_array().unwrap().len(), 1);
            assert_eq!(found["missingVariables"], json!([]));
        });
    }

    #[test]
    fn collections_named_without_a_version_are_all_listed() {
        let set = |l, key| {
            node(
                "VARIABLE_SET",
                l,
                vec![("key", text(key)), ("name", text(key))],
            )
        };
        let of = |l, key| {
            let set = object(vec![("assetRef", object(vec![("key", text(key))]))]);
            node("VARIABLE", l, vec![("variableSetID", set)])
        };
        with_page(
            &[set(1, "a"), set(2, "b"), of(3, "a"), of(4, "b")],
            |tree| {
                let found = variables(tree, None).unwrap();
                let names = found["collections"].as_array().unwrap().iter();
                let names: Vec<_> = names.map(|c| c["name"].as_str().unwrap()).collect();
                assert_eq!(names, ["a", "b"]);
            },
        );
    }

    #[test]
    fn listing_variables_stops_at_its_limits() {
        const SIZE: usize = 100_000;
        let long = || text(&"n".repeat(SIZE));
        let set = || node("VARIABLE_SET", 1, vec![]);
        let limits = |held| Limits { held, ..LIMITS };
        let whole = |tree: &Tree, held| variables_within(tree, None, limits(held));
        // The file's variables count whole, a library's twice, also when none is listed.
        let mut unread = keyed("9:1");
        unread.push(("unread", long()));
        with_page(&[set(), variable(2, vec![], unread)], |tree| {
            let few = whole(tree, 2 * SIZE).unwrap_err().to_string();
            assert!(few.contains("memory of the file's variables"), "{few}");
            assert_eq!(whole(tree, 3 * SIZE).unwrap()["variables"], json!([]));
            let id = "VariableCollectionId:1:1";
            assert!(in_collection_within(tree, id, limits(2 * SIZE)).is_err());
            assert!(in_collection_within(tree, id, limits(3 * SIZE)).is_ok());
        });
        // So does each copy in the output: here ten versions name one stored variable.
        let fan = || (0..10).map(|i| ("ALIAS", library(&format!("9:{i}"))));
        let nodes = [
            set(),
            variable(2, fan().collect(), vec![]),
            variable(
                3,
                vec![("STRING", long()), ("STRING", long())],
                keyed("9:1"),
            ),
        ];
        with_page(&nodes, |tree| {
            assert!(whole(tree, 23 * SIZE).is_err());
            let all = whole(tree, 25 * SIZE).unwrap();
            assert_eq!(all["variables"].as_array().unwrap().len(), 11);
            // The copies stop at the limit, before the rest are made and their values read.
            let both = Limits {
                held: 7 * SIZE,
                mode_values: 29,
                ..LIMITS
            };
            let early = variables_within(tree, None, both).unwrap_err().to_string();
            assert!(early.contains("memory of the listed variables"), "{early}");
            // The variables a document binds as well.
            let bound = json!([alias_to("VariableID:1:2")]);
            let bound = |held| variables_within(tree, Some(&bound), limits(held));
            assert!(bound(23 * SIZE).is_err() && bound(25 * SIZE).is_ok());
            // The document is still held then, and a smaller one would help.
            let large = json!([alias_to("VariableID:1:2"), "n".repeat(SIZE)]);
            let large = variables_within(tree, Some(&large), limits(25 * SIZE));
            let large = large.unwrap_err().to_string();
            assert!(large.contains("of a smaller node"), "{large}");
            // Their values are also read again for each: ten here, and two for each version.
            let read = |mode_values| {
                variables_within(
                    tree,
                    None,
                    Limits {
                        mode_values,
                        ..LIMITS
                    },
                )
            };
            let few = read(29).unwrap_err().to_string();
            assert!(few.contains("mode values of the listed variables"), "{few}");
            assert!(read(30).is_ok());
        });
        // A variable without its collection is left out, so its copies are not counted.
        let mut absent = nodes.to_vec();
        absent[0] = node("FRAME", 1, vec![]);
        with_page(&absent, |tree| {
            let found = whole(tree, 5 * SIZE).unwrap();
            assert_eq!(found["missingVariables"].as_array().unwrap().len(), 11);
        });
        // And a collection's modes for each id it is listed under.
        let named = vec![(
            "variableSetModes",
            kiwi_schema::Value::Array(vec![object(vec![("name", long())])]),
        )];
        let mut stored = named.clone();
        stored.extend(keyed("8:8"));
        let in_version = |l| {
            node(
                "VARIABLE",
                l,
                vec![("variableSetID", library(&format!("8:{l}")))],
            )
        };
        let mut nodes = vec![node("VARIABLE_SET", 1, stored)];
        nodes.extend((2..12).map(in_version));
        with_page(&nodes, |tree| {
            assert!(whole(tree, 11 * SIZE).is_err() && whole(tree, 13 * SIZE).is_ok());
        });
        // Sets that extend one each keep the ids of those they extend, and list one.
        let extending = |l, of| {
            let of = object(vec![("guid", local(of))]);
            node("VARIABLE_SET", l, vec![("backingVariableSetId", of)])
        };
        let long_key = |l| node("VARIABLE_SET", l, vec![("key", long())]);
        with_page(&[long_key(1), extending(2, 1), extending(3, 2)], |tree| {
            // The key is kept twice in the set, once as a parent and once in either chain.
            let few = whole(tree, 9 * SIZE / 2).unwrap_err().to_string();
            assert!(few.contains("memory of the file's variables"), "{few}");
            assert!(whole(tree, 6 * SIZE).is_ok());
            // The table of parents is gone when variables are listed: here one missing id.
            let missing = json!([alias_to(&"n".repeat(SIZE))]);
            let missing = |held| variables_within(tree, Some(&missing), limits(held));
            assert!(missing(15 * SIZE / 2).is_err() && missing(17 * SIZE / 2).is_ok());
        });
        let of = object(vec![("guid", local(1))]);
        let keyed_set = vec![("key", long()), ("backingVariableSetId", of)];
        with_page(&[set(), node("VARIABLE_SET", 2, keyed_set)], |tree| {
            // Twice in the set, and once for each of the two tables that name it.
            assert!(whole(tree, 7 * SIZE / 2).is_err() && whole(tree, 5 * SIZE).is_ok());
        });
        let long_version = object(vec![(
            "assetRef",
            object(vec![("key", text("k")), ("version", long())]),
        )]);
        let mut nodes = vec![node("VARIABLE_SET", 1, vec![("key", text("k"))])];
        nodes.push(node("VARIABLE", 2, vec![("variableSetID", long_version)]));
        nodes.extend((3..13).map(|l| extending(l, 1)));
        with_page(&nodes, |tree| {
            // Stored once, listed with the variable and the collection, then by each of the ten.
            let few = whole(tree, 12 * SIZE).unwrap_err().to_string();
            assert!(few.contains("memory of the listed variables"), "{few}");
            assert!(whole(tree, 14 * SIZE).is_ok());
        });
        let escaped = || text(&"\u{1}".repeat(SIZE));
        let long_name = |l| {
            let of = object(vec![("guid", local(1))]);
            let fields = vec![("backingVariableSetId", of), ("name", escaped())];
            node("VARIABLE_SET", l, fields)
        };
        with_page(
            &[set(), variable(2, vec![], vec![]), long_name(3)],
            |tree| {
                // Once in the set, six in the text of the entry.
                assert!(whole(tree, 6 * SIZE).is_err() && whole(tree, 8 * SIZE).is_ok());
            },
        );
        // Copies of one extending set are listed once, so they count once.
        let mut copies = nodes[..2].to_vec();
        copies.extend((3..13).map(|l| {
            let of = object(vec![("guid", local(1))]);
            let mut fields = keyed("7:7");
            fields[0].1 = text("copy");
            fields.push(("backingVariableSetId", of));
            node("VARIABLE_SET", l, fields)
        }));
        with_page(&copies, |tree| {
            let found = whole(tree, 6 * SIZE).unwrap();
            let listed = &found["_figlens"]["extendedCollections"];
            assert_eq!(listed.as_array().unwrap().len(), 1);
        });
        // A control character is six bytes in the output.
        let nodes = [set(), variable(2, vec![("STRING", escaped())], vec![])];
        with_page(&nodes, |tree| {
            assert!(whole(tree, 6 * SIZE).is_err() && whole(tree, 8 * SIZE).is_ok());
        });
        // An id the file cannot resolve is kept as well.
        with_page(&[set()], |tree| {
            let missing = json!([alias_to(&"n".repeat(SIZE))]);
            let missing = |held| variables_within(tree, Some(&missing), limits(held));
            assert!(missing(3 * SIZE).is_err() && missing(5 * SIZE).is_ok());
        });
    }

    fn alias_to(id: &str) -> Json {
        json!({ "type": "VARIABLE_ALIAS", "id": id })
    }

    #[test]
    fn library_variable_snapshot_takes_key_version_ids_and_default_scope() {
        let mode = json!({ "sessionID": 23, "localID": 0 });
        let v = json!({
            "name": "Neutral/1", "key": "18c9", "variableResolvedType": "COLOR",
            "variableSetID": { "assetRef": { "key": "11bb", "version": "348:503" } },
            "variableDataValues": { "entries": [{ "modeID": mode, "variableData": {
                "dataType": "ALIAS", "value": { "alias": { "assetRef": { "key": "aa", "version": "1:2" } } } } }] },
        });
        let s = snapshot("VariableID:18c9/2551:5", &v);
        assert_eq!(
            (
                &s["variableCollectionId"],
                &s["valuesByMode"]["23:0"]["id"],
                &s["scopes"],
                &s["key"]
            ),
            (
                &json!("VariableCollectionId:11bb/348:503"),
                &json!("VariableID:aa/1:2"),
                &json!(["ALL_SCOPES"]),
                &json!("18c9")
            )
        );
    }
}
