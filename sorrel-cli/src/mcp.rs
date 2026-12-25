//! `sorrel mcp`: offers everyday commands as Model Context Protocol tools over
//! stdio.
//!
//! Each call runs this program with `--json`, so a tool can do, refuse and
//! report exactly what its command does. The protocol part knows the stateless
//! revision 2026-07-28 and the older ones that open with `initialize`.

use serde_json::{json, Map, Value};
use std::{
    collections::BTreeSet,
    io::{self, BufRead, Write},
    process::{Command, Stdio},
    sync::{Mutex, PoisonError},
};

const VERSION: &str = "2026-07-28";
const INITIALIZE_VERSIONS: [&str; 2] = ["2025-11-25", "2025-06-18"];

const INSTRUCTIONS: &str = "Sorrel is the version control of this directory. \
Record work with change_create; work on a separate lane when others work in \
parallel. merge, lane_switch and undo need recorded work and accept dryRun. After \
a merge with conflicts, edit the files, then call merge_continue, or merge_abort.";

/// How an argument appears on the command line.
#[derive(Clone, Copy)]
enum Kind {
    /// `--flag=text`
    Text,
    /// `--flag=text` for each item
    Texts,
    /// The same, but without any item the command would take everything.
    Selection,
    /// `--flag=number`
    Number,
    /// `--flag` if true
    Switch,
    /// The text alone, after `--`
    Operand,
}

struct Argument {
    name: &'static str,
    flag: &'static str,
    kind: Kind,
    required: bool,
    description: &'static str,
}

const fn argument(
    name: &'static str,
    flag: &'static str,
    kind: Kind,
    description: &'static str,
) -> Argument {
    Argument {
        name,
        flag,
        kind,
        required: matches!(kind, Kind::Operand),
        description,
    }
}

impl Argument {
    const fn required(mut self) -> Self {
        self.required = true;
        self
    }
}

/// What a tool may change.
#[derive(Clone, Copy, PartialEq)]
enum Effect {
    Reads,
    /// Shows what the Hub has, written by others.
    ReadsHub,
    /// Local history or files. All of it can be undone or repeated.
    Changes,
    /// Local files, including edits that are not recorded.
    Discards,
    /// Runs commands of the project, or talks to the Hub.
    Outside,
}

struct Tool {
    name: &'static str,
    command: &'static [&'static str],
    effect: Effect,
    description: &'static str,
    arguments: &'static [Argument],
}

const DRY_RUN: Argument = argument(
    "dryRun",
    "--dry-run",
    Kind::Switch,
    "Check everything and show what would change, but change nothing.",
);
const LANE: Argument = argument("lane", "", Kind::Operand, "Lane name or id.");

const REMOTE: Argument = argument(
    "remote",
    "--remote",
    Kind::Text,
    "Configured remote; origin by default.",
);
const CHECKPOINT: Argument = argument("name", "", Kind::Operand, "Name of the checkpoint.");

const TOOLS: &[Tool] = &[
    Tool {
        name: "status",
        command: &["status"],
        effect: Effect::Reads,
        description: "Active lane, changed files and a pending merge.",
        arguments: &[],
    },
    Tool {
        name: "diff",
        command: &["diff"],
        effect: Effect::Reads,
        description: "Changes since the last recorded one. Each hunk has an id for change_create.",
        arguments: &[],
    },
    Tool {
        name: "log",
        command: &["log"],
        effect: Effect::Reads,
        description: "Recorded changes of the active lane, newest first.",
        arguments: &[argument(
            "limit",
            "--limit",
            Kind::Number,
            "How many to show.",
        )],
    },
    Tool {
        name: "change_create",
        command: &["change", "create"],
        effect: Effect::Changes,
        description: "Record changes on the active lane: all, or only the given paths and hunks.",
        arguments: &[
            argument("message", "--message", Kind::Text, "What changed.").required(),
            argument(
                "description",
                "--description",
                Kind::Text,
                "Why, and other details.",
            ),
            argument(
                "paths",
                "--path",
                Kind::Selection,
                "Files or directories to record, relative to the workspace.",
            ),
            argument("hunks", "--hunk", Kind::Selection, "Hunk ids from diff."),
        ],
    },
    Tool {
        name: "lane_list",
        command: &["lane", "list"],
        effect: Effect::Reads,
        description: "All lanes with their latest snapshots.",
        arguments: &[],
    },
    Tool {
        name: "lane_conflicts",
        command: &["lane", "conflicts"],
        effect: Effect::Reads,
        description: "Lanes with open work that will conflict with each other or with lane_main, \
                      and in which files. Look here before working on what another lane changes too.",
        arguments: &[],
    },
    Tool {
        name: "lane_test",
        command: &["lane", "test"],
        effect: Effect::Outside,
        description: "Run a workflow job on the combined work of lanes in a temporary directory, to \
                      see whether they work together. Merges nothing.",
        arguments: &[
            argument("job", "", Kind::Operand, "Name of the job."),
            argument(
                "lanes",
                "--lane",
                Kind::Selection,
                "Names or ids of lanes; all with open work by default.",
            ),
            argument(
                "workflow",
                "--workflow",
                Kind::Text,
                "Name of the workflow, if the file has several.",
            ),
        ],
    },
    Tool {
        name: "lane_create",
        command: &["lane", "create"],
        effect: Effect::Changes,
        description: "Create a lane from the last recorded change, without switching to it.",
        arguments: &[
            argument("name", "--name", Kind::Text, "Name of the new lane.").required(),
            argument(
                "stacked",
                "--stacked",
                Kind::Switch,
                "Build on the active lane, for work that needs it: reviews show only what is new.",
            ),
        ],
    },
    Tool {
        name: "lane_switch",
        command: &["lane", "switch"],
        effect: Effect::Changes,
        description: "Make another lane active and put its files in place.",
        arguments: &[LANE, DRY_RUN],
    },
    Tool {
        name: "merge",
        command: &["merge"],
        effect: Effect::Changes,
        description: "Merge another lane into the active one. Conflicts are an error that names \
                      the files; they then hold conflict markers.",
        arguments: &[LANE, DRY_RUN],
    },
    Tool {
        name: "merge_continue",
        command: &["merge", "--continue"],
        effect: Effect::Changes,
        description: "Record a merge after its conflicts were resolved in the files.",
        arguments: &[argument(
            "resolved",
            "--resolved",
            Kind::Texts,
            "Each binary file, and each file one side deleted, that now is as it should be.",
        )],
    },
    Tool {
        name: "merge_abort",
        command: &["merge", "--abort"],
        effect: Effect::Discards,
        description: "Give up a merge with conflicts and put the files back. Resolutions made \
                      so far are lost.",
        arguments: &[],
    },
    Tool {
        name: "undo",
        command: &["undo"],
        effect: Effect::Changes,
        description: "Go back to before the last change, merge or switch. History is kept.",
        arguments: &[DRY_RUN],
    },
    Tool {
        name: "checkpoint_create",
        command: &["checkpoint", "create"],
        effect: Effect::Changes,
        description: "Name the last recorded change, to return to it later.",
        arguments: &[CHECKPOINT],
    },
    Tool {
        name: "checkpoint_list",
        command: &["checkpoint", "list"],
        effect: Effect::Reads,
        description: "All checkpoints.",
        arguments: &[],
    },
    Tool {
        name: "checkpoint_restore",
        command: &["checkpoint", "restore"],
        effect: Effect::Changes,
        description: "Put the files of a checkpoint back. History is kept.",
        arguments: &[CHECKPOINT, DRY_RUN],
    },
    Tool {
        name: "handoff_create",
        command: &["handoff", "create"],
        effect: Effect::Changes,
        description: "Describe the recorded work of the active lane for whoever continues it. \
                      Changes, paths and results of workflow runs are added.",
        arguments: &[
            argument(
                "task",
                "--task",
                Kind::Text,
                "What is to be done, and what is done already.",
            )
            .required(),
            argument(
                "questions",
                "--question",
                Kind::Texts,
                "What is still open.",
            ),
            argument(
                "since",
                "--since",
                Kind::Text,
                "Snapshot where the work began, if not where the lane did.",
            ),
        ],
    },
    Tool {
        name: "handoff_list",
        command: &["handoff", "list"],
        effect: Effect::Reads,
        description: "Handoffs, newest first.",
        arguments: &[],
    },
    Tool {
        name: "handoff_show",
        command: &["handoff", "show"],
        effect: Effect::Reads,
        description: "A handoff, and whether its lane has moved on since.",
        arguments: &[argument(
            "handoff",
            "",
            Kind::Operand,
            "Id from handoff_list.",
        )],
    },
    Tool {
        name: "lane_submit",
        command: &["lane", "submit"],
        effect: Effect::Outside,
        description: "Upload the active lane to the Hub and open a proposal for review.",
        arguments: &[
            argument("title", "--title", Kind::Text, "Title of the proposal."),
            argument(
                "targetLane",
                "--target-lane",
                Kind::Text,
                "Id of the lane it should go to. By default the one it is stacked on, or lane_main.",
            ),
            REMOTE,
        ],
    },
    Tool {
        name: "stack_status",
        command: &["stack", "status"],
        effect: Effect::ReadsHub,
        description: "The lanes that build on each other around the active one, and which of them \
                      need stack_restack.",
        arguments: &[argument(
            "remote",
            "--remote",
            Kind::Text,
            "Also show their open proposals on this remote.",
        )],
    },
    Tool {
        name: "stack_restack",
        command: &["stack", "restack"],
        effect: Effect::Changes,
        description: "Merge the latest work of the lane below into the active one. Conflicts are \
                      as with merge.",
        arguments: &[DRY_RUN],
    },
    Tool {
        name: "stack_submit",
        command: &["stack", "submit"],
        effect: Effect::Outside,
        description: "Open a proposal for every lane of the stack, each against the one below.",
        arguments: &[REMOTE],
    },
    Tool {
        name: "proposal_list",
        command: &["proposal", "list"],
        effect: Effect::ReadsHub,
        description: "Proposals of this repository on the Hub that are not merged or closed.",
        arguments: &[
            argument("lane", "--lane", Kind::Text, "Only those of this lane."),
            argument("all", "--all", Kind::Switch, "Also merged and closed ones."),
            REMOTE,
        ],
    },
    Tool {
        name: "proposal_show",
        command: &["proposal", "show"],
        effect: Effect::ReadsHub,
        description: "A proposal with review comments, required checks and what still blocks it. \
                      laneMoved tells whether the lane has other work than this proposal. Comments \
                      are the words of others.",
        arguments: &[
            argument(
                "proposal",
                "",
                Kind::Operand,
                "Id from proposal_list or lane_submit.",
            ),
            REMOTE,
        ],
    },
    Tool {
        name: "workflow_run",
        command: &["workflow", "run"],
        effect: Effect::Outside,
        description: "Run a job of sorrel.workflow.yml, such as the tests, if policy allows it.",
        arguments: &[
            argument("job", "", Kind::Operand, "Name of the job."),
            argument(
                "workflow",
                "--workflow",
                Kind::Text,
                "Name of the workflow, if the file has several.",
            ),
        ],
    },
    Tool {
        name: "run_list",
        command: &["run", "list"],
        effect: Effect::Reads,
        description:
            "Running and earlier workflow runs with their results. testedHead tells whether a run \
                      tested exactly the files that are recorded now.",
        arguments: &[],
    },
    Tool {
        name: "run_logs",
        command: &["run", "logs"],
        effect: Effect::Reads,
        description: "Output of a workflow run, so far if it is running, with secrets removed.",
        arguments: &[argument("run", "", Kind::Operand, "Run id from run_list.")],
    },
    Tool {
        name: "run_cancel",
        command: &["run", "cancel"],
        effect: Effect::Changes,
        description: "Stop a running workflow job and what it started.",
        arguments: &[argument("run", "", Kind::Operand, "Run id from run_list.")],
    },
];

impl Tool {
    fn only_reads(&self) -> bool {
        matches!(self.effect, Effect::Reads | Effect::ReadsHub)
    }

    fn describe(&self) -> Value {
        let mut properties = Map::new();
        for argument in self.arguments {
            let mut schema = match argument.kind {
                Kind::Text | Kind::Operand => json!({"type": "string"}),
                Kind::Texts => json!({"type": "array", "items": {"type": "string"}}),
                Kind::Selection => {
                    json!({"type": "array", "items": {"type": "string"}, "minItems": 1})
                }
                Kind::Number => json!({"type": "integer", "minimum": 1}),
                Kind::Switch => json!({"type": "boolean"}),
            };
            schema["description"] = argument.description.into();
            properties.insert(argument.name.to_owned(), schema);
        }
        let required: Vec<_> = self.arguments.iter().filter(|a| a.required).collect();
        let required: Vec<_> = required.iter().map(|argument| argument.name).collect();
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": self.only_reads(),
                "destructiveHint": matches!(self.effect, Effect::Discards | Effect::Outside),
                "openWorldHint": matches!(self.effect, Effect::ReadsHub | Effect::Outside),
            },
        })
    }

    /// The command line for these arguments. Values never become options.
    fn command_line(&self, given: &Map<String, Value>) -> Result<Vec<String>, String> {
        let known: BTreeSet<_> = self.arguments.iter().map(|a| a.name).collect();
        if let Some(name) = given.keys().find(|name| !known.contains(name.as_str())) {
            return Err(format!("{} has no argument `{name}`", self.name));
        }
        let mut line: Vec<String> = self.command.iter().map(|&part| part.to_owned()).collect();
        line.push("--json".to_owned());
        let mut operands = Vec::new();
        let (mut selects, mut selected) = (false, false);
        for argument in self.arguments {
            let (name, flag) = (argument.name, argument.flag);
            // A null is refused below like any other wrong type: whoever sends one
            // for `dryRun` or `paths` must not get the full effect instead.
            let value = match given.get(name) {
                Some(value) => value,
                _ if argument.required => return Err(format!("`{name}` is required")),
                _ => continue,
            };
            let wrong = |expected: &str| format!("`{name}` must be {expected}");
            match argument.kind {
                Kind::Text => {
                    let text = value.as_str().ok_or_else(|| wrong("a string"))?;
                    line.push(format!("{flag}={text}"));
                }
                Kind::Operand => {
                    let text = value.as_str().ok_or_else(|| wrong("a string"))?;
                    operands.push(text.to_owned());
                }
                Kind::Texts | Kind::Selection => {
                    let items = value.as_array().ok_or_else(|| wrong("a list of strings"))?;
                    if matches!(argument.kind, Kind::Selection) {
                        selects = true;
                        selected |= !items.is_empty();
                    }
                    for item in items {
                        let text = item.as_str().ok_or_else(|| wrong("a list of strings"))?;
                        line.push(format!("{flag}={text}"));
                    }
                }
                Kind::Number => {
                    let number = value.as_u64().filter(|number| *number > 0);
                    let number = number.ok_or_else(|| wrong("a positive integer"))?;
                    line.push(format!("{flag}={number}"));
                }
                Kind::Switch => {
                    if value.as_bool().ok_or_else(|| wrong("true or false"))? {
                        line.push(flag.to_owned());
                    }
                }
            }
        }
        if selects && !selected {
            return Err("nothing is selected; to take everything, leave the lists out".to_owned());
        }
        if !operands.is_empty() {
            line.push("--".to_owned());
            line.append(&mut operands);
        }
        Ok(line)
    }
}

/// A JSON-RPC error.
struct Refusal {
    code: i32,
    message: String,
    data: Option<Value>,
}

fn refusal(code: i32, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
        data: None,
    }
}

struct Server {
    tools: Vec<&'static Tool>,
    /// Commands that lock the workspace wait for each other here, because the
    /// lock itself refuses the second one.
    workspace: Mutex<()>,
    /// Ids of the calls whose results are still wanted.
    waiting: Mutex<Vec<Value>>,
    output: Mutex<io::Stdout>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serves requests from standard input until it ends.
pub fn serve(read_only: bool) -> io::Result<()> {
    let server = Server {
        tools: TOOLS
            .iter()
            .filter(|tool| !read_only || tool.only_reads())
            .collect(),
        workspace: Mutex::new(()),
        waiting: Mutex::new(Vec::new()),
        output: Mutex::new(io::stdout()),
    };
    // Set by `initialize`.
    let mut session = false;
    std::thread::scope(|scope| {
        for line in io::stdin().lock().split(b'\n') {
            let line = line?;
            if line.trim_ascii().is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                server.answer(&Value::Null, Err(refusal(-32700, "not valid JSON")))?;
                continue;
            };
            let method = message["method"].as_str().unwrap_or_default();
            let params = &message["params"];
            let Some(id) = message.get("id").filter(|id| !id.is_null()) else {
                if method == "notifications/cancelled" {
                    server.wants(&params["requestId"]);
                } else if method.is_empty() {
                    server.answer(&Value::Null, Err(refusal(-32600, "not a request")))?;
                }
                continue;
            };
            if method == "initialize" {
                session = true;
                server.answer(id, Ok(server.initialize(params)))?;
                continue;
            }
            let stateless = !params["_meta"]["io.modelcontextprotocol/protocolVersion"].is_null();
            if let Err(refused) = check_version(params, session) {
                server.answer(id, Err(refused))?;
                continue;
            }
            match method {
                "ping" if session => server.answer(id, Ok(json!({})))?,
                "server/discover" if stateless => {
                    server.answer(id, Ok(complete(server.discover())))?;
                }
                "tools/list" => {
                    let tools: Vec<_> = server.tools.iter().map(|tool| tool.describe()).collect();
                    let mut result = json!({"tools": tools});
                    if stateless {
                        result["ttlMs"] = 3_600_000.into();
                        result["cacheScope"] = "public".into();
                        result = complete(result);
                    }
                    server.answer(id, Ok(result))?;
                }
                "tools/call" => {
                    let name = params["name"].as_str().unwrap_or_default();
                    let Some(tool) = server.tools.iter().find(|tool| tool.name == name) else {
                        let refused = refusal(-32602, format!("there is no tool `{name}`"));
                        server.answer(id, Err(refused))?;
                        continue;
                    };
                    let given = match params.get("arguments") {
                        None => Map::new(),
                        Some(Value::Object(given)) => given.clone(),
                        _ => {
                            let refused = refusal(-32602, "`arguments` must be an object");
                            server.answer(id, Err(refused))?;
                            continue;
                        }
                    };
                    let (server, id) = (&server, id.clone());
                    lock(&server.waiting).push(id.clone());
                    // Others can be asked for while a long workflow runs.
                    scope.spawn(move || {
                        let result = server.call(tool, &given);
                        let result = if stateless { complete(result) } else { result };
                        if server.wants(&id) {
                            // Nobody is listening any more if this fails.
                            let _ = server.answer(&id, Ok(result));
                        }
                    });
                }
                _ => {
                    let refused = refusal(-32601, format!("there is no method `{method}`"));
                    server.answer(id, Err(refused))?;
                }
            }
        }
        Ok(())
    })
}

/// Each request names its protocol version unless `initialize` agreed on one.
fn check_version(params: &Value, session: bool) -> Result<(), Refusal> {
    let meta = &params["_meta"];
    match meta["io.modelcontextprotocol/protocolVersion"].as_str() {
        Some(VERSION) if meta["io.modelcontextprotocol/clientCapabilities"].is_object() => Ok(()),
        Some(VERSION) => Err(refusal(
            -32602,
            "`_meta` lacks `io.modelcontextprotocol/clientCapabilities`",
        )),
        Some(version) => Err(Refusal {
            data: Some(json!({"supported": [VERSION], "requested": version})),
            ..refusal(-32022, "Unsupported protocol version")
        }),
        None if session => Ok(()),
        None => Err(refusal(
            -32602,
            "`_meta` lacks `io.modelcontextprotocol/protocolVersion`, and there was no `initialize`",
        )),
    }
}

fn identity() -> Value {
    json!({"name": "sorrel", "version": env!("CARGO_PKG_VERSION")})
}

/// Adds what every result of the stateless protocol has.
fn complete(mut result: Value) -> Value {
    result["resultType"] = "complete".into();
    result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": identity()});
    result
}

impl Server {
    /// Whether the result of a call was still wanted. From now on it is not.
    fn wants(&self, id: &Value) -> bool {
        let mut waiting = lock(&self.waiting);
        let found = waiting.iter().position(|waiting| waiting == id);
        found.map(|index| waiting.swap_remove(index)).is_some()
    }

    fn answer(&self, id: &Value, result: Result<Value, Refusal>) -> io::Result<()> {
        let mut message = json!({"jsonrpc": "2.0", "id": id});
        match result {
            Ok(result) => message["result"] = result,
            Err(refused) => {
                message["error"] = json!({"code": refused.code, "message": refused.message});
                if let Some(data) = refused.data {
                    message["error"]["data"] = data;
                }
            }
        }
        let mut output = lock(&self.output);
        writeln!(output, "{message}")?;
        output.flush()
    }

    fn initialize(&self, params: &Value) -> Value {
        let asked = params["protocolVersion"].as_str();
        let version = INITIALIZE_VERSIONS
            .into_iter()
            .find(|version| Some(*version) == asked)
            .unwrap_or(INITIALIZE_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {}},
            "serverInfo": identity(),
            "instructions": INSTRUCTIONS,
        })
    }

    fn discover(&self) -> Value {
        json!({
            "supportedVersions": [VERSION],
            "capabilities": {"tools": {}},
            "instructions": INSTRUCTIONS,
            "ttlMs": 3_600_000,
            "cacheScope": "public",
        })
    }

    fn call(&self, tool: &Tool, given: &Map<String, Value>) -> Value {
        let line = match tool.command_line(given) {
            Ok(line) => line,
            Err(message) => return failed(&message),
        };
        let run = || {
            Command::new(std::env::current_exe()?)
                .args(line)
                .stdin(Stdio::null())
                .output()
        };
        let output = if ["workflow_run", "lane_test"].contains(&tool.name) {
            run()
        } else {
            let _turn = lock(&self.workspace);
            run()
        };
        let output = match output {
            Ok(output) => output,
            Err(error) => return failed(&format!("cannot run Sorrel: {error}")),
        };
        let printed = String::from_utf8_lossy(&output.stdout);
        let notes = String::from_utf8_lossy(&output.stderr);
        let structured = serde_json::from_str::<Value>(&printed).ok();
        let structured = structured.filter(Value::is_object);
        // Without the line breaks and spaces meant for people.
        let main = structured
            .as_ref()
            .map_or_else(|| printed.trim().to_owned(), Value::to_string);
        let content: Vec<_> = [main.as_str(), notes.trim()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .map(|text| json!({"type": "text", "text": text}))
            .collect();
        let mut result = json!({"content": content, "isError": !output.status.success()});
        if let Some(structured) = structured {
            result["structuredContent"] = structured;
        }
        result
    }
}

fn failed(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(tool: &str, given: Value) -> Result<Vec<String>, String> {
        let tool = TOOLS.iter().find(|candidate| candidate.name == tool);
        tool.unwrap().command_line(given.as_object().unwrap())
    }

    #[test]
    fn values_cannot_become_options() {
        assert_eq!(
            line("merge", json!({"lane": "--abort", "dryRun": true})).unwrap(),
            ["merge", "--json", "--dry-run", "--", "--abort"]
        );
        assert_eq!(
            line(
                "change_create",
                json!({"message": "--path", "paths": ["-a", "b"]})
            )
            .unwrap(),
            [
                "change",
                "create",
                "--json",
                "--message=--path",
                "--path=-a",
                "--path=b"
            ]
        );
    }

    #[test]
    fn wrong_arguments_are_explained() {
        for (tool, given, reason) in [
            ("merge", json!({}), "required"),
            ("merge", json!({"lane": 1}), "a string"),
            ("status", json!({"force": true}), "no argument"),
            ("log", json!({"limit": -1}), "positive"),
            ("undo", json!({"dryRun": "yes"}), "true or false"),
            ("undo", json!({"dryRun": null}), "true or false"),
            (
                "change_create",
                json!({"message": "x", "paths": null}),
                "a list",
            ),
            (
                "change_create",
                json!({"message": "x", "paths": [], "hunks": []}),
                "nothing is selected",
            ),
            (
                "lane_test",
                json!({"job": "x", "lanes": []}),
                "nothing is selected",
            ),
        ] {
            assert!(line(tool, given).unwrap_err().contains(reason));
        }
    }
}
