//! Tool parts of a transcript row: their bodies, labels, kinds, details and states.

use std::io::{self, Read, Write};

use reviewq_protocol::api::transcripts::{ToolKind, TranscriptToolState};
use struson::reader::{JsonReader, JsonStreamReader, ValueType};
use struson::writer::{JsonStreamWriter, JsonWriter};

use super::browser_json::{self, cut_utf16, js_trim};
use super::file::json::NameBudget;
use super::file::json::{capture, invalid};
use super::file::records::{StringSpan, Text, Window};
use crate::Error;

pub const MAX_PARTS: u16 = 32;
const AUX_PREVIEW_BYTES: usize = 256;
/// The arguments a call's detail is taken from, the first that holds text.
const DETAIL_KEYS: [&str; 8] = [
    "file_path",
    "filePath",
    "path",
    "command",
    "cmd",
    "query",
    "pattern",
    "url",
];
/// UTF-16 units of a command written as plain text that its detail keeps.
const COMMAND_DETAIL_UNITS: usize = 180;
/// UTF-16 units of an argument that a detail keeps.
const ARGUMENT_DETAIL_UNITS: usize = 200;

struct Slice<'a> {
    window: Window,
    text: Text,
    output: Option<&'a mut dyn Write>,
}

impl Write for Slice<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(output) = self.output.as_mut() {
            output.write_all(bytes)?;
        }
        let start = self.text.bytes;
        let end = start
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("Content length overflows."))?;
        let low = start.max(self.window.start);
        let high = end.min(self.window.start.saturating_add(self.window.limit as u64));
        if low < high {
            self.text
                .picked
                .extend_from_slice(&bytes[(low - start) as usize..(high - start) as usize]);
        }
        self.text.bytes = end;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn part_window(window: Window, index: u16) -> Window {
    match window.part {
        None => Window {
            start: 0,
            limit: window.limit.min(AUX_PREVIEW_BYTES),
            part: None,
        },
        Some(target) if target == index => Window {
            part: None,
            ..window
        },
        Some(_) => Window {
            start: 0,
            limit: 0,
            part: None,
        },
    }
}

pub fn body<R: Read>(
    reader: &mut JsonStreamReader<R>,
    window: Window,
    output: Option<&mut dyn Write>,
) -> Result<Text, Error> {
    match reader.peek().map_err(invalid)? {
        ValueType::String => capture(reader, window, 0, output),
        ValueType::Null => {
            reader.skip_value().map_err(invalid)?;
            Ok(Text::default())
        }
        _ => {
            let start = reader.current_position(false).data_pos;
            let mut writer = JsonStreamWriter::new(Slice {
                window,
                text: Text::default(),
                output,
            });
            reader.transfer_to(&mut writer).map_err(invalid)?;
            let mut text = writer.finish_document().map_err(invalid)?.text;
            if let (Some(start), Some(end)) = (start, reader.current_position(false).data_pos) {
                text.native_value = Some(StringSpan {
                    span: start..end,
                    string: false,
                });
            }
            Ok(text)
        }
    }
}

/// Project the exact value selected by the verified native record, with the same
/// JSON writer used to render and count its visible body.
pub fn stream_value(input: impl Read, output: &mut dyn Write) -> Result<u64, Error> {
    let mut reader = JsonStreamReader::new(NameBudget::new(input));
    let text = body(
        &mut reader,
        Window {
            start: 0,
            limit: 0,
            part: None,
        },
        Some(output),
    )?;
    reader.consume_trailing_whitespace().map_err(invalid)?;
    Ok(text.bytes)
}

pub fn label(name: &str) -> &'static str {
    match name {
        "Bash" | "PowerShell" | "CommandExecution" | "exec_command" => "CommandExecution",
        "Read" => "FileRead",
        "Glob" | "list_files" => "FileSearch",
        "Grep" => "TextSearch",
        "Write" | "Edit" | "MultiEdit" | "FileChange" | "apply_patch" => "FileEdit",
        "WebSearch" | "web_search" => "WebSearch",
        "WebFetch" | "web_fetch" => "WebFetch",
        "WebFind" => "WebFind",
        "ImageView" | "view_image" => "ImageView",
        "ImageGeneration" | "image_gen" => "ImageGeneration",
        "CodeMode" | "code_mode" => "CodeExecution",
        "Agent" | "Task" | "spawn_agent" | "CollabAgentToolCall" => "AgentSpawn",
        "SendMessage" | "send_input" => "AgentMessage",
        "followup_task" => "AgentFollowup",
        "wait_agent" => "AgentWait",
        "interrupt_agent" => "AgentInterrupt",
        "resume_agent" => "AgentResume",
        "close_agent" => "AgentClose",
        "TodoWrite" | "ExitPlanMode" => "Plan",
        "TaskCreate" | "TaskUpdate" => "Task",
        "AskUserQuestion" => "UserQuestion",
        _ if name.starts_with("mcp__") => "MCP",
        _ => "Tool",
    }
}

pub fn state(value: Option<&str>) -> TranscriptToolState {
    match value {
        Some("in_progress" | "inProgress" | "running") => TranscriptToolState::Running,
        Some("completed" | "success") => TranscriptToolState::Completed,
        Some("failed" | "error" | "declined") => TranscriptToolState::Failed,
        _ => TranscriptToolState::Unknown,
    }
}

/// What a call with this label does, tested in this order.
pub(super) fn kind(label: &str) -> ToolKind {
    match label {
        "CommandExecution" | "CodeExecution" => ToolKind::Command,
        "FileRead" => ToolKind::Read,
        _ if label.ends_with("Search") && !label.starts_with("Web") => ToolKind::Search,
        _ if label.ends_with("Edit") => ToolKind::Edit,
        _ if label.starts_with("Web") => ToolKind::Web,
        _ if label.starts_with("Image") => ToolKind::Image,
        "AgentMessage" | "AgentFollowup" => ToolKind::Message,
        _ if label.starts_with("Agent") => ToolKind::Agent,
        "Plan" | "Task" => ToolKind::Plan,
        "UserQuestion" => ToolKind::Question,
        "MCP" | "McpToolCall" | "DynamicToolCall" => ToolKind::Plugin,
        _ => ToolKind::Other,
    }
}

/// A call's main argument from its text as sent: a command's first line when the text is not
/// a JSON object, or else the first of `DETAIL_KEYS` whose last value is text that is not blank.
/// A text cut short is not valid JSON, so it has no detail.
pub(super) fn detail(kind: ToolKind, text: &str) -> Option<String> {
    let value = js_trim(text);
    if value.is_empty() {
        return None;
    }
    if !value.starts_with('{') {
        let line = value.split('\n').next().unwrap_or(value);
        return (kind == ToolKind::Command).then(|| cut_utf16(line, COMMAND_DETAIL_UNITS));
    }
    let mut found: [Option<String>; DETAIL_KEYS.len()] = Default::default();
    browser_json::read(value, |reader| {
        reader.begin_object()?;
        while reader.has_next()? {
            let name = reader.next_name()?;
            let Some(slot) = DETAIL_KEYS.iter().position(|key| *key == name) else {
                reader.skip_value()?;
                continue;
            };
            found[slot] = if reader.peek()? == ValueType::String {
                let field = js_trim(reader.next_str()?);
                (!field.is_empty()).then(|| cut_utf16(field, ARGUMENT_DETAIL_UNITS))
            } else {
                reader.skip_value()?;
                None
            };
        }
        reader.end_object()
    })?;
    found.into_iter().flatten().next()
}

#[cfg(test)]
mod tests {
    use reviewq_protocol::api::transcripts::ToolKind;

    use super::detail;

    /// The detail reads what `JSON.parse` reads and trims and cuts as the browser did; a JSON
    /// reader with a depth limit, number limits or no lone surrogates would lose these.
    #[test]
    fn detail_reads_arguments_as_the_browser_did() {
        let deep = format!(
            r#"{{"x":{}{},"cmd":"deep"}}"#,
            "[".repeat(300),
            "]".repeat(300)
        );
        let paired = format!(r#"{{"url":"{}😀"}}"#, "a".repeat(199));
        let cases = [
            (r#"{"path":"\uD800x"}"#, Some("\u{FFFD}x".to_owned())),
            (r#"{"path":"\\uD800"}"#, Some(r"\uD800".to_owned())),
            (r#"{"n":1e400,"path":"big"}"#, Some("big".to_owned())),
            (&deep, Some("deep".to_owned())),
            (r#"{"path":"a","path":5,"cmd":"c"}"#, Some("c".to_owned())),
            (r#"{"path":"  ","query":"q"}"#, Some("q".to_owned())),
            (&paired, Some(format!("{}\u{FFFD}", "a".repeat(199)))),
            ("\u{FEFF}{\"path\":\"p\"}\u{FEFF}", Some("p".to_owned())),
            ("\u{85}{\"path\":\"p\"}", None),
            (r#"{"path":"cut sho"#, None),
        ];
        for (text, expected) in cases {
            assert_eq!(detail(ToolKind::Read, text), expected, "{text}");
        }
        assert_eq!(
            detail(ToolKind::Command, " ls -la\r\nsecond"),
            Some("ls -la\r".to_owned())
        );
        assert_eq!(detail(ToolKind::Read, "ls -la"), None);
    }
}
