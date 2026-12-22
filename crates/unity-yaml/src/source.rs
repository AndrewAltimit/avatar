//! Where a project's files come from: a directory on disk, or a set of files held in memory.
//!
//! The lint and stats passes read a project only through [`ProjectSource`], so the same rules run
//! over a checked-out Unity project, the contents of a `.unitypackage` that was never extracted,
//! and a folder dropped onto the docs site's inspector (wasm has no filesystem).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, BufReader, Cursor, Read, Seek};
use std::path::{Component, Path, PathBuf};

/// An open file.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Read access to a project's files.
pub trait ProjectSource: Sync {
    /// Every file under `dir`, recursively, in sorted path order.
    fn walk(&self, dir: &Path) -> Vec<PathBuf>;

    /// `true` if `path` is a readable file.
    fn is_file(&self, path: &Path) -> bool;

    /// The file's bytes.
    fn read(&self, path: &Path) -> io::Result<Cow<'_, [u8]>>;

    /// The file opened for reading, for formats that need only parts of a large file.
    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek + '_>>;

    /// The file as text; `None` if it is missing or not UTF-8.
    fn read_text(&self, path: &Path) -> Option<String> {
        String::from_utf8(self.read(path).ok()?.into_owned()).ok()
    }
}

/// The host filesystem.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiskSource;

impl ProjectSource for DiskSource {
    fn walk(&self, dir: &Path) -> Vec<PathBuf> {
        crate::walk_assets(dir)
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn read(&self, path: &Path) -> io::Result<Cow<'_, [u8]>> {
        std::fs::read(path).map(Cow::Owned)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek + '_>> {
        Ok(Box::new(BufReader::new(std::fs::File::open(path)?)))
    }
}

/// Files held in memory, keyed by project-relative path (`Assets/Avatar/Avatar.prefab`).
#[derive(Debug, Clone, Default)]
pub struct MemorySource {
    files: BTreeMap<PathBuf, Vec<u8>>,
}

impl MemorySource {
    /// Add a file. `path` is project-relative with `/` or `\` separators; `.` segments are dropped.
    /// Returns `false`, storing nothing, for an empty, absolute, or parent-escaping path.
    pub fn insert(&mut self, path: &str, bytes: Vec<u8>) -> bool {
        let mut key = PathBuf::new();
        for comp in Path::new(&path.replace('\\', "/")).components() {
            match comp {
                Component::Normal(s) => key.push(s),
                Component::CurDir => {}
                _ => return false,
            }
        }
        if key.as_os_str().is_empty() {
            return false;
        }
        self.files.insert(key, bytes);
        true
    }

    /// Add every file of `other`, replacing files at the same path.
    pub fn merge(&mut self, other: MemorySource) {
        self.files.extend(other.files);
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

impl ProjectSource for MemorySource {
    fn walk(&self, dir: &Path) -> Vec<PathBuf> {
        self.files
            .keys()
            .filter(|p| p.starts_with(dir))
            .cloned()
            .collect()
    }

    fn is_file(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    fn read(&self, path: &Path) -> io::Result<Cow<'_, [u8]>> {
        self.files
            .get(path)
            .map(|b| Cow::Borrowed(b.as_slice()))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.display().to_string()))
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek + '_>> {
        match self.files.get(path) {
            Some(bytes) => Ok(Box::new(Cursor::new(bytes.as_slice()))),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                path.display().to_string(),
            )),
        }
    }
}

/// Apply `f` to every item on a few worker threads, returning results in input order.
///
/// Project passes are dominated by reading and parsing many independent files. Capped at 8 workers
/// so a lint doesn't monopolize a workstation; runs inline for tiny inputs and on wasm.
pub fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let workers = if cfg!(target_family = "wasm") {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
    }
    .min(items.len());
    if workers <= 1 {
        return items.iter().map(f).collect();
    }

    // Workers pull the next index, so one huge scene doesn't stall a pre-assigned chunk.
    let next = AtomicUsize::new(0);
    let mut indexed: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else { break };
                        out.push((i, f(item)));
                    }
                    out
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| match h.join() {
                Ok(part) => part,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    });
    indexed.sort_unstable_by_key(|(i, _)| *i);
    indexed.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_source_normalizes_and_rejects_escapes() {
        let mut src = MemorySource::default();
        assert!(src.insert("Assets\\A\\x.asset", b"x".to_vec()));
        assert!(src.insert("./Assets/b.mat", b"b".to_vec()));
        assert!(!src.insert("../evil", vec![]));
        assert!(!src.insert("/etc/passwd", vec![]));
        assert!(!src.insert("", vec![]));
        assert_eq!(src.len(), 2);
        assert!(src.is_file(Path::new("Assets/A/x.asset")));
        assert_eq!(src.read_text(Path::new("Assets/b.mat")).unwrap(), "b");
        assert!(src.read(Path::new("Assets/none")).is_err());
        assert_eq!(src.walk(Path::new("Assets")).len(), 2);
        assert!(src.walk(Path::new("Packages")).is_empty());
    }

    #[test]
    fn par_map_keeps_input_order() {
        let items: Vec<usize> = (0..1000).collect();
        assert_eq!(par_map(&items, |i| i * 2)[999], 1998);
        assert!(par_map(&items, |i| *i).is_sorted());
        assert!(par_map(&[] as &[usize], |i| *i).is_empty());
    }
}
