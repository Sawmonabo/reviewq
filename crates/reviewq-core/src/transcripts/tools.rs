//! Tool parts of a transcript row: their bodies, labels and states.

use std::io::{self, Read, Write};

use reviewq_protocol::api::transcripts::TranscriptToolState;
use struson::reader::{JsonReader, JsonStreamReader, ValueType};
use struson::writer::{JsonStreamWriter, JsonWriter};

use super::file::json::NameBudget;
use super::file::json::{capture, invalid};
use super::file::records::{StringSpan, Text, Window};
use crate::Error;

pub const MAX_PARTS: u16 = 32;
const AUX_PREVIEW_BYTES: usize = 256;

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
