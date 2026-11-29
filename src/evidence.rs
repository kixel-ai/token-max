//! The scan cache: what reading each transcript derived, kept so a later scan applies it
//! again instead of reading a transcript that has not changed.
//!
//! An entry holds one transcript's effects (see `reader.rs`), never a record's text, under a
//! key naming everything reading it depended on: the transcript's identity, length and
//! modification time, the subagent metadata beside it, its profiles and their roots, the
//! window and this build's analyzer. Removing the directory is always safe; the next scan
//! reads every transcript again.

use std::any::Any;
use std::cell::RefCell;
use std::sync::Arc;

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::collections::HashMap;

/// One shared value as an entry stores it: an earlier value's index, or the value itself.
#[derive(Serialize, Deserialize)]
enum Wire<A> {
    Seen(u32),
    New(A),
}

/// Values already written to the entry being written, by address, each kept alive so no
/// other value takes its address.
#[derive(Default)]
struct Writing {
    seen: HashMap<usize, u32>,
    kept: Vec<Box<dyn Any>>,
}

thread_local! {
    static WRITING: RefCell<Option<Writing>> = const { RefCell::new(None) };
    static READING: RefCell<Option<Vec<Box<dyn Any>>>> = const { RefCell::new(None) };
}

/// Writes values one after another, storing each shared value once.
#[derive(Default)]
pub(crate) struct Encoder {
    table: Option<Writing>,
    bytes: Vec<u8>,
}

impl Encoder {
    /// Append `value`.
    pub(crate) fn push<T: Serialize>(&mut self, value: &T) -> Result<(), postcard::Error> {
        let table = self.table.take().unwrap_or_default();
        WRITING.with(|w| w.replace(Some(table)));
        let written = postcard::to_extend(value, std::mem::take(&mut self.bytes));
        self.table = WRITING.with(|w| w.replace(None));
        self.bytes = written?;
        Ok(())
    }

    /// Everything appended.
    pub(crate) fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// Reads values an [`Encoder`] wrote, in order.
pub(crate) struct Decoder<'a> {
    table: Option<Vec<Box<dyn Any>>>,
    rest: &'a [u8],
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            table: Some(vec![]),
            rest: bytes,
        }
    }

    /// Whether every value has been read.
    pub(crate) fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    /// The next value.
    pub(crate) fn next<T: DeserializeOwned>(&mut self) -> Result<T, postcard::Error> {
        READING.with(|r| r.replace(self.table.take()));
        let read = postcard::take_from_bytes(self.rest);
        self.table = READING.with(|r| r.replace(None));
        let (value, rest) = read?;
        self.rest = rest;
        Ok(value)
    }
}

/// The index `address` was written at, if it was.
fn seen(address: usize) -> Option<Option<u32>> {
    WRITING.with(|w| Some(w.borrow().as_ref()?.seen.get(&address).copied()))
}

/// Note that `value`, at `address`, was written.
fn wrote(address: usize, value: Box<dyn Any>) {
    WRITING.with(|w| {
        if let Some(w) = w.borrow_mut().as_mut() {
            let index = w.kept.len() as u32;
            w.seen.insert(address, index);
            w.kept.push(value);
        }
    });
}

fn active() -> bool {
    READING.with(|r| r.borrow().is_some())
}

fn read<T: Clone + 'static, E: serde::de::Error>(index: u32) -> Result<T, E> {
    READING.with(|r| {
        r.borrow()
            .as_ref()
            .and_then(|r| r.get(index as usize))
            .and_then(|v| v.downcast_ref::<T>())
            .cloned()
            .ok_or_else(|| E::custom("unknown shared value"))
    })
}

fn keep<T: 'static>(value: T) {
    READING.with(|r| {
        if let Some(r) = r.borrow_mut().as_mut() {
            r.push(Box::new(value));
        }
    });
}

/// Serde for an `Arc` many values share, written once per entry; outside an entry, plain.
pub(crate) mod shared {
    use super::*;

    pub fn serialize<T, S>(value: &Arc<T>, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: ?Sized + Serialize + 'static,
        S: Serializer,
    {
        let address = Arc::as_ptr(value) as *const () as usize;
        match seen(address) {
            None => value.serialize(serializer),
            Some(Some(index)) => Wire::<&T>::Seen(index).serialize(serializer),
            Some(None) => {
                // Written after its contents, as reading registers it.
                let written = Wire::New(&**value).serialize(serializer)?;
                wrote(address, Box::new(value.clone()));
                Ok(written)
            }
        }
    }

    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Arc<T>, D::Error>
    where
        T: ?Sized + 'static,
        Arc<T>: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        if !active() {
            return Arc::<T>::deserialize(deserializer);
        }
        match Wire::<Arc<T>>::deserialize(deserializer)? {
            Wire::Seen(index) => read(index),
            Wire::New(value) => {
                keep(value.clone());
                Ok(value)
            }
        }
    }
}

/// [`shared`] for an optional `Arc`.
pub(crate) mod shared_option {
    use super::*;

    struct Ref<'a, T: ?Sized>(&'a Arc<T>);

    impl<T: ?Sized + Serialize + 'static> Serialize for Ref<'_, T> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            shared::serialize(self.0, serializer)
        }
    }

    struct Own<T: ?Sized>(Arc<T>);

    impl<'de, T: ?Sized + 'static> Deserialize<'de> for Own<T>
    where
        Arc<T>: Deserialize<'de>,
    {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            shared::deserialize(deserializer).map(Own)
        }
    }

    pub fn serialize<T, S>(value: &Option<Arc<T>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: ?Sized + Serialize + 'static,
        S: Serializer,
    {
        value.as_ref().map(Ref).serialize(serializer)
    }

    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<Arc<T>>, D::Error>
    where
        T: ?Sized + 'static,
        Arc<T>: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Ok(Option::<Own<T>>::deserialize(deserializer)?.map(|own| own.0))
    }
}

/// Write a list node: its base node, as shared, then how much of the base it keeps and its
/// own tail; `address` names the node.
pub(crate) fn write_node<B: Serialize, S: Serializer>(
    address: usize,
    node: (Option<&B>, usize, &Arc<[crate::model::Text]>),
    keep_alive: Box<dyn Any>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match seen(address) {
        None => Err(serde::ser::Error::custom(
            "a shared list is written only to the scan cache",
        )),
        Some(Some(index)) => Wire::<()>::Seen(index).serialize(serializer),
        Some(None) => {
            let written = Wire::New(node).serialize(serializer)?;
            wrote(address, keep_alive);
            Ok(written)
        }
    }
}

/// Read a list node [`write_node`] wrote, building it with `build`.
pub(crate) fn read_node<'de, T, B, D>(
    deserializer: D,
    build: impl FnOnce(Option<B>, usize, Arc<[crate::model::Text]>) -> T,
) -> Result<T, D::Error>
where
    T: Clone + 'static,
    B: DeserializeOwned,
    D: Deserializer<'de>,
{
    if !active() {
        return Err(D::Error::custom(
            "a shared list is read only from the scan cache",
        ));
    }
    match Wire::<(Option<B>, usize, Arc<[crate::model::Text]>)>::deserialize(deserializer)? {
        Wire::Seen(index) => read(index),
        Wire::New((base, keep_count, tail)) => {
            let node = build(base, keep_count, tail);
            keep(node.clone());
            Ok(node)
        }
    }
}
