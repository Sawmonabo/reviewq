//! Optional Codex hooks installed alongside the stable user launcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reviewq_core::providers::agents::installer::files::{conflict, read_json, sync, write_json};
use reviewq_core::providers::agents::installer::{InstallContext, InstallFailure};
use serde::{Deserialize, Serialize};

use super::config_file::{self, Existing, Replacement, read};

mod json;

const TIMEOUT_SECONDS: u32 = 5;
pub(super) const OWNERSHIP: &str = "codex-hooks.json";
/// The service's own record of when it last wrote Codex's trust in ReviewQ's hooks.
pub(super) const SERVICE_NOTE: &str = "codex-trust-note.json";
const MIXED: &str = "A hook group there runs ReviewQ's command beside other hooks.";

/// A Codex hook event ReviewQ answers.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Event {
    /// The turn is about to end: ReviewQ's gate may keep it open.
    Stop,
    /// Codex compacted the conversation: ReviewQ adds the rule and the draft's short list back.
    SessionStart,
}

impl Event {
    /// Every event, in install order. Entries are removed in the reverse order.
    const ALL: [Self; 2] = [Self::Stop, Self::SessionStart];

    /// The event's key in the hooks object.
    const fn name(self) -> &'static str {
        match self {
            Self::Stop => "Stop",
            Self::SessionStart => "SessionStart",
        }
    }

    /// The path from the document to the event's array.
    const fn path(self) -> &'static [&'static str] {
        match self {
            Self::Stop => &["hooks", "Stop"],
            Self::SessionStart => &["hooks", "SessionStart"],
        }
    }

    /// The matcher of ReviewQ's entry: `SessionStart` runs only for the `compact` source.
    const fn matcher(self) -> Option<&'static str> {
        match self {
            Self::Stop => None,
            Self::SessionStart => Some("^compact$"),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    path: PathBuf,
    event: Event,
    command: String,
    added: json::Added,
    applied: bool,
    /// When ReviewQ last wrote Codex's trust in its hooks, in milliseconds since the Unix
    /// epoch, at or before the write. Only a real approval writes it; a record without it,
    /// as an earlier build wrote, leaves that time unknown until the next one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trusted_at: Option<u64>,
}

impl Registration {
    fn plan(path: &Path, event: Event, command: &str) -> Result<Option<Self>, InstallFailure> {
        let file = read(path)?;
        let bytes = file.as_ref().map(|file| file.bytes.as_slice());
        let plan = json::plan(bytes, event, command)?;
        Ok(plan.map(|added| Self {
            path: path.to_owned(),
            event,
            command: command.to_owned(),
            added,
            applied: false,
            trusted_at: None,
        }))
    }

    fn install(&self) -> Result<(), InstallFailure> {
        self.edit(true)
    }

    fn remove(&self) -> Result<(), InstallFailure> {
        self.edit(false)
    }

    fn edit(&self, installing: bool) -> Result<(), InstallFailure> {
        let present = rewrite(&self.path, |bytes| {
            if installing {
                json::install(bytes, self.event, &self.command, self.added, self.applied)
            } else {
                json::remove(bytes, self.event, &self.command, self.added)
            }
        })?;
        if installing && !present {
            return Err(conflict(&self.path));
        }
        Ok(())
    }
}

/// What `reconcile` did with the Codex hooks.
pub(super) enum Reconciled {
    /// ReviewQ owns exactly the entries it wants.
    Done,
    /// Entries ReviewQ no longer wants are still in these `hooks.json` files, usually because
    /// the user changed them or put ReviewQ's command beside other hooks; `reason` is the last
    /// refusal, and every other entry was reconciled.
    Kept {
        files: Vec<PathBuf>,
        reason: InstallFailure,
    },
}

/// Makes ReviewQ own exactly its `Stop` and `SessionStart` entries in
/// `$CODEX_HOME/hooks.json` when `has_codex`, and none otherwise. An owned entry with another
/// file or command is removed first, so an upgrade replaces ReviewQ's entries; a user's other
/// hooks and Codex's trust state are never touched. The release journal is read by older
/// binaries during rollback, so ownership lives in its own file under the same installation
/// lock.
///
/// The record repairs itself from `hooks.json`. When it is missing or cannot be read, as
/// after a release that wrote another shape, ReviewQ's entries are the ones that run its
/// launcher for this data directory: all but the wanted ones are removed by that, under whichever
/// event, and the record starts over. A wanted entry that is recorded but gone is added
/// again, and one that is there but not recorded is taken as ReviewQ's own.
///
/// An entry that cannot be removed, usually because the user changed it, is kept and
/// reported as `Kept` after every other entry was tried; so is a `hooks.json` that cannot be
/// cleared without a record, which leaves the record for the next run. Fails when the
/// ownership file cannot be written or a wanted entry cannot be installed; installation stops
/// at the first entry it cannot write.
pub(super) fn reconcile(
    cx: &InstallContext,
    has_codex: bool,
) -> Result<Reconciled, InstallFailure> {
    let sidecar = cx.state.join(OWNERSHIP);
    let hooks = cx.agent_home.join("hooks.json");
    let wanted = if has_codex {
        Some((hooks.clone(), command(cx)?))
    } else {
        None
    };
    let mut kept = Vec::new();
    let mut retire_error = None;
    let record = read_json::<Vec<Registration>>(&sidecar);
    let mut owned = if let Ok(Some(owned)) = record {
        owned
    } else {
        let keep = wanted.as_ref().map(|(_, command)| command.as_str());
        match own_prefix(cx).and_then(|prefix| sweep(&hooks, &prefix, keep)) {
            Ok(false) => {}
            Ok(true) => {
                kept.push(hooks.clone());
                retire_error = Some(MIXED.into());
            }
            Err(reason) => {
                return Ok(Reconciled::Kept {
                    files: vec![hooks],
                    reason,
                });
            }
        }
        if record.is_err() {
            fs::remove_file(&sidecar)?;
            sync(&cx.state)?;
        }
        Vec::new()
    };
    let is_wanted = |hook: &Registration| {
        wanted
            .as_ref()
            .is_some_and(|(path, command)| hook.path == *path && hook.command == *command)
    };
    let original_count = owned.len();
    // Newest first, so the entry that created the document removes it last.
    for index in (0..owned.len()).rev() {
        if is_wanted(&owned[index]) {
            continue;
        }
        match owned[index].remove() {
            Ok(()) => {
                owned.remove(index);
            }
            Err(error) => {
                if !kept.contains(&owned[index].path) {
                    kept.push(owned[index].path.clone());
                }
                retire_error = Some(error);
            }
        }
    }
    if owned.len() != original_count {
        if owned.is_empty() {
            fs::remove_file(&sidecar)?;
            remove_service_note(&cx.state)?;
            sync(&cx.state)?;
        } else {
            write_json(&sidecar, &owned)?;
        }
    }
    if let Some((path, command)) = &wanted {
        for event in Event::ALL {
            let location = owned
                .iter()
                .position(|hook| is_wanted(hook) && hook.event == event);
            // What the file lacks now decides what to add, whatever was recorded.
            let missing = Registration::plan(path, event, command)?;
            let index = match (location, missing) {
                (Some(index), None) => index,
                (Some(index), Some(hook)) => {
                    owned[index] = hook;
                    write_json(&sidecar, &owned)?;
                    index
                }
                (None, missing) => {
                    owned.push(missing.unwrap_or_else(|| Registration {
                        path: path.clone(),
                        event,
                        command: command.clone(),
                        added: json::Added::Matcher,
                        applied: true,
                        trusted_at: None,
                    }));
                    write_json(&sidecar, &owned)?;
                    owned.len() - 1
                }
            };
            let hook = &mut owned[index];
            hook.install()?;
            if !hook.applied {
                hook.applied = true;
                write_json(&sidecar, &owned)?;
            }
        }
    }
    Ok(match retire_error {
        Some(reason) => Reconciled::Kept {
            files: kept,
            reason,
        },
        None => Reconciled::Done,
    })
}

/// Records that ReviewQ wrote Codex's trust in its hooks no earlier than `at`, for every
/// entry it owns. An entry keeps a later time it already holds, so a note that arrives late
/// never moves the time back, unless that time is later than now. The caller holds the
/// installation lock.
pub(super) fn note_trusted(state: &Path, at: SystemTime) -> Result<(), InstallFailure> {
    let sidecar = state.join(OWNERSHIP);
    let Some(mut owned) = read_json::<Vec<Registration>>(&sidecar)? else {
        return Ok(());
    };
    let millis = u64::try_from(at.duration_since(UNIX_EPOCH)?.as_millis())?;
    for hook in &mut owned {
        if replaces(hook.trusted_at, millis) {
            hook.trusted_at = Some(millis);
        }
    }
    write_json(&sidecar, &owned)
}

/// The service's reader and writer of the trust time. The service writes its note to a file of
/// its own, which nothing else writes, so it needs no installation lock and records at once,
/// even while an install holds that lock and is about to stop the service; that install may
/// find the hooks already trusted by the service and record nothing. The note counts only
/// while ReviewQ owns hooks: removing the last of them removes it too. Called on the
/// service's async threads, the writer hands the file's write and sync to a blocking thread,
/// and the reader counts the latest time noted at once, before that write lands.
pub(crate) fn trust_record(
    cx: &InstallContext,
) -> (
    impl Fn() -> Option<SystemTime> + Send + Sync + 'static,
    impl Fn(SystemTime) + Send + Sync + 'static,
) {
    let state = cx.state.clone();
    let latest = Arc::new(AtomicU64::new(0));
    let (reader, noted) = (state.clone(), latest.clone());
    let read = move || {
        let noted = noted.load(Ordering::Acquire);
        trusted_at(&reader, (noted != 0).then_some(noted))
    };
    // One write at a time, so a slower write of an earlier time never lands last.
    let writing = Arc::new(Mutex::new(()));
    // A time that could not be written stays as it was, which can only keep a notice away.
    let note = move |at: SystemTime| {
        let Some(millis) = at
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_millis()).ok())
        else {
            return;
        };
        let _ = latest.try_update(Ordering::AcqRel, Ordering::Acquire, |noted| {
            replaces((noted != 0).then_some(noted), millis).then_some(millis)
        });
        let (state, writing) = (state.clone(), writing.clone());
        let write = move || {
            let Ok(_writing) = writing.lock() else { return };
            if !replaces(service_note(&state), millis) {
                return;
            }
            let _ = write_json(&state.join(SERVICE_NOTE), &millis);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(write)),
            Err(_) => write(),
        }
    };
    (read, note)
}

/// The installed launcher running `internal codex-hook` for the installed data directory. `|| :`
/// keeps a missing or older launcher from exiting 2, which Codex reads as a block; stdout
/// stays the hook's answer.
pub(super) fn command(cx: &InstallContext) -> Result<String, InstallFailure> {
    Ok(format!("{}codex-hook || :", own_prefix(cx)?))
}

/// How every hook command of this installation starts, in any release: the installed
/// launcher running an internal command for the installed data directory. The Codex plugin's header
/// helper starts the same way.
pub(super) fn own_prefix(cx: &InstallContext) -> Result<String, InstallFailure> {
    Ok(format!(
        "{} --data-dir {} internal ",
        shell_path(&cx.launcher)?,
        shell_path(&cx.data_dir)?,
    ))
}

/// When ReviewQ last wrote Codex's trust in its hooks: the latest time the record, the
/// service's note or `noted`, the note this service is still writing, holds. `None` when none
/// holds one or the record cannot be read. A time later than now was taken while the clock ran
/// ahead and is left out, so it never stands for every later write.
fn trusted_at(state: &Path, noted: Option<u64>) -> Option<SystemTime> {
    let owned = read_json::<Vec<Registration>>(&state.join(OWNERSHIP)).ok()??;
    let now = now_millis()?;
    let millis = owned
        .iter()
        .filter_map(|hook| hook.trusted_at)
        .chain(service_note(state))
        .chain(noted)
        .filter(|&millis| millis <= now)
        .max()?;
    UNIX_EPOCH.checked_add(Duration::from_millis(millis))
}

/// Now, in milliseconds since the Unix epoch.
fn now_millis() -> Option<u64> {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since.as_millis()).ok()
}

/// Whether the trust time `millis` takes the place of `stored`: one it holds that is earlier,
/// or later than now, as a time taken while the clock ran ahead is. Kept, such a time would
/// stand for every later write until the clock caught up.
fn replaces(stored: Option<u64>, millis: u64) -> bool {
    stored.is_none_or(|stored| stored < millis || now_millis().is_none_or(|now| stored > now))
}

/// The latest trust time the service noted, in milliseconds since the Unix epoch.
fn service_note(state: &Path) -> Option<u64> {
    read_json::<u64>(&state.join(SERVICE_NOTE)).ok()?
}

/// Removes the service's note with the last hook ReviewQ owned.
fn remove_service_note(state: &Path) -> Result<(), InstallFailure> {
    match fs::remove_file(state.join(SERVICE_NOTE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        removed => Ok(removed?),
    }
}

/// Removes the groups of `hooks` that run only commands starting with `prefix`, except one
/// that runs `keep`. Returns whether a group that runs one beside other hooks was left.
fn sweep(hooks: &Path, prefix: &str, keep: Option<&str>) -> Result<bool, InstallFailure> {
    let mut mixed = false;
    rewrite(hooks, |bytes| {
        let (change, left) = json::sweep(bytes, prefix, keep)?;
        mixed = left;
        Ok(change)
    })?;
    Ok(mixed)
}

/// Replaces `hooks` with what `change` makes of its bytes, keeping its mode. Returns whether
/// the Codex home it belongs in is there.
fn rewrite(
    hooks: &Path,
    mut change: impl FnMut(Option<&[u8]>) -> Result<json::Change, InstallFailure>,
) -> Result<bool, InstallFailure> {
    let replaced = config_file::replace(hooks, |before| {
        let change = change(before.map(|file| file.bytes.as_slice()))?;
        Ok(change.map(|change| {
            change.map(|bytes| Existing {
                bytes,
                mode: before.map_or(0o600, |file| file.mode),
            })
        }))
    })?;
    match replaced {
        Replacement::Unchanged => Ok(true),
        Replacement::Missing => Ok(false),
        Replacement::Replaced { verified } => {
            verified?;
            config_file::sync_parent(hooks)?;
            Ok(true)
        }
    }
}

fn shell_path(path: &Path) -> Result<String, InstallFailure> {
    let path = path
        .to_str()
        .filter(|value| !value.chars().any(char::is_control))
        .ok_or("Expected a UTF-8 path without control characters for the Codex hook.")?;
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn hook_lifecycle_keeps_other_entries_modes_and_trust_slots() -> Result<(), InstallFailure> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().canonicalize()?;
        let codex_home = home.join("codex home's");
        fs::create_dir(&codex_home)?;
        let paths = InstallContext {
            data_dir: home.join("data"),
            launcher: home.join("reviewq dir's/reviewq"),
            state: home.join("state"),
            config: home.join("config"),
            user_home: home.clone(),
            agent_home: codex_home.clone(),
            agent_home_is_explicit: true,
            agent_command: None,
            bundle_root: None,
            mcp_url: None,
            daemon: None,
        };
        let file = codex_home.join("hooks.json");
        let config = codex_home.join("config.toml");
        let trust = b"[hooks.state.example]\nenabled = false\n";
        fs::write(&config, trust)?;
        fs::create_dir(&paths.state)?;
        let release_journal = paths.state.join("install.json");
        let release_bytes = b"{\"active\":null,\"store_id\":null,\"pending\":null,\"known\":[],\"removing\":false}\n";
        fs::write(&release_journal, release_bytes)?;
        let sidecar = paths.state.join(OWNERSHIP);
        let command = command(&paths)?;

        // A fresh Codex home gets exactly the two entries, and removing them removes the file.
        reconcile(&paths, true)?;
        let created = fs::read(&file)?;
        let doc: serde_json::Value = serde_json::from_slice(&created)?;
        let entry = |matcher: Option<&str>| {
            let mut group = serde_json::json!({
                "hooks": [{"type": "command", "command": command, "timeout": TIMEOUT_SECONDS}],
            });
            if let Some(matcher) = matcher {
                group["matcher"] = matcher.into();
            }
            group
        };
        assert_eq!(
            doc,
            serde_json::json!({"hooks": {
                "Stop": [entry(None)],
                "SessionStart": [entry(Some("^compact$"))],
            }})
        );
        assert!(!command.contains('>') && command.ends_with(" internal codex-hook || :"));
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&sidecar)?.permissions().mode() & 0o777, 0o600);
        let owned = read_json::<Vec<Registration>>(&sidecar)?.expect("hook ownership");
        assert_eq!(
            owned
                .iter()
                .map(|hook| (hook.event, hook.applied))
                .collect::<Vec<_>>(),
            [(Event::Stop, true), (Event::SessionStart, true)]
        );
        // The trust time an approval records survives a reconcile that changes nothing.
        assert_eq!(trusted_at(&paths.state, None), None);
        let approved = UNIX_EPOCH + Duration::from_millis(1_795_852_133_147);
        note_trusted(&paths.state, approved)?;
        reconcile(&paths, true)?;
        assert_eq!(fs::read(&file)?, created);
        assert_eq!(trusted_at(&paths.state, None), Some(approved));
        // A late note of an earlier write never moves the time back. The service's note while
        // an install holds the lock, about to stop that service, counts at once, and goes
        // with the last hook.
        note_trusted(&paths.state, approved - Duration::from_secs(60))?;
        assert_eq!(trusted_at(&paths.state, None), Some(approved));
        fs::set_permissions(&paths.state, fs::Permissions::from_mode(0o700))?;
        let later = approved + Duration::from_secs(60);
        let (_, note) = trust_record(&paths);
        // The installation lock, as an install holds it.
        let held = fs::File::create(paths.state.join("install.lock"))?;
        held.lock()?;
        note(later);
        note(approved);
        assert_eq!(trusted_at(&paths.state, None), Some(later));
        drop(held);
        reconcile(&paths, false)?;
        assert!(!file.try_exists()? && !sidecar.try_exists()?);
        assert!(!paths.state.join(SERVICE_NOTE).try_exists()?);

        // A user's hooks, number literals and file mode survive install, upgrade and removal.
        let user_stop = r#"{"hooks":[{"type":"command","command":"/bin/false"}]}"#;
        let later = r#"{"matcher":"^Edit$","hooks":[{"type":"command","command":"/bin/true"}]}"#;
        let original = format!(
            "{{ \"metadata\": 0.123456789012345678901, \"hooks\" : {{ \"PreToolUse\" : [ {later} ], \"Stop\" : [ {user_stop} ] }} }}\n"
        );
        fs::write(&file, &original)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640))?;
        reconcile(&paths, true)?;
        let upgraded = InstallContext {
            launcher: home.join("other/reviewq"),
            ..paths.clone()
        };
        reconcile(&upgraded, true)?;
        let with_hooks = fs::read_to_string(&file)?;
        let doc: serde_json::Value = serde_json::from_str(&with_hooks)?;
        let upgraded_command = super::command(&upgraded)?;
        assert_eq!(
            doc["hooks"]["Stop"][1]["hooks"][0]["command"],
            upgraded_command
        );
        assert_eq!(
            doc["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            upgraded_command
        );
        assert!(!with_hooks.contains(&command) && with_hooks.contains("0.123456789012345678901"));
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o640);

        // An entry the user edited is preserved and reported with its file.
        let edited = with_hooks.replace("\"timeout\":5", "\"timeout\":7");
        fs::write(&file, &edited)?;
        assert!(matches!(
            reconcile(&upgraded, false)?,
            Reconciled::Kept { files, .. } if files == [file.clone()]
        ));
        assert_eq!(fs::read_to_string(&file)?, edited);

        // A later user entry keeps its slot, which Codex's trust keys name.
        let owned_stop = serde_json::to_string(&doc["hooks"]["Stop"][1])?;
        fs::write(
            &file,
            with_hooks.replace(&owned_stop, &format!("{owned_stop},{later}")),
        )?;
        reconcile(&upgraded, false)?;
        assert_eq!(
            fs::read_to_string(&file)?,
            original.replace(user_stop, &format!(r#"{user_stop},{{"hooks":[]}},{later}"#)),
        );
        assert!(!sidecar.try_exists()?);
        assert_eq!(fs::read(&release_journal)?, release_bytes);
        assert_eq!(fs::read(&config)?, trust);
        assert!(!file.with_extension("json.lock").try_exists()?);

        // A record this build cannot read: ReviewQ's entries go by the command they run,
        // under whichever event an earlier release used, and the record starts over.
        let stale = serde_json::json!({"matcher": "^old$", "hooks": [{"type": "command",
            "command": format!("{}old-witness || :", own_prefix(&upgraded)?), "timeout": 5}]});
        let slots = format!(r#""Stop":[{user_stop},{owned_stop},{later}]"#);
        fs::write(
            &file,
            format!(r#"{{"hooks":{{"PreToolUse":[{stale},{later},{stale}],{slots}}}}}"#),
        )?;
        fs::write(&sidecar, br#"[{"path":"hooks.json"}]"#)?;
        fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600))?;
        assert!(matches!(reconcile(&upgraded, true)?, Reconciled::Done));
        let healed = fs::read_to_string(&file)?;
        assert!(healed.contains(&format!(r#""PreToolUse":[{{"hooks":[]}},{later}]"#)));
        assert!(healed.contains(&slots));
        let installed = |text: &str| -> Result<bool, InstallFailure> {
            let doc: serde_json::Value = serde_json::from_str(text)?;
            Ok(
                doc["hooks"]["Stop"][1]["hooks"][0]["command"] == upgraded_command
                    && doc["hooks"]["SessionStart"][0]["hooks"][0]["command"] == upgraded_command,
            )
        };
        assert!(installed(&healed)?);
        let recorded = || read_json::<Vec<Registration>>(&sidecar);
        assert_eq!(recorded()?.map(|owned| owned.len()), Some(2));

        // An entry removed behind ReviewQ's back comes back. Without a record, an entry that
        // is there is taken as ReviewQ's own and an earlier release's goes.
        fs::write(&file, format!(r#"{{"hooks":{{"Stop":[{user_stop}]}}}}"#))?;
        reconcile(&upgraded, true)?;
        let current = fs::read_to_string(&file)?;
        assert!(installed(&current)?);
        fs::remove_file(&sidecar)?;
        let earlier = format!(r#"{{"hooks":{{"PreToolUse":[{stale}],"#);
        fs::write(&file, current.replacen(r#"{"hooks":{"#, &earlier, 1))?;
        reconcile(&upgraded, true)?;
        assert_eq!(recorded()?.map(|owned| owned.len()), Some(2));
        let adopted = fs::read_to_string(&file)?;
        assert!(installed(&adopted)? && !adopted.contains("old-witness"));
        reconcile(&upgraded, false)?;
        assert!(!fs::read_to_string(&file)?.contains(&upgraded_command));

        // Hooks that cannot be cleared without a record are reported, and the record stays
        // for the next run.
        fs::write(&file, "not JSON")?;
        fs::write(&sidecar, br#"[{"path":"hooks.json"}]"#)?;
        fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600))?;
        assert!(matches!(
            reconcile(&upgraded, false)?,
            Reconciled::Kept { files, .. } if files == [file.clone()]
        ));
        assert!(sidecar.try_exists()?);
        Ok(())
    }
}
