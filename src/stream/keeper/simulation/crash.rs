//! Materialize power-cut images independently of the keeper's recovery code.
//!
//! File sync makes contents durable, directory sync makes names durable, and
//! a rename is one namespace change. The simulator retains each possible subset
//! of pending namespace changes and deterministically samples unsynced bytes.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use super::network::random;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Directory,
    File(usize),
}

type Namespace = BTreeMap<PathBuf, Node>;

struct Change {
    path: PathBuf,
    old_name: Option<PathBuf>,
    node: Option<Node>,
}

impl Change {
    fn apply(&self, names: &mut Namespace) {
        if let Some(old_name) = &self.old_name {
            names.remove(old_name);
        }
        if let Some(node) = self.node {
            names.insert(self.path.clone(), node);
        } else {
            names.remove(&self.path);
        }
    }
}

#[derive(Default)]
struct Contents {
    visible: Vec<u8>,
    synced: Vec<u8>,
}

impl Contents {
    fn crash_choices(&self, seed: u64) -> BTreeSet<Vec<u8>> {
        let mut choices = BTreeSet::from([self.synced.clone()]);
        if self.synced == self.visible {
            return choices;
        }
        let stable_prefix = self
            .synced
            .iter()
            .zip(&self.visible)
            .take_while(|(synced, visible)| synced == visible)
            .count();
        let tail = self.visible.len() - stable_prefix;
        let prefix = &self.visible[..stable_prefix];
        choices.insert(self.visible.clone());
        choices.insert(prefix.to_vec());
        choices.insert(self.visible[..stable_prefix + tail / 2].to_vec());
        let mut zeroed = prefix.to_vec();
        zeroed.resize(self.visible.len(), 0);
        choices.insert(zeroed);
        let mut garbage = prefix.to_vec();
        let mut seed = seed;
        garbage.extend((0..tail).map(|_| random(&mut seed).to_le_bytes()[0]));
        choices.insert(garbage);
        choices
    }
}

#[derive(Default)]
struct CrashDisk {
    files: Vec<Contents>,
    visible: Namespace,
    synced: Namespace,
    pending: Vec<Change>,
}

impl CrashDisk {
    fn create_directory(&mut self, path: &Path) {
        assert!(
            !self.visible.contains_key(path),
            "duplicate directory {path:?}"
        );
        self.change(path, None, Some(Node::Directory));
    }

    fn write_file(&mut self, path: &Path, observed_bytes: Vec<u8>) {
        let inode = match self.visible.get(path) {
            Some(Node::File(inode)) => *inode,
            Some(Node::Directory) => panic!("write to directory {path:?}"),
            None => {
                let inode = self.files.len();
                self.files.push(Contents::default());
                self.change(path, None, Some(Node::File(inode)));
                inode
            }
        };
        self.files[inode].visible = observed_bytes;
    }

    fn sync_file(&mut self, path: &Path) {
        let Node::File(inode) = self.visible[path] else {
            panic!("file sync on directory {path:?}");
        };
        let contents = &mut self.files[inode];
        contents.synced.clone_from(&contents.visible);
    }

    fn rename_file(&mut self, from: &Path, to: &Path) {
        assert_eq!(from.parent(), to.parent(), "rename crosses directories");
        let node = self.visible[from];
        assert!(
            matches!(node, Node::File(_)),
            "rename source is a directory"
        );
        self.change(to, Some(from), Some(node));
    }

    fn remove_file(&mut self, path: &Path) {
        assert!(matches!(self.visible[path], Node::File(_)));
        self.change(path, None, None);
    }

    fn change(&mut self, path: &Path, old_name: Option<&Path>, node: Option<Node>) {
        let parent = path.parent().expect("effect names a file within the store");
        assert!(!path.is_absolute(), "expected a store-relative path");
        assert!(
            parent.as_os_str().is_empty() || self.visible.get(parent) == Some(&Node::Directory)
        );
        let change = Change {
            path: path.to_path_buf(),
            old_name: old_name.map(Path::to_path_buf),
            node,
        };
        change.apply(&mut self.visible);
        self.pending.push(change);
    }

    fn sync_directory(&mut self, path: &Path) {
        self.pending.retain(|change| {
            if change.path.parent() == Some(path) {
                change.apply(&mut self.synced);
                false
            } else {
                true
            }
        });
    }

    fn visit_crashes(&self, seed: u64, mut check: impl FnMut(&Path)) -> io::Result<usize> {
        let mut possible = BTreeSet::from([self.synced.clone()]);
        for change in &self.pending {
            let persisted: Vec<_> = possible
                .iter()
                .map(|names| {
                    let mut names = names.clone();
                    change.apply(&mut names);
                    names
                })
                .collect();
            possible.extend(persisted);
        }
        let images = possible
            .into_iter()
            .map(reachable_paths)
            .collect::<BTreeSet<_>>();
        let mut count = 0;
        for names in images {
            let mut directories = Vec::new();
            let mut files = Vec::new();
            for (path, node) in &names {
                match *node {
                    Node::Directory => directories.push(path.as_path()),
                    Node::File(inode) => files.push((
                        path.as_path(),
                        self.files[inode].crash_choices(seed ^ inode as u64),
                    )),
                }
            }
            visit_file_choices(&directories, &files, &mut Vec::new(), &mut |path| {
                count += 1;
                check(path);
            })?;
        }
        Ok(count)
    }
}

fn reachable_paths(mut names: Namespace) -> Namespace {
    let reachable = names
        .keys()
        .filter(|path| {
            path.ancestors()
                .skip(1)
                .take_while(|parent| !parent.as_os_str().is_empty())
                .all(|parent| names.get(parent) == Some(&Node::Directory))
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    names.retain(|path, _| reachable.contains(path));
    names
}

fn visit_file_choices<'files>(
    directories: &[&Path],
    files: &'files [(&'files Path, BTreeSet<Vec<u8>>)],
    selected: &mut Vec<(&'files Path, &'files [u8])>,
    check: &mut impl FnMut(&Path),
) -> io::Result<()> {
    if let Some(((path, choices), rest)) = files.split_first() {
        for bytes in choices {
            selected.push((path, bytes));
            visit_file_choices(directories, rest, selected, check)?;
            selected.pop();
        }
    } else {
        let image = tempfile::tempdir()?;
        for path in directories {
            fs::create_dir_all(image.path().join(path))?;
        }
        for (path, contents) in selected {
            fs::write(image.path().join(path), contents)?;
        }
        check(image.path());
    }
    Ok(())
}

#[test]
fn power_cut_images_preserve_only_published_names_and_synced_bytes() {
    let mut disk = CrashDisk::default();
    let root = Path::new("");
    let segments = Path::new("segments");
    let tail = Path::new("segments/log.seg");
    let marker = Path::new("segments/end");
    let staged_marker = Path::new("segments/end.tmp");
    let retired = Path::new("segments/retired.seg");
    disk.create_directory(segments);
    disk.sync_directory(root);
    for (path, bytes) in [
        (tail, b"kept".as_slice()),
        (marker, b"4"),
        (retired, b"old"),
    ] {
        disk.write_file(path, bytes.to_vec());
        disk.sync_file(path);
    }
    disk.sync_directory(segments);

    // A failed sync leaves the full append readable in the live process.
    disk.write_file(tail, b"keptunsynced".to_vec());
    assert_eq!(disk.files[0].visible, b"keptunsynced");
    let mut tails = BTreeSet::new();
    assert_eq!(
        disk.visit_crashes(7, |image| {
            assert_eq!(fs::read(image.join(marker)).unwrap(), b"4");
            assert_eq!(fs::read(image.join(retired)).unwrap(), b"old");
            let bytes = fs::read(image.join(tail)).unwrap();
            assert!(bytes.starts_with(b"kept"));
            tails.insert(bytes);
        })
        .unwrap(),
        5
    );
    assert!(tails.contains(b"kept".as_slice()));
    assert!(tails.contains(b"keptunsy".as_slice()));
    assert!(tails.contains(b"keptunsynced".as_slice()));
    assert!(tails.contains(b"kept\0\0\0\0\0\0\0\0".as_slice()));

    // Replacing a synced marker before directory sync can persist either name.
    disk.sync_file(tail);
    disk.write_file(staged_marker, b"12".to_vec());
    disk.sync_file(staged_marker);
    disk.rename_file(staged_marker, marker);
    disk.remove_file(retired);
    let mut states = BTreeSet::new();
    disk.visit_crashes(7, |image| {
        assert_eq!(fs::read(image.join(tail)).unwrap(), b"keptunsynced");
        states.insert((
            fs::read(image.join(marker)).unwrap(),
            image.join(retired).exists(),
        ));
    })
    .unwrap();
    assert_eq!(
        states,
        BTreeSet::from([
            (b"4".to_vec(), false),
            (b"4".to_vec(), true),
            (b"12".to_vec(), false),
            (b"12".to_vec(), true),
        ])
    );
    disk.sync_directory(segments);
    assert_eq!(
        disk.visit_crashes(7, |image| {
            assert_eq!(fs::read(image.join(marker)).unwrap(), b"12");
            assert!(!image.join(staged_marker).exists());
            assert!(!image.join(retired).exists());
        })
        .unwrap(),
        1
    );

    // A synced row file is reachable only if the new directory name survives.
    let rows = Path::new("checkpoint/rows");
    let checkpoint = rows.parent().unwrap();
    disk.create_directory(checkpoint);
    disk.write_file(rows, b"row bytes".to_vec());
    disk.sync_file(rows);
    disk.sync_directory(checkpoint);
    let mut found = BTreeSet::new();
    assert_eq!(
        disk.visit_crashes(7, |image| {
            let exists = image.join(rows).exists();
            assert_eq!(image.join(checkpoint).exists(), exists);
            if exists {
                assert_eq!(fs::read(image.join(rows)).unwrap(), b"row bytes");
            }
            found.insert(exists);
        })
        .unwrap(),
        2
    );
    assert_eq!(found, BTreeSet::from([false, true]));
}
