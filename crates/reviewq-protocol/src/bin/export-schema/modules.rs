//! The browser's API types as one module per area. json-schema-to-typescript writes every
//! declaration of the schema into one text and cannot write imports, so this takes its text,
//! gives each declaration the area that owns it, and writes each area's declarations as the
//! tool wrote them, with an `import type` line for each type another area declares.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::Path;

use reviewq_protocol::api::{decisions, launch, markdown, reports, sessions, settings};
use reviewq_protocol::{ids, message_text, reply, timestamp};
use schemars::JsonSchema;

const HEADER: &str = "/**
 * Written by `make types` from the protocol crate's API schema with json-schema-to-typescript.
 * Do not edit it by hand.
 */
";
/// The module of the schema's own root, which json-schema-to-typescript declares too.
const ROOT_AREA: &str = "api_schema";
/// Every type more than one area uses, with its schema name and ID. Its module is the area of
/// the protocol module that declares it, so the other areas import it from there.
const HOMES: &[fn() -> (String, String)] = &[
    home::<ids::CheckpointId>,
    home::<ids::GitSha>,
    home::<ids::PageCursor>,
    home::<ids::ReportHash>,
    home::<ids::ResourceId>,
    home::<ids::ReviewId>,
    home::<ids::RunId>,
    home::<ids::SessionKey>,
    home::<ids::SubmissionId>,
    home::<ids::TicketKey>,
    home::<ids::TranscriptCursor>,
    home::<ids::TranscriptGeneration>,
    home::<ids::TranscriptItemId>,
    home::<ids::TurnId>,
    home::<ids::numbers::EventCursor>,
    home::<ids::numbers::Revision>,
    home::<ids::numbers::SafeCount>,
    home::<ids::provider::BoardId>,
    home::<ids::provider::MergeRequestIid>,
    home::<ids::provider::NoteId>,
    home::<ids::provider::ProjectId>,
    home::<ids::provider::SprintId>,
    home::<ids::provider::UserId>,
    home::<timestamp::Timestamp>,
    home::<message_text::MessageText>,
    home::<reply::ErrorBody>,
    home::<reply::ErrorCode>,
    home::<decisions::Disposition>,
    home::<launch::Invocation>,
    home::<launch::LaunchState>,
    home::<markdown::MarkdownContainer>,
    home::<markdown::MarkdownDefinition>,
    home::<markdown::MarkdownDefinitionUse>,
    home::<markdown::MarkdownFootnote>,
    home::<markdown::MarkdownNextLine>,
    home::<markdown::MarkdownWindow>,
    home::<reports::Coverage>,
    home::<reports::DisplayBlock>,
    home::<reports::DisplayBlockKind>,
    home::<reports::DisplayFallback>,
    home::<reports::DocumentDisplay>,
    home::<reports::FindingConclusion>,
    home::<reports::TableColumn>,
    home::<reports::table::PreparedTable>,
    home::<reports::table::TablePage>,
    home::<ids::ProviderId>,
    home::<sessions::ObservedInputDto>,
    home::<sessions::questions::Question>,
    home::<settings::ConnectionsState>,
    home::<settings::Skill>,
];
/// The width json-schema-to-typescript formats to, which the import lines follow.
const PRINT_WIDTH: usize = 120;

/// One declaration as json-schema-to-typescript wrote it: its comment and its code.
struct Declaration {
    name: String,
    text: String,
    references: BTreeSet<String>,
}

/// Writes the modules for `text`, the TypeScript of the whole schema, into `folder`. `roots`
/// gives the area of each registered type; `schema_root` is the name of the schema's own root.
pub(super) fn write(
    text: &str,
    roots: &BTreeMap<&str, &str>,
    schema_root: &str,
    folder: &Path,
) -> Result<(), Box<dyn Error>> {
    let declarations = declarations(text)?;
    let areas = areas(&declarations, roots, schema_root)?;
    let mut modules: BTreeMap<&str, Vec<&Declaration>> = BTreeMap::new();
    for declaration in &declarations {
        modules
            .entry(&areas[&declaration.name])
            .or_default()
            .push(declaration);
    }
    for (area, members) in modules {
        let path = folder.join(format!("{}.ts", module_path(area)));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, module(area, &members, &areas))?;
    }
    Ok(())
}

/// Splits the text into declarations, each from its comment to the line before the next one.
fn declarations(text: &str) -> Result<Vec<Declaration>, Box<dyn Error>> {
    let mut parts: Vec<(Option<String>, Vec<&str>)> = Vec::new();
    for line in text.lines() {
        let opens = line.starts_with("/**");
        let exports = line.starts_with("export ");
        let current = parts
            .last_mut()
            .filter(|(name, _)| !opens && !(exports && name.is_some()));
        if let Some((name, lines)) = current {
            if exports {
                *name = Some(declared_name(line)?);
            }
            lines.push(line);
        } else if opens || exports {
            let name = if exports {
                Some(declared_name(line)?)
            } else {
                None
            };
            parts.push((name, vec![line]));
        } else if !line.is_empty() {
            return Err(format!("unexpected line before any declaration: {line}").into());
        }
    }
    let mut declarations: Vec<Declaration> = Vec::new();
    for (name, mut lines) in parts {
        let name = name.ok_or("a comment that no declaration follows")?;
        if declarations.iter().any(|it| it.name == name) {
            return Err(format!("{name} is declared twice").into());
        }
        while lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        declarations.push(Declaration {
            name,
            text: lines.join("\n"),
            references: BTreeSet::new(),
        });
    }
    let names: BTreeSet<String> = declarations.iter().map(|it| it.name.clone()).collect();
    for declaration in &mut declarations {
        declaration.references = references(&declaration.text, &names);
        declaration.references.remove(&declaration.name);
    }
    Ok(declarations)
}

/// The area of every declaration. A registered type and a type in `HOMES` have their own; any
/// other type belongs to the one area whose types use it.
fn areas(
    declarations: &[Declaration],
    roots: &BTreeMap<&str, &str>,
    schema_root: &str,
) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let by_name: BTreeMap<&str, &Declaration> = declarations
        .iter()
        .map(|it| (it.name.as_str(), it))
        .collect();
    let declared = |name: &str| {
        by_name
            .contains_key(name)
            .then(|| name.to_owned())
            .ok_or_else(|| format!("{name} is not declared"))
    };
    let known: BTreeSet<&str> = roots.values().copied().collect();
    let mut fixed: BTreeMap<String, String> = BTreeMap::new();
    for (name, area) in roots {
        fixed.insert(declared(name)?, (*area).to_owned());
    }
    for home in HOMES {
        let (name, id) = home();
        fixed.insert(declared(&name)?, home_area(&id, &known)?);
    }
    fixed.insert(declared(schema_root)?, ROOT_AREA.to_owned());

    let mut users: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (start, area) in &fixed {
        let mut pending: Vec<&str> = by_name[start.as_str()]
            .references
            .iter()
            .map(String::as_str)
            .collect();
        let mut seen = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if fixed.contains_key(name) || !seen.insert(name) {
                continue;
            }
            users.entry(name).or_default().insert(area);
            pending.extend(by_name[name].references.iter().map(String::as_str));
        }
    }
    let mut areas = fixed.clone();
    for declaration in declarations {
        let name = declaration.name.as_str();
        if fixed.contains_key(name) {
            continue;
        }
        let used_by: Vec<&str> = users.remove(name).unwrap_or_default().into_iter().collect();
        match used_by.as_slice() {
            [area] => {
                areas.insert(name.to_owned(), (*area).to_owned());
            }
            [] => return Err(format!("no registered type uses {name}").into()),
            _ => {
                return Err(format!(
                    "{name} is used by the areas {}: add it to HOMES in export-schema/modules.rs",
                    used_by.join(", ")
                )
                .into());
            }
        }
    }
    Ok(areas)
}

/// One module's text: the header, an import line for each other module it uses, and its
/// declarations in the order json-schema-to-typescript wrote them.
fn module(area: &str, members: &[&Declaration], areas: &BTreeMap<String, String>) -> String {
    let mut imports: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for member in members {
        for name in &member.references {
            let owner = &areas[name];
            if owner != area {
                imports
                    .entry(module_path(owner))
                    .or_default()
                    .insert(name.as_str());
            }
        }
    }
    let mut text = String::from(HEADER);
    text.push('\n');
    let depth = module_path(area).matches('/').count();
    for (path, names) in &imports {
        let from = if depth == 0 {
            format!("./{path}")
        } else {
            format!("{}{path}", "../".repeat(depth))
        };
        let names: Vec<&str> = names.iter().copied().collect();
        let line = format!("import type {{{}}} from \"{from}\";\n", names.join(", "));
        if line.len() <= PRINT_WIDTH + 1 {
            text.push_str(&line);
        } else {
            text.push_str(&format!(
                "import type {{\n  {}\n}} from \"{from}\";\n",
                names.join(",\n  ")
            ));
        }
    }
    if !imports.is_empty() {
        text.push('\n');
    }
    for member in members {
        text.push_str(&member.text);
        text.push('\n');
    }
    text
}

/// The name a line that starts with `export ` declares.
fn declared_name(line: &str) -> Result<String, Box<dyn Error>> {
    let rest = line
        .strip_prefix("export type ")
        .or_else(|| line.strip_prefix("export interface "))
        .ok_or_else(|| format!("unexpected declaration: {line}"))?;
    let name: String = rest
        .chars()
        .take_while(|it| it.is_ascii_alphanumeric() || *it == '_')
        .collect();
    if name.is_empty() {
        return Err(format!("unexpected declaration: {line}").into());
    }
    Ok(name)
}

/// The declared names a declaration's code uses, outside its comments, its string literals
/// and its property names.
fn references(text: &str, names: &BTreeSet<String>) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut index = 0;
    while let Some(rest) = text.get(index..) {
        let Some(first) = rest.chars().next() else {
            break;
        };
        if rest.starts_with("/*") {
            index += rest.find("*/").map_or(rest.len(), |end| end + 2);
        } else if rest.starts_with("//") {
            index += rest.find('\n').unwrap_or(rest.len());
        } else if first == '"' || first == '\'' {
            let mut escaped = false;
            let length = rest[1..]
                .find(|it: char| {
                    let closes = it == first && !escaped;
                    escaped = it == '\\' && !escaped;
                    closes
                })
                .map_or(rest.len(), |end| end + 2);
            index += length;
        } else if first.is_ascii_alphabetic() || first == '_' || first == '$' {
            let length = rest
                .find(|it: char| !(it.is_ascii_alphanumeric() || it == '_' || it == '$'))
                .unwrap_or(rest.len());
            let word = &rest[..length];
            let after = rest[length..].trim_start();
            let property = after.starts_with(':') || after.starts_with("?:");
            if !property && names.contains(word) {
                found.insert(word.to_owned());
            }
            index += length;
        } else {
            index += first.len_utf8();
        }
    }
    found
}

/// The area of the protocol module a schema ID names: the longest leading part of its module
/// path, without `api`, that is a registered type's area, or else its first part.
fn home_area(id: &str, known: &BTreeSet<&str>) -> Result<String, Box<dyn Error>> {
    let path = id
        .strip_prefix("reviewq_protocol::")
        .and_then(|path| path.rsplit_once("::"))
        .map(|(module, _)| module.strip_prefix("api::").unwrap_or(module))
        .ok_or_else(|| format!("{id} is not a protocol type"))?;
    let mut candidate = path;
    while !known.contains(candidate) {
        match candidate.rsplit_once("::") {
            Some((parent, _)) => candidate = parent,
            None => break,
        }
    }
    Ok(candidate.to_owned())
}

/// A module's path under the generated folder, without its extension.
fn module_path(area: &str) -> String {
    area.replace("::", "/").replace('_', "-")
}

fn home<T: JsonSchema>() -> (String, String) {
    (T::schema_name().into_owned(), T::schema_id().into_owned())
}
