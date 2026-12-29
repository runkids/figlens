//! Time and memory of the node index against the full decode. Prints counts, never names or text.
//!
//! `node-index-probe <file.fig> open|index|decode|check|same`: one mode for each process, because the
//! peak of a process never goes down. `check` compares the index with the decoded nodes, and `same`
//! the JSON of every screen from both trees. `eager|lazy <node>...` measures `nodes` for those ids.
use std::error::Error;
use std::path::Path;
use std::time::Instant;

use figlens::{Document, NodeEntry, Tree, guid_key};
use kiwi_schema::Value;
use serde_json::{Value as Json, json};

fn stage<T>(name: &str, rows: &mut Vec<Json>, action: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let value = action();
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    // Linux only; `null` on other systems.
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let peak = status.lines().find_map(|line| {
        line.strip_prefix("VmHWM:")?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    });
    rows.push(json!({"stage": name, "ms": ms, "peakRssKiB": peak}));
    value
}

const USAGE: &str = "usage: node-index-probe <file.fig> open|index|decode|check|same\n\
       node-index-probe <file.fig> eager|lazy <node>...";

/// The JSON of `nodes` for one id, or its error.
fn nodes_json(tree: &Tree, id: &str) -> String {
    match figlens::rest::resolve_nodes(tree, id) {
        Ok(json) => json.to_string(),
        Err(error) => format!("error: {error}"),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [file, mode, ids @ ..] = args.as_slice() else {
        return Err(USAGE.into());
    };
    let mut rows = Vec::new();
    let document = stage("open", &mut rows, || Document::open(Path::new(file)))?;
    let mut nodes = Json::Null;
    let mut index_bytes = Json::Null;
    let mut json_bytes = 0;
    match mode.as_str() {
        "open" => {}
        "index" => {
            let index = stage("index", &mut rows, || document.node_index())?;
            nodes = index.nodes.len().into();
            // The peak of the process hides it: opening the file needs more.
            let text =
                |node: &NodeEntry| node.position.len() + node.key.as_deref().map_or(0, str::len);
            let bytes = index.nodes.capacity() * size_of::<NodeEntry>()
                + index.blobs.capacity() * size_of::<std::ops::Range<usize>>()
                + index.nodes.iter().map(text).sum::<usize>();
            index_bytes = bytes.into();
        }
        "decode" => {
            let message = stage("preflightDecode", &mut rows, || document.message())?;
            nodes = stage("tree", &mut rows, || Tree::new(&message))
                .nodes
                .len()
                .into();
        }
        "check" => {
            let index = document.node_index()?.nodes;
            let message = document.message()?;
            let Some(Value::Array(decoded)) = message.get("nodeChanges") else {
                return Err("no nodeChanges".into());
            };
            // The index leaves out records without an id.
            let named = |node: &&Value| node.get("guid").and_then(guid_key).is_some();
            let decoded: Vec<_> = decoded.iter().filter(named).collect();
            let id = |guid: Option<(u32, u32)>| guid.map(|(s, l)| format!("{s}:{l}"));
            let same = index.len() == decoded.len()
                && index.iter().zip(decoded).all(|(entry, node)| {
                    let parent = node.get("parentIndex").and_then(|p| p.get("guid"));
                    id(entry.guid) == node.get("guid").and_then(guid_key)
                        && id(entry.parent) == parent.and_then(guid_key)
                        && entry.node_type
                            == node.get("type").and_then(|kind| match kind {
                                Value::Enum(_, name) => Some(*name),
                                _ => None,
                            })
                        && entry.key.as_deref() == node.get("key").map(|key| key.as_string())
                });
            if !same {
                return Err("the index and the decoded nodes differ".into());
            }
            nodes = index.len().into();
        }
        // The cost of `nodes` for some ids, with the whole message decoded or only what it reads.
        "eager" => {
            let message = stage("preflightDecode", &mut rows, || document.message())?;
            let tree = stage("tree", &mut rows, || Tree::new(&message));
            for id in ids {
                let json = stage("nodes", &mut rows, || nodes_json(&tree, id));
                json_bytes += json.len();
            }
        }
        "lazy" => {
            let source = stage("index", &mut rows, || document.lazy_nodes())?;
            let tree = stage("tree", &mut rows, || Tree::lazy(&source));
            for id in ids {
                let json = stage("nodes", &mut rows, || nodes_json(&tree, id));
                json_bytes += json.len();
            }
            nodes = json!({"decoded": source.decoded().0, "all": tree.nodes.len()});
        }
        // `nodes` for every child of every page: a fresh lazy tree for each one, so that no
        // screen hides what another one failed to read.
        "same" => {
            let message = document.message()?;
            let eager = Tree::new(&message);
            let mut screens = 0;
            for page in eager.children.get("0:0").into_iter().flatten() {
                for id in eager.children.get(page).into_iter().flatten() {
                    let source = document.lazy_nodes()?;
                    if nodes_json(&eager, id) != nodes_json(&Tree::lazy(&source), id) {
                        return Err(format!("{id} differs").into());
                    }
                    screens += 1;
                }
            }
            nodes = screens.into();
        }
        _ => return Err(USAGE.into()),
    }
    println!(
        "{}",
        json!({"mode": mode, "nodes": nodes, "indexBytes": index_bytes, "jsonBytes": json_bytes, "stages": rows})
    );
    Ok(())
}
