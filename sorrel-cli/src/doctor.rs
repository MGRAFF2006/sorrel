//! `sorrel doctor`: checks that everything the workspace refers to exists and
//! is intact, and accounts for storage. Changes nothing.

use crate::{repo, restore, workspace, CommandOutput};
use serde_json::{json, Value};
use sorrel_core::{FileObjectStore, ObjectId, ObjectStore, ObjectStoreError};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

struct Problem {
    kind: &'static str,
    object: Option<ObjectId>,
    /// What refers to it.
    needed_by: String,
    message: String,
}

#[derive(Default)]
struct Doctor {
    problems: Vec<Problem>,
    /// Object ids and what refers to them.
    roots: Vec<(ObjectId, String)>,
}

impl Doctor {
    fn metadata_problem(&mut self, what: &str, error: impl std::fmt::Display) {
        self.problems.push(Problem {
            kind: "unreadable-metadata",
            object: None,
            needed_by: what.to_owned(),
            message: format!("{what}: {error}"),
        });
    }

    fn root(&mut self, id: &str, what: impl Into<String>) {
        let what = what.into();
        match id.parse() {
            Ok(id) => self.roots.push((id, what)),
            Err(error) => self.metadata_problem(&what, error),
        }
    }

    fn head(&mut self, head: &repo::Head, what: impl Into<String>) {
        self.root(&head.snapshot, what);
    }

    /// Metadata of one directory: HEAD, operations and checkpoints.
    fn directory(&mut self, local: &Path, of: &str) {
        match restore::is_pending_at(local.parent().unwrap_or(Path::new("."))) {
            Ok(false) => {}
            Ok(true) => self.metadata_problem(
                &format!("files{of}"),
                "a command was interrupted; `sorrel status` there finishes or undoes it",
            ),
            Err(error) => self.metadata_problem(&format!("files{of}"), error),
        }
        match repo::load_head_at(local) {
            Ok(Some(head)) => {
                self.head(&head, format!("HEAD{of}"));
                if !repo::lane_exists(&head.lane) {
                    let problem = format!("names lane {}, which has no record", head.lane);
                    self.metadata_problem(&format!("HEAD{of}"), problem);
                }
            }
            Ok(None) => self.metadata_problem(&format!("HEAD{of}"), "is missing"),
            Err(error) => self.metadata_problem(&format!("HEAD{of}"), error),
        }
        match repo::load_operations_at(local) {
            Ok(operations) => {
                for (_, operation) in operations {
                    let what = format!("operation {}{of}", operation.sequence);
                    for state in [&operation.before, &operation.after] {
                        if let Some(head) = &state.head {
                            self.head(head, what.clone());
                        }
                        for snapshot in state.lane_heads.values().flatten() {
                            self.root(snapshot, what.clone());
                        }
                    }
                }
            }
            Err(error) => self.metadata_problem(&format!("operation log{of}"), error),
        }
        match repo::load_checkpoints_at(local) {
            Ok(checkpoints) => {
                for checkpoint in checkpoints {
                    let what = format!("checkpoint {}{of}", checkpoint.name);
                    self.head(&checkpoint.head, what);
                }
            }
            Err(error) => self.metadata_problem(&format!("checkpoints{of}"), error),
        }
        let merge = local.join(repo::MERGE_STATE_FILE);
        if fs::symlink_metadata(&merge).is_ok() {
            match read_json(&merge) {
                Ok(state) => {
                    let what = format!("pending merge{of}");
                    for field in [
                        "mergeResult",
                        "baseSnapshot",
                        "oursSnapshot",
                        "theirsSnapshot",
                    ] {
                        match state[field].as_str() {
                            Some(id) => self.root(id, what.clone()),
                            None => self.metadata_problem(&what, format!("has no {field}")),
                        }
                    }
                    // Older versions did not record it.
                    if let Some(id) = state["workingSnapshot"].as_str() {
                        self.root(id, what);
                    }
                }
                Err(error) => self.metadata_problem(&format!("pending merge{of}"), error),
            }
        }
    }

    /// Metadata that all directories share.
    fn common(&mut self, common: &Path) {
        // Other commands would create it again, with the active lane only.
        if !common.join(repo::HEADS_DIR).is_dir() {
            self.metadata_problem("lane heads", "`.sorrel/heads` is missing");
        }
        match repo::list_registry_entries(repo::LANES_DIR) {
            Ok(lanes) => {
                let mut heads = lane_heads(common);
                for lane in lanes {
                    let Some(id) = lane["id"].as_str() else {
                        self.metadata_problem("lanes", "a lane record has no id");
                        continue;
                    };
                    heads.retain(|lane| lane != id);
                    let what = format!("lane {}", repo::lane_display_name(id));
                    if repo::valid_digest(id) {
                        self.root(id, what.clone());
                    }
                    match repo::read_lane_head(id) {
                        Ok(Some(snapshot)) => self.root(&snapshot, what),
                        Ok(None) => self.metadata_problem(&what, "has no head"),
                        Err(error) => self.metadata_problem(&what, error),
                    }
                }
                for id in heads {
                    self.metadata_problem(&format!("lane {id}"), "has a head, but no record");
                }
            }
            Err(error) => self.metadata_problem("lanes", error),
        }
        match repo::list_registry_entries(repo::STACKS_DIR) {
            Ok(stacks) => {
                for stack in stacks {
                    if let Some(id) = stack["id"].as_str() {
                        self.root(id, format!("stack {id}"));
                    }
                }
            }
            Err(error) => self.metadata_problem("stacks", error),
        }
        self.changes_index(&common.join(repo::CHANGES_INDEX_FILE));
        let map = common.join(repo::GIT_MAP_FILE);
        if map.exists() {
            match repo::GitMap::read(&map) {
                Ok(map) => {
                    let by_sha = map.git_to_snapshot.as_object().into_iter().flatten();
                    let by_sha = by_sha.map(|(sha, snapshot)| (sha.as_str(), snapshot));
                    let commits = map.commits.as_array().into_iter().flatten();
                    let commits = commits.map(|commit| {
                        let sha = commit["gitSha"].as_str().unwrap_or("?");
                        (sha, &commit["snapshot"])
                    });
                    for (sha, snapshot) in by_sha.chain(commits) {
                        self.root(
                            snapshot.as_str().unwrap_or_default(),
                            format!("Git commit {sha}"),
                        );
                    }
                }
                Err(error) => self.metadata_problem("Git commit map", error),
            }
        }
    }

    /// Other commands skip lines they cannot read, which hides messages in
    /// `log`, so this reads the file itself.
    fn changes_index(&mut self, path: &Path) {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => return self.metadata_problem("changes index", error),
        };
        for (number, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let what = format!("changes index line {}", number + 1);
            match serde_json::from_str::<Value>(line) {
                Ok(entry) => {
                    for field in ["snapshot", "change"] {
                        self.root(entry[field].as_str().unwrap_or_default(), what.clone());
                    }
                }
                Err(error) => self.metadata_problem(&what, error),
            }
        }
    }

    /// Reads every object the roots lead to. Returns those that exist.
    fn follow(&mut self, store: &FileObjectStore) -> BTreeSet<ObjectId> {
        let mut seen = BTreeSet::new();
        let mut found = BTreeSet::new();
        let mut pending = std::mem::take(&mut self.roots);
        pending.reverse();
        while let Some((id, needed_by)) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            match store.read(&id) {
                Ok(bytes) => {
                    found.insert(id);
                    pending.extend(
                        references(&bytes)
                            .into_iter()
                            .map(|id| (id, needed_by.clone())),
                    );
                }
                Err(ObjectStoreError::NotFound(_)) => self.problems.push(Problem {
                    kind: "missing-object",
                    object: Some(id),
                    message: format!("object {id}, needed by {needed_by}, is missing"),
                    needed_by,
                }),
                Err(error) => {
                    found.insert(id);
                    self.problems.push(Problem {
                        kind: "damaged-object",
                        object: Some(id),
                        message: format!("{error}, needed by {needed_by}"),
                        needed_by,
                    });
                }
            }
        }
        found
    }
}

/// Lanes that have a head. Whether that can be read is found out elsewhere.
fn lane_heads(common: &Path) -> Vec<String> {
    let entries = fs::read_dir(common.join(repo::HEADS_DIR));
    let names = entries.into_iter().flatten().flatten();
    names
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| repo::is_lane_id_syntax(name))
        .collect()
}

fn read_json(path: &Path) -> io::Result<Value> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Ids a stored object names. Only fields that hold references count, because
/// a message or file may contain anything.
fn references(bytes: &[u8]) -> Vec<ObjectId> {
    fn collect(value: &Value, ids: &mut Vec<ObjectId>) {
        let mut add = |value: &Value| {
            ids.extend(value.as_str().and_then(|id| id.parse::<ObjectId>().ok()));
        };
        match value {
            Value::Array(items) => items.iter().for_each(|item| collect(item, ids)),
            Value::Object(fields) => {
                if fields.contains_key("kind") {
                    fields.get("id").into_iter().for_each(&mut add);
                }
                for (name, value) in fields {
                    match name.as_str() {
                        "baseSnapshot" | "oursSnapshot" | "theirsSnapshot" | "mergedSnapshot"
                        | "object"
                            if value.is_string() =>
                        {
                            add(value);
                        }
                        "conflicts" => value.as_array().into_iter().flatten().for_each(&mut add),
                        _ => {}
                    }
                }
                fields.values().for_each(|value| collect(value, ids));
            }
            _ => {}
        }
    }
    let mut ids = Vec::new();
    // Blobs start with a prefix that is not JSON.
    if let Ok(value) = serde_json::from_slice(bytes) {
        collect(&value, &mut ids);
    }
    ids
}

#[derive(Default, Clone, Copy)]
struct Usage {
    count: u64,
    bytes: u64,
}

impl Usage {
    fn add(&mut self, bytes: u64) {
        self.count += 1;
        self.bytes += bytes;
    }

    fn json(self) -> Value {
        json!({"count": self.count, "bytes": self.bytes})
    }
}

/// Every file in the object store with its size, and names that are no ids.
fn stored(common: &Path) -> io::Result<(BTreeMap<ObjectId, u64>, Vec<PathBuf>)> {
    let mut objects = BTreeMap::new();
    let mut unexpected = Vec::new();
    for shard in fs::read_dir(common.join("objects"))? {
        let shard = shard?;
        if !shard.file_type()?.is_dir() {
            unexpected.push(shard.path());
            continue;
        }
        for file in fs::read_dir(shard.path())? {
            let file = file?;
            let name = [shard.file_name(), file.file_name()]
                .map(|part| part.to_string_lossy().into_owned())
                .concat();
            match name.parse::<ObjectId>() {
                Ok(id) if file.file_type()?.is_file() => {
                    objects.insert(id, file.metadata()?.len());
                }
                _ => unexpected.push(file.path()),
            }
        }
    }
    Ok((objects, unexpected))
}

/// Total size of the files below `path`, without following links.
fn size_of(path: &Path) -> io::Result<Usage> {
    let mut usage = Usage::default();
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(usage),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let below = size_of(&entry.path())?;
            usage.count += below.count;
            usage.bytes += below.bytes;
        } else {
            usage.add(entry.metadata()?.len());
        }
    }
    Ok(usage)
}

/// Sizes in the units people read, `512 B` or `1.5 MiB`.
fn human_size(bytes: u64) -> String {
    let mut size = bytes as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        if size < 1024.0 {
            break;
        }
        size /= 1024.0;
        unit = next;
    }
    if unit == "B" {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {unit}")
    }
}

/// Runs all checks. Call with the workspace lock held.
pub fn check() -> io::Result<CommandOutput> {
    if repo::load_manifest()?.is_none() {
        return Err(io::Error::other(
            "no Sorrel workspace here (`.sorrel/manifest.json` not found); run `sorrel init`",
        ));
    }
    let common = workspace::common_dir();
    let mut doctor = Doctor::default();
    let mut linked = Vec::new();
    match workspace::current() {
        None => doctor.directory(&repo::sorrel_dir(), ""),
        Some(layout) => {
            for (id, binding) in workspace::registered(layout)? {
                let local = binding.root.join(repo::SORREL_DIR);
                let of = format!(" of workspace {id}");
                if local.is_dir() {
                    doctor.directory(&local, &of);
                    if local != common {
                        linked.push(local);
                    }
                } else {
                    let root = repo::display_path(&binding.root);
                    doctor.metadata_problem(
                        &format!("directory{of}"),
                        format!("{root} is missing; see `sorrel workspace move` and `remove`"),
                    );
                }
            }
        }
    }
    doctor.common(&common);

    let store = FileObjectStore::open_existing(&common).map_err(io::Error::other)?;
    let (stored, unexpected) = stored(&common)?;
    let needed = doctor.follow(&store);
    for path in unexpected {
        doctor.problems.push(Problem {
            kind: "unexpected-file",
            object: None,
            needed_by: "object store".to_owned(),
            message: format!("{} is not an object", repo::display_path(&path)),
        });
    }

    let (mut objects, mut unreferenced) = (Usage::default(), Usage::default());
    for (id, bytes) in &stored {
        objects.add(*bytes);
        if !needed.contains(id) {
            unreferenced.add(*bytes);
        }
    }
    let mut all = size_of(&common)?;
    for directory in linked {
        let own = size_of(&directory)?;
        all.count += own.count;
        all.bytes += own.bytes;
    }
    let other = Usage {
        count: all.count.saturating_sub(objects.count),
        bytes: all.bytes.saturating_sub(objects.bytes),
    };

    let status = if doctor.problems.is_empty() {
        "ok"
    } else {
        "problems"
    };
    let mut human = String::new();
    for problem in &doctor.problems {
        human.push_str(&format!("{}: {}\n", problem.kind, problem.message));
    }
    if doctor
        .problems
        .iter()
        .any(|problem| problem.object.is_some())
    {
        human.push_str(
            "An intact copy of an object from any other copy of this repository can be put back at the same place in `.sorrel/objects/` (the first two characters of its id name the directory).\n",
        );
    }
    if doctor.problems.is_empty() {
        human.push_str("No problems found\n");
    }
    human.push_str(&format!(
        "Objects: {} ({}), of which {} ({}) are not needed by anything recorded\nOther metadata: {} files ({})",
        objects.count,
        human_size(objects.bytes),
        unreferenced.count,
        human_size(unreferenced.bytes),
        other.count,
        human_size(other.bytes),
    ));
    let problems: Vec<Value> = doctor
        .problems
        .iter()
        .map(|problem| {
            json!({
                "kind": problem.kind,
                "object": problem.object.map(|id| id.to_hex()),
                "neededBy": problem.needed_by,
                "message": problem.message,
            })
        })
        .collect();
    Ok(CommandOutput {
        json: json!({
            "command": "doctor",
            "mocked": false,
            "status": status,
            "problems": problems,
            "storage": {
                "objects": objects.json(),
                "unreferencedObjects": unreferenced.json(),
                "otherMetadata": other.json(),
            },
        }),
        human,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reference_fields_name_objects() {
        let id = |digit: &str| digit.repeat(64);
        let object = json!({
            "kind": "Change",
            "message": id("1"),
            "contentHash": {"algorithm": "sha256", "value": id("2")},
            "baseSnapshot": {"kind": "Snapshot", "id": id("3")},
            "theirsSnapshot": id("4"),
            "conflicts": [id("5")],
            "ours": {"object": id("6")},
            "author": {"type": "agent", "id": id("7")},
        });
        let mut found: Vec<_> = references(object.to_string().as_bytes())
            .iter()
            .map(|id| id.to_hex()[..1].to_owned())
            .collect();
        found.sort();
        assert_eq!(found, ["3", "4", "5", "6"]);
        assert!(references(b"sorrel.blob.v0\n{}").is_empty());
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(3 << 30), "3.0 GiB");
    }
}
