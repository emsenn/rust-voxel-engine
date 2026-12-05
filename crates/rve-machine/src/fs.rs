//! The disk of a machine: a small hierarchical file system held in memory.
//!
//! Paths are absolute and `/`-separated. Everything under `/rom` comes from
//! the shared read-only [`Rom`]; the rest belongs to the machine and counts
//! against its quota.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

const MAX_PATH: usize = 200;

/// Read-only files shared by every machine: the operating system, the
/// programs and the manual.
#[derive(Default, Debug)]
pub struct Rom {
    files: BTreeMap<String, String>,
}

impl Rom {
    pub fn new() -> Rom {
        Rom::default()
    }

    /// Adds a file. `path` is relative to `/rom`, e.g. `help/turtle.txt`.
    pub fn add(&mut self, path: &str, content: impl Into<String>) {
        self.files.insert(format!("/rom/{}", path.trim_start_matches('/')), content.into());
    }

    fn is_dir(&self, path: &str) -> bool {
        let inside = format!("{path}/");
        path == "/rom" || self.files.range(inside.clone()..).next().is_some_and(|(p, _)| p.starts_with(&inside))
    }
}

/// Splits a path into its components, resolving `.` and `..`.
pub fn normalize(path: &str) -> Result<String, String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name if name.chars().any(|c| c.is_control()) => return Err("bad character in path".into()),
            name => parts.push(name),
        }
    }
    let path = format!("/{}", parts.join("/"));
    if path.len() > MAX_PATH {
        return Err("path is too long".into());
    }
    Ok(path)
}

fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(at) => &path[..at],
    }
}

fn is_rom(path: &str) -> bool {
    path == "/rom" || path.starts_with("/rom/")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileSystem {
    files: BTreeMap<String, String>,
    dirs: BTreeSet<String>,
    used: usize,
    quota: usize,
    #[serde(skip)]
    rom: Arc<Rom>,
    /// Counts changes, so that whoever keeps a copy can tell it is stale.
    #[serde(skip)]
    revision: u64,
}

impl FileSystem {
    pub fn new(rom: Arc<Rom>, quota: usize) -> FileSystem {
        FileSystem { files: BTreeMap::new(), dirs: BTreeSet::new(), used: 0, quota, rom, revision: 0 }
    }

    /// A number that changes whenever the disk's contents do.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Replaces the disk's contents with those of a saved disk, keeping
    /// this one's ROM and size. Files that no longer fit are left out,
    /// largest paths last.
    pub fn adopt(&mut self, saved: FileSystem) {
        self.files.clear();
        self.dirs.clear();
        self.used = 0;
        for dir in saved.dirs {
            let _ = self.mkdir(&dir);
        }
        for (path, content) in saved.files {
            let _ = self.write(&path, &content);
        }
        self.revision += 1;
    }

    /// Reattaches the ROM after deserialising.
    pub fn set_rom(&mut self, rom: Arc<Rom>) {
        self.rom = rom;
    }

    /// Bytes still available.
    pub fn free(&self) -> usize {
        self.quota.saturating_sub(self.used)
    }

    pub fn read(&self, path: &str) -> Result<Option<&str>, String> {
        let path = normalize(path)?;
        let file = if is_rom(&path) { self.rom.files.get(&path) } else { self.files.get(&path) };
        Ok(file.map(String::as_str))
    }

    pub fn is_dir(&self, path: &str) -> Result<bool, String> {
        let path = normalize(path)?;
        Ok(path == "/" || self.dirs.contains(&path) || self.rom.is_dir(&path))
    }

    pub fn exists(&self, path: &str) -> Result<bool, String> {
        Ok(self.read(path)?.is_some() || self.is_dir(path)?)
    }

    fn writable(&self, path: &str) -> Result<(), String> {
        if is_rom(path) {
            return Err("/rom is read-only".into());
        }
        if path == "/" {
            return Err("not a file".into());
        }
        Ok(())
    }

    /// Creates a directory and any missing parents.
    pub fn mkdir(&mut self, path: &str) -> Result<(), String> {
        let path = normalize(path)?;
        if path == "/" {
            return Ok(());
        }
        self.writable(&path)?;
        let mut dir = path.as_str();
        let mut missing = Vec::new();
        while dir != "/" {
            if self.files.contains_key(dir) {
                return Err(format!("{dir} is a file"));
            }
            if !self.dirs.contains(dir) {
                missing.push(dir.to_string());
            }
            dir = parent(dir);
        }
        let cost: usize = missing.iter().map(|d| d.len()).sum();
        if cost > self.free() {
            return Err("disk full".into());
        }
        if !missing.is_empty() {
            self.revision += 1;
        }
        self.used += cost;
        self.dirs.extend(missing);
        Ok(())
    }

    /// Writes a file, creating missing directories.
    pub fn write(&mut self, path: &str, content: &str) -> Result<(), String> {
        let path = normalize(path)?;
        self.writable(&path)?;
        if self.dirs.contains(&path) {
            return Err(format!("{path} is a directory"));
        }
        self.mkdir(parent(&path))?;
        let old = self.files.get(&path).map(|f| f.len() + path.len()).unwrap_or(0);
        let new = content.len() + path.len();
        if self.used - old + new > self.quota {
            return Err("disk full".into());
        }
        self.used = self.used - old + new;
        self.files.insert(path, content.into());
        self.revision += 1;
        Ok(())
    }

    /// Removes a file, or a directory with everything in it. Returns whether
    /// anything was there.
    pub fn delete(&mut self, path: &str) -> Result<bool, String> {
        let path = normalize(path)?;
        self.writable(&path)?;
        if let Some(file) = self.files.remove(&path) {
            self.used -= file.len() + path.len();
            self.revision += 1;
            return Ok(true);
        }
        if !self.dirs.remove(&path) {
            return Ok(false);
        }
        self.revision += 1;
        self.used -= path.len();
        let inside = format!("{path}/");
        let files: Vec<String> = self
            .files
            .range(inside.clone()..)
            .take_while(|(p, _)| p.starts_with(&inside))
            .map(|(p, _)| p.clone())
            .collect();
        for file in files {
            let content = self.files.remove(&file).expect("listed above");
            self.used -= content.len() + file.len();
        }
        let dirs: Vec<String> =
            self.dirs.range(inside.clone()..).take_while(|p| p.starts_with(&inside)).cloned().collect();
        for dir in dirs {
            self.dirs.remove(&dir);
            self.used -= dir.len();
        }
        Ok(true)
    }

    /// The names directly inside a directory, sorted; directories end in `/`.
    pub fn list(&self, path: &str) -> Result<Vec<String>, String> {
        let path = normalize(path)?;
        if !self.is_dir(&path)? {
            return Err(format!("{path} is not a directory"));
        }
        let inside = if path == "/" { "/".to_string() } else { format!("{path}/") };
        let mut names = BTreeSet::new();
        let files = if is_rom(&path) { &self.rom.files } else { &self.files };
        let all_files = files.keys().map(|p| (p, false));
        let all = all_files.chain(self.dirs.iter().map(|p| (p, true)));
        for (entry, is_dir) in all {
            let Some(rest) = entry.strip_prefix(&inside) else {
                continue;
            };
            match rest.split_once('/') {
                Some((dir, _)) => names.insert(format!("{dir}/")),
                None if is_dir => names.insert(format!("{rest}/")),
                None => names.insert(rest.to_string()),
            };
        }
        if path == "/" {
            names.insert("rom/".to_string());
        }
        // A directory and the files inside it both produce "name/".
        Ok(names.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk() -> FileSystem {
        let mut rom = Rom::new();
        rom.add("boot.lisp", "(boot)");
        rom.add("bin/ls.lisp", "(ls)");
        FileSystem::new(Arc::new(rom), 200)
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize("a//b/./c/../d").unwrap(), "/a/b/d");
        assert_eq!(normalize("/../..").unwrap(), "/");
        assert!(normalize("a\nb").is_err());
    }

    #[test]
    fn reads_writes_lists_and_deletes() {
        let mut fs = disk();
        fs.write("/home/notes.txt", "hello").unwrap();
        fs.write("/a", "1").unwrap();
        assert_eq!(fs.read("/home/notes.txt").unwrap(), Some("hello"));
        assert_eq!(fs.read("/missing").unwrap(), None);
        assert_eq!(fs.list("/").unwrap(), ["a", "home/", "rom/"]);
        assert_eq!(fs.list("/home").unwrap(), ["notes.txt"]);
        assert!(fs.is_dir("/home").unwrap());
        assert!(fs.write("/home", "x").is_err());
        assert!(fs.write("/a/b", "x").is_err());
        assert!(fs.delete("/home").unwrap());
        assert!(!fs.exists("/home/notes.txt").unwrap());
        assert!(!fs.delete("/home").unwrap());
    }

    #[test]
    fn the_rom_is_visible_and_read_only() {
        let mut fs = disk();
        assert_eq!(fs.read("/rom/boot.lisp").unwrap(), Some("(boot)"));
        assert_eq!(fs.list("/rom").unwrap(), ["bin/", "boot.lisp"]);
        assert_eq!(fs.list("/rom/bin").unwrap(), ["ls.lisp"]);
        assert!(fs.is_dir("/rom/bin").unwrap());
        assert!(fs.write("/rom/boot.lisp", "x").is_err());
        assert!(fs.delete("/rom/bin").is_err());
    }

    #[test]
    fn the_quota_holds_and_space_is_given_back() {
        let mut fs = disk();
        let free = fs.free();
        assert_eq!(fs.write("/big", &"x".repeat(300)), Err("disk full".into()));
        fs.write("/f", &"x".repeat(100)).unwrap();
        assert!(fs.write("/g", &"x".repeat(100)).is_err());
        fs.write("/f", "small").unwrap();
        fs.write("/g", &"x".repeat(100)).unwrap();
        fs.delete("/f").unwrap();
        fs.delete("/g").unwrap();
        assert_eq!(fs.free(), free);
    }
}
