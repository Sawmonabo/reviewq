//! The three modules the Claude plugin registers its tools from, written into each release:
//! `tool-schema.js` with the tool prefix, the reviewing tools, the action tool and the managing
//! tools, which the two modules under `tool-schema/` hold, one for the tools that read and one
//! for those that change something.

use std::borrow::Cow;

use reviewq_core::providers::agents::installer::ReleaseFile;
use reviewq_protocol::tools::{TOOLS, Tool, ToolGroup, ToolNames, sorted};
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};

/// The first line of each module.
const HEADER: &str = "// Generated when the release is built.";
/// The module of the managing tools that read and of those that change something, each with
/// the name it exports and its path beside `tool-schema.js`.
const MANAGE_MODULES: [(&str, &str); 2] = [
    ("manageReads", "tool-schema/manage-reads.js"),
    ("manageChanges", "tool-schema/manage-changes.js"),
];
/// What Claude Code puts before the name of each tool the plugin registers.
pub(super) const TOOL_PREFIX: &str = "mcp__reviewq__";
/// The draft a host that refuses draft 2020-12 is given each tool's schema in.
const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";

/// The three modules, at their paths in a release, with the provider names of `tools`.
pub(super) fn files(tools: &ToolNames) -> [ReleaseFile; 3] {
    let [(reads, _), (changes, _)] = MANAGE_MODULES;
    let mut main = format!("{HEADER}\n");
    for (name, path) in MANAGE_MODULES {
        main.push_str(&format!("import {{ {name} }} from \"./{path}\";\n"));
    }
    main.push_str(&format!("export const toolPrefix = \"{TOOL_PREFIX}\";\n"));
    main.push_str(&format!(
        "export const reviewingTools = {};\n",
        pretty(&Value::Array(group(ToolGroup::Reviewing, tools).collect()))
    ));
    main.push_str(&format!(
        "export const actionTool = {};\n",
        pretty(&entry(Tool::TrackAction, tools))
    ));
    main.push_str(&format!(
        "export const manageTools = [...{reads}, ...{changes}];\n"
    ));
    let manage = |name: &str, changes: bool| {
        let listed = TOOLS
            .into_iter()
            .filter(|tool| tool.group() == ToolGroup::Managing && tool.changes() == changes)
            .map(|tool| entry(tool, tools))
            .collect();
        format!(
            "{HEADER}\nexport const {name} = {};\n",
            pretty(&Value::Array(listed))
        )
    };
    [
        ReleaseFile {
            path: "hosts/claude/plugin/hooks/tool-schema.js",
            contents: Cow::Owned(main.into_bytes()),
        },
        ReleaseFile {
            path: "hosts/claude/plugin/hooks/tool-schema/manage-reads.js",
            contents: Cow::Owned(manage(reads, false).into_bytes()),
        },
        ReleaseFile {
            path: "hosts/claude/plugin/hooks/tool-schema/manage-changes.js",
            contents: Cow::Owned(manage(changes, true).into_bytes()),
        },
    ]
}

/// The tools of `group` as the plugin registers them, in table order.
fn group(group: ToolGroup, tools: &ToolNames) -> impl Iterator<Item = Value> {
    TOOLS
        .into_iter()
        .filter(move |tool| tool.group() == group)
        .map(move |tool| entry(tool, tools))
}

/// A tool as the plugin registers it, its keys in byte order as the modules have always listed
/// them: its description, its draft 2020-12 input schema, the same schema in draft 7 for a host
/// that refuses the newer form, its name, and how long the plugin waits for the bridge's answer
/// to a call, in milliseconds.
fn entry(tool: Tool, tools: &ToolNames) -> Value {
    let (input, draft07) = match tool.group() {
        ToolGroup::Action => {
            let input = action_input();
            let mut draft07 = input.clone();
            if let Value::Object(schema) = &mut draft07 {
                schema.insert("$schema".into(), DRAFT_07.into());
            }
            (input, draft07)
        }
        ToolGroup::Reviewing | ToolGroup::Managing => {
            let schema = |found: Option<Map<String, Value>>| {
                sorted(found.map_or(Value::Null, Value::Object))
            };
            (
                schema(tool.input_schema(tools)),
                schema(tool.input_schema_in(SchemaSettings::draft07(), tools)),
            )
        }
    };
    // Claude Code's hook budget does not count "a `tool.call` or `tool.run` hook on a tool its
    // own plugin registered", so the plugin's wait on `$.process.run`, this one, is the only
    // limit on a call.
    let wait = u64::try_from(tool.deadline().plugin_wait().as_millis()).unwrap_or(u64::MAX);
    json!({
        "description": tool.description(tools),
        "inputSchema": input,
        "inputSchemaDraft07": draft07,
        "name": tool.name(),
        "waitMs": wait,
    })
}

/// The action tool's input, the schema the model has always read for it: an operation, and for
/// a declaration the intent, the reviewed commit and each comment's text digest and discussion.
fn action_input() -> Value {
    json!({
        "type": "object",
        "properties": {
            "operation": { "enum": ["declare", "reconcile"] },
            "declaration": {
                "type": "object",
                "properties": {
                    "intent": { "enum": ["comments", "approval", "both", "cancel"] },
                    "reviewedSha": { "type": "string", "pattern": "^(?:[a-f0-9]{40}|[a-f0-9]{64})$" },
                    "comments": {
                        "type": "array",
                        "maxItems": 50,
                        "items": {
                            "type": "object",
                            "properties": {
                                "bodySha256": { "type": "string", "pattern": "^[a-f0-9]{64}$" },
                                "discussionId": { "type": "string", "minLength": 1, "maxLength": 512 },
                            },
                            "required": ["bodySha256"],
                            "additionalProperties": false,
                        },
                    },
                },
                "required": ["intent", "reviewedSha"],
                "additionalProperties": false,
            },
        },
        "required": ["operation"],
        "additionalProperties": false,
    })
}

/// `value` as the modules print it: two-space indents, one key or item a line.
fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use reviewq_core::providers::tool_names;
    use reviewq_git_hosting::GIT_HOSTING_PROVIDERS;
    use reviewq_issue_trackers::ISSUE_TRACKER_PROVIDERS;
    use reviewq_protocol::tools::validate::Validators;
    use reviewq_protocol::tools::{TOOLS, Tool, ToolGroup};
    use serde_json::{Value, json};

    use crate::AGENT_PROVIDERS;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

    /// Every tool the plugin registers carries a draft 2020-12 schema that compiles, and every
    /// reviewing tool's worked example passes the service's check of its input.
    #[test]
    fn every_registered_schema_is_draft_2020_12_and_accepts_its_examples() {
        let names = tool_names(
            AGENT_PROVIDERS.iter().map(|agent| agent.descriptor),
            GIT_HOSTING_PROVIDERS.iter().map(|host| host.descriptor),
            ISSUE_TRACKER_PROVIDERS
                .iter()
                .map(|tracker| tracker.descriptor),
        )
        .unwrap();
        for tool in TOOLS {
            let entry = super::entry(tool, &names);
            let schema = &entry["inputSchema"];
            assert!(
                schema
                    .get("$schema")
                    .is_none_or(|draft| draft == DRAFT_2020_12),
                "{} declares another draft",
                tool.name()
            );
            if let Err(error) = jsonschema::draft202012::meta::validate(schema) {
                panic!("{} is not a draft 2020-12 schema: {error}", tool.name());
            }
            if let Err(error) = jsonschema::draft202012::new(&without_surrogates(schema.clone())) {
                panic!("{}'s schema does not compile: {error}", tool.name());
            }
        }
        let samples = tool_inputs();
        let validators = Validators::new(&names);
        for (tool, input) in &samples {
            if let Err(errors) = validators.validate(*tool, input) {
                panic!("the {} example is refused: {errors:?}", tool.name());
            }
        }
        for tool in TOOLS
            .into_iter()
            .filter(|tool| tool.group() == ToolGroup::Reviewing)
        {
            assert!(
                samples.iter().any(|(sampled, _)| *sampled == tool),
                "the {} tool has no example",
                tool.name()
            );
        }
    }

    /// The schema with the UTF-16 surrogate ranges the host's JavaScript patterns keep left out,
    /// which the Rust regex engine refuses. A Rust string holds none, so this compiles the same
    /// rules.
    fn without_surrogates(schema: Value) -> Value {
        match schema {
            Value::Object(object) => Value::Object(
                object
                    .into_iter()
                    .map(|(key, value)| match value {
                        Value::String(pattern) if key == "pattern" => (
                            key,
                            pattern
                                .replace(r"[^\ud800-\udfff]", r"[\s\S]")
                                .replace(r"\ud800-\udfff", "")
                                .into(),
                        ),
                        value => (key, without_surrogates(value)),
                    })
                    .collect(),
            ),
            Value::Array(items) => {
                Value::Array(items.into_iter().map(without_surrogates).collect())
            }
            other => other,
        }
    }

    /// At least one input per reviewing tool, after the spec's worked calls. `submit_review` has
    /// two, one for each of its shapes.
    fn tool_inputs() -> [(Tool, Value); 7] {
        [
            (
                Tool::SaveFinding,
                json!({
                    "title": "Retry writes the same invoice twice",
                    "severity": "P1",
                    "blocking": true,
                    "kind": "functional",
                    "locations": [{ "path": "src/invoices.rs", "line": 74 }],
                    "issue": "The retry builds a fresh idempotency key after the first insert commits.",
                    "consequence": "A lost acknowledgement creates a duplicate invoice.",
                    "evidence": { "kind": "observed", "text": "Replaying the request inserted two rows." },
                    "proposedComment": "Reuse the key stored with the first attempt.",
                    "replyToNote": "9001",
                }),
            ),
            (
                Tool::SetFindingOutcome,
                json!({
                    "id": "F-01",
                    "expectedRevision": 1,
                    "outcome": "fixed",
                    "reason": "The retry now reuses the stored key.",
                    "checkedSha": SHA,
                }),
            ),
            (
                Tool::SaveSection,
                json!({ "section": "summary", "body": "The MR retries invoice creation." }),
            ),
            (Tool::ReadDraft, json!({ "ids": ["F-01"] })),
            (
                Tool::SubmitReview,
                json!({ "verdict": "request_changes", "revision": { "sha": SHA } }),
            ),
            (
                Tool::SubmitReview,
                json!({
                    "assessments": [{
                        "discussionId": "D7",
                        "conclusion": "still_present",
                        "reason": "The selected guard still permits an empty list.",
                        "findingIds": ["F-01"],
                        "nextAction": "waiting_author",
                    }],
                }),
            ),
            (
                Tool::WaitForUser,
                json!({ "question": "Should a retried invoice keep its original number?" }),
            ),
        ]
    }
}
