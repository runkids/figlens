//! `design/variables.json` as the plugin writes it: every variable a frame's nodes bind
//! (and the variables those alias), their collections, and the ids the file cannot resolve.

use serde_json::{Value as Json, json};

use crate::Tree;
use crate::rest::{
    Vars, alias, copies, extended, guid, variable_order, variables as file_variables,
};

/// Variables referenced by the REST `document` (or, without one, every local variable).
pub fn variables(tree: &Tree, document: Option<&Json>) -> Json {
    let vars = file_variables(tree);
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
            for v in local {
                push(
                    &mut ids,
                    guid(&v["guid"]).map(|g| format!("VariableID:{g}")),
                );
            }
        }
    }
    resolve(&vars, ids)
}

/// Every variable of collection `id`, local or a library's copies cached in the file, in
/// collection order, plus the variables they alias.
pub fn in_collection(tree: &Tree, id: &str) -> Json {
    let vars = file_variables(tree);
    let mut members: Vec<&Json> = vars
        .values()
        .flatten()
        .filter(|v| {
            v["type"] == "VARIABLE" && collection_id(&v["variableSetID"]).as_deref() == Some(id)
        })
        .collect();
    sort_by_position(&mut members);
    let mut ids = Vec::new();
    for v in members {
        // A cached copy is bound by its library key and version, as `lookup` reads it back.
        let own = match (v["key"].as_str(), v["version"].as_str()) {
            (Some(key), Some(version)) => Some(format!("VariableID:{key}/{version}")),
            _ => guid(&v["guid"]).map(|g| format!("VariableID:{g}")),
        };
        push(&mut ids, own);
    }
    resolve(&vars, ids)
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

/// The snapshots of `ids` and of every variable they alias, their collections, and the ids
/// the file cannot resolve.
fn resolve(vars: &Vars, mut ids: Vec<String>) -> Json {
    let (mut found, mut missing, mut collections) = (Vec::new(), Vec::new(), Vec::<Json>::new());
    // Aliases can point at further aliases, so the list grows while it is read.
    let mut i = 0;
    while i < ids.len() {
        let id = ids[i].clone();
        i += 1;
        let Some(v) = lookup(vars, &id) else {
            missing.push(json!(id));
            continue;
        };
        let snapshot = snapshot(&id, v);
        aliases(&snapshot["valuesByMode"], &mut ids);
        let set = &v["variableSetID"];
        let set_id = collection_id(set);
        // Without its collection a variable has no modes, so the plugin counts it as unresolved.
        let Some(set_node) = copies(vars, set).into_iter().next() else {
            missing.push(json!(id));
            continue;
        };
        if !collections
            .iter()
            .any(|c| c["id"].as_str() == set_id.as_deref())
        {
            collections.push(collection(set_id.as_deref().unwrap_or(""), set_node));
        }
        found.push(snapshot);
    }
    let extensions = extensions(vars, &collections);
    let mut out =
        json!({ "variables": found, "collections": collections, "missingVariables": missing });
    if !extensions.is_empty() {
        out["_figlens"] = json!({ "extendedCollections": extensions, "reason": "These collections extend a listed one; their own values are not read, so the values here are those of the collection they extend." });
    }
    out
}

/// The collections of the file that extend one in `listed`, directly or through another, by id.
fn extensions(vars: &Vars, listed: &[Json]) -> Vec<Json> {
    let mut out = std::collections::BTreeMap::new();
    // A keyed set is in `vars` twice, under its guid and its key; its id is the same.
    for set in vars
        .values()
        .flatten()
        .filter(|s| s["type"] == "VARIABLE_SET")
    {
        let own = match (set["key"].as_str(), set["version"].as_str()) {
            (Some(key), Some(version)) => json!({ "assetRef": { "key": key, "version": version } }),
            _ => json!({ "guid": set["guid"] }),
        };
        let (Some(id), Some((parent, mut mode))) = (collection_id(&own), extended(set, None))
        else {
            continue;
        };
        let direct = collection_id(&parent);
        let mut ancestor = parent;
        // Stops a chain that loops.
        for _ in 0..16 {
            let is = collection_id(&ancestor);
            if listed.iter().any(|c| c["id"].as_str() == is.as_deref()) {
                let entry = json!({ "id": id, "name": set["name"], "parentCollectionId": direct });
                out.insert(id, entry);
                break;
            }
            let Some(next) = copies(vars, &ancestor)
                .first()
                .and_then(|s| extended(s, mode.as_deref()))
            else {
                break;
            };
            (ancestor, mode) = next;
        }
    }
    out.into_values().collect()
}

/// One line per variable, collection or unresolved id that differs from a plugin `variables.json`.
pub fn diff(ours: &Json, plugin: &Json) -> Vec<String> {
    let mut lines = Vec::new();
    for list in ["variables", "collections"] {
        let by_id = |v: &Json| -> std::collections::BTreeMap<String, Json> {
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

fn push(ids: &mut Vec<String>, id: Option<String>) {
    if let Some(id) = id.filter(|id| !ids.contains(id)) {
        ids.push(id);
    }
}

/// Every `VARIABLE_ALIAS` id under `v`, once each, appended to `ids` in first-seen order.
pub(crate) fn aliases(v: &Json, ids: &mut Vec<String>) {
    // A set keeps thousands of distinct aliases linear.
    let mut seen: std::collections::HashSet<String> = ids.iter().cloned().collect();
    walk_aliases(v, ids, &mut seen);
}

fn walk_aliases(v: &Json, ids: &mut Vec<String>, seen: &mut std::collections::HashSet<String>) {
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

/// The kiwi variable a REST id names: `VariableID:<guid>` or `VariableID:<key>/<version>`.
fn lookup<'v>(vars: &'v Vars, id: &str) -> Option<&'v Json> {
    copies(vars, &reference(id)?)
        .into_iter()
        .find(|v| v["type"] == "VARIABLE")
}

/// The kiwi reference of a REST variable id.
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

fn snapshot(id: &str, v: &Json) -> Json {
    let values: serde_json::Map<String, Json> = v["variableDataValues"]["entries"]
        .as_array()
        .into_iter()
        .flatten()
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
        use std::collections::HashMap;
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
        assert_eq!(variables(&tree, None)["collections"], json!([]));
        let snapshot = in_collection(&tree, id);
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
                .collect::<std::collections::HashMap<_, _>>()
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
                ids(variables(&tree, None)),
                ["1:9", "1:10", "1:7", "1:8", "1:5", "1:6"]
            );
            assert_eq!(
                ids(in_collection(&tree, "VariableCollectionId:1:1")),
                ["1:10", "1:8", "1:5", "1:6"]
            );
        }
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
