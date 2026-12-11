//! The scan cache: what reading each transcript derived, kept so a later scan applies it
//! again instead of reading a transcript that has not changed.
//!
//! An entry holds one transcript's effects (see `reader.rs`), compressed, never a record's
//! text, under a key naming everything reading it depended on: the transcript's identity,
//! length and modification time, the subagent metadata beside it, its profiles and their
//! roots, the window and this build's analyzer. Removing the directory is always safe; the
//! next scan reads every transcript again.

use std::any::Any;
use std::cell::RefCell;
use std::sync::Arc;

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::collections::{HashMap, HashSet};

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

/// What reading an entry has met: its shared values by index, and the identifiers every
/// entry one cache reader decodes shares one copy of.
struct Decoding {
    table: Vec<Box<dyn Any>>,
    texts: HashSet<crate::model::Text>,
}

thread_local! {
    static WRITING: RefCell<Option<Writing>> = const { RefCell::new(None) };
    static READING: RefCell<Option<Decoding>> = const { RefCell::new(None) };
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
    state: Option<Decoding>,
    rest: &'a [u8],
}

impl<'a> Decoder<'a> {
    /// Read `bytes`, sharing identifiers with `texts`.
    pub(crate) fn new(bytes: &'a [u8], texts: HashSet<crate::model::Text>) -> Self {
        Self {
            state: Some(Decoding {
                table: vec![],
                texts,
            }),
            rest: bytes,
        }
    }

    /// The identifiers, with any this entry added.
    pub(crate) fn texts(self) -> HashSet<crate::model::Text> {
        self.state.map(|s| s.texts).unwrap_or_default()
    }

    /// Whether every value has been read.
    pub(crate) fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    /// The next value.
    pub(crate) fn next<T: DeserializeOwned>(&mut self) -> Result<T, postcard::Error> {
        READING.with(|r| r.replace(self.state.take()));
        let read = postcard::take_from_bytes(self.rest);
        self.state = READING.with(|r| r.replace(None));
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
            .and_then(|r| r.table.get(index as usize))
            .and_then(|v| v.downcast_ref::<T>())
            .cloned()
            .ok_or_else(|| E::custom("unknown shared value"))
    })
}

fn keep<T: 'static>(value: T) {
    READING.with(|r| {
        if let Some(r) = r.borrow_mut().as_mut() {
            r.table.push(Box::new(value));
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
            let node = build(base, keep_count, shared_texts(tail));
            keep(node.clone());
            Ok(node)
        }
    }
}

/// `texts` as the copies every entry this reader decodes shares: a list names identifiers
/// many lists in many transcripts name, which a fresh read shares too.
fn shared_texts(texts: Arc<[crate::model::Text]>) -> Arc<[crate::model::Text]> {
    READING.with(|r| match r.borrow_mut().as_mut() {
        Some(r) => texts
            .iter()
            .map(|text| match r.texts.get(&**text) {
                Some(shared) => shared.clone(),
                None => {
                    r.texts.insert(text.clone());
                    text.clone()
                }
            })
            .collect(),
        None => texts,
    })
}

/// The first bytes of every entry, naming its format.
const MAGIC: &[u8] = b"token-max scan cache 5\n";

/// The zstd level entries are compressed at: an entry repeats many identifiers, so even the
/// fastest level keeps about a quarter of its bytes, and populating the cache stays cheap.
const LEVEL: i32 = 1;

/// How long before the scan a transcript must have last changed to be kept, so a write later
/// in the same tick of a coarse clock can't leave an entry looking current.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(2);

/// Everything reading one transcript depended on besides its bytes: an entry is reused only
/// under an equal key.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Key {
    analyzer: String,
    file: String,
    harness: crate::model::Harness,
    profiles: Vec<String>,
    /// Each profile's root and aliases, where its auto memory lives.
    roots: Vec<Vec<String>>,
    since: Option<crate::model::Millis>,
    replay: bool,
    /// Whether native ids were read for T3.
    t3: bool,
    stat: Stat,
    /// A digest of the subagent metadata beside a Claude subagent transcript.
    sidecar: Option<[u8; 32]>,
}

/// How a scan reads its transcripts, which every key names.
pub(crate) struct Reading {
    pub since: Option<crate::model::Millis>,
    pub replay: bool,
    pub t3: bool,
    /// Each profile's root and aliases, by profile id.
    pub roots: HashMap<String, Vec<String>>,
}

/// A transcript's identity, snapshotted length and modification times: any append,
/// truncation or replacement changes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Stat {
    device: u64,
    inode: u64,
    bytes: u64,
    /// When it was last modified and, where the platform records it, last changed.
    modified: (u64, u32),
    changed: Option<(i64, i64)>,
}

impl Stat {
    /// The stat of `snapshot` as it is now; None when its file can't be inspected, or when it
    /// is no longer the file the snapshot froze.
    pub(crate) fn of(snapshot: &crate::model::Snapshot) -> Option<Self> {
        Self::of_file(&crate::safe::open_regular(&snapshot.file).ok()?, snapshot)
    }

    /// [`Stat::of`] through `file`, open at the snapshot's path.
    pub(crate) fn of_file(file: &std::fs::File, snapshot: &crate::model::Snapshot) -> Option<Self> {
        // Identity and times come from one handle, so a file swapped in between can't lend its
        // times to the snapshot's identity.
        let info = file.metadata().ok()?;
        let (device, inode) = crate::reader::file_identity(file).ok()?;
        let modified = info
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt;
            Some((info.ctime(), info.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let changed = None;
        if (device, inode) != (snapshot.device, snapshot.inode) || info.len() < snapshot.bytes {
            return None;
        }
        Some(Stat {
            device,
            inode,
            bytes: snapshot.bytes,
            modified: (modified.as_secs(), modified.subsec_nanos()),
            changed,
        })
    }

    /// Whether the transcript last changed long enough before `started` for a later change
    /// to change its stat.
    pub(crate) fn settled(&self, started: std::time::SystemTime) -> bool {
        let modified =
            std::time::UNIX_EPOCH + std::time::Duration::new(self.modified.0, self.modified.1);
        modified + SETTLED <= started
    }
}

impl Key {
    /// The key of `snapshot` as it is now; None when its file can't be inspected, or when it
    /// is no longer the file the snapshot froze.
    pub(crate) fn of(snapshot: &crate::model::Snapshot, reading: &Reading) -> Option<Self> {
        let stat = Stat::of(snapshot)?;
        let subagent = snapshot.harness == crate::model::Harness::Claude
            && crate::exposure::is_subagent(&snapshot.file);
        let sidecar: Option<[u8; 32]> = subagent
            .then(|| snapshot.file.strip_suffix(".jsonl"))
            .flatten()
            .and_then(|stem| {
                let path = format!("{stem}.meta.json");
                crate::safe::read_regular_capped(path, crate::safe::MAX_CONFIG_BYTES).ok()
            })
            .map(|bytes| sha2::Sha256::digest(&bytes).into());
        Some(Key {
            analyzer: crate::build_info::ANALYZER.to_string(),
            file: snapshot.file.clone(),
            harness: snapshot.harness,
            profiles: snapshot.profiles.clone(),
            roots: snapshot
                .profiles
                .iter()
                .map(|p| reading.roots.get(p).cloned().unwrap_or_default())
                .collect(),
            since: reading.since,
            replay: reading.replay,
            t3: reading.t3,
            stat,
            sidecar,
        })
    }

    /// Whether the transcript last changed long enough before `started` for a later change
    /// to change its key.
    pub(crate) fn settled(&self, started: std::time::SystemTime) -> bool {
        self.stat.settled(started)
    }

    /// The entry's file name: the same transcript under the same profiles always has the
    /// same entry, which a change replaces.
    fn name(&self) -> String {
        let named = postcard::to_stdvec(&(&self.file, self.harness, &self.profiles))
            .expect("a key serializes");
        let digest: [u8; 32] = sha2::Sha256::digest(&named).into();
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

use sha2::Digest as _;

/// What reading a transcript set on its snapshot.
#[derive(Serialize, Deserialize)]
pub(crate) struct Counts {
    pub deferred_bytes: u64,
    pub skipped_lines: u64,
    pub unreadable: crate::unreadable::Unreadable,
    pub lines: u64,
}

impl Counts {
    pub(crate) fn of(snapshot: &crate::model::Snapshot) -> Self {
        Counts {
            deferred_bytes: snapshot.deferred_bytes,
            skipped_lines: snapshot.skipped_lines,
            unreadable: snapshot.unreadable.clone(),
            lines: snapshot.lines,
        }
    }

    pub(crate) fn restore(self, snapshot: &mut crate::model::Snapshot) {
        snapshot.deferred_bytes = self.deferred_bytes;
        snapshot.skipped_lines = self.skipped_lines;
        snapshot.unreadable = self.unreadable;
        snapshot.lines = self.lines;
    }
}

/// One transcript's entry, read whole.
pub(crate) struct Entry<T> {
    pub counts: Counts,
    pub lookups: crate::exposure::Lookups,
    /// The effects, in record order.
    pub effects: Vec<T>,
}

/// A transcript's key, or None when its file can't be inspected, and its entry, if a whole
/// one is stored under that key.
pub(crate) type Read<T> = (Option<Key>, Option<Entry<T>>);

/// An entry's name, key and uncompressed contents, for the writer thread.
type Write = (String, Vec<u8>, Vec<u8>);

/// What the writer thread reuses from one entry to the next: the compressor's tables, and
/// the buffer an entry is built in.
struct Writer {
    dir: std::path::PathBuf,
    compressor: zstd::bulk::Compressor<'static>,
    bytes: Vec<u8>,
}

/// The scan cache's directory, and the entries one scan used.
pub(crate) struct Cache {
    dir: std::path::PathBuf,
    /// Entries this scan used or wrote, which collecting keeps.
    used: HashSet<String>,
    /// Compresses and writes entries off the scan's thread, a few behind it at most.
    writer: Option<(
        std::sync::mpsc::SyncSender<Write>,
        std::thread::JoinHandle<()>,
    )>,
}

/// How many threads read entries ahead of a scan. Applying an entry takes about half as long
/// as reading and decoding it, so two keep the scan busy and a third absorbs slow reads.
const READERS: usize = 3;

/// How many entries each reader holds decoded ahead of the scan, besides the one it is reading.
const AHEAD: usize = 1;

/// Reads and decodes one entry after another on one thread.
struct Loader {
    dir: std::path::PathBuf,
    /// The identifiers the entries it read so far name, one copy each.
    texts: HashSet<crate::model::Text>,
    /// The decompressor's tables, and buffers for the entry last read and its contents,
    /// reused from one entry to the next.
    decompressor: Option<zstd::bulk::Decompressor<'static>>,
    file: Vec<u8>,
    /// The effects, then the counts and lookups.
    contents: Vec<u8>,
}

/// The transcripts' keys and entries, read and decoded on other threads ahead of the scan
/// and handed to it in the transcripts' order.
pub(crate) struct Ahead<T> {
    /// Reader `i` reads transcripts `i`, `i + n`, `i + 2n` and so on, for `n` readers.
    readers: Vec<Reader<T>>,
    next: usize,
}

/// One reader thread, and what it hands over.
struct Reader<T> {
    receiver: std::sync::mpsc::Receiver<Read<T>>,
    /// Taken once the thread is joined.
    thread: Option<std::thread::JoinHandle<()>>,
}

impl<T> Ahead<T> {
    /// The next transcript's key and entry; None after the last transcript.
    pub(crate) fn next(&mut self) -> Option<Read<T>> {
        let count = self.readers.len();
        let reader = self.readers.get_mut(self.next % count.max(1))?;
        match reader.receiver.recv() {
            Ok(read) => {
                self.next += 1;
                Some(read)
            }
            // A reader stops early only by panicking, which the scan rethrows.
            Err(_) => match reader.thread.take().map(std::thread::JoinHandle::join) {
                Some(Err(panic)) => std::panic::resume_unwind(panic),
                _ => None,
            },
        }
    }
}

impl<T> Drop for Ahead<T> {
    /// Stop the readers: each one's next hand-off fails once its receiver is gone.
    fn drop(&mut self) {
        let threads: Vec<_> = self
            .readers
            .drain(..)
            .filter_map(|reader| reader.thread)
            .collect();
        for thread in threads {
            let _ = thread.join();
        }
    }
}

impl Cache {
    pub(crate) fn new(dir: std::path::PathBuf) -> Self {
        Self {
            dir,
            used: Default::default(),
            writer: None,
        }
    }

    /// Read each of `snapshots`' entries ahead of the scan, which takes them from the result
    /// in order.
    pub(crate) fn ahead<T: DeserializeOwned + Send + 'static>(
        &self,
        snapshots: Vec<crate::model::Snapshot>,
        reading: Arc<Reading>,
    ) -> Ahead<T> {
        let snapshots = Arc::new(snapshots);
        let count = READERS.min(snapshots.len());
        let readers = (0..count)
            .map(|first| {
                let (sender, receiver) = std::sync::mpsc::sync_channel(AHEAD);
                let snapshots = snapshots.clone();
                let reading = reading.clone();
                let mut loader = Loader {
                    dir: self.dir.clone(),
                    texts: Default::default(),
                    decompressor: None,
                    file: vec![],
                    contents: vec![],
                };
                let thread = std::thread::spawn(move || {
                    for snapshot in snapshots.iter().skip(first).step_by(count) {
                        let key = Key::of(snapshot, &reading);
                        let entry = key.as_ref().and_then(|key| loader.load(key));
                        if sender.send((key, entry)).is_err() {
                            return;
                        }
                    }
                });
                Reader {
                    receiver,
                    thread: Some(thread),
                }
            })
            .collect();
        Ahead { readers, next: 0 }
    }

    /// Keep the entry under `key` when collecting, as one this scan used.
    pub(crate) fn used(&mut self, key: &Key) {
        self.used.insert(key.name());
    }

    /// Store what reading the transcript under `key` derived; [`write`] replaces its entry.
    pub(crate) fn store(
        &mut self,
        key: &Key,
        counts: &Counts,
        lookups: &crate::exposure::Lookups,
        effects: Encoder,
    ) {
        let name = key.name();
        self.used.insert(name.clone());
        let Ok(header) = postcard::to_stdvec(key) else {
            return;
        };
        // Appended to the effects rather than copied ahead of them; the effects' length ends
        // the contents.
        let effects = effects.finish();
        let Ok(length) = u32::try_from(effects.len()) else {
            return;
        };
        let body =
            postcard::to_extend(counts, effects).and_then(|b| postcard::to_extend(lookups, b));
        let Ok(mut body) = body else { return };
        body.extend_from_slice(&length.to_le_bytes());
        let (sender, _) = self.writer.get_or_insert_with(|| {
            let (sender, receiver) = std::sync::mpsc::sync_channel::<Write>(16);
            let dir = self.dir.clone();
            let writing = std::thread::spawn(move || {
                let Ok(compressor) = zstd::bulk::Compressor::new(LEVEL) else {
                    return;
                };
                let mut writer = Writer {
                    dir,
                    compressor,
                    bytes: vec![],
                };
                for (name, header, body) in receiver {
                    writer.write(&name, &header, &body);
                }
            });
            (sender, writing)
        });
        let _ = sender.send((name, header, body));
    }

    /// Finish writing, then remove the entries of transcripts that are gone, this scan's
    /// unfinished writes and any an interrupted scan left a day ago. An entry this scan didn't use, such as one a scan of other roots
    /// wrote, stays while its transcript does; no other file is touched.
    pub(crate) fn collect(mut self) {
        if let Some((sender, writing)) = self.writer.take() {
            drop(sender);
            let _ = writing.join();
        }
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let gone = if is_name(&name) {
                // Only an entry whose key names it, and whose transcript is gone; a damaged
                // entry of a live transcript is replaced when it is next read.
                !self.used.contains(&name)
                    && header(&entry.path()).is_some_and(|key| {
                        key.name() == name && !std::fs::exists(&key.file).unwrap_or(true)
                    })
            } else {
                leftover(&name, &entry, is_name)
            };
            if gone {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

impl Loader {
    /// The entry stored under `key`, if a whole one is; an unreadable or mismatched entry is
    /// none.
    fn load<T: DeserializeOwned>(&mut self, key: &Key) -> Option<Entry<T>> {
        self.file.clear();
        let mut file = crate::safe::open_regular(self.dir.join(key.name())).ok()?;
        std::io::Read::read_to_end(&mut file, &mut self.file).ok()?;
        let (stored, compressed) = parse(&self.file)?;
        // A changed transcript's entry is rejected before the work of decompressing it.
        if stored != *key {
            return None;
        }
        let size = zstd::bulk::Decompressor::upper_bound(compressed)?;
        let decompressor = match &mut self.decompressor {
            Some(decompressor) => decompressor,
            None => self
                .decompressor
                .insert(zstd::bulk::Decompressor::new().ok()?),
        };
        self.contents.clear();
        self.contents.try_reserve(size).ok()?;
        decompressor
            .decompress_to_buffer(compressed, &mut self.contents)
            .ok()?;
        // The counts and lookups follow the effects, whose length ends the contents.
        let (contents, effects) = self.contents.split_last_chunk::<4>()?;
        let effects = usize::try_from(u32::from_le_bytes(*effects)).ok()?;
        let (counts, rest) = postcard::take_from_bytes::<Counts>(contents.get(effects..)?).ok()?;
        let (lookups, rest) = postcard::take_from_bytes(rest).ok()?;
        if !rest.is_empty() {
            return None;
        }
        let mut decoder = Decoder::new(contents.get(..effects)?, std::mem::take(&mut self.texts));
        let mut read = vec![];
        let mut whole = true;
        while whole && !decoder.is_empty() {
            match decoder.next() {
                Ok(effect) => read.push(effect),
                Err(_) => whole = false,
            }
        }
        self.texts = decoder.texts();
        whole.then_some(Entry {
            counts,
            lookups,
            effects: read,
        })
    }
}

/// Whether `name` is an entry's name, as [`Key::name`] makes it.
fn is_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// An entry's key and its compressed contents; None when the entry is cut short or damaged.
fn parse(bytes: &[u8]) -> Option<(Key, &[u8])> {
    // A whole entry ends with its checksum; anything less is no entry.
    let (body, sum) = bytes.split_last_chunk::<8>()?;
    if checksum(body) != u64::from_le_bytes(*sum) {
        return None;
    }
    let (length, rest) = body.strip_prefix(MAGIC)?.split_first_chunk::<4>()?;
    let (key, rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
    Some((postcard::from_bytes(key).ok()?, rest))
}

/// The key at the head of the entry at `path`, read without the rest of the entry.
fn header(path: &std::path::Path) -> Option<Key> {
    use std::io::Read as _;
    let mut file = crate::safe::open_regular(path).ok()?;
    let mut head = [0; MAGIC.len() + 4];
    file.read_exact(&mut head).ok()?;
    let length = u32::from_le_bytes(*head.strip_prefix(MAGIC)?.first_chunk::<4>()?);
    // A key is a path, a few roots and some numbers; a longer one is no entry's.
    let mut key = vec![0; usize::try_from(length).ok().filter(|l| *l <= 1 << 20)?];
    file.read_exact(&mut key).ok()?;
    postcard::from_bytes(&key).ok()
}

/// An entry's key and contents, uncompressed, for tests that look inside one.
#[cfg(test)]
pub(crate) fn contents(entry: &[u8]) -> Vec<u8> {
    let (_, compressed) = parse(entry).unwrap();
    let mut bytes = entry[..entry.len() - 8 - compressed.len()].to_vec();
    bytes.extend(zstd::decode_all(compressed).unwrap());
    bytes
}

#[cfg(test)]
thread_local! {
    /// Transcripts this thread's scans read from the cache.
    pub(crate) static HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl Writer {
    /// Write the entry `name`: the length of its key `header`, the key, then `body`
    /// compressed. A failure leaves the transcript to be read next time.
    fn write(&mut self, name: &str, header: &[u8], body: &[u8]) {
        let Ok(length) = u32::try_from(header.len()) else {
            return;
        };
        let bytes = &mut self.bytes;
        bytes.clear();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(header);
        let start = bytes.len();
        bytes.reserve(zstd::zstd_safe::compress_bound(body.len()) + 8);
        let mut cursor = std::io::Cursor::new(&mut *bytes);
        cursor.set_position(start as u64);
        if self
            .compressor
            .compress_to_buffer(body, &mut cursor)
            .is_err()
        {
            return;
        }
        let sum = checksum(bytes);
        bytes.extend_from_slice(&sum.to_le_bytes());
        replace(&self.dir, name, bytes);
    }
}

/// Write `bytes` as the entry `name` in `dir`, replacing any entry of that name whole so no
/// reader sees part of it. A failure leaves any earlier entry as it was.
pub(crate) fn replace(dir: &std::path::Path, name: &str, bytes: &[u8]) {
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = dir.join(format!("{name}.{}.{n}.tmp", std::process::id()));
    let written = private_dir(dir)
        .and_then(|()| private_file(&temporary))
        .and_then(|mut file| std::io::Write::write_all(&mut file, bytes))
        .and_then(|()| std::fs::rename(&temporary, dir.join(name)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
}

/// Whether `entry`, named `name`, is a temporary file [`replace`] left for an entry named as
/// `base` accepts: this process's, or one an interrupted process left a day ago.
pub(crate) fn leftover(name: &str, entry: &std::fs::DirEntry, base: impl Fn(&str) -> bool) -> bool {
    // A temporary file is `<name>.<process>.<write>.tmp`. Another running process's is about
    // to be renamed into place, and a write takes far less than a day.
    const ABANDONED: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let mut parts = name.split('.');
    let process = parts
        .next()
        .filter(|n| base(n))
        .and_then(|_| parts.next()?.parse::<u32>().ok());
    let temporary = process.is_some()
        && parts.next().is_some_and(|w| w.parse::<u64>().is_ok())
        && parts.next() == Some("tmp")
        && parts.next().is_none();
    let abandoned = || {
        entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > ABANDONED))
    };
    temporary && (process == Some(std::process::id()) || abandoned())
}

/// Create `dir` readable only by this user, as the transcripts an entry derives from are.
fn private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Create a new file readable only by this user.
fn private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// A checksum of an entry's bytes, which a build computes the same every time.
pub(crate) fn checksum(bytes: &[u8]) -> u64 {
    use std::hash::BuildHasher;
    foldhash::fast::FixedState::with_seed(0).hash_one(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Readers hand each transcript over in order, and stop when the scan stops early.
    #[test]
    fn ahead_reads_in_order_and_stops_with_the_scan() {
        let w = crate::test_support::Workspace::new();
        let snapshots: Vec<_> = (0..4 * READERS)
            .map(|i| {
                let file = w.home.join(format!("{i}.jsonl"));
                std::fs::write(&file, "{}\n").unwrap();
                let opened = std::fs::File::open(&file).unwrap();
                let (device, inode) = crate::reader::file_identity(&opened).unwrap();
                crate::model::Snapshot {
                    file: file.to_string_lossy().into_owned(),
                    device,
                    inode,
                    bytes: 3,
                    ..crate::test_support::make_snapshot("p", &[], 0)
                }
            })
            .collect();
        let reading = Arc::new(Reading {
            since: None,
            replay: false,
            t3: false,
            roots: HashMap::default(),
        });
        let cache = Cache::new(w.home.join("cache"));
        let mut ahead = cache.ahead::<u8>(snapshots.clone(), reading.clone());
        for snapshot in &snapshots {
            let (key, entry) = ahead.next().unwrap();
            assert_eq!(key.unwrap().file, snapshot.file);
            assert!(entry.is_none());
        }
        assert!(ahead.next().is_none());
        // Every reader is blocked handing over a transcript the scan never takes.
        let mut ahead = cache.ahead::<u8>(snapshots, reading);
        ahead.next().unwrap();
        drop(ahead);
    }
}
