//! Figma REST-shaped `nodes.json` (the plugin's export) built from a `.fig`:
//! kiwi fields are renamed and reshaped into the REST fields design-to-code reads.

use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value as Json, json};

use crate::expand::{
    Bounds, Expansion, HEAP_PER_BYTE, Mat, Stop, Vec2, abs_matrix, check_depth,
    expand_instances_held, heap_bytes, kiwi_heap_bytes, object_bytes, plugin_type,
};
use crate::render::{self, Rect};
use crate::{Tree, to_json};

mod annotations;
pub mod compact;
pub(crate) mod handoff;
mod semantics;

type Obj = Map<String, Json>;
/// Variables and variable sets by guid and by library key; a key can name several imported copies.
pub(crate) struct Vars {
    by_id: HashMap<String, Vec<Json>>,
    /// Id of a set that extends another → the sets it extends, nearest first.
    pub(crate) extends: HashMap<String, Vec<String>>,
}

impl Vars {
    /// Many sets can extend one, and each keeps the ids of those it extends, so they count as
    /// `held`.
    fn new(
        by_id: HashMap<String, Vec<Json>>,
        held: &mut usize,
        limits: Limits,
    ) -> Result<Vars, crate::FigError> {
        let mut vars = Vars {
            by_id,
            extends: HashMap::new(),
        };
        let mut hold = |bytes: usize| {
            let bytes = size_of::<String>() + bytes;
            *held += bytes;
            if *held > limits.held {
                return Err(variables_too_large(limits.held));
            }
            Ok(bytes)
        };
        // Read once here: a file can name one set from many nodes, and give it many modes.
        let mut parents = HashMap::<String, String>::new();
        let mut parent_bytes = 0;
        for (id, sets) in vars.iter() {
            let parent = sets.iter().find_map(extended);
            if let Some(parent) = parent.and_then(|p| set_id(&vars, p)) {
                parent_bytes += hold(id.len() + parent.len())?;
                parents.insert(id.clone(), parent);
            }
        }
        for id in parents.keys() {
            hold(id.len())?;
            // Extensions can be extended again; the limit stops a chain that loops.
            let chain = std::iter::successors(parents.get(id), |p| parents.get(*p));
            let mut ids = Vec::new();
            for ancestor in chain.take(16) {
                hold(ancestor.len())?;
                ids.push(ancestor.clone());
            }
            vars.extends.insert(id.clone(), ids);
        }
        // The table of parents ends here.
        *held -= parent_bytes;
        Ok(vars)
    }
}

#[cfg(test)]
impl From<HashMap<String, Vec<Json>>> for Vars {
    fn from(by_id: HashMap<String, Vec<Json>>) -> Vars {
        Vars::new(by_id, &mut 0, LIMITS).unwrap()
    }
}

#[cfg(test)]
impl<const N: usize> From<[(String, Vec<Json>); N]> for Vars {
    fn from(entries: [(String, Vec<Json>); N]) -> Vars {
        HashMap::from(entries).into()
    }
}

impl std::ops::Deref for Vars {
    type Target = HashMap<String, Vec<Json>>;
    fn deref(&self) -> &Self::Target {
        &self.by_id
    }
}
/// Variable set (library key, or guid when local) → the mode a node resolves it in; `None` when
/// a collection extending the set decides, as its own values are not read.
type Modes = HashMap<String, Option<String>>;

/// `{"document": ...}` for the frame `root`, with instances expanded, plus the
/// `components`, `componentSets` and `styles` the document references.
pub fn nodes(tree: &Tree, root: &str) -> Json {
    build(tree, root, false, None).unwrap_or_else(|e| panic!("{e}"))
}

/// `nodes` with each node's render input under `_r`, for `render::Svg`.
pub fn render_nodes(tree: &Tree, root: &str) -> Json {
    build(tree, root, true, None).unwrap_or_else(|e| panic!("{e}"))
}

/// Select an exact stored or expanded ID, retaining its instance overrides and geometry.
pub fn resolve_nodes(tree: &Tree, id: &str) -> Result<Json, Box<dyn std::error::Error>> {
    resolve_target(tree, id, false, None, false, None)
}

/// `resolve_nodes`, or `resolve_render_nodes` when `render`, plus the node's `ancestor_path`;
/// an instance sublayer's path continues through its expanded parents.
pub fn resolve_nodes_with_path(
    tree: &Tree,
    id: &str,
    render: bool,
) -> Result<(Json, Json), Box<dyn std::error::Error>> {
    let mut expanded = Vec::new();
    let doc = resolve_target(tree, id, render, None, false, Some(&mut expanded))?;
    let mut path = ancestor_path(tree, crate::export::root_of(id));
    path.extend(expanded);
    Ok((doc, Json::Array(path)))
}

/// A stored node's ancestors from the document down to the node itself, as `[{id, name}]`.
pub fn ancestor_path(tree: &Tree, id: &str) -> Vec<Json> {
    let mut path = Vec::new();
    let mut at = Some(id.to_owned());
    while let Some(id) = at {
        let Some(node) = tree.nodes.get(&id) else {
            break;
        };
        let name = node.get("name").map(|v| v.as_string()).unwrap_or("");
        path.push(json!({"id": id, "name": name}));
        at = parent_id(tree, &id);
    }
    path.reverse();
    path
}

/// `resolve_nodes` that stops building, with `ResponseBudget`, once the selection's JSON exceeds `bytes`.
pub fn resolve_nodes_within(
    tree: &Tree,
    id: &str,
    bytes: usize,
) -> Result<Json, Box<dyn std::error::Error>> {
    resolve_target(tree, id, false, Some(bytes), false, None)
}

/// `resolve_nodes` with renderer input, for selected-node image inspection and export.
pub fn resolve_render_nodes(tree: &Tree, id: &str) -> Result<Json, Box<dyn std::error::Error>> {
    resolve_target(tree, id, true, None, false, None)
}

/// Opt-in lossless sharing, with a separate finite construction guard before encoding.
/// `bytes` limits the compact JSON, not the larger REST representation it resolves to.
pub fn resolve_compact_nodes(
    tree: &Tree,
    id: &str,
    subtrees: bool,
    bytes: Option<usize>,
) -> Result<Json, Box<dyn std::error::Error>> {
    let data = resolve_target(tree, id, false, Some(64 * 1024 * 1024), true, None)?;
    let result = compact::encode(data, subtrees);
    if bytes.is_some_and(|limit| compact::serialized_size(&result, limit) > limit) {
        return Err(crate::FigError::new(
            crate::ErrorKind::ResponseBudget,
            "compact nodes exceeds response budget; select a smaller node or use CLI nodes",
        )
        .into());
    }
    Ok(result)
}

fn resolve_target(
    tree: &Tree,
    id: &str,
    render: bool,
    bytes: Option<usize>,
    compact: bool,
    path: Option<&mut Vec<Json>>,
) -> Result<Json, Box<dyn std::error::Error>> {
    let root = crate::export::root_of(id);
    if !tree.nodes.contains_key(root) {
        return Err(crate::FigError::new(
            crate::ErrorKind::NodeNotFound,
            format!("node {id} not found; list ids with `figlens tree <file.fig> --depth 2`"),
        )
        .into());
    }
    let budget = bytes.map(|bytes| Budget {
        target: id,
        bytes,
        used: Cell::new(0),
        inside: Cell::new(false),
        compact,
    });
    let mut doc = build(tree, root, render, budget.as_ref())?;
    if let Some(b) = budget.filter(Budget::exceeded) {
        if compact {
            return Err(crate::FigError::new(
                crate::ErrorKind::ResponseBudget,
                "compact nodes construction exceeds 64 MiB; select a smaller node",
            )
            .into());
        }
        return Err(crate::FigError::new(crate::ErrorKind::ResponseBudget, format!(
            "response exceeds {} bytes; use inspect, a scoped bundle, or CLI nodes instead of a larger MCP reply", b.bytes
        ))
        .into());
    }
    if root != id {
        // Expand the outer instance first; selecting the component's raw child loses context.
        let mut chain = Vec::new();
        if !render::find_path(&doc["document"], id, &mut chain) {
            return Err(crate::FigError::new(crate::ErrorKind::NodeNotFound, format!(
                "node {id} not found in expanded instance {root}; inspect {root} for available sublayer IDs"
            ))
            .into());
        }
        if let Some(path) = path {
            path.extend(
                chain[1..]
                    .iter()
                    .map(|n| json!({"id": n["id"], "name": n["name"].as_str().unwrap_or("")})),
            );
        }
        let selected = chain[chain.len() - 1].clone();
        doc["document"] = selected;
        handoff::select(&mut doc);
    }
    Ok(doc)
}

/// Counts each selected node's compact fields without children, `_r` or later bounds:
/// a lower bound of the selection's JSON, so exceeding it never rejects a reply that would fit.
struct Budget<'a> {
    target: &'a str,
    bytes: usize,
    used: Cell<usize>,
    /// Inside the selected node, which may be an expanded sublayer of the built root.
    inside: Cell<bool>,
    compact: bool,
}

impl Budget<'_> {
    fn exceeded(&self) -> bool {
        self.used.get() > self.bytes
    }
}

/// Library style key → its copies in this file.
pub(crate) type Styles = HashMap<String, StyleCopies>;

/// Indexed by version, as a file can hold many copies and name them from many nodes.
pub(crate) struct StyleCopies {
    /// The lowest id of all.
    first: String,
    /// Version → the lowest id with it.
    versions: HashMap<String, String>,
}

fn library_styles(tree: &Tree) -> Styles {
    library_styles_within(tree, &mut |_| true).unwrap_or_default()
}

/// `library_styles`, asking `charge` for each copy's bytes first; `None` when it refuses.
pub(crate) fn library_styles_within(
    tree: &Tree,
    charge: &mut impl FnMut(usize) -> bool,
) -> Option<Styles> {
    let mut styles: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (id, node) in tree.nodes.file_wide() {
        if let (Some(_), Some(key)) = (node.get("styleType"), node.get("key")) {
            let version = node.get("version").map_or("", |v| v.as_string());
            if !charge(256 + key.as_string().len() + version.len() + 2 * id.len()) {
                return None;
            }
            styles
                .entry(key.as_string().to_owned())
                .or_default()
                .push((id.clone(), version.to_owned()));
        }
    }
    // The map has no order; without one, equal copies would resolve differently on each run.
    let index = |mut copies: Vec<(String, String)>| {
        copies.sort_by_cached_key(|(id, _)| variable_order(id));
        let first = copies[0].0.clone();
        let mut versions = HashMap::new();
        for (id, version) in copies {
            versions.entry(version).or_insert(id);
        }
        StyleCopies { first, versions }
    };
    let styles = styles.into_iter().map(|(key, c)| (key, index(c)));
    Some(styles.collect())
}

/// The style node in this file that a `styleIdFor*` value names: a local style, or the copy of
/// a library one, of the same version when there is one.
pub(crate) fn style_id(tree: &Tree, styles: &Styles, r: &Json) -> Option<String> {
    let Some(key) = r["assetRef"]["key"].as_str() else {
        return guid(&r["guid"]).filter(|id| tree.nodes.contains_key(id));
    };
    let copies = styles.get(key)?;
    let version = r["assetRef"]["version"].as_str().unwrap_or("");
    copies
        .versions
        .get(version)
        .or(Some(&copies.first))
        .cloned()
}

/// What one build converts, copies and holds. The decoded-item limit counts a style's paints or
/// a component's layers once, however many copies are taken, and leaves room for a single layer
/// whose JSON needs gigabytes.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// `expand::kiwi_bytes` of the paints and effects copied from linked styles, all layers
    /// together.
    pub(crate) style_copies: usize,
    /// `expand::kiwi_bytes` of the stored fields of one layer.
    pub(crate) layer: usize,
    /// `expand::heap_bytes` of the JSON all layers hold at once, expanded ones included; or of
    /// the variables a file stores and those its `variables` output lists.
    pub(crate) held: usize,
    /// `expand::Bounds` of the instance expansion.
    pub(crate) expand_work: usize,
    pub(crate) expand_bytes: usize,
    /// Mode values read to list variables. Each is stored once, but ids of several library
    /// versions can name one variable.
    pub(crate) mode_values: usize,
}

pub(crate) const LIMITS: Limits = Limits {
    style_copies: 128 * 1024 * 1024,
    layer: 128 * 1024 * 1024,
    held: 2 * 1024 * 1024 * 1024,
    expand_work: 128_000_000,
    expand_bytes: 4 * 1024 * 1024 * 1024,
    // A stored value is over ten decoded items, so only repeated or empty ones come near this.
    mode_values: 10_000_000,
};

/// Like `parse::exceeded`, for limits a smaller scope stays under.
fn too_large(kind: &str, limit: usize) -> crate::FigError {
    crate::FigError::new(
        crate::ErrorKind::ParseBudget,
        format!(
            "parse budget exceeded: {kind} (limit {limit}); select a smaller node, or report this limit for review"
        ),
    )
}

/// Every node of the file needs them, so a smaller one would not help.
fn variables_too_large(limit: usize) -> crate::FigError {
    crate::parse::exceeded("estimated memory of the file's variables", limit)
}

fn held_too_large(limit: usize) -> crate::FigError {
    too_large("estimated memory of the selected layers", limit)
}

/// Whether `values`, converted together, stay under the layer limit and, on top of `held`, under
/// the memory limit; past that one the error is `over`.
fn check(
    values: &[&kiwi_schema::Value],
    held: usize,
    limits: Limits,
    over: fn(usize) -> crate::FigError,
) -> Result<(), crate::FigError> {
    let mut bytes = 0;
    for v in values {
        bytes += estimate(v, limits.layer - bytes)
            .ok_or_else(|| crate::parse::exceeded("estimated bytes of one layer", limits.layer))?;
    }
    // Few layers come near the limit, so only those are measured before they are converted.
    let left = limits.held.saturating_sub(held);
    if bytes.saturating_mul(HEAP_PER_BYTE) > left
        && values.iter().map(|v| kiwi_heap_bytes(v)).sum::<usize>() > left
    {
        return Err(over(limits.held));
    }
    Ok(())
}

/// `kiwi_bytes` of `v`; `None` when they are more than `left`.
fn estimate(v: &kiwi_schema::Value, left: usize) -> Option<usize> {
    // Every value counts at least one byte, so an estimate cut short is over too.
    let bytes = crate::expand::kiwi_bytes(v, &mut left.saturating_add(1));
    (bytes <= left).then_some(bytes)
}

/// Every visible instance under `root` expanded, those with stored children too, which REST
/// output leaves as stored.
pub(crate) fn expand_every(tree: &Tree, root: &str) -> Result<Expansion, crate::FigError> {
    let run = expand_within(tree, root, None, 0, LIMITS, true)?;
    Ok(run.expect("only an emitted budget leaves it out").0)
}

/// `root`'s instances expanded within `limits`, and the memory that takes on top of `held`;
/// `None` once they alone emit more than `emitted` bytes.
fn expand_within(
    tree: &Tree,
    root: &str,
    emitted: Option<usize>,
    held: usize,
    limits: Limits,
    over_stored: bool,
) -> Result<Option<(Expansion, usize)>, crate::FigError> {
    let run = expand_instances_held(
        tree,
        root,
        emitted,
        limits.held.saturating_sub(held),
        over_stored,
        Bounds {
            work: limits.expand_work,
            bytes: limits.expand_bytes,
            // A chain that stored children hide from REST output ends there without an error.
            depth: if over_stored {
                usize::MAX
            } else {
                crate::expand::MAX_DEPTH
            },
            // The work limit ends the run: a time limit would refuse a design on a slow computer.
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(24 * 60 * 60),
            stop: None,
        },
    );
    if run.emitted_over {
        return Ok(None);
    }
    match run.stop {
        None => Ok(Some((run.ex, run.bytes))),
        Some(Stop::Bytes) if run.held_over => Err(held_too_large(limits.held)),
        Some(Stop::Bytes) => Err(too_large(
            "estimated bytes copied while expanding instances",
            limits.expand_bytes,
        )),
        Some(Stop::Depth) => Err(crate::parse::exceeded(
            "layer depth",
            crate::expand::MAX_DEPTH,
        )),
        Some(_) => Err(too_large("steps expanding instances", limits.expand_work)),
    }
}

fn build(
    tree: &Tree,
    root: &str,
    render: bool,
    budget: Option<&Budget>,
) -> Result<Json, crate::FigError> {
    build_within(tree, root, render, budget, LIMITS)
}

fn build_within(
    tree: &Tree,
    root: &str,
    render: bool,
    budget: Option<&Budget>,
    limits: Limits,
) -> Result<Json, crate::FigError> {
    let styles = library_styles(tree);
    let mut dev_status = HashMap::new();
    let mut categories = HashMap::new();
    let mut held = 0;
    for (_, node) in tree.nodes.file_wide() {
        // Each page records the Ready for dev status of its frames and sections.
        if let Some(kiwi_schema::Value::Array(entries)) =
            node.get("handoffStatusMap").and_then(|m| m.get("entries"))
        {
            for entry in entries {
                if let (Some(id), Some(status)) = (
                    entry.get("guid").and_then(crate::guid_key),
                    entry
                        .get("handoffStatus")
                        .and_then(|s| annotations::dev_status(&to_json(s))),
                ) {
                    dev_status.insert(id, status);
                }
            }
        }
        // The document lists its annotation categories.
        if let Some(stored) = node.get("annotationCategories") {
            let over = |limit| {
                crate::parse::exceeded(
                    "estimated memory of the file's annotation categories",
                    limit,
                )
            };
            check(&[stored], held, limits, over)?;
            let stored = to_json(stored);
            held += heap_bytes(&stored);
            categories.extend(annotations::categories(&stored));
        }
    }
    let vars = variables_within(tree, &mut held, limits)?;
    // Every expansion under a selected stored root is emitted, so expansion can stop early too.
    let (ex, expanded) = if budget.is_some_and(|b| b.compact) {
        let run = expand_instances_held(
            tree,
            root,
            None,
            // `bytes` below allows no more than a fraction of `held`.
            usize::MAX,
            false,
            Bounds {
                work: 2_000_000,
                bytes: 64 * 1024 * 1024,
                depth: crate::expand::MAX_DEPTH,
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
                stop: None,
            },
        );
        if run.stop.is_some() {
            return Err(crate::FigError::new(
                crate::ErrorKind::ResponseBudget,
                "compact nodes expansion limit reached; select a smaller node",
            ));
        }
        (run.ex, run.bytes)
    } else {
        let whole = budget.filter(|b| b.target == root);
        match (
            expand_within(tree, root, whole.map(|b| b.bytes), held, limits, false)?,
            whole,
        ) {
            (Some(run), _) => run,
            (None, b) => {
                if let Some(b) = b {
                    b.used.set(b.bytes.saturating_add(1));
                }
                return Ok(Json::Null);
            }
        }
    };
    // Building, rendering and dropping the result all recurse once per layer.
    check_depth(root, |id| {
        tree.children.get(id).or_else(|| ex.children.get(id))
    })?;
    let mut b = Builder {
        tree,
        ex,
        // Expanded matrices are relative to `root`'s own space.
        base: abs_matrix(tree, root, ""),
        vars,
        styles,
        dev_status,
        render,
        budget,
        limits,
        copied: Cell::new(0),
        held: Cell::new(held + expanded),
        over: OnceCell::new(),
    };
    // Explicit variable modes are inherited from ancestors above `root` too.
    let modes = parent_id(tree, root).map_or_else(Modes::new, |p| b.context(&p));
    let document = b.node(root, None, &modes, true, None);
    if let Some(e) = b.over.take() {
        return Err(e);
    }
    if budget.is_some_and(Budget::exceeded) {
        return Ok(Json::Null);
    }
    let (mut components, mut sets, mut styles) = (Obj::new(), Obj::new(), Obj::new());
    let mut used_categories = Obj::new();
    let mut handoff = handoff::Inventory::default();
    let mut stack = vec![&document];
    while let Some(n) = stack.pop() {
        handoff.record(n);
        stack.extend(n["children"].as_array().into_iter().flatten());
        for id in n["annotations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["categoryId"].as_str())
        {
            if let (false, Some(category)) = (used_categories.contains_key(id), categories.get(id))
            {
                used_categories.insert(id.to_owned(), category.clone());
            }
        }
        if let Some(main) = n["componentId"]
            .as_str()
            .filter(|m| tree.nodes.contains_key(*m) && !components.contains_key(*m))
        {
            let Some(meta) = b.component_meta(main) else {
                break;
            };
            if let Some(set) = meta["componentSetId"]
                .as_str()
                .filter(|set| !sets.contains_key(*set))
            {
                let Some(mut s) = b.component_meta(set) else {
                    break;
                };
                s.as_object_mut().map(|s| s.remove("documentationLinks"));
                sets.insert(set.to_owned(), s);
            }
            components.insert(main.to_owned(), meta);
        }
        for id in n["styles"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, v)| v.as_str())
        {
            if styles.contains_key(id) {
                continue;
            }
            let Some(s) = b.stored(id).map(Json::Object) else {
                break;
            };
            let mut meta = json!({
                "name": s["name"],
                "styleType": s["styleType"],
                // Only library copies carry a key; a local style's key is not stored in the .fig.
                "remote": s["key"].is_string(),
                "description": s["description"].as_str().unwrap_or(""),
            });
            if s["key"].is_string() {
                meta["key"] = s["key"].clone();
            }
            styles.insert(id.to_owned(), meta);
        }
    }
    if let Some(e) = b.over.take() {
        return Err(e);
    }
    let mut result = json!({
        "document": document,
        "components": components,
        "componentSets": sets,
        "styles": styles,
        "schemaVersion": 0,
    });
    // Like `styles`: the categories the emitted annotations name, as the Plugin API reads them.
    if !used_categories.is_empty() {
        result["annotationCategories"] = used_categories.into();
    }
    // Stated once here rather than on every node's `_figlens.semantics`.
    result["_figlens"] = json!({"semantics":{"verification":"not-compared-with-figma"}});
    if let Some(summary) = handoff.finish() {
        result["_figlens"]["handoffDiagnostics"] = summary;
    }
    Ok(result)
}

fn parent_id(tree: &Tree, id: &str) -> Option<String> {
    let p = tree.nodes.get(id)?.get("parentIndex")?.get("guid")?;
    crate::guid_key(p).filter(|p| tree.nodes.contains_key(p))
}

/// Figma keeps variables and their sets, local or imported from libraries, at the top of a canvas.
/// Their reader keeps them all, so they count as `held`.
pub(crate) fn variables_within(
    tree: &Tree,
    held: &mut usize,
    limits: Limits,
) -> Result<Vars, crate::FigError> {
    let mut out = HashMap::<String, Vec<Json>>::new();
    for canvas in tree.children.get("0:0").into_iter().flatten() {
        for id in tree.children.get(canvas).into_iter().flatten() {
            let kind = tree.nodes.kind(id);
            if !kind.is_some_and(|t| t.starts_with("VARIABLE")) {
                continue;
            }
            check(&[tree.nodes[id]], *held, limits, variables_too_large)?;
            let node = to_json(tree.nodes[id]);
            let copies = 1 + usize::from(node["key"].is_string());
            *held += copies * (size_of::<Json>() + heap_bytes(&node));
            if *held > limits.held {
                return Err(variables_too_large(limits.held));
            }
            if let Some(key) = node["key"].as_str() {
                out.entry(key.to_owned()).or_default().push(node.clone());
            }
            out.entry(id.clone()).or_default().push(node);
        }
    }
    Vars::new(out, held, limits)
}

/// A local guid or library key reference, as a `Vars` key.
pub(crate) fn ref_id(r: &Json) -> Option<String> {
    r["assetRef"]["key"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| guid(&r["guid"]))
}

/// The copies `r` names, the copy of `r`'s library version first.
pub(crate) fn copies<'v>(vars: &'v Vars, r: &Json) -> Vec<&'v Json> {
    let mut list: Vec<&Json> = ref_id(r)
        .and_then(|id| vars.get(&id))
        .into_iter()
        .flatten()
        .collect();
    list.sort_by_key(|v| v["version"] != r["assetRef"]["version"]);
    list
}

/// Sets are matched by library key when they have one, since nodes may reference them either way.
pub(crate) fn set_id(vars: &Vars, r: &Json) -> Option<String> {
    let id = ref_id(r)?;
    let key = vars.get(&id).and_then(|s| s[0]["key"].as_str());
    Some(key.map_or(id, str::to_owned))
}

/// `modes` with a node's own explicit variable modes (`variableModeBySetMap`) on top.
fn with_modes(vars: &Vars, map: &Json, modes: &Modes) -> Modes {
    let mut out = modes.clone();
    for e in map["entries"].as_array().into_iter().flatten() {
        if let (Some(set), Some(mode)) = (
            set_id(vars, &e["variableSetID"]),
            guid(&e["variableModeID"]),
        ) {
            out.insert(set, Some(mode));
        }
    }
    // Last, so that an extension wins over an entry for the collection it extends.
    for e in map["entries"].as_array().into_iter().flatten() {
        let ancestors = set_id(vars, &e["variableSetID"]).and_then(|s| vars.extends.get(&s));
        out.extend(ancestors.into_iter().flatten().map(|s| (s.clone(), None)));
    }
    out
}

/// The collection that `set` extends; `None` for one that extends no other and for a variable.
pub(crate) fn extended(set: &Json) -> Option<&Json> {
    if set["type"] != "VARIABLE_SET" {
        return None;
    }
    let modes = set["variableSetModes"].as_array();
    modes
        .into_iter()
        .flatten()
        .find_map(|m| m.get("parentVariableSetId"))
        .or_else(|| set.get("backingVariableSetId"))
}

/// The color a variable binding (`colorVar`) takes in `modes`, following aliases; a set without
/// an explicit mode uses its first one by sort position. `None` keeps the cached color; `unread`
/// is set when that is because an extended collection decides the value.
fn resolve(
    vars: &Vars,
    binding: &Json,
    modes: &Modes,
    depth: u8,
    unread: &mut bool,
) -> Option<Json> {
    resolve_value(vars, binding, modes, depth, unread).filter(Json::is_object)
}

/// `resolve` for a color or number variable.
fn resolve_value(
    vars: &Vars,
    binding: &Json,
    modes: &Modes,
    depth: u8,
    unread: &mut bool,
) -> Option<Json> {
    if depth > 16 {
        return None;
    }
    copies(vars, &binding["value"]["alias"])
        .into_iter()
        .find_map(|var| {
            let set = set_id(vars, &var["variableSetID"])?;
            let mode = match modes.get(&set) {
                Some(Some(mode)) => mode.clone(),
                Some(None) => {
                    *unread = true;
                    return None;
                }
                None => {
                    let first = copies(vars, &var["variableSetID"]).first()?["variableSetModes"]
                        .as_array()?
                        .iter()
                        .min_by(|a, b| {
                            a["sortPosition"].as_str().cmp(&b["sortPosition"].as_str())
                        })?;
                    guid(&first["id"])?
                }
            };
            let data = &var["variableDataValues"]["entries"]
                .as_array()?
                .iter()
                .find(|e| guid(&e["modeID"]).as_ref() == Some(&mode))?["variableData"];
            match data["dataType"].as_str()? {
                "ALIAS" => resolve_value(vars, data, modes, depth + 1, unread),
                "COLOR" => Some(data["value"]["colorValue"].clone()),
                "FLOAT" => Some(data["value"]["floatValue"].clone()),
                _ => None,
            }
        })
}

/// Replaces the cached colors of variable-bound paints with the colors they resolve to in `modes`.
/// True when one kept its cached color because an extended collection decides it.
fn bind_paints(vars: &Vars, paints: Option<&mut Json>, modes: &Modes) -> bool {
    let mut unread = false;
    for p in paints.and_then(Json::as_array_mut).into_iter().flatten() {
        if let Some(c) = resolve(vars, &p["colorVar"], modes, 0, &mut unread) {
            // A solid paint carries its variable's alpha as the paint opacity.
            p["opacity"] = c["a"].clone();
            for ch in ["r", "g", "b"] {
                p["color"][ch] = c[ch].clone();
            }
        }
        let stops: Vec<_> = p["stopsVar"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| resolve(vars, &s["colorVar"], modes, 0, &mut unread))
            .collect();
        for (i, c) in stops.into_iter().enumerate() {
            if let (Some(c), Some(stop)) = (c, p["stops"].get_mut(i)) {
                stop["color"] = c;
            }
        }
    }
    unread
}

/// An effect's variable bindings, each with its REST name and the place of the value it sets.
pub(crate) const EFFECT_VARS: [(&str, &str, &[&str]); 5] = [
    ("colorVar", "color", &["color"]),
    ("radiusVar", "radius", &["radius"]),
    ("spreadVar", "spread", &["spread"]),
    ("xVar", "offsetX", &["offset", "x"]),
    ("yVar", "offsetY", &["offset", "y"]),
];

struct Builder<'t, 'a> {
    tree: &'t Tree<'a>,
    ex: Expansion,
    base: Mat,
    vars: Vars,
    styles: Styles,
    /// Keep each node's render input (`_r`) in the output.
    render: bool,
    budget: Option<&'t Budget<'t>>,
    /// Stored node id → REST `devStatus`.
    dev_status: HashMap<String, Json>,
    limits: Limits,
    /// Charged to `limits.style_copies` so far.
    copied: Cell<usize>,
    /// `heap_bytes` of the expansion, the finished layers and the fields of those being built.
    held: Cell<usize>,
    /// The limit this build crossed; the rest of it is then left out.
    over: OnceCell<crate::FigError>,
}

impl Builder<'_, '_> {
    /// `kiwi_bytes` of `v`; `None`, ending the build with `error`, when they are more than `left`.
    /// Asked before `v` is converted, whose JSON takes several times as much. Nothing more is
    /// measured once a limit was crossed.
    fn charge(
        &self,
        v: &kiwi_schema::Value,
        left: usize,
        error: impl FnOnce() -> crate::FigError,
    ) -> Option<usize> {
        if self.over.get().is_some() {
            return None;
        }
        let bytes = estimate(v, left);
        if bytes.is_none() {
            let _ = self.over.set(error());
        }
        bytes
    }

    /// Whether `values` can be converted together; false, ending the build, past a limit.
    fn fits(&self, values: &[&kiwi_schema::Value]) -> bool {
        if self.over.get().is_some() {
            return false;
        }
        check(values, self.held.get(), self.limits, held_too_large)
            .map_err(|e| self.over.set(e))
            .is_ok()
    }

    /// `v` converted; `None`, ending the build, past a limit.
    fn read(&self, v: &kiwi_schema::Value) -> Option<Json> {
        self.fits(&[v]).then(|| to_json(v))
    }

    /// The fields of the stored node `id`; `None` past a limit.
    fn stored(&self, id: &str) -> Option<Obj> {
        self.read(self.tree.nodes[id]).map(object)
    }

    /// Variable modes in effect at `id`: explicit modes of the node and its ancestors, inner ones
    /// winning.
    fn context(&self, id: &str) -> Modes {
        let mut chain = vec![id.to_owned()];
        while let Some(p) = parent_id(self.tree, &chain[chain.len() - 1]) {
            chain.push(p);
        }
        chain.iter().rev().fold(Modes::new(), |m, id| {
            let map = self.tree.nodes[id].get("variableModeBySetMap");
            let map = map.and_then(|map| self.read(map));
            with_modes(&self.vars, map.as_ref().unwrap_or(&Json::Null), &m)
        })
    }

    /// REST `components` / `componentSets` entry of a main component or component set.
    fn component_meta(&self, id: &str) -> Option<Json> {
        let tree = self.tree;
        // `semantics::definitions` converts those of the set too.
        let set = parent_id(tree, id).and_then(|p| tree.nodes[&p].get("componentPropDefs"));
        let read: Vec<_> = [Some(tree.nodes[id]), set].into_iter().flatten().collect();
        if !self.fits(&read) {
            return None;
        }
        let n = to_json(tree.nodes[id]);
        let description = n["description"]
            .as_str()
            .or(n["symbolDescription"].as_str())
            .unwrap_or("");
        let mut meta = json!({
            "key": n["componentKey"],
            "name": n["name"],
            "description": description,
            "remote": n["sourceLibraryKey"].is_string(),
            "documentationLinks": [],
        });
        if let Some(set) = parent_id(tree, id)
            .filter(|p| tree.nodes[p].get("isStateGroup").map(to_json) == Some(json!(true)))
        {
            meta["componentSetId"] = json!(set);
        }
        let mut evidence = json!({});
        semantics::definitions(
            tree,
            id,
            n.as_object().unwrap(),
            meta.as_object_mut().unwrap(),
            &mut evidence,
        );
        if evidence.as_object().is_some_and(|e| !e.is_empty()) {
            meta["_figlens"] = json!({"semantics":evidence});
        }
        Some(meta)
    }

    /// Counts `bytes` of JSON as held; false, ending the build, past the limit.
    fn hold(&self, bytes: usize) -> bool {
        self.held.set(self.held.get().saturating_add(bytes));
        if self.held.get() > self.limits.held {
            let _ = self.over.set(held_too_large(self.limits.held));
        }
        self.over.get().is_none()
    }

    fn release(&self, bytes: usize) {
        self.held.set(self.held.get().saturating_sub(bytes));
    }

    /// REST `styles`: style kind → the id of the style node (a library style's local copy).
    fn style_refs(&self, k: &Obj) -> Obj {
        let mut out = Obj::new();
        for (kiwi, rest) in [
            ("styleIdForText", "text"),
            ("styleIdForFill", "fill"),
            ("styleIdForStrokeFill", "stroke"),
            ("styleIdForEffect", "effect"),
            ("styleIdForGrid", "grid"),
        ] {
            if let Some(id) = style_id(self.tree, &self.styles, at(k, kiwi)) {
                out.insert(rest.into(), json!(id));
            }
        }
        out
    }

    /// Copies the font fields of the text style `r` applies into `k`: a node's own copies can
    /// be stale, and the plugin reports the style's. Inside a K-scaled instance the style's
    /// lengths take the node's `scale`.
    fn apply_text_style(&self, k: &mut Obj, r: &Obj, scale: f64) {
        let Some(style) = self
            .style_refs(r)
            .get("text")
            .and_then(Json::as_str)
            .map(|id| self.tree.nodes[id])
        else {
            return;
        };
        // The axis values belong to the font they were set on.
        if style.get("fontName").is_some() {
            k.remove("fontVariations");
        }
        for f in [
            "fontName",
            "fontVariations",
            "fontSize",
            "letterSpacing",
            "lineHeight",
        ] {
            if let Some(v) = style.get(f).and_then(|v| self.read(v)) {
                k.insert(f.into(), scaled(f, v, scale));
            }
        }
    }

    /// Copies the paints of the fill and stroke styles `k` applies into it, and those of the
    /// fill styles its text ranges and vector regions apply: the cached copies can be stale, as
    /// the font fields can, and REST reports the style's. A style's own cached color belongs to
    /// the default mode, so what is copied is resolved again in this node's `modes`.
    fn apply_paint_styles(&self, k: &mut Obj, modes: &Modes) {
        let refs = self.style_refs(k);
        for (style, field) in [("fill", "fillPaints"), ("stroke", "strokePaints")] {
            if let Some(v) = self.style_paints(&refs, style, modes, at(k, field)) {
                k.insert(field.into(), v);
            }
        }
        // Only the rows in use, since each takes a copy. REST lists no region paints, so those are
        // copied for the renderer alone.
        for (data, ids) in [
            (
                "textData",
                at(k, "textData")["characterStyleIDs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Json::as_u64)
                    .collect::<HashSet<_>>(),
            ),
            (
                "vectorData",
                at(k, "fillGeometry")
                    .as_array()
                    .filter(|_| self.render)
                    .into_iter()
                    .flatten()
                    .map(|g| g["styleID"].as_u64().unwrap_or(0))
                    .collect(),
            ),
        ] {
            for e in k
                .get_mut(data)
                .and_then(|d| d.get_mut("styleOverrideTable"))
                .and_then(Json::as_array_mut)
                .into_iter()
                .flatten()
                .filter(|e| e["styleID"].as_u64().is_some_and(|id| ids.contains(&id)))
                .filter_map(Json::as_object_mut)
            {
                let refs = self.style_refs(e);
                if let Some(v) = self.style_paints(&refs, "fill", modes, at(e, "fillPaints")) {
                    e.insert("fillPaints".into(), v);
                }
            }
        }
    }

    /// A copy of the `field` of the style `id`, counted first; `None` without one or past the limit.
    fn style_copy(&self, id: &str, field: &str) -> Option<Json> {
        let value = self.tree.nodes[id].get(field)?;
        let (copied, limit) = (self.copied.get(), self.limits.style_copies);
        let bytes = self.charge(value, limit - copied, || {
            too_large("estimated bytes copied from linked styles", limit)
        })?;
        self.copied.set(copied + bytes);
        Some(to_json(value))
    }

    /// The paints of the `kind` style in `refs` (`style_refs`), resolved in `modes`; `None` without
    /// that style. A color that an extended collection decides comes from the `stored` paint at the
    /// same place if it binds the same variables, as only that one can have its value.
    fn style_paints(&self, refs: &Obj, kind: &str, modes: &Modes, stored: &Json) -> Option<Json> {
        let id = refs.get(kind)?.as_str()?;
        let mut paints = self.style_copy(id, "fillPaints")?;
        bind_paints(&self.vars, Some(&mut paints), modes);
        let kept = |new: &Json, old: &Json| {
            let mut unread = false;
            resolve(&self.vars, &new["colorVar"], modes, 0, &mut unread).is_none()
                && unread
                && self.same_variable(&new["colorVar"], &old["colorVar"])
        };
        for (i, p) in paints.as_array_mut()?.iter_mut().enumerate() {
            let old = &stored[i];
            if kept(p, old) {
                p["color"] = old["color"].clone();
                // The variable's alpha; a paint without one is opaque.
                p["opacity"] = json!(old["opacity"].as_f64().unwrap_or(1.0));
            }
            for k in 0..p["stopsVar"].as_array().map_or(0, Vec::len) {
                if kept(&p["stopsVar"][k], &old["stopsVar"][k])
                    && let Some(color) = old["stops"][k].get("color")
                    && let Some(stop) = p["stops"].get_mut(k)
                {
                    stop["color"] = color.clone();
                }
            }
        }
        Some(paints)
    }

    /// Copies the effects of the effect style `k` applies into it, as `apply_paint_styles` does
    /// for paints. Inside a K-scaled instance their lengths take the node's `scale`. True when an
    /// extended collection decides one of their colors.
    fn apply_effect_style(&self, k: &mut Obj, modes: &Modes, scale: f64) -> bool {
        let Some(mut effects) = self
            .style_refs(k)
            .get("effect")
            .and_then(Json::as_str)
            .and_then(|id| self.style_copy(id, "effects"))
        else {
            return false;
        };
        let mut extended = false;
        let mut kept = Vec::new();
        for (i, e) in effects.as_array_mut().into_iter().flatten().enumerate() {
            // A malformed offset has no place for a bound value.
            if e.get("offset").is_some_and(|o| !o.is_object()) {
                e["offset"] = Json::Null;
            }
            for (var, _, path) in EFFECT_VARS {
                let fits = |v: &Json| match var {
                    "colorVar" => v.is_object(),
                    _ => v.is_number(),
                };
                let stored = &at(k, "effects")[i];
                let mut unread = false;
                // Unlike a paint's, an effect's color holds its variable's alpha.
                let value = resolve_value(&self.vars, &e[var], modes, 0, &mut unread);
                if let Some(v) = value.filter(fits) {
                    *path.iter().fold(&mut *e, |slot, f| &mut slot[*f]) = v;
                } else if unread
                    && self.same_variable(&e[var], &stored[var])
                    && fits(path.iter().fold(stored, |v, f| &v[*f]))
                {
                    kept.push((i, path));
                }
                extended |= unread && var == "colorVar";
            }
        }
        // The stored values are at `scale` already.
        effects = scaled("effects", effects, scale);
        for (i, path) in kept {
            let old = path.iter().fold(&at(k, "effects")[i], |v, f| &v[*f]);
            *path.iter().fold(&mut effects[i], |slot, f| &mut slot[*f]) = old.clone();
        }
        k.insert("effects".into(), effects);
        extended
    }

    /// Whether two bindings name one variable, by its guid or by its library key.
    fn same_variable(&self, a: &Json, b: &Json) -> bool {
        let ids = |binding: &Json| {
            let copies = copies(&self.vars, &binding["value"]["alias"]);
            let ids = copies.iter().filter_map(|v| guid(&v["guid"]));
            ids.collect::<HashSet<_>>()
        };
        !ids(a).is_disjoint(&ids(b))
    }

    /// The link stored in `hyperlink` as REST writes it: a link to a node the file no longer has
    /// is `{}`; `None` where `is_link` is false.
    fn hyperlink(&self, v: &Json) -> Option<Json> {
        if let Some(url) = v["url"].as_str() {
            return Some(json!({"type": "URL", "url": url}));
        }
        let id = node_guid(&v["guid"])?;
        Some(if self.tree.nodes.contains_key(&id) {
            json!({"type": "NODE", "nodeID": id})
        } else {
            json!({})
        })
    }

    /// `characterStyleOverrides`, `styleOverrideTable`, `lineTypes` and `lineIndentations`.
    /// An override entry lists the fields its kiwi entry sets; one that applies a text style
    /// lists the style's fields too.
    /// A range's linked text style is read at `scale`, as the node's own is.
    fn text_overrides(&self, k: &Obj, scale: f64, out: &mut Obj) {
        let td = at(k, "textData");
        let ids = td["characterStyleIDs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut table = Obj::new();
        // The finished node is counted whole, so the rows count here only while it is built.
        let mut rows = 0;
        // Each row starts from the node; its text data, with every row, is not read there.
        let mut base = k.clone();
        base.remove("textData");
        for e in td["styleOverrideTable"].as_array().into_iter().flatten() {
            let (Some(sid), Some(fields)) = (e["styleID"].as_u64(), e.as_object()) else {
                continue;
            };
            if !ids.iter().any(|i| i.as_u64() == Some(sid)) {
                continue;
            }
            let mut merged = base.clone();
            let mut set: Vec<&str> = Vec::new();
            let style = self
                .style_refs(fields)
                .get("text")
                .and_then(Json::as_str)
                .map(str::to_owned);
            if let Some(id) = &style {
                merged.remove("fontVariations");
                let Some(style) = self.stored(id) else {
                    return;
                };
                for (f, v) in style {
                    if !override_fields(&f).is_empty() {
                        set.extend(override_fields(&f));
                        let v = scaled(&f, v, scale);
                        merged.insert(f, v);
                    }
                }
            }
            if fields.contains_key("fontName") {
                merged.remove("fontVariations");
            }
            for (f, v) in fields {
                set.extend(override_fields(f));
                merged.insert(f.clone(), v.clone());
            }
            let full = text_style(&merged);
            let mut entry: Obj = set
                .into_iter()
                .filter_map(|f| Some((f.to_owned(), full.get(f)?.clone())))
                .collect();
            if let Some(p) = fields.get("fillPaints") {
                entry.insert("fills".into(), paints(Some(p)));
            }
            if let Some(v) = fields.get("isOverrideOverTextStyle") {
                entry.insert("isOverrideOverTextStyle".into(), v.clone());
            }
            if let Some(link) = fields.get("hyperlink").and_then(|v| self.hyperlink(v)) {
                entry.insert("hyperlink".into(), link);
            }
            if let Some(id) = style {
                entry.insert("inheritTextStyleId".into(), json!(id));
            }
            let bytes = object_bytes(&entry);
            rows += bytes;
            if !self.hold(bytes) {
                return;
            }
            table.insert(sid.to_string(), Json::Object(entry));
        }
        self.release(rows);
        let lines = td["lines"].as_array().cloned().unwrap_or_default();
        let line_type = |l: &Json| match l["lineType"].as_str() {
            Some("ORDERED_LIST") => json!("ORDERED"),
            Some("UNORDERED_LIST") => json!("UNORDERED"),
            _ => json!("NONE"),
        };
        out.insert("characterStyleOverrides".into(), Json::Array(ids));
        out.insert("styleOverrideTable".into(), Json::Object(table));
        out.insert("lineTypes".into(), lines.iter().map(line_type).collect());
        out.insert(
            "lineIndentations".into(),
            lines
                .iter()
                .map(|l| {
                    l["indentationLevel"]
                        .as_u64()
                        .map_or(json!(0), |v| json!(v))
                })
                .collect(),
        );
    }

    /// `rendered`: no ancestor hides this node or consumes it as a boolean operand;
    /// `clip`: the page region its clipping ancestors leave visible.
    fn node(
        &self,
        id: &str,
        parent: Option<&Obj>,
        modes: &Modes,
        rendered: bool,
        clip: Option<Rect>,
    ) -> Json {
        if self.budget.is_some_and(Budget::exceeded) {
            return Json::Null;
        }
        let entered = self
            .budget
            .is_some_and(|b| b.target == id && !b.inside.replace(true));
        let (kiwi, kind, name, matrix) = match self.ex.nodes.get(id) {
            Some(e) => {
                let Some(mut k) = self.stored(&e.source) else {
                    return Json::Null;
                };
                // The main's axis values belong to the main's font.
                if e.props.contains_key("fontName") {
                    k.remove("fontVariations");
                }
                k.extend(e.props.clone());
                // The text style wins over cached font fields, except on hidden sublayers,
                // which keep their overridden values (checked against the plugin sweep).
                if e.props.get("visible") != Some(&json!(false)) {
                    let style_ref = k.clone();
                    self.apply_text_style(&mut k, &style_ref, e.scale);
                }
                if let Some(s) = e.size {
                    k.insert("size".into(), json!({ "x": s.x, "y": s.y }));
                }
                (k, e.kind.clone(), e.name.clone(), self.base * e.matrix)
            }
            None => {
                let node = self.tree.nodes[id];
                let Some(mut k) = self.stored(id) else {
                    return Json::Null;
                };
                let style_ref = k.clone();
                self.apply_text_style(&mut k, &style_ref, 1.0);
                let name = at(&k, "name").as_str().unwrap_or("").to_owned();
                (k, plugin_type(node), name, abs_matrix(self.tree, id, ""))
            }
        };
        let mut kiwi = kiwi;
        let modes = with_modes(&self.vars, at(&kiwi, "variableModeBySetMap"), modes);
        self.apply_paint_styles(&mut kiwi, &modes);
        let scale = self.ex.nodes.get(id).map_or(1.0, |e| e.scale);
        let extended_effect = self.apply_effect_style(&mut kiwi, &modes, scale);
        let own_fields = object_bytes(&kiwi);
        if !self.hold(own_fields) {
            return Json::Null;
        }
        // A direct node's cached colors are already resolved in its own context; inside an
        // instance they are the main component's, so they are resolved again here.
        let mut kept_color = false;
        if self.ex.nodes.contains_key(id) {
            kept_color = extended_effect;
            for f in ["fillPaints", "strokePaints"] {
                kept_color |= bind_paints(&self.vars, kiwi.get_mut(f), &modes);
            }
        }
        let mut out = fields(&kiwi, &kind, parent);
        // Read from the stored node: a component's marks do not reach its instances or the
        // layers inside them.
        let marks = self
            .tree
            .nodes
            .get(id)
            .and_then(|n| n.get("exportSettings"));
        let exports = marks.map_or_else(Vec::new, |m| export_settings(&to_json(m)));
        if !exports.is_empty() {
            out.insert("exportSettings".into(), Json::Array(exports));
        }
        let root_parent = parent
            .is_none()
            .then(|| parent_id(self.tree, id))
            .flatten()
            .and_then(|p| self.stored(&p));
        // Kept until the node is finished, like its own fields.
        let parent_fields = root_parent.as_ref().map_or(0, object_bytes);
        if !self.hold(parent_fields) {
            return Json::Null;
        }
        if !matches!(kind.as_str(), "DOCUMENT" | "CANVAS" | "SECTION") {
            // A selected stored root still has a parent; don't alter the legacy sizing path.
            let placement = self.ex.nodes.get(id).map_or(&kiwi, |e| &e.props);
            let mut evidence =
                semantics::layout(placement, parent.or(root_parent.as_ref()), &mut out);
            // A grid frame's tracks are its own (merged kiwi); a child's span and alignment are
            // placement, kept from before a swap.
            let tracks = semantics::grid(
                &kiwi,
                placement,
                parent.or(root_parent.as_ref()),
                &mut out,
                &mut evidence,
            );
            if let Some(expanded) = self.ex.nodes.get(id) {
                evidence["instanceContext"] = json!({"instanceId": crate::export::root_of(id), "sourceNodeId": expanded.source, "state":"effective"});
            }
            if matches!(kind.as_str(), "COMPONENT" | "COMPONENT_SET") {
                semantics::definitions(self.tree, id, &kiwi, &mut out, &mut evidence);
            }
            if evidence.as_object().is_some_and(|e| !e.is_empty()) {
                out.insert("_figlens".into(), json!({"semantics":evidence}));
            }
            if let Some(tracks) = tracks {
                out.entry("_figlens".to_owned())
                    .or_insert_with(|| json!({}))["gridTracks"] = tracks;
            }
        }
        handoff::fields(&kiwi, &kind, parent.or(root_parent.as_ref()), &mut out);
        annotations::node(&kiwi, &mut out);
        if let Some(status) = self.dev_status.get(id) {
            out.insert("devStatus".into(), status.clone());
        }
        if let Some(prototype) = crate::prototype::node(self.tree, id, self.ex.nodes.get(id), &kind)
        {
            out.entry("_figlens".to_owned())
                .or_insert_with(|| json!({}))["prototype"] = prototype;
        }
        for list in out
            .get_mut("boundVariables")
            .and_then(Json::as_object_mut)
            .into_iter()
            .flat_map(|b| b.values_mut())
            .filter_map(Json::as_array_mut)
        {
            list.sort_by_cached_key(|a| variable_order(a["id"].as_str().unwrap_or("")));
        }
        if let Some(main) = out.get("componentId").and_then(Json::as_str) {
            if !self.fits(&PropDefs::stored(self.tree, main)) {
                return Json::Null;
            }
            let props = PropDefs::read(self.tree, main).map_or_else(Obj::new, |d| {
                d.resolve(at(&kiwi, "componentPropAssignments"))
            });
            if !props.is_empty() {
                out.insert("componentProperties".into(), Json::Object(props));
            }
        }
        if kind == "TEXT" {
            if let Some(link) = self.hyperlink(at(&kiwi, "hyperlink")) {
                out["style"]["hyperlink"] = link;
            }
            self.text_overrides(&kiwi, scale, &mut out);
        }
        let mut styles = self.style_refs(&kiwi);
        // A text style's own font-size and weight bindings show on the nodes that use it.
        if let Some(style) = styles.get("text").and_then(Json::as_str) {
            let Some(style) = self.stored(style) else {
                return Json::Null;
            };
            let style_bound = bound_variables(&style);
            let bound = out
                .entry("boundVariables")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            for f in ["fontSize", "fontWeight"] {
                if let (Some(v), false) = (style_bound.get(f), bound.contains_key(f)) {
                    bound.insert(f.into(), v.clone());
                }
            }
            if bound.is_empty() {
                out.remove("boundVariables");
            }
        }
        if modes.values().any(Option::is_none) {
            let (mut ids, mut unread) = (Vec::new(), false);
            for v in out.values() {
                crate::variables::aliases(v, &mut ids);
            }
            for r in ids.iter().filter_map(|id| crate::variables::reference(id)) {
                let binding = json!({ "value": { "alias": r } });
                resolve(&self.vars, &binding, &modes, 0, &mut unread);
            }
            handoff::extended_collections(unread, kept_color, &mut out);
        }
        // Frame-like nodes repeat their fill style under the legacy `fills` key.
        if let Some(fill) = styles.get("fill").filter(|_| {
            matches!(
                kind.as_str(),
                "FRAME" | "INSTANCE" | "COMPONENT" | "COMPONENT_SET"
            )
        }) {
            styles.insert("fills".into(), fill.clone());
        }
        if !styles.is_empty() {
            out.insert("styles".into(), Json::Object(styles));
        }
        out.insert("id".into(), json!(id));
        out.insert("name".into(), json!(name));
        out.insert("type".into(), json!(kind));
        if at(&kiwi, "size").is_object() {
            let s = vec2(at(&kiwi, "size"));
            let (o, b) = (matrix.origin(s), matrix.bbox(s));
            out.insert(
                "absoluteBoundingBox".into(),
                json!({ "x": o.x, "y": o.y, "width": b.x, "height": b.y }),
            );
        }
        if let Some(b) = self.budget.filter(|b| b.inside.get()) {
            b.used
                .set(b.used.get() + serde_json::to_vec(&out).map_or(0, |v| v.len()));
        }
        out.insert("_r".into(), render_input(&kiwi, matrix));
        let mut node = Json::Object(out);
        if !self.hold(size_of::<Json>() + heap_bytes(&node)) {
            return Json::Null;
        }
        let shown = rendered
            && node["visible"] != json!(false)
            && kiwi.get("opacity").and_then(Json::as_f64) != Some(0.0);
        // An open path has no inside: Figma draws its stroke centered whatever its alignment says.
        // Decoding the outline is left out for a node nothing draws.
        if (shown || self.render) && render::open_stroke(self.tree, &node) {
            node["_r"]["strokeAlign"] = json!("CENTER");
        }
        let base = shown
            .then(|| render::base_bounds(self.tree, &node))
            .flatten();
        let own = base.map(|b| render::grow_by_effects(&node, b));
        let (clips, own_box) = (
            node["clipsContent"] == json!(true),
            render::box_bounds(&node),
        );
        // Children of a clipping box see only the part of it their ancestors leave visible.
        let (kids_clip, clipped_away) = match (clips, own_box) {
            (true, Some(b)) => match clip {
                Some(c) => render::intersect(c, b).map_or((None, true), |r| (Some(r), false)),
                None => (Some(b), false),
            },
            _ => (clip, false),
        };
        let children = self
            .tree
            .children
            .get(id)
            .or_else(|| self.ex.children.get(id));
        let mut bounds = own;
        // Bounds no ancestor clips: a filter must see content its ancestors cut away.
        let mut kids_ub = None;
        if let Some(children) = children {
            let kids_shown = shown && kind != "BOOLEAN_OPERATION" && !clipped_away;
            let mut kids_clip = kids_clip;
            let mut list: Vec<Json> = Vec::new();
            for c in children {
                let mut child = self.node(c, Some(&kiwi), &modes, kids_shown, kids_clip);
                // A mask draws nothing itself and limits the siblings above it to its shape.
                if let Some(m) = child.as_object_mut().and_then(|o| o.remove("_mask")) {
                    let m = render::render_bounds(&json!({ "absoluteRenderBounds": m }));
                    kids_clip = match (kids_clip, m) {
                        (Some(c), Some(m)) => render::intersect(c, m).or(Some([0.0; 4])),
                        (c, m) => m.or(c),
                    };
                }
                list.push(child);
            }
            for c in &list {
                bounds = render::union(bounds, render::render_bounds(c));
                kids_ub = render::union(kids_ub, render::rect_of(&c["_r"]["ub"]));
            }
            node["children"] = Json::Array(list);
        }
        if entered {
            self.budget.unwrap().inside.set(false);
        }
        // Only rendering reads these; `_r` is dropped otherwise.
        if self.render {
            if clips {
                kids_ub = kids_ub
                    .zip(own_box)
                    .and_then(|(k, b)| render::intersect(k, b));
            }
            node["_r"]["fb"] = render::rect_json(render::union(base, kids_ub));
            node["_r"]["ub"] = render::rect_json(render::union(own, kids_ub));
        }
        let bounds = match clip {
            Some(c) => bounds.and_then(|b| render::intersect(b, c)),
            None => bounds,
        };
        if kind == "CANVAS" {
            node.as_object_mut()
                .map(|o| o.remove("absoluteRenderBounds"));
        } else if node["isMask"] == json!(true) {
            node["_mask"] = render::rect_json(own.or(bounds));
            node["absoluteRenderBounds"] = Json::Null;
        } else {
            node["absoluteRenderBounds"] = render::rect_json(bounds);
        }
        if shown && bounds.is_some() {
            let diagnostics = render::diagnostics(self.tree, &node);
            if !diagnostics.is_empty() {
                if node.get("_figlens").is_none() {
                    node["_figlens"] = json!({});
                }
                node["_figlens"]["renderDiagnostics"] = json!(diagnostics);
            }
        }
        if !self.render {
            let input = node.as_object_mut().and_then(|o| o.remove("_r"));
            self.release(input.as_ref().map_or(0, heap_bytes));
        }
        self.release(own_fields + parent_fields);
        node
    }
}

/// Per-side stroke weights in the REST shape, when the node sets them independently. A side
/// the `.fig` leaves out is 0: its saved stroke geometry draws nothing there.
fn individual_stroke_weights(k: &Obj) -> Option<Json> {
    (k.get("borderStrokeWeightsIndependent") == Some(&json!(true))).then(|| {
        let side = |s: &str| {
            k.get(&format!("border{s}Weight"))
                .and_then(Json::as_f64)
                .unwrap_or(0.0)
        };
        json!({ "top": side("Top"), "right": side("Right"), "bottom": side("Bottom"), "left": side("Left") })
    })
}

/// REST `strokeCap`; only the two line arrows are stored under another name.
fn stroke_cap(kiwi: &str) -> &str {
    match kiwi {
        "ARROW_LINES" => "LINE_ARROW",
        "ARROW_EQUILATERAL" => "TRIANGLE_ARROW",
        other => other,
    }
}

/// REST `exportSettings`: the exports the designer marked on the node.
fn export_settings(stored: &Json) -> Vec<Json> {
    stored
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let format = match e["imageType"].as_str()? {
                "JPEG" => "JPG",
                other => other,
            };
            let c = &e["constraint"];
            let kind = match c["type"].as_str() {
                Some("CONTENT_WIDTH") => "WIDTH",
                Some("CONTENT_HEIGHT") => "HEIGHT",
                _ => "SCALE",
            };
            Some(json!({
                "suffix": e["suffix"].as_str().unwrap_or(""),
                "format": format,
                "constraint": { "type": kind, "value": c["value"].as_f64().unwrap_or(1.0) },
            }))
        })
        .collect()
}

/// Whether `arcData` is the default of an ellipse: a full turn from 0 without a hole.
pub(crate) fn is_full_ellipse(arc: &Json) -> bool {
    let is = |field: &str, v: f64| (arc[field].as_f64().unwrap_or(0.0) - v).abs() < 1e-5;
    is("startingAngle", 0.0) && is("endingAngle", std::f64::consts::TAU) && is("innerRadius", 0.0)
}

/// What `render` needs of a node beyond its REST fields, with its page transform.
fn render_input(k: &Obj, matrix: Mat) -> Json {
    let text = at(k, "textData");
    json!({
        "m": render::mat_json(matrix),
        "size": at(k, "size"),
        "fillGeometrySize": k.get("fillGeometrySize").unwrap_or(at(k, "size")),
        "strokeGeometrySize": k.get("strokeGeometrySize").unwrap_or(at(k, "size")),
        "fillPaints": at(k, "fillPaints"),
        "strokePaints": at(k, "strokePaints"),
        "fillGeometry": at(k, "fillGeometry"),
        "vectorStyles": at(k, "vectorData")["styleOverrideTable"],
        "strokeGeometry": at(k, "strokeGeometry"),
        "strokeWeight": at(k, "strokeWeight"),
        "strokeAlign": at(k, "strokeAlign"),
        "dashPattern": at(k, "dashPattern"),
        "effects": at(k, "effects"),
        "glyphs": at(k, "derivedTextData")["glyphs"],
        "truncationStartIndex": at(k, "derivedTextData")["truncationStartIndex"],
        "characterStyleIDs": text["characterStyleIDs"],
        "styleOverrideTable": text["styleOverrideTable"],
    })
}

fn object(v: Json) -> Obj {
    match v {
        Json::Object(m) => m,
        _ => Obj::new(),
    }
}

/// `k[field]` without the panic `Map` indexing has on a missing key.
fn at<'a>(k: &'a Obj, field: &str) -> &'a Json {
    k.get(field).unwrap_or(&Json::Null)
}

fn vec2(v: &Json) -> Vec2 {
    Vec2 {
        x: v["x"].as_f64().unwrap_or(0.0),
        y: v["y"].as_f64().unwrap_or(0.0),
    }
}

pub(crate) fn guid(v: &Json) -> Option<String> {
    Some(format!(
        "{}:{}",
        v["sessionID"].as_u64()?,
        v["localID"].as_u64()?
    ))
}

/// Whether a stored `hyperlink` is a URL or names a node: not a cleared one (`{}`), nor a form
/// REST does not document.
fn is_link(v: &Json) -> bool {
    v["url"].is_string() || node_guid(&v["guid"]).is_some()
}

/// `guid`, except Figma's unset id (`u32::MAX` twice), which names no node (an
/// `overriddenSymbolID` holding it means not swapped), and out-of-range parts.
pub(crate) fn node_guid(v: &Json) -> Option<String> {
    let id = guid(v)?;
    let session = v["sessionID"].as_u64()?;
    let local = v["localID"].as_u64()?;
    (session <= u32::MAX as u64 && local <= u32::MAX as u64 && id != "4294967295:4294967295")
        .then_some(id)
}

/// The definition fields REST `componentProperties` reads for instances of one main, converted
/// once: its own `componentPropDefs` and `variantPropSpecs`, and its component set's
/// `componentPropDefs` (variants define their properties there and point at them).
pub(crate) struct PropDefs {
    own: Json,
    specs: Json,
    set: Json,
}

impl PropDefs {
    /// The fields of `main`, `None` when it is not in the file.
    pub(crate) fn read(tree: &Tree, main: &str) -> Option<PropDefs> {
        let m = tree.nodes.get(main)?;
        let field = |n: &kiwi_schema::Value, f: &str| n.get(f).map_or(Json::Null, to_json);
        Some(PropDefs {
            own: field(m, "componentPropDefs"),
            specs: field(m, "variantPropSpecs"),
            set: parent_id(tree, main)
                .map_or(Json::Null, |p| field(tree.nodes[&p], "componentPropDefs")),
        })
    }

    /// What `read` converts, as stored.
    fn stored<'a>(tree: &'a Tree, main: &str) -> Vec<&'a kiwi_schema::Value<'a>> {
        let set = parent_id(tree, main);
        let own = tree.nodes.get(main);
        [
            own.and_then(|n| n.get("componentPropDefs")),
            own.and_then(|n| n.get("variantPropSpecs")),
            set.and_then(|p| tree.nodes[&p].get("componentPropDefs")),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// `crate::expand::kiwi_bytes` of what `read` converts, estimated without converting it.
    pub(crate) fn bytes(tree: &Tree, main: &str, left: &mut usize) -> usize {
        use crate::expand::kiwi_bytes;
        let field = |n: &kiwi_schema::Value, f: &str, left: &mut usize| {
            n.get(f).map_or(0, |v| kiwi_bytes(v, left))
        };
        tree.nodes.get(main).map_or(0, |m| {
            field(m, "componentPropDefs", left)
                + field(m, "variantPropSpecs", left)
                + parent_id(tree, main)
                    .map_or(0, |p| field(tree.nodes[&p], "componentPropDefs", left))
        })
    }

    /// REST `componentProperties` of an instance whose `componentPropAssignments` are
    /// `assignments` (a later entry wins per definition): variant values from the main's name
    /// specs, other properties from the assignments or the definition's default.
    pub(crate) fn resolve(&self, assignments: &Json) -> Obj {
        self.resolve_with(assignments, |_, _| true)
            .expect("an unbounded resolution never stops")
    }

    /// `resolve`, showing `before` each lookup GUID, then each resolved definition with its
    /// chosen assignment (or variant spec), before copying them; `None` once it refuses.
    /// Many definitions can share one parent, so each copy is paid where it is made.
    pub(crate) fn resolve_with(
        &self,
        assignments: &Json,
        mut before: impl FnMut(&Json, Option<&Json>) -> bool,
    ) -> Option<Obj> {
        let mut out = Obj::new();
        let mut set_defs = HashMap::new();
        for d in self.set.as_array().into_iter().flatten() {
            if !before(&d["id"], None) {
                return None;
            }
            if let Some(id) = guid(&d["id"]) {
                set_defs.insert(id, d);
            }
        }
        let mut assigned = HashMap::new();
        for a in assignments.as_array().into_iter().flatten() {
            if !before(&a["defID"], None) {
                return None;
            }
            if let Some(id) = guid(&a["defID"]) {
                assigned.insert(id, a);
            }
        }
        for own in self.own.as_array().into_iter().flatten() {
            if !before(&own["id"], Some(&own["parentPropDefId"])) {
                return None;
            }
            let def = semantics::resolve_definition(own, &set_defs);
            let (Some(def_id), Some(own_id)) = (guid(&def["id"]), guid(&own["id"])) else {
                continue;
            };
            let kind = match def["type"].as_str() {
                Some("BOOL") => "BOOLEAN",
                Some("VARIANT") | None => continue,
                Some(other) => other,
            };
            let chosen = assigned.get(&own_id).or(assigned.get(&def_id)).copied();
            if !before(def, chosen) {
                return None;
            }
            let value = chosen.and_then(prop_value).or_else(|| prop_value(def));
            let mut prop = json!({ "type": kind, "value": value });
            if let Some(list) = def["preferredValues"]["instanceSwapValues"].as_array() {
                prop["preferredValues"] = list
                    .iter()
                    .map(|v| json!({ "type": v["type"], "key": v["key"] }))
                    .collect();
            }
            out.insert(
                format!("{}#{def_id}", def["name"].as_str().unwrap_or("")),
                prop,
            );
        }
        for spec in self.specs.as_array().into_iter().flatten() {
            if !before(&spec["propDefId"], None) {
                return None;
            }
            if let Some(def) = guid(&spec["propDefId"]).and_then(|id| set_defs.get(&id)) {
                if !before(def, Some(spec)) {
                    return None;
                }
                out.insert(
                    def["name"].as_str().unwrap_or("").to_owned(),
                    json!({ "value": spec["value"], "type": "VARIANT", "boundVariables": {} }),
                );
            }
        }
        Some(out)
    }
}

/// Visual, text and auto-layout fields of one node; `parent` is the parent's kiwi object.
fn fields(k: &Obj, kind: &str, parent: Option<&Obj>) -> Obj {
    let mut out = Obj::new();
    let mut put = |name: &str, v: Json| {
        out.insert(name.into(), v);
    };
    let num = |name: &str| k.get(name).and_then(Json::as_f64);
    let text = |name: &str| k.get(name).and_then(Json::as_str);

    if k.get("visible") == Some(&json!(false)) {
        put("visible", json!(false));
    }
    if let Some(o) = num("opacity").filter(|o| *o < 1.0) {
        put("opacity", json!(o));
    }
    put("fills", paints(k.get("fillPaints")));
    put("strokes", paints(k.get("strokePaints")));
    // Pages and sections are not composited, so REST gives them no blend mode or effects.
    if !matches!(kind, "SECTION" | "CANVAS") {
        put(
            "blendMode",
            k.get("blendMode").cloned().unwrap_or(json!("PASS_THROUGH")),
        );
        put(
            "effects",
            k.get("effects")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .map(effect)
                .collect(),
        );
    }
    let t = at(k, "transform");
    let rotation = t["m10"]
        .as_f64()
        .unwrap_or(0.0)
        .atan2(t["m00"].as_f64().unwrap_or(1.0));
    if rotation != 0.0 {
        put("rotation", json!(rotation));
    }
    if k.get("mask") == Some(&json!(true)) {
        put("isMask", json!(true));
        let outline = text("maskType") == Some("OUTLINE");
        put("maskType", json!(if outline { "VECTOR" } else { "ALPHA" }));
    }
    let bound = bound_variables(k);
    if !bound.is_empty() {
        put("boundVariables", Json::Object(bound));
    }
    for name in ["strokeWeight", "strokeAlign"] {
        if let Some(v) = k.get(name) {
            put(name, v.clone());
        }
    }
    if let Some(sides) = individual_stroke_weights(k) {
        put("individualStrokeWeights", sides);
    }
    if let Some(dashes) = k.get("dashPattern").filter(|d| **d != json!([])) {
        put("strokeDashes", dashes.clone());
    }
    if let Some(cap) = text("strokeCap").filter(|c| *c != "NONE") {
        put("strokeCap", json!(stroke_cap(cap)));
    }
    if let Some(arc) = k
        .get("arcData")
        .filter(|a| kind == "ELLIPSE" && !is_full_ellipse(a))
    {
        put("arcData", arc.clone());
    }
    // With independent corners the four radii win over cornerRadius; equal ones are reported as one.
    let mut radius = num("cornerRadius");
    if k.get("rectangleCornerRadiiIndependent") == Some(&json!(true)) {
        let radii: Vec<f64> = ["TopLeft", "TopRight", "BottomRight", "BottomLeft"]
            .iter()
            .map(|c| num(&format!("rectangle{c}CornerRadius")).unwrap_or(0.0))
            .collect();
        if radii.iter().any(|x| *x != radii[0]) {
            put("rectangleCornerRadii", json!(radii));
            radius = None;
        } else {
            radius = Some(radii[0]);
        }
    }
    let rounds = !matches!(kind, "ELLIPSE" | "BOOLEAN_OPERATION");
    if let Some(r) = radius.filter(|r| *r > 0.0 && rounds) {
        put("cornerRadius", json!(r));
    }
    if let Some(masked) = k.get("frameMaskDisabled").and_then(Json::as_bool) {
        put("clipsContent", json!(!masked && kind != "GROUP"));
    }
    if kind == "INSTANCE" {
        let main = k
            .get("overriddenSymbolID")
            .and_then(node_guid)
            .or_else(|| guid(&k.get("symbolData")?["symbolID"]));
        put("componentId", json!(main));
    }

    let mode = text("stackMode").filter(|m| *m != "NONE");
    let parent_mode = parent
        .and_then(|p| p.get("stackMode")?.as_str())
        .filter(|m| *m != "NONE");
    if let Some(mode) = mode {
        put("layoutMode", json!(mode));
        if mode != "GRID" {
            let wrap = text("stackWrap") == Some("WRAP");
            put("layoutWrap", json!(if wrap { "WRAP" } else { "NO_WRAP" }));
        }
    }
    // Defaults (AUTO sizing, MIN alignment) are left out, as the plugin does; grids have no flex fields.
    if mode.is_some_and(|m| m != "GRID") {
        if let Some(v) = num("stackSpacing").filter(|v| *v != 0.0) {
            put("itemSpacing", json!(v));
        }
        for (kiwi, rest) in [
            ("stackPrimaryAlignItems", "primaryAxisAlignItems"),
            ("stackCounterAlignItems", "counterAxisAlignItems"),
        ] {
            let align = match text(kiwi) {
                Some("SPACE_EVENLY") => "SPACE_BETWEEN",
                Some(other) if other != "MIN" => other,
                _ => continue,
            };
            put(rest, json!(align));
        }
    }
    if mode.is_some() {
        // The plugin leaves out zero padding.
        for (kiwi, rest) in [
            ("stackHorizontalPadding", "paddingLeft"),
            ("stackPaddingRight", "paddingRight"),
            ("stackVerticalPadding", "paddingTop"),
            ("stackPaddingBottom", "paddingBottom"),
        ] {
            if let Some(v) = num(kiwi).filter(|v| *v != 0.0) {
                put(rest, json!(v));
            }
        }
        if !hugs_primary(text("stackPrimarySizing")) {
            put("primaryAxisSizingMode", json!("FIXED"));
        }
        if !hugs_counter(text("stackCounterSizing")) {
            put("counterAxisSizingMode", json!("FIXED"));
        }
    }
    if mode.is_some() || parent_mode.is_some() {
        let sizing = |horizontal: bool| {
            // On the parent's primary axis a child fills by growing, on the counter axis by stretching.
            if let Some(pm) = parent_mode {
                // A grid counts as horizontal here.
                let fills = if (pm != "VERTICAL") == horizontal {
                    num("stackChildPrimaryGrow").unwrap_or(0.0) > 0.0
                } else {
                    text("stackChildAlignSelf") == Some("STRETCH")
                };
                if fills {
                    return "FILL";
                }
            }
            let hug = match mode {
                // A grid's primary axis is horizontal.
                Some(m) if (m != "VERTICAL") == horizontal => {
                    hugs_primary(text("stackPrimarySizing"))
                }
                Some(_) => hugs_counter(text("stackCounterSizing")),
                None => match text("textAutoResize") {
                    Some("WIDTH_AND_HEIGHT") => true,
                    Some("HEIGHT") => !horizontal,
                    _ => false,
                },
            };
            if hug { "HUG" } else { "FIXED" }
        };
        put("layoutSizingHorizontal", json!(sizing(true)));
        put("layoutSizingVertical", json!(sizing(false)));
    }
    // The plugin writes only the non-default value.
    if parent_mode.is_some() && text("stackPositioning") == Some("ABSOLUTE") {
        put("layoutPositioning", json!("ABSOLUTE"));
    }

    if kind == "TEXT" {
        put("characters", at(k, "textData")["characters"].clone());
        put("style", text_style(k));
    }
    out
}

/// Kiwi leaves out the default sizing: hug on the primary axis, fixed on the counter axis.
fn hugs_primary(sizing: Option<&str>) -> bool {
    sizing != Some("FIXED")
}

fn hugs_counter(sizing: Option<&str>) -> bool {
    sizing.is_some_and(|s| s != "FIXED")
}

fn text_style(k: &Obj) -> Json {
    let size = at(k, "fontSize").as_f64().unwrap_or(0.0);
    let font = at(k, "fontName");
    let font_style = font["style"].as_str().unwrap_or("");
    let mut style = json!({
        "fontFamily": font["family"],
        "fontPostScriptName": font["postscript"],
        "fontStyle": font_style,
        "fontWeight": declared_weight(k, font).unwrap_or_else(|| font_weight(font_style)),
        "fontSize": size,
        "textAlignHorizontal": k.get("textAlignHorizontal").unwrap_or(&json!("LEFT")),
        "textAlignVertical": k.get("textAlignVertical").unwrap_or(&json!("TOP")),
        "letterSpacing": 0.0,
    });
    if let Some(r) = k.get("textAutoResize").filter(|r| *r != "NONE") {
        style["textAutoResize"] = r.clone();
    }
    if let Some(d) = k.get("textDecoration").filter(|d| *d != "NONE") {
        style["textDecoration"] = d.clone();
    }
    if at(k, "textTruncation") == "ENDING" {
        style["textTruncation"] = json!("ENDING");
        if let Some(m) = k.get("maxLines") {
            style["maxLines"] = m.clone();
        }
    }
    let px = |v: &Json, percent_of_size: bool| {
        let value = v["value"].as_f64().unwrap_or(0.0);
        match v["units"].as_str() {
            Some("PIXELS") => Some(value),
            Some("PERCENT") if percent_of_size => Some(value * size / 100.0),
            Some("RAW") => Some(value * size),
            _ => None,
        }
    };
    if let Some(ls) = px(at(k, "letterSpacing"), true) {
        style["letterSpacing"] = json!(ls);
    }
    // Percent line heights are of the font's own line height, which the layout stores.
    let font_line = at(k, "derivedTextData")["fontMetaData"][0]["fontLineHeight"]
        .as_f64()
        .map(|f| f * size);
    let lh = at(k, "lineHeight");
    let px = match lh["units"].as_str() {
        Some("PERCENT") => font_line.map(|f| f * lh["value"].as_f64().unwrap_or(100.0) / 100.0),
        _ => px(lh, false),
    };
    if let Some(px) = px {
        style["lineHeightPx"] = json!(px);
        // Figma works these out in f32; matching its rounding keeps the values identical.
        let percent = |ratio: f64| f64::from(ratio as f32 * 100.0);
        if lh["units"] == "PERCENT" {
            style["lineHeightPercent"] = lh["value"].clone();
            style["lineHeightUnit"] = json!("INTRINSIC_%");
        } else {
            if let Some(f) = font_line {
                style["lineHeightPercent"] = json!(percent(px / f));
            }
            if size > 0.0 {
                style["lineHeightPercentFontSize"] = json!(percent(px / size));
            }
            style["lineHeightUnit"] = json!("PIXELS");
        }
    }
    let flags: Obj = [
        ("fontVariantNumericFigure", "LINING", "LNUM"),
        ("fontVariantNumericFigure", "OLDSTYLE", "ONUM"),
        ("fontVariantNumericSpacing", "TABULAR", "TNUM"),
        ("fontVariantNumericSpacing", "PROPORTIONAL", "PNUM"),
    ]
    .into_iter()
    .filter(|(field, value, _)| at(k, field) == *value)
    .map(|(_, _, flag)| (flag.to_owned(), json!(1.0)))
    .collect();
    if !flags.is_empty() {
        style["opentypeFlags"] = Json::Object(flags);
    }
    style
}

/// REST fields that a kiwi text field sets, as the plugin lists them in `styleOverrideTable`.
fn override_fields(kiwi: &str) -> &'static [&'static str] {
    const LINE: [&str; 5] = [
        "fontSize",
        "lineHeightPx",
        "lineHeightPercent",
        "lineHeightPercentFontSize",
        "lineHeightUnit",
    ];
    match kiwi {
        "fontName" => &[
            "fontFamily",
            "fontPostScriptName",
            "fontStyle",
            "fontWeight",
        ],
        "fontVariations" => &["fontWeight"],
        "fontSize" => &LINE,
        "lineHeight" => &LINE[1..],
        "letterSpacing" => &["letterSpacing"],
        "textDecoration" => &["textDecoration"],
        "textAutoResize" => &["textAutoResize"],
        "textTruncation" => &["textTruncation"],
        "maxLines" => &["maxLines"],
        _ => &[],
    }
}

/// The weight a text is set in: its variable font's weight axis, else the weight `font`
/// declares, as the text's own saved layout records it. A missing weight, or 0, is skipped.
fn declared_weight(k: &Obj, font: &Json) -> Option<u32> {
    const WGHT: u64 = u32::from_be_bytes(*b"wght") as u64;
    let axis = at(k, "fontVariations")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["axisTag"].as_u64() == Some(WGHT))
        .filter_map(|v| v["value"].as_f64());
    let layout = at(k, "derivedTextData")["fontMetaData"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| ["family", "style"].iter().all(|f| m["key"][f] == font[f]))
        .filter_map(|m| m["fontWeight"].as_f64());
    axis.chain(layout)
        .map(|w| w.round() as u32)
        .find(|w| *w > 0)
}

/// CSS-style weight from a font style name such as "SemiBold Italic", for a text whose layout
/// does not record its font's weight.
fn font_weight(style: &str) -> u32 {
    let s = style.to_lowercase().replace([' ', '-'], "");
    [
        ("thin", 100),
        ("extralight", 200),
        ("ultralight", 200),
        ("light", 300),
        ("medium", 500),
        ("semibold", 600),
        ("demibold", 600),
        ("extrabold", 800),
        ("ultrabold", 800),
        ("bold", 700),
        ("black", 900),
        ("heavy", 900),
    ]
    .into_iter()
    .find(|(name, _)| s.contains(name))
    .map_or(400, |(_, w)| w)
}

pub(crate) fn paints(list: Option<&Json>) -> Json {
    list.and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(paint)
        .collect()
}

/// REST id of a variable reference: `VariableID:<guid>` when local, `VariableID:<key>/<version>` from a library.
pub(crate) fn variable_id(r: &Json) -> Option<String> {
    let lib = &r["assetRef"];
    match (lib["key"].as_str(), lib["version"].as_str()) {
        (Some(key), Some(version)) => Some(format!("VariableID:{key}/{version}")),
        _ => guid(&r["guid"]).map(|g| format!("VariableID:{g}")),
    }
}

/// The plugin's order of bound variables: library ones by key, then local ones by numeric guid.
/// Plain node ids sort by the same numbers.
pub(crate) fn variable_order(id: &str) -> (bool, String, u64, u64) {
    let id = id.trim_start_matches("VariableID:");
    if let Some((key, _)) = id.split_once('/') {
        return (false, key.to_owned(), 0, 0);
    }
    let (s, l) = id.split_once(':').unwrap_or(("", ""));
    (
        true,
        String::new(),
        s.parse().unwrap_or(0),
        l.parse().unwrap_or(0),
    )
}

/// `{type: VARIABLE_ALIAS, id}` for a kiwi variable binding (`colorVar`, `variableData`).
pub(crate) fn alias(binding: &Json) -> Option<Json> {
    if binding["dataType"] != "ALIAS" {
        return None;
    }
    let id = variable_id(&binding["value"]["alias"])?;
    Some(json!({ "type": "VARIABLE_ALIAS", "id": id }))
}

/// The aliases bound on an effect (or a paint's color), each with its REST name. A blur has only a
/// radius to bind: one that was a shadow can keep the bindings of its other values.
fn effect_vars(e: &Json) -> impl Iterator<Item = (&'static str, Json)> + '_ {
    let blur = e["type"].as_str().is_some_and(|t| t.ends_with("_BLUR"));
    EFFECT_VARS
        .iter()
        .filter(move |(_, name, _)| !blur || *name == "radius")
        .filter_map(|(var, name, _)| Some((*name, alias(&e[*var])?)))
}

/// Aliases bound anywhere in a paint or effect list (colors, gradient stops, an effect's lengths),
/// each once.
fn paint_aliases(list: Option<&Json>) -> Vec<Json> {
    let mut out: Vec<Json> = Vec::new();
    // A set keeps thousands of distinct aliases linear; `out` keeps first-seen order.
    let mut seen = std::collections::HashSet::new();
    for p in list.and_then(Json::as_array).into_iter().flatten() {
        let stops = p["stopsVar"].as_array().into_iter().flatten();
        for a in effect_vars(p)
            .map(|(_, a)| a)
            .chain(stops.filter_map(|s| alias(&s["colorVar"])))
        {
            if seen.insert(a.to_string()) {
                out.push(a);
            }
        }
    }
    out
}

/// The value of a property assignment or definition: its typed `varValue`, else `value` / `initialValue`.
fn prop_value(a: &Json) -> Option<Json> {
    prop_value_source(a).map(|(value, _)| value)
}

fn prop_value_source(a: &Json) -> Option<(Json, &'static str)> {
    let typed = &a["varValue"]["value"];
    let plain = if a["value"].is_object() {
        &a["value"]
    } else {
        &a["initialValue"]
    };
    for (v, source) in [
        (typed, "varValue.value"),
        (
            plain,
            if a["value"].is_object() {
                "value"
            } else {
                "initialValue"
            },
        ),
    ] {
        if let Some(b) = v["boolValue"].as_bool() {
            return Some((json!(b), source));
        }
        if let Some(s) = v["textDataValue"]["characters"].as_str() {
            return Some((json!(s), source));
        }
        if let Some(s) = v["textValue"]["characters"]
            .as_str()
            .or(v["textValue"].as_str())
        {
            return Some((json!(s), source));
        }
        if let Some(id) = guid(&v["symbolIdValue"]["guid"]).or_else(|| guid(&v["guidValue"])) {
            return Some((json!(id), source));
        }
    }
    None
}

/// REST `boundVariables` of a node: paint, effect and field (`variableConsumptionMap`) bindings.
pub(crate) fn bound_variables(k: &Obj) -> Obj {
    let mut out = Obj::new();
    let text_fills: Json = at(k, "textData")["styleOverrideTable"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["fillPaints"].as_array())
        .flatten()
        .cloned()
        .collect();
    let lists = [
        ("fills", paint_aliases(k.get("fillPaints"))),
        ("strokes", paint_aliases(k.get("strokePaints"))),
        ("effects", paint_aliases(k.get("effects"))),
        ("textRangeFills", paint_aliases(Some(&text_fills))),
    ];
    for (name, list) in lists {
        if !list.is_empty() {
            out.insert(name.into(), Json::Array(list));
        }
    }
    // Newer files keep field bindings in parameterConsumptionMap; it supersedes the older map.
    let map = ["parameterConsumptionMap", "variableConsumptionMap"]
        .into_iter()
        .find_map(|m| k.get(m))
        .unwrap_or(&Json::Null);
    let entries = map["entries"].as_array().into_iter().flatten();
    for e in entries {
        let data = &e["variableData"];
        // A font-style binding wraps its weight variable.
        let a = alias(data).or_else(|| alias(&data["value"]["fontStyleValue"]["asFloat"]));
        let (Some(field), Some(a)) = (e["variableField"].as_str(), a) else {
            continue;
        };
        let (name, value) = match field {
            "STACK_SPACING" => ("itemSpacing", a),
            "STACK_PADDING_TOP" => ("paddingTop", a),
            "STACK_PADDING_BOTTOM" => ("paddingBottom", a),
            "STACK_PADDING_LEFT" => ("paddingLeft", a),
            "STACK_PADDING_RIGHT" => ("paddingRight", a),
            "OPACITY" => ("opacity", a),
            // Text fields can vary by character range, so REST lists them.
            "FONT_SIZE" => ("fontSize", json!([a])),
            "FONT_STYLE" => ("fontWeight", json!([a])),
            corner if corner.starts_with("RECTANGLE_") => {
                out.entry("rectangleCornerRadii")
                    .or_insert_with(|| json!({}))[corner] = a;
                continue;
            }
            _ => continue,
        };
        out.insert(name.into(), value);
    }
    out
}

fn effect(e: &Json) -> Json {
    let kind = match e["type"].as_str().unwrap_or("") {
        "FOREGROUND_BLUR" => "LAYER_BLUR",
        other => other,
    };
    let mut out =
        json!({ "type": kind, "visible": e["visible"] != json!(false), "radius": e["radius"] });
    let bound: Obj = effect_vars(e).map(|(n, a)| (n.to_owned(), a)).collect();
    if !bound.is_empty() {
        out["boundVariables"] = Json::Object(bound);
    }
    if kind.ends_with("_BLUR") {
        if e["blurOpType"].is_string() {
            out["blurType"] = e["blurOpType"].clone();
        }
        if e["blurOpType"] == "PROGRESSIVE" {
            for f in ["startRadius", "startOffset", "endOffset"] {
                if !e[f].is_null() {
                    out[f] = e[f].clone();
                }
            }
        }
        return out;
    }
    for f in ["color", "blendMode", "offset"] {
        out[f] = e[f].clone();
    }
    if e["spread"].as_f64().is_some_and(|s| s != 0.0) {
        out["spread"] = e["spread"].clone();
    }
    if kind == "DROP_SHADOW" {
        out["showShadowBehindNode"] = json!(e["showShadowBehindNode"] == json!(true));
    }
    out
}

fn paint(p: &Json) -> Json {
    let mut out = json!({ "type": p["type"], "blendMode": p["blendMode"] });
    if p["visible"] == json!(false) {
        out["visible"] = json!(false);
    }
    if let Some(o) = p["opacity"].as_f64().filter(|o| *o < 1.0) {
        out["opacity"] = json!(o);
    }
    if let Some(a) = alias(&p["colorVar"]) {
        out["boundVariables"] = json!({ "color": a });
    }
    match p["type"].as_str().unwrap_or("") {
        "SOLID" => out["color"] = p["color"].clone(),
        "IMAGE" => {
            out["scaleMode"] = p["imageScaleMode"].clone();
            out["imageRef"] = p["image"]["hash"].clone();
            let filters: Obj = p["paintFilter"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| v.as_f64().is_some_and(|x| x != 0.0))
                .map(|(k, v)| match k.as_str() {
                    "vibrance" => ("saturation".to_owned(), v.clone()),
                    _ => (k.clone(), v.clone()),
                })
                .collect();
            if !filters.is_empty() {
                out["filters"] = Json::Object(filters);
            }
            // Only crop (STRETCH) images carry their transform in REST.
            if p["imageScaleMode"] == json!("STRETCH") {
                let t = &p["transform"];
                out["imageTransform"] = json!([
                    [t["m00"], t["m01"], t["m02"]],
                    [t["m10"], t["m11"], t["m12"]]
                ]);
            }
        }
        kind if kind.starts_with("GRADIENT_") => {
            out["gradientStops"] = p["stops"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, s)| {
                    let mut stop = json!({ "color": s["color"], "position": s["position"] });
                    if let Some(a) = alias(&p["stopsVar"][i]["colorVar"]) {
                        stop["boundVariables"] = json!({ "color": a });
                    }
                    stop
                })
                .collect();
            out["gradientHandlePositions"] = handles(kind, &p["transform"]);
        }
        _ => {}
    }
    out
}

/// REST handles are the gradient's unit-space anchors mapped back into the node's unit box.
fn handles(kind: &str, transform: &Json) -> Json {
    let f = |name: &str| transform[name].as_f64().unwrap_or(0.0);
    let inv = Mat {
        a: f("m00"),
        b: f("m10"),
        c: f("m01"),
        d: f("m11"),
        tx: f("m02"),
        ty: f("m12"),
    }
    .inverse();
    let anchors = if kind == "GRADIENT_LINEAR" {
        [(0.0, 0.5), (1.0, 0.5), (0.0, 1.0)]
    } else {
        [(0.5, 0.5), (1.0, 0.5), (0.5, 1.0)]
    };
    anchors
        .into_iter()
        .map(|(x, y)| {
            let p = inv.apply(Vec2 { x, y });
            json!({ "x": p.x, "y": p.y })
        })
        .collect()
}

/// A text style's `field` value read in a K-scaled instance at `scale`.
fn scaled(field: &str, v: Json, scale: f64) -> Json {
    if scale == 1.0 {
        return v;
    }
    crate::expand::scale_value(field, &v, scale).unwrap_or(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Json) -> Obj {
        object(v)
    }

    #[test]
    fn an_unset_swap_guid_keeps_the_instance_on_its_main() {
        let k = obj(json!({
            "overriddenSymbolID": {"sessionID": 4294967295u32, "localID": 4294967295u32},
            "symbolData": {"symbolID": {"sessionID": 1, "localID": 2}},
        }));
        assert_eq!(fields(&k, "INSTANCE", None)["componentId"], "1:2");
    }

    #[test]
    fn diagnostics_follow_effective_node_visibility() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let size = || object(vec![("x", K::Float(20.0)), ("y", K::Float(20.0))]);
        let paint = || {
            K::Array(vec![object(vec![
                ("type", K::Enum("PaintType", "IMAGE")),
                ("imageScaleMode", K::Enum("ScaleMode", "TILE")),
            ])])
        };
        for (visible, opacity, kind, expected) in [
            (true, 1.0, "FRAME", true),
            (false, 1.0, "FRAME", false),
            (true, 0.0, "FRAME", false),
            (true, 1.0, "BOOLEAN_OPERATION", false),
        ] {
            let parent = object(vec![
                ("type", K::Enum("NodeType", kind)),
                ("visible", K::Bool(visible)),
                ("opacity", K::Float(opacity)),
                ("size", size()),
            ]);
            let child = object(vec![
                ("type", K::Enum("NodeType", "RECTANGLE")),
                ("size", size()),
                ("fillPaints", paint()),
            ]);
            let tree = Tree {
                nodes: HashMap::from([("1:1".into(), &parent), ("1:2".into(), &child)]).into(),
                children: HashMap::from([("1:1".into(), vec!["1:2".into()])]),
                blobs: Vec::new().into(),
            };
            let doc = nodes(&tree, "1:1");
            let diagnostics = &doc["document"]["children"][0]["_figlens"]["renderDiagnostics"];
            assert_eq!(
                diagnostics.is_array(),
                expected,
                "{visible} {opacity} {kind}: {doc}"
            );
            if expected {
                assert_eq!(diagnostics[0]["nodeId"], "1:2");
            }
        }
    }

    #[test]
    fn a_scaled_instance_reports_scaled_radii_and_linked_text_sizes() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let guid = |s, l| object(vec![("sessionID", K::UInt(s)), ("localID", K::UInt(l))]);
        let size = |v| object(vec![("x", K::Float(v)), ("y", K::Float(v))]);
        let inst = object(vec![
            ("type", K::Enum("NodeType", "INSTANCE")),
            ("size", size(50.0)),
            (
                "symbolData",
                object(vec![
                    ("symbolID", guid(1, 1)),
                    ("uniformScaleFactor", K::Float(0.5)),
                ]),
            ),
        ]);
        let main = object(vec![
            ("type", K::Enum("NodeType", "SYMBOL")),
            ("size", size(100.0)),
        ]);
        let rect = object(vec![
            ("type", K::Enum("NodeType", "RECTANGLE")),
            ("size", size(40.0)),
            ("cornerRadius", K::Float(8.0)),
        ]);
        let text = object(vec![
            ("type", K::Enum("NodeType", "TEXT")),
            ("size", size(40.0)),
            ("fontSize", K::Float(12.0)),
            ("styleIdForText", object(vec![("guid", guid(9, 9))])),
            (
                "textData",
                object(vec![
                    ("characters", K::String("ab".into())),
                    ("characterStyleIDs", K::Array(vec![K::UInt(0), K::UInt(1)])),
                    (
                        "styleOverrideTable",
                        K::Array(vec![object(vec![
                            ("styleID", K::UInt(1)),
                            ("styleIdForText", object(vec![("guid", guid(9, 9))])),
                        ])]),
                    ),
                ]),
            ),
        ]);
        let style = object(vec![
            ("name", K::String("Body".into())),
            ("styleType", K::Enum("StyleType", "TEXT")),
            ("fontSize", K::Float(20.0)),
            (
                "lineHeight",
                object(vec![
                    ("value", K::Float(28.0)),
                    ("units", K::Enum("NumberUnits", "PIXELS")),
                ]),
            ),
        ]);
        let tree = Tree {
            nodes: HashMap::from([
                ("inst".into(), &inst),
                ("1:1".into(), &main),
                ("1:2".into(), &rect),
                ("1:3".into(), &text),
                ("9:9".into(), &style),
            ])
            .into(),
            children: HashMap::from([("1:1".into(), vec!["1:2".into(), "1:3".into()])]),
            blobs: Vec::new().into(),
        };
        let doc = nodes(&tree, "inst");
        let children = &doc["document"]["children"];
        let text = &children[1];
        assert_eq!(
            (
                &children[0]["cornerRadius"],
                &text["style"]["fontSize"],
                &text["style"]["lineHeightPx"],
                &text["styleOverrideTable"]["1"]["fontSize"],
            ),
            (&json!(4.0), &json!(10.0), &json!(14.0), &json!(10.0)),
            "{doc}"
        );
    }

    #[test]
    fn library_style_reference_resolves_to_its_key() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let style = object(vec![
            ("name", K::String("Brand/Primary".into())),
            ("styleType", K::Enum("StyleType", "FILL")),
            ("key", K::String("abc123".into())),
        ]);
        let frame = object(vec![
            ("type", K::Enum("NodeType", "FRAME")),
            (
                "styleIdForFill",
                object(vec![(
                    "assetRef",
                    object(vec![("key", K::String("abc123".into()))]),
                )]),
            ),
        ]);
        let tree = Tree {
            nodes: HashMap::from([("1:1".into(), &frame), ("2:1".into(), &style)]).into(),
            children: HashMap::new(),
            blobs: Vec::new().into(),
        };
        assert_eq!(
            nodes(&tree, "1:1")["styles"]["2:1"],
            json!({"name": "Brand/Primary", "styleType": "FILL", "remote": true, "description": "", "key": "abc123"})
        );
    }

    #[test]
    fn a_style_with_several_copies_always_resolves_to_the_same_one() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let text = |s: &'static str| K::String(s.into());
        let style = |version| {
            object(vec![
                ("name", text("Shadow")),
                ("styleType", K::Enum("StyleType", "EFFECT")),
                ("key", text("abc123")),
                ("version", text(version)),
            ])
        };
        let resolved = |copies: [(&str, &'static str); 2], version| {
            let copies = copies.map(|(id, version)| (id.to_owned(), style(version)));
            let reference = object(vec![("key", text("abc123")), ("version", text(version))]);
            let frame = object(vec![
                ("type", K::Enum("NodeType", "FRAME")),
                ("styleIdForEffect", object(vec![("assetRef", reference)])),
            ]);
            // Every map has its own random order.
            let ids = (0..32).map(|_| {
                let mut stored = HashMap::from([("1:1".into(), &frame)]);
                stored.extend(copies.iter().map(|(id, style)| (id.clone(), style)));
                let tree = Tree {
                    nodes: stored.into(),
                    children: HashMap::new(),
                    blobs: Vec::new().into(),
                };
                nodes(&tree, "1:1")["document"]["styles"]["effect"].to_string()
            });
            ids.collect::<HashSet<_>>()
        };
        // Equal copies: the lowest id by number, not by text.
        assert_eq!(
            resolved([("10:1", "5:0"), ("9:2", "5:0")], "5:0"),
            HashSet::from(["\"9:2\"".into()])
        );
        // No copy has the referenced version.
        assert_eq!(
            resolved([("10:1", "5:0"), ("9:2", "6:0")], "7:0"),
            HashSet::from(["\"9:2\"".into()])
        );
        // The referenced version wins over a lower id.
        assert_eq!(
            resolved([("10:1", "5:0"), ("9:2", "6:0")], "5:0"),
            HashSet::from(["\"10:1\"".into()])
        );
    }

    #[test]
    fn auto_layout_fields_use_rest_names_and_skip_defaults() {
        let k = obj(json!({
            "stackMode": "HORIZONTAL",
            "stackSpacing": 2.0,
            "stackHorizontalPadding": 12.0,
            "stackPaddingRight": 4.0,
            "stackVerticalPadding": 0.0,
            "stackPrimarySizing": "FIXED",
            "stackCounterSizing": "RESIZE_TO_FIT_WITH_IMPLICIT_SIZE",
            "stackPrimaryAlignItems": "CENTER",
        }));
        let out = fields(&k, "FRAME", None);
        let got: Vec<_> = [
            "itemSpacing",
            "paddingLeft",
            "paddingRight",
            "paddingTop",
            "primaryAxisSizingMode",
            "counterAxisSizingMode",
            "primaryAxisAlignItems",
            "counterAxisAlignItems",
            "layoutSizingVertical",
        ]
        .iter()
        .map(|f| out.get(*f).cloned())
        .collect();
        assert_eq!(
            got,
            [
                Some(json!(2.0)),
                Some(json!(12.0)),
                Some(json!(4.0)),
                None,
                Some(json!("FIXED")),
                None,
                Some(json!("CENTER")),
                None,
                Some(json!("HUG")),
            ]
        );
    }

    #[test]
    fn per_side_stroke_weights_use_the_rest_shape_and_leave_out_sides_as_zero() {
        let k = obj(json!({
            "strokeWeight": 0.0,
            "borderStrokeWeightsIndependent": true,
            "borderBottomWeight": 3.0,
        }));
        assert_eq!(
            fields(&k, "FRAME", None)["individualStrokeWeights"],
            json!({ "top": 0.0, "right": 0.0, "bottom": 3.0, "left": 0.0 })
        );
        let uniform = obj(json!({ "strokeWeight": 1.0, "borderBottomWeight": 3.0 }));
        assert!(!fields(&uniform, "FRAME", None).contains_key("individualStrokeWeights"));
    }

    #[test]
    fn dashes_and_caps_use_the_rest_shape_and_skip_defaults() {
        let out = |k: Json| fields(&obj(k), "LINE", None);
        assert_eq!(
            out(json!({ "dashPattern": [8.0, 4.0] }))["strokeDashes"],
            json!([8.0, 4.0])
        );
        for (stored, rest) in [
            ("ARROW_LINES", "LINE_ARROW"),
            ("ARROW_EQUILATERAL", "TRIANGLE_ARROW"),
            ("ROUND", "ROUND"),
        ] {
            assert_eq!(out(json!({ "strokeCap": stored }))["strokeCap"], rest);
        }
        let plain = out(json!({ "dashPattern": [], "strokeCap": "NONE" }));
        assert!(!plain.contains_key("strokeDashes") && !plain.contains_key("strokeCap"));
    }

    #[test]
    fn export_settings_use_the_rest_shape_and_stay_on_the_marked_node() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let guid = |s, l| object(vec![("sessionID", K::UInt(s)), ("localID", K::UInt(l))]);
        let marks = |list: &[(&'static str, &'static str, f32)]| {
            let list = list.iter().map(|(format, kind, value)| {
                object(vec![
                    ("suffix", K::String("@2x".into())),
                    ("imageType", K::Enum("ImageType", format)),
                    (
                        "constraint",
                        object(vec![
                            ("type", K::Enum("ExportConstraintType", kind)),
                            ("value", K::Float(*value)),
                        ]),
                    ),
                ])
            });
            ("exportSettings", K::Array(list.collect()))
        };
        let instance = |mut own: Vec<(&'static str, K<'static>)>| {
            own.push(("type", K::Enum("NodeType", "INSTANCE")));
            own.push(("symbolData", object(vec![("symbolID", guid(1, 1))])));
            object(own)
        };
        let main = object(vec![
            ("type", K::Enum("NodeType", "SYMBOL")),
            marks(&[
                ("JPEG", "CONTENT_SCALE", 2.0),
                ("PNG", "CONTENT_WIDTH", 512.0),
                ("SVG", "CONTENT_HEIGHT", 64.0),
            ]),
        ]);
        let layer = object(vec![
            ("type", K::Enum("NodeType", "RECTANGLE")),
            marks(&[("PNG", "CONTENT_SCALE", 1.0)]),
        ]);
        let unmarked = instance(vec![marks(&[])]);
        let marked = instance(vec![marks(&[("PDF", "CONTENT_SCALE", 1.0)])]);
        let tree = Tree {
            nodes: HashMap::from([
                ("1:1".into(), &main),
                ("1:2".into(), &layer),
                ("2:1".into(), &unmarked),
                ("2:2".into(), &marked),
            ])
            .into(),
            children: HashMap::from([("1:1".into(), vec!["1:2".into()])]),
            blobs: Vec::new().into(),
        };
        let rest = |format: &str, kind: &str, value: f64| {
            json!({ "suffix": "@2x", "format": format,
                "constraint": { "type": kind, "value": value } })
        };
        let document = |id: &str| nodes(&tree, id)["document"].clone();
        let out = document("1:1");
        assert_eq!(
            out["exportSettings"],
            json!([
                rest("JPG", "SCALE", 2.0),
                rest("PNG", "WIDTH", 512.0),
                rest("SVG", "HEIGHT", 64.0),
            ])
        );
        assert_eq!(
            out["children"][0]["exportSettings"],
            json!([rest("PNG", "SCALE", 1.0)])
        );
        // The component's marks reach neither its instances nor the layers inside them.
        for (id, own) in [
            ("2:1", Json::Null),
            ("2:2", json!([rest("PDF", "SCALE", 1.0)])),
        ] {
            let out = document(id);
            assert_eq!(out["exportSettings"], own);
            assert_eq!(out["children"][0]["type"], "RECTANGLE");
            assert_eq!(out["children"][0]["exportSettings"], Json::Null);
        }
    }

    #[test]
    fn arc_data_is_left_out_for_a_plain_full_ellipse() {
        let arc = |start: f64, end: f64, inner: f64| json!({ "startingAngle": start, "endingAngle": end, "innerRadius": inner });
        let out = |a: &Json, kind: &str| fields(&obj(json!({ "arcData": a })), kind, None);
        let full = f64::from(std::f32::consts::TAU);
        assert!(!out(&arc(0.0, full, 0.0), "ELLIPSE").contains_key("arcData"));
        for shown in [arc(0.0, 3.0, 0.0), arc(0.0, full, 0.5), arc(1.0, full, 0.0)] {
            assert_eq!(out(&shown, "ELLIPSE")["arcData"], shown);
        }
        assert!(!out(&arc(0.0, 3.0, 0.0), "RECTANGLE").contains_key("arcData"));
    }

    #[test]
    fn child_grows_on_parent_primary_axis_and_stretches_on_counter_axis() {
        let parent = obj(json!({ "stackMode": "VERTICAL" }));
        let k = obj(json!({ "stackChildPrimaryGrow": 1.0, "stackChildAlignSelf": "STRETCH" }));
        let out = fields(&k, "FRAME", Some(&parent));
        assert_eq!(
            (&out["layoutSizingHorizontal"], &out["layoutSizingVertical"]),
            (&json!("FILL"), &json!("FILL"))
        );
    }

    #[test]
    fn a_grid_child_grows_across_its_column_and_stretches_down_its_row() {
        let parent = obj(json!({ "stackMode": "GRID" }));
        let sizing = |fill: Json| {
            let mut k = obj(json!({
                "stackMode": "HORIZONTAL",
                "stackPrimarySizing": "FIXED",
                "stackCounterSizing": "FIXED",
            }));
            k.extend(obj(fill));
            let out = fields(&k, "FRAME", Some(&parent));
            [
                out["layoutSizingHorizontal"].clone(),
                out["layoutSizingVertical"].clone(),
            ]
        };
        assert_eq!(
            sizing(json!({ "stackChildPrimaryGrow": 1.0 })),
            ["FILL", "FIXED"]
        );
        assert_eq!(
            sizing(json!({ "stackChildAlignSelf": "STRETCH" })),
            ["FIXED", "FILL"]
        );
    }

    #[test]
    fn absolute_child_of_auto_layout_is_marked() {
        let parent = obj(json!({ "stackMode": "VERTICAL" }));
        let k = obj(json!({ "stackPositioning": "ABSOLUTE" }));
        let out = fields(&k, "FRAME", Some(&parent));
        assert_eq!(out["layoutPositioning"], json!("ABSOLUTE"));
    }

    #[test]
    fn a_weight_is_the_one_the_texts_own_layout_records() {
        let entry = |family: &str, style: &str| json!({ "key": { "family": family, "style": style, "postscript": "" } });
        let weighing = |family: &str, style: &str, weight: u32| {
            let mut e = entry(family, style);
            e["fontWeight"] = json!(weight);
            e
        };
        let weight = |style: &str, meta: Json| {
            text_style(&obj(json!({
                "fontName": { "family": "Icons", "style": style, "postscript": "" },
                "derivedTextData": { "fontMetaData": meta },
            })))["fontWeight"]
                .take()
        };
        let solid = weighing("Icons", "Solid", 900);
        assert_eq!(weight("Solid", json!([solid])), 900);
        // Every font of a text has an entry, so each style range finds its own.
        let mixed = json!([solid, weighing("Icons", "Heavy", 800)]);
        assert_eq!(weight("Heavy", mixed), 800);
        // Not a multiple of 100, as fonts may declare.
        assert_eq!(
            weight("Semibold", json!([weighing("Icons", "Semibold", 590)])),
            590
        );
        // An entry without a weight, or with 0, falls through, here to a later one.
        let unset = [entry("Icons", "Solid"), weighing("Icons", "Solid", 0)];
        assert_eq!(weight("Solid", json!([unset[0], unset[1], solid])), 900);
        assert_eq!(weight("Solid", json!(unset)), 400);
        // No weight for this family and style: the style name.
        assert_eq!(
            weight("Semi Bold", json!([weighing("Other", "Semi Bold", 900)])),
            600
        );
        assert_eq!(weight("Semi Bold", Json::Null), 600);
    }

    #[test]
    fn a_range_and_an_instance_text_take_the_weights_their_layout_records() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let guid = |s, l| object(vec![("sessionID", K::UInt(s)), ("localID", K::UInt(l))]);
        let font = |style: &'static str| {
            object(vec![
                ("family", K::String("Icons".into())),
                ("style", K::String(style.into())),
                ("postscript", K::String("".into())),
            ])
        };
        let axis = |value| {
            K::Array(vec![object(vec![
                ("axisTag", K::UInt(u32::from_be_bytes(*b"wght"))),
                ("value", K::Float(value)),
            ])])
        };
        let recorded =
            |style, weight| object(vec![("key", font(style)), ("fontWeight", K::Int(weight))]);
        let range = |id, mut fields: Vec<(&'static str, K<'static>)>| {
            fields.push(("styleID", K::UInt(id)));
            object(fields)
        };
        let text = |own: Vec<(&'static str, K<'static>)>| {
            let mut fields = vec![
                ("type", K::Enum("NodeType", "TEXT")),
                ("fontName", font("Medium")),
                (
                    "derivedTextData",
                    object(vec![(
                        "fontMetaData",
                        K::Array(vec![recorded("Medium", 510), recorded("Solid", 900)]),
                    )]),
                ),
                (
                    "textData",
                    object(vec![
                        ("characters", K::String("abc".into())),
                        (
                            "characterStyleIDs",
                            K::Array(vec![K::UInt(0), K::UInt(1), K::UInt(2)]),
                        ),
                        (
                            "styleOverrideTable",
                            K::Array(vec![
                                range(1, vec![("fontName", font("Solid"))]),
                                range(
                                    2,
                                    vec![
                                        ("fontName", font("Solid")),
                                        ("fontVariations", axis(850.0)),
                                    ],
                                ),
                            ]),
                        ),
                    ]),
                ),
            ];
            fields.extend(own);
            object(fields)
        };
        let main = object(vec![("type", K::Enum("NodeType", "SYMBOL"))]);
        let inst = object(vec![
            ("type", K::Enum("NodeType", "INSTANCE")),
            ("symbolData", object(vec![("symbolID", guid(1, 1))])),
        ]);
        let (plain, variable) = (text(vec![]), text(vec![("fontVariations", axis(450.0))]));
        // An instance that sets its text in another font does not keep the main's axis either.
        let instance = |main, path: Vec<K<'static>>, own| {
            let mut row = vec![("guidPath", object(vec![("guids", K::Array(path))]))];
            row.push(own);
            object(vec![
                ("type", K::Enum("NodeType", "INSTANCE")),
                (
                    "symbolData",
                    object(vec![
                        ("symbolID", main),
                        ("symbolOverrides", K::Array(vec![object(row)])),
                    ]),
                ),
            ])
        };
        let swapped = instance(guid(1, 1), vec![guid(1, 3)], ("fontName", font("Solid")));
        // Nor the axis that an instance inside it sets.
        let inner = instance(
            guid(1, 1),
            vec![guid(1, 2)],
            ("fontVariations", axis(450.0)),
        );
        let nested = |own| instance(guid(3, 1), vec![guid(3, 2), guid(1, 2)], own);
        let (kept, refonted) = (
            nested(("fontSize", K::Float(9.0))),
            nested(("fontName", font("Solid"))),
        );
        let tree = Tree {
            nodes: HashMap::from([
                ("1:1".into(), &main),
                ("1:2".into(), &plain),
                ("1:3".into(), &variable),
                ("2:1".into(), &inst),
                ("2:2".into(), &swapped),
                ("3:1".into(), &main),
                ("3:2".into(), &inner),
                ("4:1".into(), &kept),
                ("4:2".into(), &refonted),
            ])
            .into(),
            children: HashMap::from([
                ("1:1".into(), vec!["1:2".into(), "1:3".into()]),
                ("3:1".into(), vec!["3:2".into()]),
            ]),
            blobs: Vec::new().into(),
        };
        for (id, second) in [("1:1", 450), ("2:1", 450), ("2:2", 900)] {
            let doc = nodes(&tree, id);
            let weights: Vec<_> = doc["document"]["children"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| {
                    let ranges = &t["styleOverrideTable"];
                    [
                        &t["style"]["fontWeight"],
                        &ranges["1"]["fontWeight"],
                        &ranges["2"]["fontWeight"],
                    ]
                })
                .collect();
            // A range in another font does not take the weight axis of the text's own.
            assert_eq!(json!(weights), json!([[510, 900, 850], [second, 900, 850]]));
        }
        for (id, weight) in [("4:1", 450), ("4:2", 900)] {
            let doc = nodes(&tree, id);
            let text = &doc["document"]["children"][0]["children"][0];
            assert_eq!(text["style"]["fontWeight"], weight, "{id}");
        }
    }

    #[test]
    fn a_text_style_brings_its_own_weight_axis_to_a_node_and_a_range() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let font = |style: &'static str| {
            object(vec![
                ("family", K::String("Icons".into())),
                ("style", K::String(style.into())),
                ("postscript", K::String("".into())),
            ])
        };
        let axis = |value| {
            K::Array(vec![object(vec![
                ("axisTag", K::UInt(u32::from_be_bytes(*b"wght"))),
                ("value", K::Float(value)),
            ])])
        };
        let applied = |local| {
            let guid = object(vec![("sessionID", K::UInt(9)), ("localID", K::UInt(local))]);
            ("styleIdForText", object(vec![("guid", guid)]))
        };
        let style = |own: Vec<(&'static str, K<'static>)>| {
            let mut fields = vec![
                ("styleType", K::Enum("StyleType", "TEXT")),
                ("fontName", font("Solid")),
            ];
            fields.extend(own);
            object(fields)
        };
        let (with_axis, without) = (style(vec![("fontVariations", axis(850.0))]), style(vec![]));
        // Each text has an axis of its own, which belongs to its own font.
        let text = |own: Vec<(&'static str, K<'static>)>| {
            let recorded = object(vec![("key", font("Solid")), ("fontWeight", K::Int(900))]);
            let range = |id, style| object(vec![("styleID", K::UInt(id)), applied(style)]);
            let mut fields = vec![
                ("type", K::Enum("NodeType", "TEXT")),
                ("fontName", font("Medium")),
                ("fontVariations", axis(450.0)),
                (
                    "derivedTextData",
                    object(vec![("fontMetaData", K::Array(vec![recorded]))]),
                ),
                (
                    "textData",
                    object(vec![
                        ("characters", K::String("abc".into())),
                        (
                            "characterStyleIDs",
                            K::Array(vec![K::UInt(0), K::UInt(1), K::UInt(2)]),
                        ),
                        (
                            "styleOverrideTable",
                            K::Array(vec![range(1, 1), range(2, 2)]),
                        ),
                    ]),
                ),
            ];
            fields.extend(own);
            object(fields)
        };
        let texts = [text(vec![]), text(vec![applied(1)]), text(vec![applied(2)])];
        let tree = Tree {
            nodes: HashMap::from([
                ("1:1".into(), &texts[0]),
                ("1:2".into(), &texts[1]),
                ("1:3".into(), &texts[2]),
                ("9:1".into(), &with_axis),
                ("9:2".into(), &without),
            ])
            .into(),
            children: HashMap::new(),
            blobs: Vec::new().into(),
        };
        // A style without an axis takes the weight the layout records, not the text's axis.
        for (id, own) in [("1:1", 450), ("1:2", 850), ("1:3", 900)] {
            let doc = nodes(&tree, id);
            let text = &doc["document"];
            let ranges = &text["styleOverrideTable"];
            let weights = [
                &text["style"]["fontWeight"],
                &ranges["1"]["fontWeight"],
                &ranges["2"]["fontWeight"],
            ];
            assert_eq!(json!(weights), json!([own, 850, 900]), "{id}");
        }
    }

    /// Every form as Figma's own JSON_REST_V1 export of the same file writes it.
    #[test]
    fn text_links_are_emitted_on_the_text_and_its_ranges() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let to = |local| {
            let id = object(vec![("sessionID", K::UInt(9)), ("localID", K::UInt(local))]);
            object(vec![("guid", id)])
        };
        let url = |u: &'static str| object(vec![("url", K::String(u.into()))]);
        let row = |id, link| object(vec![("styleID", K::UInt(id)), ("hyperlink", link)]);
        let text = |link| {
            let rows = vec![
                row(1, url("https://example.com/a")),
                row(2, to(1)),
                row(3, to(8)),
                row(4, object(vec![])),
                row(5, url("https://example.com/unused")),
            ];
            object(vec![
                ("type", K::Enum("NodeType", "TEXT")),
                ("hyperlink", link),
                (
                    "textData",
                    object(vec![
                        ("characters", K::String("abcde".into())),
                        ("characterStyleIDs", K::Array((0..5).map(K::UInt).collect())),
                        ("styleOverrideTable", K::Array(rows)),
                    ]),
                ),
            ])
        };
        let frame = object(vec![("type", K::Enum("NodeType", "FRAME"))]);
        let whole = "https://example.com/whole";
        // 9:8 is in no node: the target was deleted.
        for (link, style) in [
            (url(whole), json!({"type": "URL", "url": whole})),
            (to(1), json!({"type": "NODE", "nodeID": "9:1"})),
            (to(8), json!({})),
            (object(vec![]), Json::Null),
        ] {
            let text = text(link);
            let tree = Tree {
                nodes: HashMap::from([("1:1".into(), &text), ("9:1".into(), &frame)]).into(),
                children: HashMap::new(),
                blobs: Vec::new().into(),
            };
            let node = &render_nodes(&tree, "1:1")["document"];
            assert_eq!(node["style"]["hyperlink"], style);
            assert_eq!(
                node["styleOverrideTable"],
                json!({
                    "1": {"hyperlink": {"type": "URL", "url": "https://example.com/a"}},
                    "2": {"hyperlink": {"type": "NODE", "nodeID": "9:1"}},
                    "3": {"hyperlink": {}},
                    "4": {},
                })
            );
        }
    }

    #[test]
    fn linked_paint_styles_win_over_cached_copies() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let guid = |l| {
            let id = object(vec![("sessionID", K::UInt(9)), ("localID", K::UInt(l))]);
            object(vec![("guid", id)])
        };
        let paint = |r: f32| {
            let color = object(vec![
                ("r", K::Float(r)),
                ("g", K::Float(0.0)),
                ("b", K::Float(0.0)),
                ("a", K::Float(1.0)),
            ]);
            K::Array(vec![object(vec![
                ("type", K::Enum("PaintType", "SOLID")),
                ("color", color),
            ])])
        };
        let style = |r| {
            object(vec![
                ("name", K::String("Style".into())),
                ("styleType", K::Enum("StyleType", "FILL")),
                ("fillPaints", paint(r)),
            ])
        };
        let (fill, stroke, range) = (style(0.25), style(0.5), style(0.75));
        let row = |id, style| {
            object(vec![
                ("styleID", K::UInt(id)),
                ("fillPaints", paint(1.0)),
                ("styleIdForFill", guid(style)),
            ])
        };
        let text = object(vec![
            ("type", K::Enum("NodeType", "TEXT")),
            ("fillPaints", paint(1.0)),
            ("strokePaints", paint(1.0)),
            ("styleIdForFill", guid(1)),
            ("styleIdForStrokeFill", guid(2)),
            (
                "textData",
                object(vec![
                    ("characters", K::String("ab".into())),
                    ("characterStyleIDs", K::Array(vec![K::UInt(0), K::UInt(1)])),
                    ("styleOverrideTable", K::Array(vec![row(1, 3), row(5, 3)])),
                ]),
            ),
        ]);
        // Region 1 applies a style; region 2 and both paints apply one the file does not hold.
        // Nothing uses row 5, here and in the text, so no style is copied into it.
        let vector = object(vec![
            ("type", K::Enum("NodeType", "VECTOR")),
            ("fillPaints", paint(1.0)),
            ("strokePaints", paint(1.0)),
            ("styleIdForFill", guid(4)),
            ("styleIdForStrokeFill", guid(4)),
            (
                "fillGeometry",
                K::Array(vec![
                    object(vec![("styleID", K::UInt(1))]),
                    object(vec![("styleID", K::UInt(2))]),
                ]),
            ),
            (
                "vectorData",
                object(vec![(
                    "styleOverrideTable",
                    K::Array(vec![row(1, 3), row(2, 4), row(5, 3)]),
                )]),
            ),
        ]);
        let tree = Tree {
            nodes: HashMap::from([
                ("1:1".into(), &text),
                ("1:2".into(), &vector),
                ("9:1".into(), &fill),
                ("9:2".into(), &stroke),
                ("9:3".into(), &range),
            ])
            .into(),
            children: HashMap::new(),
            blobs: Vec::new().into(),
        };
        let doc = render_nodes(&tree, "1:1");
        let n = &doc["document"];
        let red = |p: &Json| p[0]["color"]["r"].as_f64().unwrap();
        assert_eq!(red(&n["fills"]), 0.25);
        assert_eq!(red(&n["strokes"]), 0.5);
        assert_eq!(red(&n["styleOverrideTable"]["1"]["fills"]), 0.75);
        // The renderer reads the same paints.
        let r = &n["_r"];
        assert_eq!(red(&r["fillPaints"]), 0.25);
        assert_eq!(red(&r["styleOverrideTable"][0]["fillPaints"]), 0.75);
        assert_eq!(red(&r["styleOverrideTable"][1]["fillPaints"]), 1.0);
        let doc = render_nodes(&tree, "1:2");
        let n = &doc["document"];
        assert_eq!([red(&n["fills"]), red(&n["strokes"])], [1.0, 1.0]);
        let regions = &n["_r"]["vectorStyles"];
        let regions = [0, 1, 2].map(|i| red(&regions[i]["fillPaints"]));
        assert_eq!(regions, [0.75, 1.0, 1.0]);
    }

    #[test]
    fn a_paint_style_bound_to_a_variable_takes_the_mode_of_the_node_using_it() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let key = |k: &'static str| {
            let asset = object(vec![("key", K::String(k.into()))]);
            object(vec![("assetRef", asset)])
        };
        // The style's cached color is the light mode's.
        let style = object(vec![(
            "fillPaints",
            K::Array(vec![object(vec![
                ("color", object(vec![("r", K::Float(0.25))])),
                (
                    "colorVar",
                    object(vec![("value", object(vec![("alias", key("accent"))]))]),
                ),
            ])]),
        )]);
        let mode = |s: u64| json!({ "sessionID": s, "localID": 0 });
        let value = |m: u64, r: f64| {
            json!({ "modeID": mode(m), "variableData": { "dataType": "COLOR",
                "value": { "colorValue": { "r": r, "g": 0.0, "b": 0.0, "a": 1.0 } } } })
        };
        let theme = json!({ "assetRef": { "key": "theme" } });
        let vars = Vars::from([
            (
                "theme".into(),
                vec![json!({ "key": "theme",
                    "variableSetModes": [{ "id": mode(1) }, { "id": mode(2) }] })],
            ),
            (
                "accent".into(),
                vec![json!({ "variableSetID": theme,
                    "variableDataValues": { "entries": [value(1, 0.25), value(2, 0.75)] } })],
            ),
        ]);
        let dark = json!({ "entries": [{ "variableSetID": theme, "variableModeID": mode(2) }] });
        let modes = with_modes(&vars, &dark, &Modes::new());
        let tree = Tree {
            nodes: HashMap::from([("9:1".into(), &style)]).into(),
            children: HashMap::new(),
            blobs: Vec::new().into(),
        };
        let builder = Builder {
            tree: &tree,
            ex: Expansion {
                nodes: HashMap::new(),
                children: HashMap::new(),
            },
            base: Mat::IDENTITY,
            vars,
            styles: HashMap::new(),
            dev_status: HashMap::new(),
            render: false,
            budget: None,
            limits: LIMITS,
            copied: Cell::new(0),
            held: Cell::new(0),
            over: OnceCell::new(),
        };
        let mut k = obj(json!({ "styleIdForFill": { "guid": { "sessionID": 9, "localID": 1 } } }));
        builder.apply_paint_styles(&mut k, &modes);
        assert_eq!(k["fillPaints"][0]["color"]["r"], 0.75);
    }

    #[test]
    fn a_build_stops_at_its_limits_before_it_copies() {
        use kiwi_schema::Value as K;
        let object = |fields: Vec<(&'static str, K<'static>)>| {
            K::Object("Test", fields.into_iter().collect())
        };
        let id = |l| object(vec![("sessionID", K::UInt(1)), ("localID", K::UInt(l))]);
        let linked = |field| (field, object(vec![("guid", id(9))]));
        let node = |kind, parent, mut more: Vec<(&'static str, K<'static>)>| {
            more.push(("type", K::Enum("NodeType", kind)));
            more.push(("parentIndex", object(vec![("guid", id(parent))])));
            object(more)
        };
        let linked_effect = || ("styleIdForEffect", object(vec![("guid", id(11))]));
        let rows = || {
            let row = |l| object(vec![("styleID", K::UInt(l)), linked("styleIdForFill")]);
            K::Array(vec![row(1), row(2), row(3)])
        };
        let paint = || object(vec![("type", K::Enum("PaintType", "SOLID"))]);
        let style = object(vec![("fillPaints", K::Array(vec![paint(), paint()]))]);
        let text = object(vec![
            ("characters", K::String("ab".into())),
            ("characterStyleIDs", K::Array(vec![K::UInt(1), K::UInt(2)])),
            ("styleOverrideTable", rows()),
        ]);
        let region = object(vec![("styleID", K::UInt(1))]);
        let main = object(vec![("symbolID", id(6))]);
        let fill = || vec![linked("styleIdForFill")];
        let changes = [
            // What surrounds the built section is not copied, rendered or not.
            ("1:8", node("FRAME", 0, fill())),
            (
                "1:1",
                node(
                    "SECTION",
                    8,
                    vec![
                        linked("styleIdForFill"),
                        ("name", K::String("n".repeat(4096))),
                    ],
                ),
            ),
            ("1:2", node("SECTION", 1, fill())),
            (
                "1:3",
                node(
                    "TEXT",
                    2,
                    vec![linked("styleIdForStrokeFill"), ("textData", text)],
                ),
            ),
            (
                "1:4",
                node(
                    "VECTOR",
                    2,
                    vec![
                        ("fillGeometry", K::Array(vec![region])),
                        ("vectorData", object(vec![("styleOverrideTable", rows())])),
                    ],
                ),
            ),
            ("1:5", node("INSTANCE", 2, vec![("symbolData", main)])),
            ("1:6", node("SYMBOL", 0, vec![])),
            ("1:7", node("RECTANGLE", 6, fill())),
            ("1:9", style),
            ("1:10", node("RECTANGLE", 0, vec![linked_effect()])),
            ("1:11", object(vec![("effects", K::Array(vec![paint()]))])),
        ];
        let children = [
            ("1:1", vec!["1:2"]),
            ("1:2", vec!["1:3", "1:4", "1:5"]),
            ("1:6", vec!["1:7"]),
        ];
        let tree = Tree {
            nodes: changes
                .iter()
                .map(|(id, n)| (id.to_string(), n))
                .collect::<HashMap<_, _>>()
                .into(),
            children: children
                .map(|(id, c)| (id.to_owned(), c.into_iter().map(Into::into).collect()))
                .into(),
            blobs: Vec::new().into(),
        };
        let bytes = |v: &K| crate::expand::kiwi_bytes(v, &mut usize::MAX.clone());
        let paints = bytes(tree.nodes["1:9"].get("fillPaints").unwrap());
        let error = |root, render, limits| {
            build_within(&tree, root, render, None, limits)
                .err()
                .map(|e| (e.kind(), e.to_string()))
        };
        // The copies each scope takes: of the text's rows and the vector's regions only those in
        // use, with the regions for the renderer alone.
        for (root, render, copies) in [
            ("1:3", false, 3),
            ("1:4", false, 0),
            ("1:4", true, 1),
            ("1:5", false, 1),
            ("1:2", false, 5),
            ("1:2", true, 6),
        ] {
            let limits = |style_copies| Limits {
                style_copies,
                ..LIMITS
            };
            let enough = copies * paints;
            assert_eq!(error(root, render, limits(enough)), None, "{root} {render}");
            if enough > 0 {
                let (kind, text) = error(root, render, limits(enough - 1)).unwrap();
                assert_eq!(kind, crate::ErrorKind::ParseBudget);
                assert!(text.contains("copied from linked styles"), "{text}");
                // The last copy meets a limit the others used up exactly.
                assert!(error(root, render, limits(enough - paints)).is_some());
            }
        }
        // An effect style's effects count the same.
        let enough = bytes(tree.nodes["1:11"].get("effects").unwrap());
        for (style_copies, fits) in [(enough, true), (enough - 1, false)] {
            let limits = Limits {
                style_copies,
                ..LIMITS
            };
            assert_eq!(error("1:10", false, limits).is_none(), fits);
        }
        // One layer's stored fields: its own, those an instance reads from its main component,
        // and those of the layer a built one is in.
        for (root, render, layer) in [
            ("1:3", false, "1:3"),
            ("1:5", false, "1:7"),
            ("1:2", true, "1:1"),
        ] {
            let limits = |layer| Limits { layer, ..LIMITS };
            let enough = bytes(tree.nodes[layer]);
            assert_eq!(error(root, render, limits(enough)), None, "{root}");
            let (kind, text) = error(root, render, limits(enough - 1)).unwrap();
            assert_eq!(kind, crate::ErrorKind::ParseBudget);
            assert!(text.contains("one layer"), "{text}");
        }
    }

    type Changes = Vec<(String, kiwi_schema::Value<'static>)>;

    fn stored(
        fields: Vec<(&'static str, kiwi_schema::Value<'static>)>,
    ) -> kiwi_schema::Value<'static> {
        kiwi_schema::Value::Object("Test", fields.into_iter().collect())
    }

    /// A `kind` node `id` with `more` fields, and its place under `parent`.
    fn change(
        kind: &'static str,
        more: Vec<(&'static str, kiwi_schema::Value<'static>)>,
    ) -> kiwi_schema::Value<'static> {
        let mut fields = vec![("type", kiwi_schema::Value::Enum("NodeType", kind))];
        fields.extend(more);
        stored(fields)
    }

    fn local(l: u32) -> kiwi_schema::Value<'static> {
        use kiwi_schema::Value as K;
        stored(vec![("sessionID", K::UInt(1)), ("localID", K::UInt(l))])
    }

    fn instance(main: u32) -> kiwi_schema::Value<'static> {
        change(
            "INSTANCE",
            vec![("symbolData", stored(vec![("symbolID", local(main))]))],
        )
    }

    fn with_tree<T>(
        changes: &Changes,
        children: &[(&str, Vec<String>)],
        read: impl FnOnce(&Tree) -> T,
    ) -> T {
        read(&Tree {
            nodes: changes
                .iter()
                .map(|(id, n)| (id.clone(), n))
                .collect::<HashMap<_, _>>()
                .into(),
            children: children
                .iter()
                .map(|(id, c)| (id.to_string(), c.clone()))
                .collect(),
            blobs: Vec::new().into(),
        })
    }

    /// The least `held` limit `root` builds under.
    fn held_by(tree: &Tree, root: &str, render: bool) -> usize {
        let fits = |held| match build_within(tree, root, render, None, Limits { held, ..LIMITS }) {
            Ok(_) => true,
            Err(e) => {
                assert_eq!(e.kind(), crate::ErrorKind::ParseBudget);
                assert!(
                    e.to_string().contains("memory of the selected layers"),
                    "{e}"
                );
                false
            }
        };
        let (mut low, mut high) = (0, 1 << 24);
        assert!(fits(high));
        while low < high {
            let middle = (low + high) / 2;
            if fits(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        high
    }

    #[test]
    fn a_build_counts_what_all_its_layers_and_instances_hold() {
        use kiwi_schema::Value as K;
        const SIZE: usize = 100_000;
        let long = || K::String("n".repeat(SIZE));
        // REST output has no `unread`; `name` is in it.
        let changes: Changes = vec![
            ("1:1".into(), change("FRAME", vec![])),
            ("1:2".into(), change("FRAME", vec![("name", long())])),
            ("1:3".into(), change("FRAME", vec![("name", long())])),
            ("2:1".into(), change("FRAME", vec![])),
            ("2:2".into(), change("FRAME", vec![("unread", long())])),
            ("2:3".into(), change("FRAME", vec![("unread", long())])),
            ("3:1".into(), change("FRAME", vec![("unread", long())])),
            ("3:2".into(), change("FRAME", vec![("unread", long())])),
            ("4:1".into(), change("FRAME", vec![])),
            ("4:2".into(), instance(5)),
            ("4:3".into(), instance(5)),
            ("4:4".into(), instance(5)),
            ("1:5".into(), change("SYMBOL", vec![])),
            (
                "1:6".into(),
                change(
                    "RECTANGLE",
                    vec![("fillPaints", K::Array(vec![stored(vec![]); 100]))],
                ),
            ),
        ];
        let kids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let children = [
            ("1:1", kids(&["1:2", "1:3"])),
            ("2:1", kids(&["2:2", "2:3"])),
            ("3:1", kids(&["3:2"])),
            ("4:1", kids(&["4:2", "4:3", "4:4"])),
            ("1:5", kids(&["1:6"])),
        ];
        with_tree(&changes, &children, |tree| {
            // Finished layers add up, on top of the stored fields of the one being built.
            let output = held_by(tree, "1:1", false);
            assert!(
                (2 * SIZE..3 * SIZE + SIZE / 2).contains(&output),
                "{output}"
            );
            // Stored fields that are not output count until their layer is finished...
            let siblings = held_by(tree, "2:1", false);
            assert!((SIZE..SIZE + SIZE / 2).contains(&siblings), "{siblings}");
            // ...so those of nested layers count together.
            let nested = held_by(tree, "3:1", false);
            assert!(
                (2 * SIZE..2 * SIZE + SIZE / 2).contains(&nested),
                "{nested}"
            );
            // Every instance holds its own copy of what the component stores once.
            let doc = build(tree, "4:1", false, None).unwrap();
            let copy = heap_bytes(&doc["document"]["children"][0]["children"][0]);
            let (one, three) = (held_by(tree, "4:2", false), held_by(tree, "4:1", false));
            assert!(
                copy > 50_000 && three > one + 2 * copy,
                "{one} {three} {copy}"
            );
            // The renderer's input stays in the document it draws.
            let drawn = build(tree, "4:1", true, None).unwrap();
            let input = heap_bytes(&drawn["document"]["children"][0]["children"][0]["_r"]);
            let rendered = held_by(tree, "4:1", true);
            assert!(
                input > 0 && rendered > three + input,
                "{rendered} {three} {input}"
            );
        });
    }

    #[test]
    fn a_build_counts_the_fields_the_expansion_and_the_text_rows_it_holds() {
        use kiwi_schema::Value as K;
        const SIZE: usize = 100_000;
        let long = || K::String("n".repeat(SIZE));
        let empty = || K::Array(vec![stored(vec![]); 1000]);
        let row = |l| {
            stored(vec![
                ("styleID", K::UInt(l)),
                ("fontName", stored(vec![("family", long())])),
            ])
        };
        let text = stored(vec![
            ("characters", K::String("ab".into())),
            ("characterStyleIDs", K::Array(vec![K::UInt(1), K::UInt(2)])),
            ("styleOverrideTable", K::Array(vec![row(1), row(2)])),
        ]);
        let over = stored(vec![
            (
                "guidPath",
                stored(vec![("guids", K::Array(vec![local(6)]))]),
            ),
            ("fillPaints", empty()),
        ]);
        let data = stored(vec![
            ("symbolID", local(5)),
            ("symbolOverrides", K::Array(vec![over])),
        ]);
        let shadow = stored(vec![("name", long())]);
        let changes: Changes = vec![
            ("1:1".into(), change("FRAME", vec![("name", long())])),
            ("1:2".into(), change("FRAME", vec![("unread", empty())])),
            ("1:3".into(), change("TEXT", vec![("textData", text)])),
            ("1:4".into(), change("INSTANCE", vec![("symbolData", data)])),
            (
                "1:7".into(),
                change(
                    "RECTANGLE",
                    vec![("styleIdForEffect", stored(vec![("guid", local(8))]))],
                ),
            ),
            (
                "1:8".into(),
                change("RECTANGLE", vec![("effects", K::Array(vec![shadow]))]),
            ),
            ("4:1".into(), change("FRAME", vec![])),
            ("4:2".into(), instance(5)),
            ("4:3".into(), instance(5)),
            ("4:4".into(), instance(5)),
            ("1:5".into(), change("SYMBOL", vec![])),
            ("1:6".into(), change("RECTANGLE", vec![("name", long())])),
        ];
        let kids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let children = [
            ("4:1", kids(&["4:2", "4:3", "4:4"])),
            ("1:5", kids(&["1:6"])),
        ];
        with_tree(&changes, &children, |tree| {
            // A lone layer: its fields and its output.
            assert!(held_by(tree, "1:1", false) > 2 * SIZE);
            // Empty objects are measured before the layer is converted.
            assert!(held_by(tree, "1:2", false) > 1000 * 600);
            // Two rows, in the stored fields, the renderer's input and the finished table.
            let text = held_by(tree, "1:3", false);
            assert!((6 * SIZE..7 * SIZE).contains(&text), "{text}");
            // A copy of a linked style's effects is one of the layer's fields; the style is also
            // measured when its name is read.
            assert!(held_by(tree, "1:7", false) > 2 * SIZE);
            // The expansion stays beside the document built from it.
            let bounds = || Bounds {
                work: LIMITS.expand_work,
                bytes: LIMITS.expand_bytes,
                depth: crate::expand::MAX_DEPTH,
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(3600),
                stop: None,
            };
            let expanded =
                |root| expand_instances_held(tree, root, None, usize::MAX, false, bounds()).bytes;
            let doc = heap_bytes(&build(tree, "4:1", true, None).unwrap()["document"]);
            let (ex, held) = (expanded("4:1"), held_by(tree, "4:1", true));
            assert!(ex > 3 * SIZE && held > doc + ex, "{held} {doc} {ex}");
            // An override is the instance's own copy.
            assert!(expanded("1:4") > expanded("4:2") + 1000 * size_of::<Json>());
        });
    }

    #[test]
    fn a_build_counts_the_overrides_the_variables_and_the_surroundings_it_keeps() {
        use kiwi_schema::Value as K;
        const SIZE: usize = 100_000;
        let long = || K::String("n".repeat(SIZE));
        let paints = || K::Array(vec![stored(vec![("name", long())])]);
        let under = |parent| ("parentIndex", stored(vec![("guid", local(parent))]));
        // An override of a layer that does not exist, so that no expanded node carries it.
        let over = stored(vec![
            (
                "guidPath",
                stored(vec![("guids", K::Array(vec![local(99)]))]),
            ),
            ("fillPaints", paints()),
        ]);
        let data = stored(vec![
            ("symbolID", local(21)),
            ("symbolOverrides", K::Array(vec![over])),
        ]);
        let set = |key: Vec<(&'static str, K<'static>)>| {
            let mut fields = vec![("unread", long())];
            fields.extend(key);
            change("VARIABLE", fields)
        };
        // A text set by a property, and an instance that assigns one.
        let property = || {
            let text = K::Enum("Field", "TEXT_DATA");
            let property = stored(vec![("defID", local(9)), ("componentPropNodeField", text)]);
            ("componentPropRefs", K::Array(vec![property]))
        };
        let assigned = |main| {
            let fields = vec![
                ("symbolData", stored(vec![("symbolID", local(main))])),
                ("componentPropAssignments", K::Array(vec![stored(vec![])])),
            ];
            change("INSTANCE", fields)
        };
        let changes = |variables: Vec<K<'static>>| -> Changes {
            let mut all: Changes = vec![
                ("0:0".into(), change("DOCUMENT", vec![])),
                ("0:1".into(), change("CANVAS", vec![])),
                ("1:1".into(), change("FRAME", vec![])),
                ("1:2".into(), change("FRAME", vec![("unread", long())])),
                ("1:3".into(), change("FRAME", vec![under(2)])),
                (
                    "1:20".into(),
                    change("INSTANCE", vec![("symbolData", data.clone())]),
                ),
                (
                    "1:7".into(),
                    change("FRAME", vec![under(2), ("name", long())]),
                ),
                ("1:21".into(), change("SYMBOL", vec![])),
                ("1:22".into(), instance(23)),
                ("1:23".into(), change("SYMBOL", vec![])),
                ("1:24".into(), instance(25)),
                ("1:25".into(), change("SYMBOL", vec![])),
                ("1:26".into(), change("RECTANGLE", vec![])),
                ("1:30".into(), instance(31)),
                ("1:36".into(), assigned(31)),
                ("1:31".into(), change("SYMBOL", vec![])),
                ("1:37".into(), instance(38)),
                ("1:38".into(), change("SYMBOL", vec![])),
                ("1:39".into(), instance(40)),
                ("1:40".into(), change("SYMBOL", vec![])),
                (
                    "1:32".into(),
                    change("TEXT", vec![("textData", long()), property()]),
                ),
                ("1:41".into(), assigned(42)),
                ("1:42".into(), change("SYMBOL", vec![])),
                ("1:43".into(), change("TEXT", vec![("textData", long())])),
                ("1:33".into(), instance(34)),
                ("1:34".into(), change("SYMBOL", vec![])),
                (
                    "1:35".into(),
                    change("FRAME", vec![("gridRowSpan", long())]),
                ),
            ];
            let id = |i| format!("2:{i}");
            all.extend(variables.into_iter().enumerate().map(|(i, v)| (id(i), v)));
            all
        };
        let kids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let children = |variables: &[&str]| {
            [
                ("0:0", kids(&["0:1"])),
                ("0:1", kids(variables)),
                ("1:21", kids(&["1:22"])),
                ("1:23", kids(&["1:24"])),
                ("1:25", kids(&["1:26"])),
                ("1:31", kids(&["1:32"])),
                ("1:42", kids(&["1:43"])),
                ("1:38", kids(&["1:30"])),
                ("1:40", kids(&["1:36"])),
                ("1:34", kids(&["1:35"])),
            ]
        };
        with_tree(&changes(vec![]), &children(&[]), |tree| {
            // The selected layer's parent stays until the layer is finished.
            assert!(held_by(tree, "1:7", false) > 3 * SIZE);
            // Each nested instance keeps its own copy of the outer overrides, and one more is
            // refused when the most it could take does not fit.
            let limits = |held| Limits { held, ..LIMITS };
            let run = |held| expand_within(tree, "1:20", None, 0, limits(held), false);
            let most = SIZE * HEAP_PER_BYTE;
            assert!(run(2 * SIZE + most).is_err() && run(3 * SIZE + most).is_ok());
            // The component's own text is not copied unless a property is assigned to it.
            assert!(expand_within(tree, "1:30", None, 0, limits(SIZE), false).is_ok());
            // With one the text counts, whether or not the assignment turns out to set it.
            assert!(expand_within(tree, "1:36", None, 0, limits(SIZE), false).is_err());
            assert!(expand_within(tree, "1:41", None, 0, limits(SIZE), false).is_ok());
            // It is not charged either, except in a search or diff, which set no such limit.
            let bounds = || Bounds {
                work: LIMITS.expand_work,
                bytes: SIZE * 3 / 2,
                depth: crate::expand::MAX_DEPTH,
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(3600),
                stop: None,
            };
            let stop = |held| expand_instances_held(tree, "1:30", None, held, false, bounds()).stop;
            assert_eq!(
                (stop(LIMITS.held), stop(usize::MAX)),
                (None, Some(Stop::Bytes))
            );
            // Nor for an instance inside another one.
            assert!(expand_within(tree, "1:37", None, 0, limits(SIZE), false).is_ok());
            assert!(expand_within(tree, "1:39", None, 0, limits(SIZE), false).is_err());
            // What a layer copies is measured first too.
            assert!(expand_within(tree, "1:33", None, 0, limits(2 * SIZE), false).is_err());
            // Only the expanded nodes are left once it is done.
            assert!(run(1 << 24).unwrap().unwrap().1 < SIZE);
        });
        // A variable with a library key is kept under its id and its key.
        let keyed = vec![set(vec![]), set(vec![("key", K::String("k".into()))])];
        with_tree(&changes(keyed), &children(&["2:0", "2:1"]), |tree| {
            let limits = |held| Limits { held, ..LIMITS };
            let run = |root, held| build_within(tree, root, false, None, limits(held));
            let over = "memory of the file's variables";
            let few = run("1:1", 3 * SIZE).unwrap_err().to_string();
            assert!(
                few.contains(over) && few.contains("smaller local copy"),
                "{few}"
            );
            assert!(run("1:1", 4 * SIZE).is_ok());
            // What the rest of the build holds comes on top.
            let more = run("1:3", 4 * SIZE).unwrap_err().to_string();
            assert!(more.contains("memory of the selected layers"), "{more}");
        });
        // So do the file's annotation categories.
        let categories = K::Array(vec![stored(vec![("unread", long())])]);
        let mut listed = changes(vec![]);
        listed[0].1 = change("DOCUMENT", vec![("annotationCategories", categories)]);
        with_tree(&listed, &children(&[]), |tree| {
            assert!(held_by(tree, "1:3", false) > 2 * SIZE);
        });
        // So does the expansion.
        with_tree(&changes(vec![]), &children(&[]), |tree| {
            let run = |held| expand_within(tree, "1:20", None, held, LIMITS, false);
            assert!(run(0).is_ok() && run(LIMITS.held - SIZE).is_err());
        });
    }

    #[test]
    fn every_stored_node_a_build_reads_is_measured_first() {
        use kiwi_schema::Value as K;
        const SIZE: usize = 10_000;
        let long = || ("unread", K::String("n".repeat(SIZE)));
        // Under the limit alone, over it with another one.
        let most = || ("unread", K::String("n".repeat(SIZE * 6 / 10)));
        let under = |parent| ("parentIndex", stored(vec![("guid", local(parent))]));
        let link = |style| stored(vec![("guid", local(style))]);
        let row = stored(vec![("styleID", K::UInt(1)), ("styleIdForText", link(9))]);
        let ranged = stored(vec![
            ("characters", K::String("a".into())),
            ("characterStyleIDs", K::Array(vec![K::UInt(1)])),
            ("styleOverrideTable", K::Array(vec![row])),
        ]);
        let modes = stored(vec![("entries", K::Array(vec![stored(vec![long()])]))]);
        let changes: Changes = vec![
            ("1:1".into(), change("FRAME", vec![under(2)])),
            ("1:2".into(), change("FRAME", vec![long()])),
            ("1:3".into(), instance(4)),
            ("1:4".into(), change("SYMBOL", vec![long()])),
            ("1:5".into(), change("FRAME", vec![under(6)])),
            ("1:6".into(), change("FRAME", vec![under(7)])),
            (
                "1:7".into(),
                change("FRAME", vec![("variableModeBySetMap", modes)]),
            ),
            ("1:8".into(), change("TEXT", vec![("textData", ranged)])),
            ("1:9".into(), change("TEXT", vec![long()])),
            (
                "1:10".into(),
                change("RECTANGLE", vec![("styleIdForEffect", link(9))]),
            ),
            ("1:11".into(), instance(12)),
            ("1:12".into(), change("SYMBOL", vec![under(13)])),
            (
                "1:13".into(),
                change("FRAME", vec![("isStateGroup", K::Bool(true)), long()]),
            ),
            (
                "1:14".into(),
                change("TEXT", vec![("styleIdForText", link(9))]),
            ),
            ("1:15".into(), change("SYMBOL", vec![under(13)])),
            ("1:19".into(), instance(20)),
            ("1:20".into(), change("SYMBOL", vec![under(21)])),
            (
                "1:21".into(),
                change("FRAME", vec![("isStateGroup", K::Bool(true)), under(22)]),
            ),
            (
                "1:22".into(),
                change("FRAME", vec![("componentPropDefs", long().1)]),
            ),
            ("1:23".into(), instance(24)),
            ("1:24".into(), change("SYMBOL", vec![under(25)])),
            ("1:25".into(), change("FRAME", vec![long()])),
            ("1:26".into(), instance(27)),
            ("1:27".into(), change("SYMBOL", vec![under(28), most()])),
            (
                "1:28".into(),
                change("FRAME", vec![("componentPropDefs", most().1)]),
            ),
        ];
        let refused = |changes: &Changes, children: &[(&str, Vec<String>)], root: &str| {
            with_tree(changes, children, |tree| {
                assert!(build(tree, root, false, None).is_ok(), "{root}");
                let limits = Limits {
                    layer: SIZE,
                    ..LIMITS
                };
                let e = build_within(tree, root, false, None, limits).unwrap_err();
                assert!(e.to_string().contains("one layer (limit 10000)"), "{e}");
            });
        };
        // The parent, the main component, an outer ancestor's modes, a range's text style, a
        // style's name, a component set, a text's style, a component's set, a set's
        // parent and a component together with its set.
        for root in [
            "1:1", "1:3", "1:5", "1:8", "1:10", "1:11", "1:14", "1:15", "1:19", "1:26",
        ] {
            refused(&changes, &[], root);
        }
        // A frame that only holds the component is not read.
        with_tree(&changes, &[], |tree| {
            let limits = Limits {
                layer: SIZE,
                ..LIMITS
            };
            assert!(build_within(tree, "1:23", false, None, limits).is_ok());
        });
        let plain = || ("1:1".to_owned(), change("FRAME", vec![]));
        let variable = vec![
            plain(),
            ("0:1".into(), change("CANVAS", vec![])),
            ("2:1".into(), change("VARIABLE", vec![long()])),
        ];
        let children = [("0:0", vec!["0:1".into()]), ("0:1", vec!["2:1".into()])];
        refused(&variable, &children, "1:1");
        let categories = K::Array(vec![stored(vec![long()])]);
        let document = change("DOCUMENT", vec![("annotationCategories", categories)]);
        refused(&vec![plain(), ("0:0".into(), document)], &[], "1:1");
    }

    #[test]
    fn compare_expands_instances_with_stored_children_within_the_limits() {
        let changes: Changes = vec![
            ("1:1".into(), instance(2)),
            ("1:2".into(), change("SYMBOL", vec![])),
            ("1:3".into(), change("RECTANGLE", vec![])),
            ("1:4".into(), change("RECTANGLE", vec![])),
        ];
        let children = [("1:1", vec!["1:4".into()]), ("1:2", vec!["1:3".into()])];
        with_tree(&changes, &children, |tree| {
            let run = |over_stored, held| {
                let limits = Limits { held, ..LIMITS };
                expand_within(tree, "1:1", None, 0, limits, over_stored)
            };
            assert!(run(false, 0).unwrap().unwrap().0.nodes.is_empty());
            assert!(run(true, 0).is_err());
            let every = expand_every(tree, "1:1").unwrap().nodes;
            assert_eq!(every.keys().collect::<Vec<_>>(), ["I1:1;1:3"]);
        });
        // A chain deeper than any output, hidden from REST output by the stored child.
        let depth = crate::expand::MAX_DEPTH as u32 + 10;
        let mut changes: Changes = vec![("1:1".into(), instance(2))];
        let mut children = vec![("1:1".to_owned(), vec!["1:4".to_owned()])];
        changes.push(("1:4".into(), change("RECTANGLE", vec![])));
        for i in 0..depth {
            let (main, inner) = (2 + 10 * i, 3 + 10 * i);
            changes.push((format!("1:{main}"), change("SYMBOL", vec![])));
            changes.push((format!("1:{inner}"), instance(main + 10)));
            children.push((format!("1:{main}"), vec![format!("1:{inner}")]));
        }
        let children: Vec<_> = children.iter().map(|(p, c)| (&p[..], c.clone())).collect();
        with_tree(&changes, &children, |tree| {
            let every = expand_every(tree, "1:1").unwrap().nodes;
            assert_eq!(every.len(), crate::expand::MAX_DEPTH + 1);
        });
    }

    #[test]
    fn the_paths_nested_overrides_are_copied_under_are_measured_first() {
        use kiwi_schema::Value as K;
        // Every nested override is kept under the ids of all instances around it.
        let id = |i: u32| 4_000_000_000 + i;
        let (depth, count) = (100, 2000);
        let mut changes: Changes = vec![("1:1".into(), instance(id(0)))];
        let mut children = Vec::new();
        for i in 0..depth {
            let (main, inner) = (id(2 * i), id(2 * i + 1));
            changes.push((format!("1:{main}"), change("SYMBOL", vec![])));
            let overrides = if i + 1 == depth { count } else { 0 };
            let list = (0..overrides).map(|n| {
                let path = stored(vec![("guids", K::Array(vec![local(n)]))]);
                stored(vec![("guidPath", path), ("visible", K::Bool(true))])
            });
            let data = stored(vec![
                ("symbolID", local(id(2 * i + 2))),
                ("symbolOverrides", K::Array(list.collect())),
            ]);
            changes.push((
                format!("1:{inner}"),
                change("INSTANCE", vec![("symbolData", data)]),
            ));
            children.push((format!("1:{main}"), vec![format!("1:{inner}")]));
        }
        changes.push((format!("1:{}", id(2 * depth)), change("SYMBOL", vec![])));
        let children: Vec<_> = children.iter().map(|(p, c)| (&p[..], c.clone())).collect();
        with_tree(&changes, &children, |tree| {
            let run = |held| {
                let limits = Limits { held, ..LIMITS };
                expand_within(tree, "1:1", None, 0, limits, false).is_ok()
            };
            // The paths alone take 100 ids of 13 bytes, 2,000 times. They are plain strings, so
            // they count about as large as they are.
            assert!(!run(13 << 20) && run(20 << 20));
        });
    }

    #[test]
    fn an_expansion_stops_at_its_limits() {
        // 60 components, each holding two instances of the next: 2^60 layers.
        let mut changes: Changes = vec![("1:1".into(), instance(100))];
        let mut children = Vec::new();
        let ids: Vec<String> = (100..160).map(|c| format!("1:{c}")).collect();
        for (i, id) in ids.iter().enumerate() {
            changes.push((id.clone(), change("SYMBOL", vec![])));
            if i + 1 < ids.len() {
                let kids = [format!("{}:1", 100 + i), format!("{}:2", 100 + i)];
                for kid in &kids {
                    changes.push((kid.clone(), instance(101 + i as u32)));
                }
                children.push((id.as_str(), kids.to_vec()));
            }
        }
        with_tree(&changes, &children, |tree| {
            for (limits, kind) in [
                (
                    Limits {
                        held: 1 << 20,
                        // Far more than the refusal takes.
                        expand_work: 1_000_000,
                        ..LIMITS
                    },
                    "memory of the selected layers (limit 1048576)",
                ),
                (
                    Limits {
                        expand_work: 10_000,
                        ..LIMITS
                    },
                    "steps expanding instances (limit 10000)",
                ),
                (
                    Limits {
                        expand_bytes: 1 << 20,
                        ..LIMITS
                    },
                    "copied while expanding instances (limit 1048576)",
                ),
            ] {
                let e = build_within(tree, "1:1", false, None, limits).unwrap_err();
                assert_eq!(e.kind(), crate::ErrorKind::ParseBudget);
                assert!(e.to_string().contains(kind), "{e}");
            }
        });
    }

    #[test]
    fn a_layer_is_measured_wherever_its_json_could_pass_the_limit() {
        use kiwi_schema::Value as K;
        for v in [
            K::Array(vec![stored(vec![]); 1000]),
            K::Array(vec![stored(vec![("a", K::UInt(1))]); 1000]),
            K::Array(vec![K::UInt(1); 1000]),
            K::String("a".repeat(1000)),
            K::Bytes(vec![0; 1000]),
        ] {
            let bytes = crate::expand::kiwi_bytes(&v, &mut usize::MAX.clone());
            let heap = kiwi_heap_bytes(&v);
            assert!(heap <= bytes * HEAP_PER_BYTE, "{heap} {bytes}");
            assert!(heap >= heap_bytes(&to_json(&v)), "{v:?}");
        }
    }

    #[test]
    fn letter_spacing_percent_is_relative_to_font_size() {
        let k = obj(json!({
            "fontSize": 20.0,
            "fontName": { "family": "Inter", "postscript": "Inter-SemiBold", "style": "Semi Bold" },
            "letterSpacing": { "units": "PERCENT", "value": 10.0 },
            "lineHeight": { "units": "PIXELS", "value": 28.0 },
        }));
        let style = text_style(&k);
        assert_eq!(
            (
                &style["letterSpacing"],
                &style["lineHeightPx"],
                &style["fontWeight"]
            ),
            (&json!(2.0), &json!(28.0), &json!(600))
        );
    }

    fn noto(line_height: Json) -> Obj {
        obj(json!({
            "fontSize": 14.0,
            "fontName": { "family": "Noto Sans SC", "postscript": "NotoSansSC-Medium", "style": "Medium" },
            "lineHeight": line_height,
            "derivedTextData": { "fontMetaData": [{ "fontLineHeight": 1.4479999542236328 }] },
        }))
    }

    #[test]
    fn auto_line_height_is_the_fonts_own() {
        let style = text_style(&noto(json!({ "units": "PERCENT", "value": 100.0 })));
        assert_eq!(
            (
                style["lineHeightPx"].as_f64().map(|v| (v * 1e3).round()),
                &style["lineHeightUnit"],
                style.get("lineHeightPercentFontSize")
            ),
            (Some(20272.0), &json!("INTRINSIC_%"), None)
        );
    }

    #[test]
    fn pixel_line_height_percents_round_like_figma() {
        let style = text_style(&noto(json!({ "units": "PIXELS", "value": 20.0 })));
        assert_eq!(
            (
                &style["lineHeightPercent"],
                &style["lineHeightPercentFontSize"]
            ),
            (&json!(98.65824890136719), &json!(142.85714721679688))
        );
    }

    #[test]
    fn a_font_size_override_also_lists_the_line_height_it_moves() {
        assert_eq!(
            override_fields("fontSize"),
            [
                "fontSize",
                "lineHeightPx",
                "lineHeightPercent",
                "lineHeightPercentFontSize",
                "lineHeightUnit"
            ]
        );
    }

    #[test]
    fn bound_paint_takes_the_inherited_mode_through_an_alias() {
        let mode = |s: u64| json!({ "sessionID": s, "localID": 0 });
        let set = |key: &str, modes: &[u64]| {
            let modes: Vec<_> = modes.iter().map(|m| json!({ "id": mode(*m) })).collect();
            json!({ "key": key, "variableSetModes": modes })
        };
        let value = |m: u64, value: Json| json!({ "modeID": mode(m), "variableData": value });
        let color = |r: f64, a: f64| json!({ "dataType": "COLOR", "value": { "colorValue": { "r": r, "g": 0.0, "b": 0.0, "a": a } } });
        let alias = |key: &str| json!({ "dataType": "ALIAS", "value": { "alias": { "assetRef": { "key": key } } } });
        // A themed library variable whose dark mode points at a single-mode primitive.
        let vars = Vars::from([
            ("theme".into(), vec![set("theme", &[1, 2])]),
            ("base".into(), vec![set("base", &[9])]),
            (
                "accent".into(),
                vec![json!({
                    "variableSetID": { "assetRef": { "key": "theme" } },
                    "variableDataValues": { "entries": [value(1, color(0.1, 1.0)), value(2, alias("red"))] },
                })],
            ),
            (
                "red".into(),
                vec![json!({
                    "variableSetID": { "assetRef": { "key": "base" } },
                    "variableDataValues": { "entries": [value(9, color(0.9, 0.4))] },
                })],
            ),
        ]);
        let frame = json!({ "entries": [
            { "variableSetID": { "assetRef": { "key": "theme" } }, "variableModeID": mode(2) },
        ] });
        let modes = with_modes(&vars, &frame, &Modes::new());
        let mut fills = json!([{
            "type": "SOLID",
            "color": { "r": 0.1, "g": 0.0, "b": 0.0, "a": 1.0 },
            "colorVar": alias("accent"),
        }]);
        bind_paints(&vars, Some(&mut fills), &modes);
        assert_eq!(
            (&fills[0]["color"], &fills[0]["opacity"]),
            (
                &json!({ "r": 0.9, "g": 0.0, "b": 0.0, "a": 1.0 }),
                &json!(0.4)
            )
        );
    }

    /// Kiwi values from JSON, for a tree without a file: whole numbers are `UInt`, others `Float`.
    fn kiwi(v: &Json, field: &str) -> kiwi_schema::Value<'static> {
        use kiwi_schema::Value as K;
        let leak = |s: &str| -> &'static str { Box::leak(s.to_owned().into_boxed_str()) };
        match v {
            Json::String(s) if matches!(field, "type" | "dataType") => K::Enum("Test", leak(s)),
            Json::String(s) => K::String(s.clone()),
            Json::Number(n) if n.is_u64() => K::UInt(n.as_u64().unwrap() as u32),
            Json::Number(n) => K::Float(n.as_f64().unwrap() as f32),
            Json::Array(a) => K::Array(a.iter().map(|x| kiwi(x, "")).collect()),
            Json::Object(o) => {
                let fields = o.iter().map(|(k, x)| (leak(k), kiwi(x, k)));
                K::Object("Test", fields.collect())
            }
            _ => panic!("no kiwi value for {v}"),
        }
    }

    fn nodes_of(tree: &Tree) -> Json {
        nodes(tree, "1:70")
    }

    /// A Theme collection (modes 1:11 and 1:12), Brand extending it (1:31), Sub extending Brand
    /// (1:51), a component whose layer binds a Theme color, and a frame in `mode` of `set` with
    /// an instance that replaces that color by 0.75.
    fn extended_collections(set: u64, mode: u64) -> Vec<Json> {
        let id = |l: u64| json!({ "sessionID": 1, "localID": l });
        let r = |l: u64| json!({ "guid": id(l) });
        let color = |r: f64| json!({ "r": r, "g": 0.0, "b": 0.0, "a": 1.0 });
        let value = |m: u64, c: f64| json!({ "modeID": id(m), "variableData": { "dataType": "COLOR", "value": { "colorValue": color(c) } } });
        let node = |l: u64, parent: u64, kind: &str, mut rest: Json| {
            rest["guid"] = id(l);
            rest["type"] = json!(kind);
            rest["parentIndex"] = json!({ "guid": id(parent), "position": "a" });
            rest
        };
        let paint = |c: f64| {
            json!([{ "type": "SOLID", "color": color(c),
                "colorVar": { "dataType": "ALIAS", "value": { "alias": r(20) } } }])
        };
        let size = json!({ "x": 20.0, "y": 20.0 });
        vec![
            json!({ "guid": { "sessionID": 0, "localID": 0 }, "type": "DOCUMENT" }),
            json!({ "guid": id(1), "type": "CANVAS",
                "parentIndex": { "guid": { "sessionID": 0, "localID": 0 }, "position": "a" } }),
            node(
                10,
                1,
                "VARIABLE_SET",
                json!({ "name": "Theme", "variableSetModes": [
                { "id": id(11), "sortPosition": "a" }, { "id": id(12), "sortPosition": "b" }] }),
            ),
            node(
                20,
                1,
                "VARIABLE",
                json!({ "variableSetID": r(10),
                "variableDataValues": { "entries": [value(11, 0.125), value(12, 0.25)] } }),
            ),
            node(
                30,
                1,
                "VARIABLE_SET",
                json!({ "name": "Brand", "variableSetModes": [
                { "id": id(31), "parentVariableSetId": r(10), "parentModeId": id(11) }] }),
            ),
            node(
                50,
                1,
                "VARIABLE_SET",
                json!({ "name": "Sub", "variableSetModes": [
                { "id": id(51), "parentVariableSetId": r(30), "parentModeId": id(31) }] }),
            ),
            node(60, 1, "SYMBOL", json!({ "size": size })),
            node(
                61,
                60,
                "RECTANGLE",
                json!({ "size": size, "fillPaints": paint(0.125) }),
            ),
            node(
                70,
                1,
                "FRAME",
                json!({ "size": size, "variableModeBySetMap": { "entries": [
                { "variableSetID": r(set), "variableModeID": id(mode) }] } }),
            ),
            node(
                71,
                70,
                "INSTANCE",
                json!({ "size": size, "symbolData": { "symbolID": id(60),
                "symbolOverrides": [{ "guidPath": { "guids": [id(61)] }, "fillPaints": paint(0.75) }] } }),
            ),
        ]
    }

    #[test]
    fn an_extended_collection_keeps_the_stored_color_and_says_so() {
        let run = |set, mode| {
            let message = kiwi(
                &json!({ "nodeChanges": extended_collections(set, mode) }),
                "",
            );
            let doc = nodes(&Tree::new(&message), "1:70");
            let color = doc["document"]["children"][0]["children"][0]["fills"][0]["color"]["r"]
                .as_f64()
                .unwrap();
            let features: Vec<_> = doc["_figlens"]["handoffDiagnostics"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| i["feature"].as_str().unwrap().to_owned())
                .collect();
            (color, features)
        };
        let noted = vec!["extendedCollectionColors", "extendedCollections"];
        let noted: Vec<_> = noted.into_iter().map(String::from).collect();
        assert_eq!(run(30, 31), (0.75, noted.clone()));
        assert_eq!(run(50, 51), (0.75, noted), "through another extension");
        assert_eq!(run(10, 12), (0.25, vec![]), "the collection's own mode");
    }

    #[test]
    fn the_effects_of_a_linked_style_win_over_the_stored_ones() {
        let id = |l: u64| json!({ "sessionID": 1, "localID": l });
        let effect = |r: f64, bound: bool| {
            let mut e = json!({ "type": "DROP_SHADOW", "radius": 4.0,
                "spread": 2.0, "offset": { "x": 6.0, "y": 8.0 },
                "color": { "r": r, "g": 0.0, "b": 0.0, "a": 0.5 } });
            if bound {
                e["colorVar"] = json!({ "dataType": "ALIAS",
                    "value": { "alias": { "guid": id(20) } } });
            }
            json!([e])
        };
        // The layer in the main and the instance's override of it both store 0.75. The color
        // variable is 0.125 in mode 11 and 0.25 in mode 12.
        let run = |mode: (u64, u64), stored: Json, style: Option<Json>, factor: f64| {
            let mut nodes = extended_collections(mode.0, mode.1);
            let link = json!({ "guid": id(80) });
            for layer in [7, 9] {
                let o = match layer {
                    7 => &mut nodes[7],
                    _ => &mut nodes[9]["symbolData"]["symbolOverrides"][0],
                };
                o.as_object_mut().unwrap().remove("fillPaints");
                o["effects"] = stored.clone();
                o["styleIdForEffect"] = link.clone();
            }
            nodes[9]["symbolData"]["uniformScaleFactor"] = json!(factor);
            if let Some(effects) = style {
                nodes.push(
                    json!({ "guid": id(80), "type": "RECTANGLE", "styleType": "EFFECT",
                    "parentIndex": { "guid": id(1), "position": "b" }, "effects": effects }),
                );
            }
            let message = kiwi(&json!({ "nodeChanges": nodes }), "");
            let tree = Tree::new(&message);
            let direct = super::nodes(&tree, "1:61")["document"]["effects"].clone();
            let doc = render_nodes(&tree, "1:70");
            let layer = &doc["document"]["children"][0]["children"][0];
            assert_eq!(
                layer["_r"]["effects"].as_array().map(Vec::len),
                layer["effects"].as_array().map(Vec::len),
                "the renderer reads the same effects"
            );
            let features: Vec<_> = doc["_figlens"]["handoffDiagnostics"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| i["feature"].as_str().unwrap().to_owned())
                .collect();
            (direct, layer["effects"].clone(), features)
        };
        let color = |e: &Json| {
            let c = &e[0]["color"];
            (c["r"].as_f64().unwrap(), c["a"].as_f64().unwrap())
        };
        let (theme, extended) = ((10, 12), (30, 31));

        let (direct, inner, _) = run(theme, effect(0.75, true), Some(effect(1.0, false)), 1.0);
        assert_eq!([color(&direct), color(&inner)], [(1.0, 0.5); 2]);
        assert!(inner[0]["boundVariables"].is_null(), "the style binds none");
        // Without a stored effect, and with a style that has none.
        let (direct, inner, _) = run(theme, json!([]), Some(effect(1.0, false)), 1.0);
        assert_eq!([color(&direct), color(&inner)], [(1.0, 0.5); 2]);
        let (direct, inner, _) = run(theme, effect(0.75, false), Some(json!([])), 1.0);
        assert_eq!([direct, inner], [json!([]), json!([])]);
        // A style this file does not hold leaves the stored effects.
        let (direct, inner, _) = run(theme, effect(0.75, false), None, 1.0);
        assert_eq!([color(&direct), color(&inner)], [(0.75, 0.5); 2]);

        // Lengths follow the instance's scale.
        let (direct, inner, _) = run(theme, effect(0.75, false), Some(effect(1.0, false)), 2.0);
        for (e, k) in [(direct, 1.0), (inner, 2.0)] {
            assert_eq!(e[0]["radius"].as_f64(), Some(4.0 * k));
            assert_eq!(e[0]["spread"].as_f64(), Some(2.0 * k));
            assert_eq!(e[0]["offset"]["y"].as_f64(), Some(8.0 * k));
        }

        // A bound color and its alpha are those of the mode where the layer is.
        let (direct, inner, features) =
            run(theme, effect(0.75, false), Some(effect(1.0, true)), 1.0);
        assert_eq!([color(&direct), color(&inner)], [(0.125, 1.0), (0.25, 1.0)]);
        assert!(inner[0]["boundVariables"]["color"].is_object());
        assert!(features.is_empty());
        // An extended collection's own value is unread: the stored color stays if it binds the
        // same variable, else the style's does, and the response says so.
        for (bound, expected) in [(true, 0.75), (false, 1.0)] {
            let (_, inner, features) =
                run(extended, effect(0.75, bound), Some(effect(1.0, true)), 1.0);
            assert_eq!(color(&inner), (expected, 0.5));
            assert_eq!(
                features,
                ["extendedCollectionColors", "extendedCollections"]
            );
        }
    }

    #[test]
    fn the_bound_lengths_of_an_effect_style_follow_the_mode_of_the_layer() {
        let id = |l: u64| json!({ "sessionID": 1, "localID": l });
        // Variables 21 to 24 are their id in mode 11 and ten times that in mode 12.
        let effect = |v: f64, bound: bool| {
            let mut e = json!({ "type": "DROP_SHADOW", "radius": v, "spread": v,
                "offset": { "x": v, "y": v } });
            for (var, l) in ["radiusVar", "spreadVar", "xVar", "yVar"].iter().zip(21..) {
                if bound {
                    e[*var] = json!({ "dataType": "ALIAS",
                        "value": { "alias": { "guid": id(l) } } });
                }
            }
            json!([e])
        };
        let run = |mode: (u64, u64), stored: Json, factor: f64| {
            let mut nodes = extended_collections(mode.0, mode.1);
            for l in 21..25u64 {
                let value = |m: u64, v: f64| {
                    json!({ "modeID": id(m), "variableData": { "dataType": "FLOAT",
                        "value": { "floatValue": v } } })
                };
                let values = [value(11, l as f64), value(12, 10.0 * l as f64)];
                nodes.push(json!({ "guid": id(l), "type": "VARIABLE",
                    "parentIndex": { "guid": id(1), "position": "a" },
                    "variableSetID": { "guid": id(10) },
                    "variableDataValues": { "entries": values } }));
            }
            nodes.push(
                json!({ "guid": id(80), "type": "RECTANGLE", "styleType": "EFFECT",
                "parentIndex": { "guid": id(1), "position": "b" }, "effects": effect(1.0, true) }),
            );
            nodes[7]["effects"] = stored;
            nodes[7]["styleIdForEffect"] = json!({ "guid": id(80) });
            nodes[9]["symbolData"]["uniformScaleFactor"] = json!(factor);
            let message = kiwi(&json!({ "nodeChanges": nodes }), "");
            let tree = Tree::new(&message);
            let lengths = |n: &Json| {
                let e = &n["effects"][0];
                let list = [
                    &e["radius"],
                    &e["spread"],
                    &e["offset"]["x"],
                    &e["offset"]["y"],
                ];
                list.map(|v| v.as_f64().unwrap())
            };
            let main = super::nodes(&tree, "1:61");
            let frame = super::nodes(&tree, "1:70");
            (
                lengths(&main["document"]),
                lengths(&frame["document"]["children"][0]["children"][0]),
            )
        };
        let first = [21.0, 22.0, 23.0, 24.0];
        let second = first.map(|v| 10.0 * v);
        let plain = || effect(4.0, false);
        assert_eq!(run((10, 12), plain(), 1.0), (first, second));
        let doubled = second.map(|v| 2.0 * v);
        assert_eq!(run((10, 12), plain(), 2.0), (first, doubled));
        // An extended collection's own value is unread: the stored length stays, at the
        // instance's scale, if it binds the same variable, else the style's does.
        let bound = effect(4.0, true);
        assert_eq!(run((30, 31), bound, 2.0), (first, [8.0; 4]));
        assert_eq!(run((30, 31), plain(), 2.0), (first, [2.0; 4]));
    }

    #[test]
    fn a_malformed_effect_style_gives_only_values_of_the_right_type() {
        let id = |l: u64| json!({ "sessionID": 1, "localID": l });
        let bind = |l: u64| json!({ "dataType": "ALIAS", "value": { "alias": { "guid": id(l) } } });
        let color = json!({ "r": 1.0, "g": 0.0, "b": 0.0, "a": 1.0 });
        // The layer in the instance stores `effect` too, so that an extended collection (mode 31)
        // would keep its values. Variable 21 has `value`; 20 is a color.
        let run = |effect: &Json, value: Json, mode: (u64, u64)| {
            let mut nodes = extended_collections(mode.0, mode.1);
            let data = json!({ "dataType": "FLOAT", "value": value });
            let entries = [11, 12].map(|m| json!({ "modeID": id(m), "variableData": data }));
            nodes.push(json!({ "guid": id(21), "type": "VARIABLE",
                "parentIndex": { "guid": id(1), "position": "a" },
                "variableSetID": { "guid": id(10) },
                "variableDataValues": { "entries": entries } }));
            nodes.push(
                json!({ "guid": id(80), "type": "RECTANGLE", "styleType": "EFFECT",
                "parentIndex": { "guid": id(1), "position": "b" }, "effects": [effect] }),
            );
            nodes[7]["effects"] = json!([effect]);
            let own = &mut nodes[9]["symbolData"]["symbolOverrides"][0];
            own.as_object_mut().unwrap().remove("fillPaints");
            if let Some(var) = effect.get("colorVar") {
                nodes[7]["fillPaints"][0]["colorVar"] = var.clone();
            }
            nodes[7]["styleIdForEffect"] = json!({ "guid": id(80) });
            let message = kiwi(&json!({ "nodeChanges": nodes }), "");
            let doc = super::nodes(&Tree::new(&message), "1:70");
            doc["document"]["children"][0]["children"][0].clone()
        };
        for mode in [(10, 12), (30, 31)] {
            for offset in [json!(3.0), json!("a"), json!([1.0])] {
                let effect = json!({ "type": "DROP_SHADOW", "radius": 4.0, "color": color,
                    "offset": offset, "xVar": bind(21) });
                let layer = run(&effect, json!({ "floatValue": 9.0 }), mode);
                let x = (mode.1 == 12).then(|| json!(9.0));
                assert_eq!(layer["effects"][0]["offset"].get("x"), x.as_ref());
            }
            // A number without its value, a string, and a color bound to a number or a length to
            // a color: the style's own values stay.
            for (value, length, tint) in [
                (json!({}), 21, 21),
                (json!({ "floatValue": "a" }), 21, 21),
                (json!({ "floatValue": 9.0 }), 20, 21),
            ] {
                let effect = json!({ "type": "DROP_SHADOW", "radius": 4.0, "color": color,
                    "offset": { "x": 6.0, "y": 8.0 }, "xVar": bind(length),
                    "radiusVar": bind(length), "colorVar": bind(tint) });
                let layer = run(&effect, value, mode);
                let e = &layer["effects"][0];
                assert_eq!(e["radius"].as_f64(), Some(4.0));
                assert_eq!(e["offset"]["x"].as_f64(), Some(6.0));
                assert_eq!(e["color"]["r"].as_f64(), Some(1.0));
                assert_eq!(layer["fills"][0]["color"]["r"].as_f64(), Some(0.125));
            }
        }
    }

    #[test]
    fn a_style_color_an_extended_collection_decides_keeps_the_stored_one() {
        // `change` edits the nodes, the override's fields and the style.
        let run = |set, mode, change: &dyn Fn(&mut Vec<Json>)| {
            let id = |l: u64| json!({ "sessionID": 1, "localID": l });
            let mut nodes = extended_collections(set, mode);
            let mut style = nodes[7].clone();
            style["guid"] = id(80);
            style["parentIndex"]["guid"] = id(1);
            style["styleType"] = json!("FILL");
            nodes.push(style);
            nodes[9]["symbolData"]["symbolOverrides"][0]["styleIdForFill"] =
                json!({ "guid": id(80) });
            change(&mut nodes);
            let message = kiwi(&json!({ "nodeChanges": nodes }), "");
            let doc = nodes_of(&Tree::new(&message));
            let fills = doc["document"]["children"][0]["children"][0]["fills"].clone();
            let items = &doc["_figlens"]["handoffDiagnostics"]["items"];
            assert!(fills[0]["boundVariables"].is_object());
            assert!(fills[0]["opacity"].is_null(), "opaque");
            (
                fills[0]["color"]["r"].as_f64().unwrap(),
                fills[1]["imageRef"].as_str().map(str::to_owned),
                items.as_array().map_or(0, Vec::len),
            )
        };
        let layer = |n: &mut Vec<Json>, f: &dyn Fn(&mut Json)| {
            f(&mut n[9]["symbolData"]["symbolOverrides"][0]["fillPaints"]);
        };
        assert_eq!(run(30, 31, &|_| {}), (0.75, None, 2));
        assert_eq!(run(10, 12, &|_| {}), (0.25, None, 0), "its own mode");
        // A stored paint without the style's variable is an old one.
        let unbound = |n: &mut Vec<Json>| {
            layer(n, &|p| {
                p[0].as_object_mut().unwrap().remove("colorVar");
            });
        };
        assert_eq!(run(30, 31, &unbound), (0.125, None, 2));
        // Only the color is kept: the other paints are the style's.
        let image = |hash: &str| json!({ "type": "IMAGE", "image": { "hash": hash } });
        let images = |n: &mut Vec<Json>| {
            layer(n, &|p| p.as_array_mut().unwrap().push(image("old")));
            let style = n[10]["fillPaints"].as_array_mut().unwrap();
            style.push(image("new"));
        };
        assert_eq!(run(30, 31, &images), (0.75, Some("new".into()), 2));
        // The stored color comes with its own opacity, here the default.
        let faint = |n: &mut Vec<Json>| n[10]["fillPaints"][0]["opacity"] = json!(0.5);
        assert_eq!(run(30, 31, &faint), (0.75, None, 2));
        // The style names the layer's variable by its library key.
        let keyed = |n: &mut Vec<Json>| {
            n[3]["key"] = json!("accent");
            n[3]["version"] = json!("1:0");
            n[10]["fillPaints"][0]["colorVar"]["value"]["alias"] =
                json!({ "assetRef": { "key": "accent", "version": "1:0" } });
        };
        assert_eq!(run(30, 31, &keyed), (0.75, None, 2));

        // Each gradient stop on its own: the first binds the same variable, the second does not.
        let id = |l: u64| json!({ "sessionID": 1, "localID": l });
        let mut nodes = extended_collections(30, 31);
        let stops = |nodes: &Vec<Json>, c: f64, second_bound: bool| {
            let mut stop = nodes[7]["fillPaints"][0].clone();
            stop["color"]["r"] = json!(c);
            stop["position"] = json!(0.5);
            let mut second = stop.clone();
            if !second_bound {
                second.as_object_mut().unwrap().remove("colorVar");
            }
            let stops = [stop, second];
            json!([{ "type": "GRADIENT_LINEAR", "stops": stops, "stopsVar": stops }])
        };
        let mut style = nodes[7].clone();
        style["guid"] = id(80);
        style["parentIndex"]["guid"] = id(1);
        style["styleType"] = json!("FILL");
        style["fillPaints"] = stops(&nodes, 0.125, true);
        let stored = stops(&nodes, 0.75, false);
        nodes.push(style);
        let layer = &mut nodes[9]["symbolData"]["symbolOverrides"][0];
        layer["styleIdForFill"] = json!({ "guid": id(80) });
        layer["fillPaints"] = stored;
        let message = kiwi(&json!({ "nodeChanges": nodes }), "");
        let doc = nodes_of(&Tree::new(&message));
        let stops = &doc["document"]["children"][0]["children"][0]["fills"][0]["gradientStops"];
        let reds = [0, 1].map(|i| stops[i]["color"]["r"].as_f64().unwrap());
        assert_eq!(reds, [0.75, 0.125]);
    }

    #[test]
    fn an_extended_collection_is_found_however_it_is_named() {
        let features = |nodes: Vec<Json>| {
            let message = kiwi(&json!({ "nodeChanges": nodes }), "");
            let tree = Tree::new(&message);
            let doc = self::nodes(&tree, "1:70");
            let named =
                crate::variables::variables(&tree, Some(&doc["document"])).unwrap()["_figlens"]["extendedCollections"]
                    [0]["name"]
                    .clone();
            let items = doc["_figlens"]["handoffDiagnostics"]["items"].clone();
            (items.as_array().map_or(0, Vec::len), named)
        };
        let expected = (2, json!("Brand"));

        // The library set is keyed; the extension names an older version of it.
        let mut keyed = extended_collections(30, 31);
        keyed[2]["key"] = json!("theme");
        keyed[2]["version"] = json!("2:0");
        let lib = |version: &str| json!({ "assetRef": { "key": "theme", "version": version } });
        assert_eq!(features(keyed.clone()), expected, "both by guid");
        keyed[3]["variableSetID"] = lib("2:0");
        assert_eq!(features(keyed.clone()), expected, "by key and by guid");
        keyed[4]["variableSetModes"][0]["parentVariableSetId"] = lib("1:0");
        assert_eq!(features(keyed), expected, "by two versions");

        // Only the set, not its modes, names the collection it extends.
        let mut backing = extended_collections(30, 31);
        backing[4]["variableSetModes"] = json!([{ "id": { "sessionID": 1, "localID": 31 } }]);
        backing[4]["backingVariableSetId"] = json!({ "guid": { "sessionID": 1, "localID": 10 } });
        assert_eq!(features(backing), expected, "by the set");

        // The same field on a variable makes it no collection.
        let mut variable = extended_collections(10, 11);
        variable.drain(4..6);
        variable[3]["name"] = json!("accent");
        variable[3]["backingVariableSetId"] = json!({ "guid": { "sessionID": 1, "localID": 10 } });
        assert_eq!(features(variable), (0, Json::Null), "a variable");

        let mut stale = extended_collections(30, 99);
        stale.remove(5);
        assert_eq!(features(stale), expected, "a mode the extension lacks");
    }

    #[test]
    fn an_extended_collection_is_noted_for_gradient_stops_and_text_styles() {
        let run = |nodes: Vec<Json>| {
            let message = kiwi(&json!({ "nodeChanges": nodes }), "");
            let doc = nodes_of(&Tree::new(&message));
            let items = doc["_figlens"]["handoffDiagnostics"]["items"].clone();
            let examples = |f: &str| {
                let item = items.as_array().unwrap().iter().find(|i| i["feature"] == f);
                item.map(|i| i["exampleNodeIds"].clone())
            };
            (
                examples("extendedCollectionColors"),
                examples("extendedCollections"),
            )
        };
        let mut gradient = extended_collections(30, 31);
        let solid = gradient[9]["symbolData"]["symbolOverrides"][0]["fillPaints"][0].clone();
        let mut stop = solid.clone();
        stop["position"] = json!(0.0);
        gradient[9]["symbolData"]["symbolOverrides"][0]["fillPaints"] =
            json!([{ "type": "GRADIENT_LINEAR", "stops": [stop.clone()], "stopsVar": [stop] }]);
        assert_eq!(run(gradient).0, Some(json!(["I1:71;1:61"])));

        // The size binding of a text style shows on the layer that uses the style.
        let id = |l: u64| json!({ "sessionID": 1, "localID": l });
        let mut text = extended_collections(30, 31);
        text.pop();
        text.push(json!({ "guid": id(80), "type": "TEXT", "styleType": "TEXT",
            "parentIndex": { "guid": id(1), "position": "a" },
            "variableConsumptionMap": { "entries": [{ "variableField": "FONT_SIZE", "variableData":
                { "dataType": "ALIAS", "value": { "alias": { "guid": id(20) } } } }] } }));
        text.push(
            json!({ "guid": id(81), "type": "TEXT", "size": { "x": 20.0, "y": 20.0 },
            "parentIndex": { "guid": id(70), "position": "a" },
            "styleIdForText": { "guid": id(80) } }),
        );
        assert_eq!(run(text), (None, Some(json!(["1:81"]))));
    }

    #[test]
    fn a_mode_of_the_extended_collection_wins_only_further_in() {
        let nodes = extended_collections(30, 31);
        let vars: HashMap<_, _> = nodes[2..6]
            .iter()
            .map(|n| (guid(&n["guid"]).unwrap(), vec![n.clone()]))
            .collect();
        let vars = Vars::from(vars);
        let entry = |set: u64, mode: u64| {
            let id = |l| json!({ "sessionID": 1, "localID": l });
            json!({ "variableSetID": { "guid": id(set) }, "variableModeID": id(mode) })
        };
        let brand = with_modes(&vars, &json!({ "entries": [entry(30, 31)] }), &Modes::new());
        assert_eq!(brand["1:10"], None);
        let inner = with_modes(&vars, &json!({ "entries": [entry(10, 12)] }), &brand);
        assert_eq!(inner["1:10"].as_deref(), Some("1:12"));
        let both = json!({ "entries": [entry(30, 31), entry(10, 12)] });
        assert_eq!(with_modes(&vars, &both, &Modes::new())["1:10"], None);
    }

    #[test]
    fn variables_and_exports_name_an_extended_collection() {
        let message = kiwi(&json!({ "nodeChanges": extended_collections(30, 31) }), "");
        let tree = Tree::new(&message);
        let id = |l: u64| format!("VariableCollectionId:1:{l}");
        assert_eq!(
            crate::variables::variables(&tree, None).unwrap()["_figlens"]["extendedCollections"],
            json!([
                { "id": id(30), "name": "Brand", "parentCollectionId": id(10) },
                { "id": id(50), "name": "Sub", "parentCollectionId": id(30) },
            ])
        );
        let (_, report) = crate::export::export(
            &tree,
            std::path::Path::new("unread.fig"),
            "1:70",
            crate::export::Format::Svg,
            false,
            1.0,
            80,
            None,
            None,
            &[],
        )
        .unwrap();
        let shot = resvg::tiny_skia::Pixmap::new(20, 20).unwrap();
        let options = crate::compare_image::Options::default();
        let path = std::path::Path::new("unread.fig");
        let compared = crate::compare_image::compare(&tree, path, "1:70", &shot, &options)
            .unwrap()
            .0;
        for report in [report.into(), compared] {
            let warnings = report["warnings"].as_array().unwrap();
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            let warning = warnings[0].as_str().unwrap();
            assert!(warning.contains("extendedCollectionColors"));
        }
    }

    #[test]
    fn foreground_blur_is_a_layer_blur_and_zero_spread_is_left_out() {
        let blur = effect(&json!({ "type": "FOREGROUND_BLUR", "radius": 4.0, "visible": true }));
        let shadow = effect(
            &json!({ "type": "INNER_SHADOW", "radius": 2.0, "spread": 0.0, "color": {}, "offset": {} }),
        );
        assert_eq!(
            (
                &blur["type"],
                shadow.get("spread"),
                shadow.get("showShadowBehindNode")
            ),
            (&json!("LAYER_BLUR"), None, None)
        );
    }

    #[test]
    fn each_bound_value_of_an_effect_is_listed_on_it_and_on_the_node() {
        let var = |l: u32| json!({ "dataType": "ALIAS", "value": { "alias": { "guid": { "sessionID": 1, "localID": l } } } });
        let a = |l: u32| json!({ "type": "VARIABLE_ALIAS", "id": format!("VariableID:1:{l}") });
        let shadow = json!({ "type": "DROP_SHADOW", "colorVar": var(1), "radiusVar": var(2),
            "spreadVar": var(3), "xVar": var(4), "yVar": var(5) });
        // An unbound value has no alias. A second effect repeats a variable. A blur that was a
        // shadow can keep the bindings of its color and offset, which a blur does not have.
        let blur = json!({ "type": "FOREGROUND_BLUR", "blurOpType": "NORMAL", "radiusVar": var(2),
            "colorVar": var(6), "xVar": var(7),
            "spreadVar": { "dataType": "FLOAT", "value": { "floatValue": 1.0 } } });
        assert_eq!(
            effect(&shadow)["boundVariables"],
            json!({ "color": a(1), "radius": a(2), "spread": a(3), "offsetX": a(4), "offsetY": a(5) })
        );
        let out = effect(&blur);
        assert_eq!(out["boundVariables"], json!({ "radius": a(2) }));
        assert_eq!(out["blurType"], "NORMAL");
        assert!(
            effect(&json!({ "type": "BACKGROUND_BLUR" }))
                .get("blurType")
                .is_none()
        );
        let k = obj(json!({ "effects": [shadow, blur] }));
        assert_eq!(
            bound_variables(&k)["effects"],
            json!([a(1), a(2), a(3), a(4), a(5)])
        );
    }

    #[test]
    fn a_progressive_blur_has_its_start_and_end() {
        let blur = |op: &str| {
            effect(
                &json!({ "type": "BACKGROUND_BLUR", "blurOpType": op, "radius": 24.0,
                "startRadius": 0.0, "startOffset": { "x": 0.5, "y": 0.25 },
                "endOffset": { "x": 0.5, "y": 1.0 } }),
            )
        };
        assert_eq!(
            blur("PROGRESSIVE"),
            json!({ "type": "BACKGROUND_BLUR", "visible": true, "radius": 24.0,
                "blurType": "PROGRESSIVE", "startRadius": 0.0,
                "startOffset": { "x": 0.5, "y": 0.25 }, "endOffset": { "x": 0.5, "y": 1.0 } })
        );
        assert!(blur("NORMAL").get("startRadius").is_none());
        let bare = effect(&json!({ "type": "BACKGROUND_BLUR", "blurOpType": "PROGRESSIVE" }));
        assert!(bare.get("startOffset").is_none());
    }

    #[test]
    fn newer_consumption_map_wins_and_font_style_binds_weight() {
        let lib = |key: &str| json!({ "dataType": "ALIAS", "value": { "alias": { "assetRef": { "key": key, "version": "1:2" } } } });
        let k = obj(json!({
            "variableConsumptionMap": { "entries": [{ "variableField": "STACK_PADDING_TOP", "variableData": lib("old") }] },
            "parameterConsumptionMap": { "entries": [
                { "variableField": "STACK_SPACING", "variableData": lib("gap") },
                { "variableField": "FONT_STYLE", "variableData": { "dataType": "FONT_STYLE", "value": { "fontStyleValue": { "asFloat": lib("weight") } } } },
            ] },
        }));
        let b = bound_variables(&k);
        assert_eq!(
            (
                b.get("paddingTop"),
                &b["itemSpacing"]["id"],
                &b["fontWeight"][0]["id"]
            ),
            (
                None,
                &json!("VariableID:gap/1:2"),
                &json!("VariableID:weight/1:2")
            )
        );
    }

    #[test]
    fn paint_aliases_list_each_color_and_stop_alias_once_in_first_seen_order() {
        let var = |l: u32| json!({ "dataType": "ALIAS", "value": { "alias": { "guid": { "sessionID": 1, "localID": l } } } });
        let paints = json!([
            { "colorVar": var(3), "stopsVar": [{ "colorVar": var(1) }, { "colorVar": var(3) }] },
            { "colorVar": var(1) },
            { "stopsVar": [{ "colorVar": var(2) }] },
        ]);
        let ids: Vec<Json> = paint_aliases(Some(&paints))
            .into_iter()
            .map(|a| a["id"].clone())
            .collect();
        assert_eq!(
            ids,
            [
                json!("VariableID:1:3"),
                json!("VariableID:1:1"),
                json!("VariableID:1:2")
            ]
        );
    }

    #[test]
    fn bound_variables_list_library_ones_by_key_then_local_ones_by_guid() {
        let mut ids = [
            "VariableID:6:14",
            "VariableID:6:4",
            "VariableID:b/9:9",
            "VariableID:a/1:1",
        ];
        ids.sort_by_key(|id| variable_order(id));
        assert_eq!(
            ids,
            [
                "VariableID:a/1:1",
                "VariableID:b/9:9",
                "VariableID:6:4",
                "VariableID:6:14"
            ]
        );
    }

    #[test]
    fn vertical_linear_gradient_handles_run_top_to_bottom() {
        // Kiwi stores the node-to-gradient transform; this one is a quarter turn.
        let t = json!({ "m00": 0.0, "m01": 1.0, "m02": 0.0, "m10": -1.0, "m11": 0.0, "m12": 1.0 });
        let h = handles("GRADIENT_LINEAR", &t);
        let points: Vec<(f64, f64)> = h
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap()))
            .collect();
        assert_eq!(points, [(0.5, 0.0), (0.5, 1.0), (0.0, 0.0)]);
    }
}
