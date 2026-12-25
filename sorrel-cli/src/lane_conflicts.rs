//! `sorrel lane conflicts`: which lanes will not merge cleanly with each other,
//! while the work on them still goes on.

use crate::{
    preview::StatusPreview,
    repo::{self, display_path},
    stack::Lanes,
    CommandOutput,
};
use serde_json::{json, Value};
use sorrel_core::{
    merge_base, merge_snapshots, read_conflict, FileObjectStore, MergeError, MergeOptions,
    ObjectId, ObjectStore, Principal,
};
use std::io;

/// Merges every pair of lanes with open work, and each of them with `lane_main`.
/// The results are thrown away: no lane, file or stored object changes.
pub fn output() -> io::Result<CommandOutput> {
    let lanes = Lanes::load()?;
    let open = lanes.open()?;
    let store =
        FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)?;
    let preview = StatusPreview::new(&store, &repo::sorrel_dir().join("tmp"))?;

    let main = lanes.main();
    let others: Vec<_> = main.iter().chain(&open).collect();
    let mut conflicts = Vec::new();
    let mut lines = Vec::new();
    for (index, one) in others.iter().enumerate() {
        for other in &others[index + 1..] {
            let found = conflicts_between(&preview, &one.head, &other.head)?;
            if found.is_empty() {
                continue;
            }
            lines.push(format!("{} and {}:", one.name, other.name));
            lines.extend(found.iter().map(|conflict| match conflict {
                Conflict::Path(path, kind) => format!("  {path}  ({kind})"),
                Conflict::Unrelated => "  no common history".to_owned(),
            }));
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

/// A lane as it is compared.
pub struct Tip {
    pub id: String,
    pub name: String,
    pub head: ObjectId,
}

fn describe(tip: &Tip) -> Value {
    json!({
        "id": tip.id,
        "name": tip.name,
        "headSnapshot": { "kind": "Snapshot", "id": tip.head.to_hex() },
    })
}

enum Conflict {
    Path(String, &'static str),
    Unrelated,
}

impl Conflict {
    fn json(&self) -> Value {
        match self {
            Self::Path(path, kind) => json!({ "path": path, "type": kind }),
            Self::Unrelated => json!({ "path": null, "type": "unrelated_histories" }),
        }
    }
}

fn conflicts_between(
    store: &impl ObjectStore,
    one: &ObjectId,
    other: &ObjectId,
) -> io::Result<Vec<Conflict>> {
    let Some(base) = merge_base(store, *one, *other).map_err(io::Error::other)? else {
        return Ok(vec![Conflict::Unrelated]);
    };
    // One has all work of the other.
    if base == *one || base == *other {
        return Ok(Vec::new());
    }
    let options = MergeOptions::new(Principal::system(), "preview", "preview");
    let merged = match merge_snapshots(store, &base, one, other, &options) {
        Ok(merged) => merged,
        Err(MergeError::PathCollision { path }) => {
            return Ok(vec![Conflict::Path(display_path(&path), "file_directory")])
        }
        Err(error) => return Err(io::Error::other(error)),
    };
    let mut found = Vec::new();
    for id in &merged.conflicts {
        let conflict = read_conflict(store, id).map_err(io::Error::other)?;
        let kind = conflict.conflict_type.as_protocol();
        found.push(Conflict::Path(display_path(&conflict.path), kind));
    }
    Ok(found)
}
