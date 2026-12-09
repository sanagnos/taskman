//! A token variable that isn't set, as a command run in a session of the background service sees
//! it: the advice is the service's (its login file, quit and attach), not a new terminal's.

mod common;

use std::path::Path;
use std::process::Output;

/// A project whose Jira account reads its token from a variable nobody sets.
fn project_with_unset_token(dir: &Path) {
    let repo = common::project(dir, &[]);
    let site = "https://example.atlassian.net";
    let saved = serde_json::json!({
        "projects": [{
            "name": "acme",
            "repo": repo,
            "tracker": {"provider": "jira", "site": site, "key": "ENG", "account": "jira-1"},
        }],
        "tickets": [],
    });
    std::fs::write(dir.join("state/taskman/tickets.json"), saved.to_string()).unwrap();
    let config = serde_json::json!({ "accounts": [
        {
            "id": "jira-1",
            "provider": "jira",
            "site": site,
            "email": "ana@example.com",
            "token": "env:TASKMAN_TEST_NOT_SET",
        },
    ]});
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
}

/// `taskman status` in `dir`, in the cgroup `cgroup` names (`/dev/null`: none).
fn status(dir: &Path, cgroup: &Path) -> String {
    let out: Output = common::taskman(dir)
        .args(["status", "ENG-52", "--project", "acme"])
        // systemd's way of telling, also on macOS, where it isn't the manager.
        .env("TASKMAN_TEST_MANAGER", "systemd")
        .env("TASKMAN_TEST_CGROUP", cgroup)
        .env_remove("TASKMAN_TEST_NOT_SET")
        .output()
        .unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn a_command_in_the_service_is_told_where_the_service_reads_its_variables() {
    let dir = common::scratch_dir("service-tokens");
    project_with_unset_token(&dir);
    let cgroup = dir.join("cgroup");
    std::fs::write(&cgroup, "0::/user.slice/user@1.service/app.slice/taskman.service\n").unwrap();
    let said = status(&dir, &cgroup);
    assert!(
        said.contains("TASKMAN_TEST_NOT_SET isn't set in taskman's background service"),
        "{said}"
    );
    assert!(said.contains("then quit taskman"), "{said}");
    assert!(said.contains("and run taskman attach"), "{said}");

    let said = status(&dir, Path::new("/dev/null"));
    assert!(
        said.contains("TASKMAN_TEST_NOT_SET isn't set in the shell taskman started from"),
        "{said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
