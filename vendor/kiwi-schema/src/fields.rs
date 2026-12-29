use std::collections::HashMap;
use std::iter::FromIterator;
use std::ops::Index;

use crate::Value;

/// The fields of a [Value::Object](enum.Value.html#variant.Object): a map from
/// name to value with the usual calls of a `HashMap`, kept as one array sorted
/// by name. Most Kiwi objects have a few fields, and a hash table for each of
/// them needs far more memory than the values in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fields<'a>(Vec<(&'a str, Value<'a>)>);

impl<'a> Fields<'a> {
    pub fn new() -> Self {
        Fields(Vec::new())
    }

    /// Sorts the entries once. The last value of a repeated name wins.
    pub(crate) fn from_entries(mut entries: Vec<(&'a str, Value<'a>)>) -> Self {
        // Stable, so that values of one name stay in the order they came in.
        entries.sort_by(|a, b| a.0.cmp(b.0));
        entries.dedup_by(|later, kept| {
            let repeated = later.0 == kept.0;
            if repeated {
                std::mem::swap(later, kept);
            }
            repeated
        });
        Fields(entries)
    }

    fn find(&self, name: &str) -> Result<usize, usize> {
        self.0.binary_search_by(|entry| entry.0.cmp(name))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.find(name).is_ok()
    }

    pub fn get(&self, name: &str) -> Option<&Value<'a>> {
        self.find(name).ok().map(|at| &self.0[at].1)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value<'a>> {
        match self.find(name) {
            Ok(at) => Some(&mut self.0[at].1),
            Err(_) => None,
        }
    }

    /// Returns the value that `name` had before.
    pub fn insert(&mut self, name: &'a str, value: Value<'a>) -> Option<Value<'a>> {
        match self.find(name) {
            Ok(at) => Some(std::mem::replace(&mut self.0[at].1, value)),
            Err(at) => {
                self.0.insert(at, (name, value));
                None
            }
        }
    }

    pub fn remove(&mut self, name: &str) -> Option<Value<'a>> {
        match self.find(name) {
            Ok(at) => Some(self.0.remove(at).1),
            Err(_) => None,
        }
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&&'a str, &Value<'a>)> {
        self.0.iter().map(|(name, value)| (name, value))
    }

    pub fn keys(&self) -> impl ExactSizeIterator<Item = &&'a str> {
        self.0.iter().map(|(name, _)| name)
    }

    pub fn values(&self) -> impl ExactSizeIterator<Item = &Value<'a>> {
        self.0.iter().map(|(_, value)| value)
    }
}

/// Collects the fields of one message. Figma writes them in the order of the
/// schema. A field that is not after the last one may be a repeated one, whose
/// old value must go now: a small file can repeat a field millions of times.
#[derive(Default)]
pub(crate) struct Builder<'a> {
    ordered: Vec<(&'a str, Value<'a>)>,
    next: usize,
    unordered: Option<HashMap<&'a str, Value<'a>>>,
}

impl<'a> Builder<'a> {
    /// `index` is the position of the field in its schema definition.
    pub(crate) fn push(&mut self, index: usize, name: &'a str, value: Value<'a>) {
        if self.unordered.is_none() && index >= self.next {
            self.next = index + 1;
            self.ordered.push((name, value));
        } else {
            let ordered = &mut self.ordered;
            self.unordered
                .get_or_insert_with(|| ordered.drain(..).collect())
                .insert(name, value);
        }
    }

    pub(crate) fn finish(self) -> Fields<'a> {
        match self.unordered {
            Some(fields) => exact(fields.into_iter()),
            None => exact(self.ordered.into_iter()),
        }
    }
}

/// Copies the fields to an array of just their size. Shrinking the one they were
/// collected in would leave a hole behind each message, and later allocations
/// then slow down.
fn exact<'a>(fields: impl ExactSizeIterator<Item = (&'a str, Value<'a>)>) -> Fields<'a> {
    let mut entries = Vec::with_capacity(fields.len());
    entries.extend(fields);
    Fields::from_entries(entries)
}

impl<'a> FromIterator<(&'a str, Value<'a>)> for Fields<'a> {
    fn from_iter<I: IntoIterator<Item = (&'a str, Value<'a>)>>(entries: I) -> Self {
        Fields::from_entries(entries.into_iter().collect())
    }
}

impl<'a, const N: usize> From<[(&'a str, Value<'a>); N]> for Fields<'a> {
    fn from(entries: [(&'a str, Value<'a>); N]) -> Self {
        Fields::from_entries(Vec::from(entries))
    }
}

impl<'a> Extend<(&'a str, Value<'a>)> for Fields<'a> {
    fn extend<I: IntoIterator<Item = (&'a str, Value<'a>)>>(&mut self, entries: I) {
        for (name, value) in entries {
            self.insert(name, value);
        }
    }
}

impl<'a> IntoIterator for Fields<'a> {
    type Item = (&'a str, Value<'a>);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

type Entry<'a> = (&'a str, Value<'a>);

impl<'b, 'a> IntoIterator for &'b Fields<'a> {
    type Item = (&'b &'a str, &'b Value<'a>);
    type IntoIter = std::iter::Map<std::slice::Iter<'b, Entry<'a>>, fn(&'b Entry<'a>) -> Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|(name, value)| (name, value))
    }
}

impl<'a> Index<&str> for Fields<'a> {
    type Output = Value<'a>;

    fn index(&self, name: &str) -> &Value<'a> {
        self.get(name).expect("no field with this name")
    }
}
