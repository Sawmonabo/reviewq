use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

use reviewq_core::launch::{LaunchAsk, LaunchCheck, LaunchLocator, LaunchRead};
use reviewq_core::providers::agents::provider::AgentLauncher;
use reviewq_utils::fs::AbsolutePath;
use serde_json::json;

use super::{Cli, SavedLocator};

/// A session's registration hands over every launch in its checkout that has no session yet,
/// and all of them are matched against one read of Claude Code's job list, however many there
/// are: 30 launches cost one run of the list program, and each finds its own job. The list
/// program is a script in a private folder that counts its runs; no Claude Code runs.
#[tokio::test]
async fn the_launches_a_registration_hands_over_share_one_read_of_the_job_list() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let (home, checkout) = (root.join("home"), root.join("work"));
    fs::create_dir(&home).unwrap();
    fs::create_dir(&checkout).unwrap();
    let (runs, list) = (root.join("runs"), root.join("list.json"));
    let session = |index: usize| format!("00000000-0000-4000-8000-{index:012}");
    let jobs: Vec<_> = (0..30)
        .map(|index| {
            json!({"sessionId":session(index),"cwd":checkout,"kind":"background",
                "id":format!("job{index}"),"pid":1000 + index,"name":format!("review {index}"),
                "startedAt":1})
        })
        .collect();
    fs::write(&list, serde_json::to_vec(&jobs).unwrap()).unwrap();
    let executable = root.join("claude");
    fs::write(
        &executable,
        format!(
            "#!/bin/sh\nprintf x >> '{}'\ncat '{}'\n",
            runs.display(),
            list.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

    let cli = Cli::new(executable, home.clone(), true).unwrap();
    let (home, checkout) = (
        AbsolutePath::from_canonical(home).unwrap(),
        AbsolutePath::from_canonical(checkout).unwrap(),
    );
    let checks = (0..30)
        .map(|index| LaunchCheck {
            delivery: format!("00000000-0000-4000-9000-{index:012}")
                .parse()
                .unwrap(),
            created_at_ms: 0,
            target: None,
            locator: Some(LaunchLocator(
                serde_json::to_string(&SavedLocator {
                    agent_home: home.as_path().as_os_str().as_bytes().to_vec(),
                    name: format!("review {index}"),
                    job: None,
                })
                .unwrap(),
            )),
            checkout: Some(checkout.clone()),
            agent_id: None,
            agent_job_id: Some(format!("job{index}")),
            agent_home: Some(home.clone()),
            ask: LaunchAsk::Listed,
        })
        .collect();
    let reads = cli.settle_listed(checks).await;

    assert_eq!(
        fs::read(&runs).unwrap().len(),
        1,
        "the job list was read more than once"
    );
    assert_eq!(reads.len(), 30);
    for (index, read) in reads.into_iter().enumerate() {
        let LaunchRead::Listed { proof, job } = read else {
            panic!("launch {index} did not find its job in the shared read");
        };
        assert_eq!(job, format!("job{index}"));
        assert_eq!(
            proof.binding.identity().agent_session_id().as_str(),
            session(index)
        );
    }
}
