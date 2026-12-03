//! The installation's one agent key: the bearer an agent host's MCP client presents to `/mcp`.
//! The service is its only writer; a host reads it through `reviewq internal mcp-headers` for
//! each connection, so the key never sits in a host's own files.

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reviewq_utils::fs::write_atomic;
use reviewq_utils::text::with_full_stop;
use sha2::{Digest, Sha256};

use crate::Error;
use crate::endpoint::private_file;

/// The key's file in the data directory.
pub const FILE: &str = "agent-key";
/// The key's length as text: 32 random bytes in unpadded base64url.
const ENCODED_LEN: usize = 43;

/// What the key's path holds.
enum Held {
    Key([u8; 32]),
    Missing,
    /// Anything else, with the reason, which names the path.
    Unsound(String),
}

/// The SHA-256 verifier of the agent key in `data_dir`, which the service keeps in place of the
/// key. It creates the key when there is none, with an exclusive create. Since a host reads
/// the file again for each connection, an entry that is not a sound key is replaced the same
/// way, with no step for the user: the entry itself goes, never a symlink's target. Only an
/// entry that cannot be removed, such as a folder that holds files, fails, naming the path.
pub fn verifier(data_dir: &Path) -> Result<[u8; 32], Error> {
    let path = data_dir.join(FILE);
    match read(&path) {
        Held::Key(key) => return Ok(Sha256::digest(key).into()),
        Held::Missing => {}
        Held::Unsound(reason) => {
            eprintln!("ReviewQ is replacing its agent key: {reason}.");
            remove(&path).map_err(|error| {
                format!(
                    "ReviewQ cannot replace its agent key at {}. {}",
                    path.display(),
                    with_full_stop(&error.to_string())
                )
            })?;
        }
    }
    let mut key = [0; 32];
    let created = getrandom::fill(&mut key)
        .map_err(|error| Error::from(error.to_string()))
        .and_then(|()| {
            Ok(write_atomic(
                &path,
                URL_SAFE_NO_PAD.encode(key).as_bytes(),
                false,
            )?)
        });
    created.map_err(|error| {
        format!(
            "ReviewQ could not create its agent key at {}. {}",
            path.display(),
            with_full_stop(&error.to_string())
        )
    })?;
    Ok(Sha256::digest(key).into())
}

/// The headers an MCP client sends to `/mcp`, as `reviewq internal mcp-headers` prints them: a
/// JSON object with the agent key as its bearer. It only reads the key: the service replaces
/// one that is not sound when it starts.
pub fn headers(data_dir: &Path) -> Result<String, Error> {
    let path = data_dir.join(FILE);
    let key = match read(&path) {
        Held::Key(key) => key,
        Held::Missing => {
            return Err(format!(
                "ReviewQ has no agent key at {} yet; restart ReviewQ to create it: run `reviewq stop`, then `reviewq start`.",
                path.display()
            )
            .into());
        }
        Held::Unsound(reason) => {
            return Err(format!(
                "ReviewQ's agent key is unusable: {reason}; restart ReviewQ to replace it: run `reviewq stop`, then `reviewq start`."
            )
            .into());
        }
    };
    let bearer = format!("Bearer {}", URL_SAFE_NO_PAD.encode(key));
    Ok(serde_json::json!({ "Authorization": bearer }).to_string())
}

/// Removes the entry at `path` itself: an empty folder, or anything else that is not a folder,
/// a symlink included, and returns whether there was one. A folder that holds files stays, and
/// fails.
pub fn remove(path: &Path) -> std::io::Result<bool> {
    match path.symlink_metadata() {
        Ok(entry) if entry.is_dir() => fs::remove_dir(path).map(|()| true),
        Ok(_) => fs::remove_file(path).map(|()| true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// What the owner-only file at `path` holds.
fn read(path: &Path) -> Held {
    let file = match private_file(path) {
        Ok(file) => file,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == ErrorKind::NotFound) =>
        {
            return Held::Missing;
        }
        // The reason sits mid-sentence, so its own full stop is dropped.
        Err(error) => return Held::Unsound(error.to_string().trim_end_matches('.').to_owned()),
    };
    let mut text = Vec::new();
    if let Err(error) = file.take(ENCODED_LEN as u64 + 1).read_to_end(&mut text) {
        return Held::Unsound(format!("{}: {error}", path.display()));
    }
    let mut key = [0; 32];
    match URL_SAFE_NO_PAD.decode_slice(&text, &mut key) {
        Ok(32) if text.len() == ENCODED_LEN => Held::Key(key),
        _ => Held::Unsound(format!("{} does not hold a key", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::{FILE, headers, verifier};
    use crate::Error;

    /// Every entry at the key's path that is not a sound key is replaced at start, and none is
    /// followed or repaired by the header helper; a folder that holds files is the one failure.
    #[test]
    fn the_service_replaces_any_unsound_key_entry() -> Result<(), Error> {
        let root = tempfile::tempdir()?;
        let data_dir = root.path().join("data");
        let path = data_dir.join(FILE);
        let outside = root.path().join("outside");
        let sound = |data_dir: &std::path::Path| -> Result<(), Error> {
            let entry = std::fs::symlink_metadata(data_dir.join(FILE))?;
            assert!(entry.is_file() && entry.permissions().mode() & 0o777 == 0o600);
            Ok(())
        };
        let plants: [(&str, &dyn Fn() -> std::io::Result<()>); 5] = [
            ("wrong mode", &|| {
                std::fs::write(&path, "A".repeat(43))?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            }),
            ("second link", &|| {
                std::fs::write(&path, "A".repeat(43))?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
                std::fs::hard_link(&path, root.path().join("link"))
            }),
            ("symlink", &|| {
                std::fs::write(&outside, "keep")?;
                symlink(&outside, &path)
            }),
            ("not a key", &|| std::fs::write(&path, "not a key")),
            ("empty folder", &|| std::fs::create_dir(&path)),
        ];
        for (plant, create) in plants {
            std::fs::create_dir_all(&data_dir)?;
            create()?;
            let refused = headers(&data_dir).expect_err(plant).to_string();
            assert!(
                refused.contains(&path.display().to_string()),
                "{plant}: {refused}"
            );
            verifier(&data_dir)?;
            sound(&data_dir)?;
            assert!(headers(&data_dir).is_ok(), "{plant}");
            std::fs::remove_dir_all(&data_dir)?;
            let _ = std::fs::remove_file(root.path().join("link"));
        }
        assert_eq!(std::fs::read_to_string(&outside)?, "keep");

        std::fs::create_dir_all(path.join("held"))?;
        let refused = verifier(&data_dir)
            .expect_err("a folder with files")
            .to_string();
        assert!(refused.contains(&path.display().to_string()), "{refused}");
        Ok(())
    }
}
