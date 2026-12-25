//! `sorrel lane conflicts`: which lanes will not merge cleanly with each other,
//! while the work on them still goes on.

use crate::{
    preview::StatusPreview,
    repo::{self, display_path},
    signals::Signals,
    stack::Lanes,
    CommandOutput,
};
use serde_json::{json, Value};
use sorrel_core::{
    merge_base, merge_path_collisions, merge_snapshots, read_conflict, FileObjectStore, MergeError,
    MergeOptions, ObjectId, ObjectStore, Principal,
};
use std::{collections::BTreeSet, fmt, io};

/// Merges every pair of lanes with open work, and each of them with `lane_main`.
/// The results are thrown away: no lane, file or stored object changes.
pub fn output() -> io::Result<CommandOutput> {
    // Dropped last, so that whoever interrupts this finds no temporary files.
    let signals = Signals::expect()?;
    let lanes = Lanes::load()?;
    lanes.require_heads()?;
    let open = lanes.open()?;
    let store =
        FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)?;
    let preview = StatusPreview::new(&store, &repo::sorrel_dir().join("tmp"))?;

    let main = lanes.tip(repo::DEFAULT_LANE_ID)?;
    let others: Vec<_> = std::iter::once(&main).chain(&open).collect();
    let mut conflicts = Vec::new();
    let mut lines = Vec::new();
    for (index, one) in others.iter().enumerate() {
        for other in &others[index + 1..] {
            stop_if_asked(&signals)?;
            let Err(found) = merge(&preview, &one.head, &other.head)? else {
                continue;
            };
            lines.push(format!("{} and {}:", one.name, other.name));
            lines.extend(found.iter().map(ToString::to_string));
            conflicts.push(json!({
                "lanes": [describe(one), describe(other)],
                "conflicts": found.iter().map(Conflict::json).collect::<Vec<_>>(),
            }));
        }
    }
    preview.close()?;

    let human = match (open.len(), conflicts.len()) {
        (0, _) => "No lane has work that is not in lane_main".to_owned(),
        (count, 0) => {
            format!("No conflicts: {count} lane(s) with open work merge cleanly in pairs")
        }
        _ => format!("These lanes will conflict\n{}", lines.join("\n")),
    };
    Ok(CommandOutput {
        json: json!({
            "command": "lane conflicts",
            "mocked": false,
            "clean": conflicts.is_empty(),
            "openLanes": open.iter().map(describe).collect::<Vec<_>>(),
            "pairs": conflicts,
        }),
        human,
    })
}

/// Ends a command that has changed nothing yet, on request.
pub fn stop_if_asked(signals: &Signals) -> io::Result<()> {
    if signals.count() == 0 {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"))
}

/// A lane as it is compared.
pub struct Tip {
    pub id: String,
    pub name: String,
    pub head: ObjectId,
}

pub fn describe(tip: &Tip) -> Value {
    json!({
        "id": tip.id,
        "name": tip.name,
        "headSnapshot": { "kind": "Snapshot", "id": tip.head.to_hex() },
    })
}

pub enum Conflict {
    Path(String, &'static str),
    Unrelated,
}

impl Conflict {
    pub fn json(&self) -> Value {
        match self {
            Self::Path(path, kind) => json!({ "path": path, "type": kind }),
            Self::Unrelated => json!({ "path": null, "type": "unrelated_histories" }),
        }
    }
}

impl fmt::Display for Conflict {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path, kind) => write!(formatter, "  {path}  ({kind})"),
            Self::Unrelated => write!(formatter, "  no common history"),
        }
    }
}

/// The snapshot with the work of both, or what they conflict in.
pub fn merge(
    store: &impl ObjectStore,
    one: &ObjectId,
    other: &ObjectId,
) -> io::Result<Result<ObjectId, Vec<Conflict>>> {
    let Some(base) = merge_base(store, *one, *other).map_err(io::Error::other)? else {
        return Ok(Err(vec![Conflict::Unrelated]));
    };
    // One has all work of the other.
    if base == *one {
        return Ok(Ok(*other));
    }
    if base == *other {
        return Ok(Ok(*one));
    }
    let options = MergeOptions::new(Principal::system(), "preview", "preview");
    let merged = match merge_snapshots(store, &base, one, other, &options) {
        Ok(merged) => Some(merged),
        // All of them are listed below.
        Err(MergeError::PathCollision { .. }) => None,
        Err(error) => return Err(io::Error::other(error)),
    };
    if let Some(snapshot) = merged.as_ref().and_then(|merged| merged.merged_snapshot) {
        return Ok(Ok(snapshot));
    }
    let mut found = Vec::new();
    let mut paths = BTreeSet::new();
    for id in merged.iter().flat_map(|merged| &merged.conflicts) {
        let conflict = read_conflict(store, id).map_err(io::Error::other)?;
        let kind = conflict.conflict_type.as_protocol();
        found.push(Conflict::Path(display_path(&conflict.path), kind));
        paths.insert(conflict.path);
    }
    for path in
        merge_path_collisions(store, &base, one, other, &options).map_err(io::Error::other)?
    {
        if !paths.contains(&path) {
            found.push(Conflict::Path(display_path(&path), "file_directory"));
        }
    }
    Ok(Err(found))
}
