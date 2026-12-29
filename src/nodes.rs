//! The nodes and the blobs of a [`Tree`](crate::Tree), behind the lookups that the rest of the
//! crate uses. How they are stored stays here.
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Index;

use kiwi_schema::Value;

/// Nodes by id, with the lookups of a `HashMap`.
#[derive(Default)]
pub struct Nodes<'a>(HashMap<String, &'a Value<'a>>);

impl<'a> Nodes<'a> {
    pub(crate) fn insert(&mut self, id: String, node: &'a Value<'a>) {
        self.0.insert(id, node);
    }

    pub fn get<Q>(&self, id: &Q) -> Option<&&'a Value<'a>>
    where
        String: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.0.get(id)
    }

    pub fn contains_key<Q>(&self, id: &Q) -> bool
    where
        String: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.0.contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    /// Every node of the file with its id. The name shows at the call site that the caller needs
    /// the value of all of them, and not only of the ones it looks up.
    pub fn decode_all(&self) -> impl Iterator<Item = (&String, &&'a Value<'a>)> {
        self.0.iter()
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(&String) -> bool) {
        self.0.retain(|id, _| keep(id));
    }
}

impl<'a> From<HashMap<String, &'a Value<'a>>> for Nodes<'a> {
    fn from(nodes: HashMap<String, &'a Value<'a>>) -> Self {
        Nodes(nodes)
    }
}

impl<'a, Q> Index<&Q> for Nodes<'a>
where
    String: Borrow<Q>,
    Q: Eq + Hash + ?Sized,
{
    type Output = &'a Value<'a>;

    fn index(&self, id: &Q) -> &Self::Output {
        &self.0[id]
    }
}

/// The message's byte blobs by position.
#[derive(Default)]
pub struct Blobs<'a>(Vec<&'a Value<'a>>);

impl<'a> Blobs<'a> {
    pub fn get(&self, at: usize) -> Option<&'a Value<'a>> {
        self.0.get(at).copied()
    }
}

impl<'a> From<Vec<&'a Value<'a>>> for Blobs<'a> {
    fn from(blobs: Vec<&'a Value<'a>>) -> Self {
        Blobs(blobs)
    }
}
