//! Lanes that build on other lanes. A lane created with `--stacked` records its
//! parent. Everything else follows from the heads of the lanes, so that a stack
//! cannot disagree with them.

use crate::{hub, lane_conflicts::Tip, repo, CommandOutput};
use serde_json::{json, Value};
use sorrel_core::{
    merge_base, parse_object_id_hex, FileObjectStore, LaneOptions, ObjectId, Principal, Visibility,
};
use std::{collections::BTreeMap, io};

pub struct Lanes {
    store: FileObjectStore,
    lanes: BTreeMap<String, Lane>,
    /// Lanes whose head is missing.
    headless: Vec<String>,
}

struct Lane {
    name: String,
    created_at: String,
    parent: Option<String>,
    head: ObjectId,
}

/// Creates a lane and returns its record. It is not switched to. `change` is the
/// one that led to `head`, if that is new.
pub fn create_lane(
    store: &FileObjectStore,
    name: &str,
    base: ObjectId,
    head: ObjectId,
    parent: Option<&str>,
    change: Option<&repo::ChangesIndexEntry>,
) -> io::Result<Value> {
    let mut options = LaneOptions::new(name, base, head, Principal::system(), Visibility::Private);
    options.created_at = repo::now_rfc3339();
    if let Some(change) = change {
        options.changes = vec![parse_object_id_hex(&change.change).map_err(io::Error::other)?];
    }
    let lane = sorrel_core::create_lane(store, options).map_err(io::Error::other)?;
    let id = lane.id.to_hex();
    // The id is made of name, contents and time in seconds.
    if repo::lane_exists(&id) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("lane {name} was created here a moment ago ({id})"),
        ));
    }
    let mut entry = json!({
        "kind": "Lane",
        "id": id,
        "name": lane.name,
        "baseSnapshot": { "kind": "Snapshot", "id": base.to_hex() },
        "headSnapshot": { "kind": "Snapshot", "id": head.to_hex() },
        "createdAt": lane.created_at,
    });
    if let Some(parent) = parent {
        entry["parent"] = json!(parent);
    }
    // Without its record, the head of an interrupted command is in nobody's way.
    repo::ensure_heads_migrated()?;
    repo::write_lane_head_and_change_action(&id, &head.to_hex(), change, "lane create")?;
    repo::write_registry_entry(repo::LANES_DIR, &id, &entry)?;
    Ok(entry)
}

fn tip((id, lane): (&String, &Lane)) -> Tip {
    Tip {
        id: id.clone(),
        name: lane.name.clone(),
        head: lane.head,
    }
}

impl Lanes {
    pub fn load() -> io::Result<Self> {
        let store =
            FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)?;
        let (mut lanes, mut headless) = (BTreeMap::new(), Vec::new());
        for record in repo::list_registry_entries(repo::LANES_DIR)? {
            let text = |field: &str| record[field].as_str().unwrap_or_default().to_owned();
            let id = text("id");
            // `doctor` reports lanes without a head.
            let Some(head) = repo::shown_lane_head(&id)? else {
                headless.push(id);
                continue;
            };
            let lane = Lane {
                name: text("name"),
                created_at: text("createdAt"),
                parent: match &record["parent"] {
                    Value::Null => None,
                    Value::String(parent) => Some(parent.clone()),
                    // Names no lane, which is reported like a lost one.
                    other => Some(other.to_string()),
                },
                head: head.parse().map_err(io::Error::other)?,
            };
            if lanes.insert(id.clone(), lane).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("lane {id} has two records in `.sorrel/lanes`; remove the one whose file is not named after it"),
                ));
            }
        }
        Ok(Self {
            store,
            lanes,
            headless,
        })
    }

    pub fn name<'a>(&'a self, id: &'a str) -> &'a str {
        self.lanes.get(id).map_or(id, |lane| &lane.name)
    }

    /// Lanes with recorded work that `lane_main` does not have, oldest first.
    pub fn open(&self) -> io::Result<Vec<Tip>> {
        let has_main = self.lanes.contains_key(repo::DEFAULT_LANE_ID);
        let mut open: Vec<(&String, &Lane)> = Vec::new();
        for (id, lane) in &self.lanes {
            if id != repo::DEFAULT_LANE_ID
                && !(has_main && self.is_in(id, repo::DEFAULT_LANE_ID)?)
            {
                open.push((id, lane));
            }
        }
        open.sort_by_key(|(id, lane)| (&lane.created_at, *id));
        Ok(open.into_iter().map(tip).collect())
    }

    /// Fails if a lane has no head, for commands that promise to look at all.
    pub fn require_heads(&self) -> io::Result<()> {
        match self.headless.first() {
            None => Ok(()),
            Some(id) => self.get(id).map(|_| ()),
        }
    }

    pub fn tip(&self, id: &str) -> io::Result<Tip> {
        let lane = self.get(id)?;
        Ok(tip((&id.to_owned(), lane)))
    }

    fn get(&self, id: &str) -> io::Result<&Lane> {
        self.lanes.get(id).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("lane `{id}` has no record or no head; see `sorrel doctor`"),
            )
        })
    }

    /// The lane that `id` goes to: the one it builds on, or `lane_main` when that
    /// has all work of the lane below. Lanes further down do not count then, as
    /// `lane_main` already has what `id` needs of them.
    pub fn target<'a>(&'a self, id: &str) -> io::Result<&'a str> {
        match self.lanes.get(id).and_then(|lane| lane.parent.as_deref()) {
            None | Some(repo::DEFAULT_LANE_ID) => Ok(repo::DEFAULT_LANE_ID),
            // A review against `lane_main` would show the work of both.
            Some(parent) if parent == id || !self.lanes.contains_key(parent) => {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "lane {} builds on lane `{parent}`, which has no usable record or head; see `sorrel doctor`, or name a lane with `sorrel lane submit --target-lane`",
                        self.name(id)
                    ),
                ))
            }
            Some(parent) if !self.is_in(parent, repo::DEFAULT_LANE_ID)? => Ok(parent),
            Some(_) => Ok(repo::DEFAULT_LANE_ID),
        }
    }

    /// The lanes that `id` builds on, closest first, without `lane_main`, on
    /// which every stack stands.
    fn below<'a>(&'a self, id: &str) -> Vec<&'a str> {
        let mut found: Vec<&str> = Vec::new();
        let mut next = self.lanes.get(id).and_then(|lane| lane.parent.as_deref());
        while let Some(parent) = next {
            // Records are files that anybody can edit.
            if parent == id
                || parent == repo::DEFAULT_LANE_ID
                || found.contains(&parent)
                || !self.lanes.contains_key(parent)
            {
                break;
            }
            found.push(parent);
            next = self.lanes[parent].parent.as_deref();
        }
        found
    }

    /// Whether `other` has all recorded work of the lane.
    fn is_in(&self, id: &str, other: &str) -> io::Result<bool> {
        let (lane, other) = (self.get(id)?.head, self.get(other)?.head);
        let base = merge_base(&self.store, lane, other).map_err(io::Error::other)?;
        Ok(base == Some(lane))
    }

    /// Whether the lane it goes to has work that `id` does not have.
    pub fn needs_restack(&self, id: &str) -> io::Result<bool> {
        Ok(!self.is_in(self.target(id)?, id)?)
    }

    /// Refuses a review of a stacked lane against one that has moved on: it would
    /// show the new work there as removed.
    pub fn check_submittable(&self, id: &str) -> io::Result<()> {
        let target = self.target(id)?;
        if self.get(id)?.parent.is_none() || self.is_in(target, id)? {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "lane {} does not have the latest work of {}, to which it goes; run `sorrel stack restack` on it first",
            self.name(id),
            self.name(target)
        )))
    }

    /// The whole stack of a lane, every lane after the one it builds on, with
    /// its distance from the bottom.
    fn stack<'a>(&'a self, id: &'a str) -> Vec<(&'a str, usize)> {
        let bottom = self.below(id).last().copied().unwrap_or(id);
        let mut found: Vec<(&str, usize)> = Vec::new();
        let mut open = vec![(bottom, 0)];
        while let Some((id, depth)) = open.pop() {
            if found.iter().any(|(known, _)| *known == id) {
                continue;
            }
            found.push((id, depth));
            if id == repo::DEFAULT_LANE_ID {
                continue;
            }
            let mut above: Vec<_> = self
                .lanes
                .iter()
                .filter(|(_, lane)| lane.parent.as_deref() == Some(id))
                .map(|(child, lane)| (&lane.created_at, child.as_str()))
                .collect();
            above.sort_unstable();
            open.extend(above.iter().rev().map(|(_, child)| (*child, depth + 1)));
        }
        found
    }

    /// The lanes of a stack that have something to review, lowest first.
    pub fn to_submit<'a>(&'a self, id: &'a str) -> io::Result<Vec<(&'a str, ObjectId)>> {
        let mut lanes = Vec::new();
        for (id, _) in self.stack(id) {
            // What is in `lane_main` is so whatever happens to the lane below.
            if !self.is_in(id, repo::DEFAULT_LANE_ID)? && !self.is_in(id, self.target(id)?)? {
                lanes.push((id, self.get(id)?.head));
            }
        }
        Ok(lanes)
    }

    /// Those that build directly on `id` and lack some of its work. Lanes for
    /// which that cannot be told are left to `stack status`, since the restack
    /// that asks for them is done.
    pub fn left_behind(&self, id: &str) -> Vec<&str> {
        let is_behind = |lane: &str| -> io::Result<bool> {
            Ok(!self.is_in(lane, repo::DEFAULT_LANE_ID)?
                && self.target(lane)? == id
                && self.needs_restack(lane)?)
        };
        self.lanes
            .iter()
            .filter(|(_, record)| {
                id != repo::DEFAULT_LANE_ID && record.parent.as_deref() == Some(id)
            })
            .filter(|(lane, _)| is_behind(lane).unwrap_or(false))
            .map(|(_, record)| record.name.as_str())
            .collect()
    }
}

/// `sorrel stack status`: the stack of the active lane, with its proposals if a
/// remote is given.
pub fn status(remote: Option<&str>) -> io::Result<CommandOutput> {
    let Some(head) = repo::load_head()? else {
        return Err(io::Error::other(
            "workspace is not initialized; run `sorrel init`",
        ));
    };
    let lanes = Lanes::load()?;
    let proposals = match remote {
        Some(remote) => {
            let (_, remote) = repo::load_remotes()?.resolve(Some(remote))?;
            hub::proposals(&remote, None)?
        }
        None => Vec::new(),
    };
    let mut objects = Vec::new();
    let mut lines = Vec::new();
    for (id, depth) in lanes.stack(&head.lane) {
        let lane = lanes.get(id)?;
        let (target, problem) = match lanes.target(id) {
            Ok(target) => (Some(target), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let is_main = id == repo::DEFAULT_LANE_ID;
        let integrated = !is_main && lanes.is_in(id, repo::DEFAULT_LANE_ID)?;
        let needs_restack =
            target.is_some() && !is_main && !integrated && lanes.needs_restack(id)?;
        let active = id == head.lane;
        let mut line = format!(
            "{} {}{}  {}",
            if active { "*" } else { " " },
            "  ".repeat(depth),
            lane.name,
            &lane.head.to_hex()[..12],
        );
        if integrated {
            line.push_str("  in lane_main");
        }
        if let Some(target) = target.filter(|_| needs_restack) {
            line.push_str(&format!(
                "  needs restack ({} has moved)",
                lanes.name(target)
            ));
        }
        if let Some(problem) = &problem {
            line.push_str(&format!("  problem: {problem}"));
        }
        let mut object = json!({
            "kind": "Lane",
            "id": id,
            "name": lane.name,
            "active": active,
            "parent": lane.parent,
            "target": target.filter(|_| !is_main),
            "headSnapshot": { "kind": "Snapshot", "id": lane.head.to_hex() },
            "integrated": integrated,
            "needsRestack": needs_restack,
            "problem": problem,
        });
        if remote.is_some() {
            let target_head = match target {
                Some(target) => Some(lanes.get(target)?.head.to_hex()),
                None => None,
            };
            let outdated = |proposal: &Value| {
                proposal["sourceSnapshot"] != lane.head.to_hex().as_str()
                    // What is in `lane_main` goes nowhere else.
                    || !integrated
                        && (proposal["targetLane"].as_str() != target
                        // `lane_main` moves all the time for lanes without a stack.
                        || lane.parent.is_some()
                            && proposal["targetSnapshot"].as_str() != target_head.as_deref())
            };
            // The Hub answers a submission with an older proposal if that fits.
            let proposal = proposals
                .iter()
                .filter(|proposal| proposal["sourceLane"] == id)
                .filter(|proposal| matches!(proposal["status"].as_str(), Some("open" | "draft")))
                .max_by_key(|proposal| (!outdated(proposal), proposal["createdAt"].as_str()));
            object["proposal"] = json!(proposal.map(|proposal| {
                let outdated = outdated(proposal);
                line.push_str(&format!(
                    "  {}{}",
                    proposal["id"].as_str().unwrap_or("?"),
                    if outdated { " (outdated)" } else { "" }
                ));
                json!({
                    "id": proposal["id"],
                    "status": proposal["status"],
                    "outdated": outdated,
                })
            }));
        }
        objects.push(object);
        lines.push(line);
    }
    Ok(CommandOutput {
        json: json!({
            "command": "stack status",
            "mocked": false,
            "count": objects.len(),
            "lanes": objects,
        }),
        human: lines.join("\n"),
    })
}
