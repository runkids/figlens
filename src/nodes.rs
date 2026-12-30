//! The nodes of a [`Tree`](crate::Tree), decoded up front or each one on its first lookup.
//!
//! A lazy tree has every id, parent and child of the file from the node index. A lookup decodes
//! the node it asks for, so no lookup can miss a node that is in the file. Only
//! [`Nodes::decode_all`] decodes all of them.
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Index;
use std::sync::OnceLock;

use kiwi_schema::{Schema, Value};

use crate::parse::{FILE_WIDE, NodeIndex};

/// The undecoded message of a [`Document`](crate::Document) and the nodes decoded from it so far.
pub struct LazyNodes<'a> {
    schema: &'a Schema,
    message: &'a [u8],
    /// Whether its fields have old names (`crate::legacy`).
    old: bool,
    pub(crate) index: NodeIndex<'a>,
    /// Boxed, so that a node nothing reads costs a pointer and not a `Value`.
    nodes: Vec<OnceLock<Box<Value<'a>>>>,
    blobs: Vec<OnceLock<Box<Value<'a>>>>,
}

impl<'a> LazyNodes<'a> {
    pub(crate) fn new(schema: &'a Schema, message: &'a [u8], index: NodeIndex<'a>) -> Self {
        let empty = |len| std::iter::repeat_with(OnceLock::new).take(len).collect();
        LazyNodes {
            schema,
            message,
            old: crate::legacy::is_old(schema),
            nodes: empty(index.nodes.len()),
            blobs: empty(index.blobs.len()),
            index,
        }
    }

    /// Nodes and blobs decoded so far.
    pub fn decoded(&self) -> (usize, usize) {
        let count = |cells: &[OnceLock<_>]| cells.iter().filter(|c| c.get().is_some()).count();
        (count(&self.nodes), count(&self.blobs))
    }

    fn decode(&self, type_id: i32, bytes: std::ops::Range<usize>) -> Box<Value<'a>> {
        let value = Value::decode(self.schema, type_id, &self.message[bytes]);
        // The index walked these bytes under the rules of the decoder.
        let mut value = value.expect("the index accepts only what the decoder reads");
        if self.old {
            crate::legacy::upgrade(&mut value);
        }
        Box::new(value)
    }

    fn node(&self, at: usize) -> &Value<'a> {
        self.nodes[at].get_or_init(|| {
            self.decode(self.index.node_type_id, self.index.nodes[at].bytes.clone())
        })
    }

    fn blob(&self, at: usize) -> Option<&Value<'a>> {
        let bytes = self.index.blobs.get(at)?.clone();
        Some(self.blobs[at].get_or_init(|| self.decode(self.index.blob_type_id, bytes)))
    }
}

/// Adds the blob index of the image of each paint in `value`; a full image wins over a reduced
/// copy under the same hash.
fn image_blobs(value: &Value, out: &mut HashMap<String, u64>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| image_blobs(v, out)),
        Value::Object(_, fields) => {
            if let Some(image) = fields.get("image")
                && image.get("dataBlob").is_some()
            {
                let reduced = image.get(crate::legacy::REDUCED).is_some();
                let image = crate::to_json(image);
                if let (Some(hash), Some(blob)) =
                    (image["hash"].as_str(), image["dataBlob"].as_u64())
                    && !(reduced && out.contains_key(hash))
                {
                    out.insert(hash.to_owned(), blob);
                }
            }
            fields.values().for_each(|v| image_blobs(v, out));
        }
        _ => {}
    }
}

struct Slot<'a> {
    value: OnceLock<&'a Value<'a>>,
    /// Position in the index; unused in a tree that was decoded up front.
    at: usize,
}

/// Nodes by id, with the lookups of a `HashMap`.
#[derive(Default)]
pub struct Nodes<'a> {
    slots: HashMap<String, Slot<'a>>,
    lazy: Option<&'a LazyNodes<'a>>,
    image_blobs: OnceLock<HashMap<String, u64>>,
}

impl<'a> Nodes<'a> {
    pub(crate) fn lazy(lazy: &'a LazyNodes<'a>) -> Self {
        Nodes {
            slots: HashMap::with_capacity(lazy.index.nodes.len()),
            lazy: Some(lazy),
            image_blobs: OnceLock::new(),
        }
    }

    pub(crate) fn insert(&mut self, id: String, node: &'a Value<'a>) {
        let value = OnceLock::from(node);
        self.slots.insert(id, Slot { value, at: 0 });
    }

    /// Adds the node at position `at` of the index, not decoded.
    pub(crate) fn insert_lazy(&mut self, id: String, at: usize) {
        let value = OnceLock::new();
        self.slots.insert(id, Slot { value, at });
    }

    fn value<'t>(&'t self, slot: &'t Slot<'a>) -> &'t &'a Value<'a> {
        slot.value.get_or_init(|| match self.lazy {
            Some(lazy) => lazy.node(slot.at),
            None => unreachable!("a slot without a lazy source is made with its value"),
        })
    }

    pub fn get<Q>(&self, id: &Q) -> Option<&&'a Value<'a>>
    where
        String: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.slots.get(id).map(|slot| self.value(slot))
    }

    pub fn contains_key<Q>(&self, id: &Q) -> bool
    where
        String: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.slots.contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.slots.keys()
    }

    /// Every node of the file with its id: a lazy tree decodes the whole file for it.
    pub fn decode_all(&self) -> impl Iterator<Item = (&String, &&'a Value<'a>)> {
        self.slots.iter().map(|(id, slot)| (id, self.value(slot)))
    }

    /// Blob index of each image a bare canvas holds, by imageRef. The first call reads every node.
    pub(crate) fn image_blobs(&self) -> &HashMap<String, u64> {
        self.image_blobs.get_or_init(|| {
            let mut blobs = HashMap::new();
            self.decode_all()
                .for_each(|(_, node)| image_blobs(node, &mut blobs));
            blobs
        })
    }

    /// The `type` of a node, from the index when the tree is lazy.
    pub(crate) fn kind(&self, id: &str) -> Option<&str> {
        let slot = self.slots.get(id)?;
        let known = self.lazy.and_then(|l| l.index.nodes[slot.at].node_type);
        known.or_else(|| match self.value(slot).get("type")? {
            Value::Enum(_, name) => Some(*name),
            Value::String(name) => Some(name),
            _ => None,
        })
    }

    /// The nodes with a field of `FILE_WIDE`. A decoded tree filters by the same list, so a reader
    /// of a field that is not in it fails in both.
    pub(crate) fn file_wide(&self) -> impl Iterator<Item = (&String, &&'a Value<'a>)> {
        self.slots.iter().filter_map(|(id, slot)| {
            let listed = match self.lazy {
                Some(lazy) => lazy.index.nodes[slot.at].file_wide,
                None => FILE_WIDE.iter().any(|f| self.value(slot).get(f).is_some()),
            };
            listed.then(|| (id, self.value(slot)))
        })
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(&String) -> bool) {
        self.slots.retain(|id, _| keep(id));
    }
}

impl<'a> From<HashMap<String, &'a Value<'a>>> for Nodes<'a> {
    fn from(nodes: HashMap<String, &'a Value<'a>>) -> Self {
        let mut out = Nodes::default();
        for (id, node) in nodes {
            out.insert(id, node);
        }
        out
    }
}

impl<'a, Q> Index<&Q> for Nodes<'a>
where
    String: Borrow<Q>,
    Q: Eq + Hash + ?Sized,
{
    type Output = &'a Value<'a>;

    fn index(&self, id: &Q) -> &Self::Output {
        self.get(id).expect("no node with this id")
    }
}

/// The message's byte blobs by position.
pub enum Blobs<'a> {
    Decoded(Vec<&'a Value<'a>>),
    Lazy(&'a LazyNodes<'a>),
}

impl<'a> Blobs<'a> {
    pub fn get(&self, at: usize) -> Option<&'a Value<'a>> {
        match self {
            Blobs::Decoded(blobs) => blobs.get(at).copied(),
            Blobs::Lazy(lazy) => lazy.blob(at),
        }
    }
}

impl Default for Blobs<'_> {
    fn default() -> Self {
        Blobs::Decoded(Vec::new())
    }
}

impl<'a> From<Vec<&'a Value<'a>>> for Blobs<'a> {
    fn from(blobs: Vec<&'a Value<'a>>) -> Self {
        Blobs::Decoded(blobs)
    }
}

#[cfg(test)]
mod tests;
