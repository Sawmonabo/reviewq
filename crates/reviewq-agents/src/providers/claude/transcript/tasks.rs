//! The task list Claude Code keeps beside a lead's transcript, one file per task.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::AgentBinding;
use reviewq_core::transcripts::PlanTask;
use reviewq_core::transcripts::file::{Cancel, FileSource, OpenKind, open_root, open_under};
use reviewq_protocol::api::transcripts::PlanTaskStatus;
use rustix::fs::Dir;
use serde::Deserialize;

const MAX_FILE: u64 = 16 * 1024;
const MAX_TASKS: usize = 100;

#[derive(Deserialize)]
struct Task {
    id: String,
    subject: String,
    status: Status,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    InProgress,
    Completed,
}

pub(super) fn read(
    binding: &AgentBinding,
    source: &FileSource,
    cancel: &AtomicBool,
) -> Result<Option<Vec<PlanTask>>, Error> {
    if source.root_session.is_some() {
        return Ok(None);
    }
    let session = source.session_id.as_str();
    let exact = uuid::Uuid::parse_str(session).map_err(|_| Error::Unavailable)?;
    if exact.hyphenated().to_string() != session || exact.is_nil() {
        return Err(Error::Unavailable);
    }
    let root =
        open_root(binding.identity().agent_home().as_path()).map_err(|_| Error::Unavailable)?;
    let folder = Path::new("tasks").join(session);
    let dir = match open_under(&root, &folder, OpenKind::Directory) {
        Ok(Some(dir)) => dir,
        Ok(None) => return Ok(None),
        Err(_) => return Err(Error::Unavailable),
    };
    let owner = rustix::process::getuid().as_raw();
    let prior = dir.metadata().map_err(|_| Error::Unavailable)?;
    if prior.uid() != owner {
        return Err(Error::Forbidden);
    }
    let mut tasks = Vec::new();
    let mut inspected = 0;
    for item in Dir::read_from(&dir).map_err(|_| Error::Unavailable)? {
        inspected += 1;
        if inspected > MAX_TASKS * 2 {
            return Err(Error::PayloadTooLarge);
        }
        Cancel::check(cancel)?;
        let item = item.map_err(|_| Error::Unavailable)?;
        let Ok(name) = item.file_name().to_str() else {
            continue;
        };
        let Some(id) = name
            .strip_suffix(".json")
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        if id == 0 || name != format!("{id}.json") {
            continue;
        }
        if tasks.len() >= MAX_TASKS {
            return Err(Error::PayloadTooLarge);
        }
        // The name is one part, so beneath the folder it names only the folder's own entry.
        let file = open_under(&dir, Path::new(name), OpenKind::File)
            .map_err(|_| Error::Unavailable)?
            .ok_or(Error::Unavailable)?;
        let first = file.metadata().map_err(|_| Error::Unavailable)?;
        if !first.is_file() || first.uid() != owner || first.len() > MAX_FILE {
            return Err(Error::Unavailable);
        }
        let mut bytes = Vec::new();
        (&file)
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        let last = file.metadata().map_err(|_| Error::Unavailable)?;
        if bytes.len() as u64 != first.len() || changed(&first, &last) {
            return Err(Error::Unavailable);
        }
        let task: Task = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if task.id != id.to_string()
            || task.subject.is_empty()
            || task.subject.len() > 256
            || task.subject.chars().any(char::is_control)
        {
            return Err(Error::Unavailable);
        }
        let status = match task.status {
            Status::Pending => PlanTaskStatus::Pending,
            Status::InProgress => PlanTaskStatus::InProgress,
            Status::Completed => PlanTaskStatus::Completed,
        };
        tasks.push((
            id,
            PlanTask {
                id: task.id,
                title: task.subject,
                status,
            },
        ));
    }
    if changed(&prior, &dir.metadata().map_err(|_| Error::Unavailable)?) {
        return Err(Error::Unavailable);
    }
    tasks.sort_unstable_by_key(|(id, _)| *id);
    Ok(Some(tasks.into_iter().map(|(_, task)| task).collect()))
}

fn changed(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    (
        a.len(),
        a.mtime(),
        a.mtime_nsec(),
        a.ctime(),
        a.ctime_nsec(),
    ) != (
        b.len(),
        b.mtime(),
        b.mtime_nsec(),
        b.ctime(),
        b.ctime_nsec(),
    )
}
