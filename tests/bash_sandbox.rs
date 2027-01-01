#![cfg(target_os = "linux")]

use std::process::Command;

fn run_sandboxed(workspace: &std::path::Path, command: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_claux"))
        .arg("__sandbox-exec")
        .arg("--workspace")
        .arg(workspace)
        .arg("--command")
        .arg(command)
        .output()
        .expect("sandbox helper should start")
}

fn run_sandboxed_with_env(
    workspace: &std::path::Path,
    command: &str,
    env: &[(&str, &str)],
) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_claux"));
    child
        .arg("__sandbox-exec")
        .arg("--workspace")
        .arg(workspace)
        .arg("--command")
        .arg(command);
    for (name, value) in env {
        child.env(name, value);
    }
    child.output().expect("sandbox helper should start")
}

#[test]
fn landlock_probe_verifies_real_enforcement() {
    let output = Command::new(env!("CARGO_BIN_EXE_claux"))
        .arg("__sandbox-probe")
        .output()
        .expect("sandbox probe should start");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn workspace_write_allows_writes_inside_the_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("inside.txt");
    let output = run_sandboxed(
        workspace.path(),
        &format!("printf allowed > '{}'", target.display()),
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(target).unwrap(), "allowed");
}

#[test]
fn workspace_write_denies_writes_outside_the_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let target = outside.path().join("outside.txt");
    let output = run_sandboxed(
        workspace.path(),
        &format!("printf denied > '{}'", target.display()),
    );

    assert!(!output.status.success());
    assert!(!target.exists());
}

#[test]
fn workspace_write_denies_truncating_an_existing_outside_file() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let target = outside.path().join("outside.txt");
    std::fs::write(&target, "preserved").unwrap();
    let output = run_sandboxed(
        workspace.path(),
        &format!("printf denied > '{}'", target.display()),
    );

    assert!(!output.status.success());
    assert_eq!(std::fs::read_to_string(target).unwrap(), "preserved");
}

#[test]
fn workspace_write_keeps_the_filesystem_readable() {
    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let source = parent.path().join("outside.txt");
    std::fs::write(&source, "readable").unwrap();
    let output = run_sandboxed(&workspace, &format!("cat '{}'", source.display()));

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "readable");
}

#[test]
fn workspace_write_restrictions_are_inherited_by_child_processes() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let target = outside.path().join("child-outside.txt");
    let output = run_sandboxed(
        workspace.path(),
        &format!("sh -c \"printf denied > '{}'\"", target.display()),
    );

    assert!(!output.status.success());
    assert!(!target.exists());
}

#[test]
fn workspace_write_children_do_not_inherit_credentials_or_socket_handles() {
    let workspace = tempfile::tempdir().unwrap();
    let output = run_sandboxed_with_env(
        workspace.path(),
        "printf '%s|%s|%s|%s' \"${CLAUX_TEST_API_KEY-unset}\" \"${OPENAI_API_KEY-unset}\" \"${SSH_AUTH_SOCK-unset}\" \"$CLAUX_TEST_NORMAL\"",
        &[
            ("CLAUX_TEST_API_KEY", "secret"),
            ("OPENAI_API_KEY", "secret"),
            ("SSH_AUTH_SOCK", "/tmp/agent.sock"),
            ("CLAUX_TEST_NORMAL", "retained"),
        ],
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "unset|unset|unset|"
    );
}

#[cfg(unix)]
#[test]
fn workspace_write_denies_symlink_escapes() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    symlink(outside.path(), workspace.path().join("escape")).unwrap();
    let target = outside.path().join("symlink-outside.txt");
    let output = run_sandboxed(
        workspace.path(),
        &format!(
            "printf denied > '{}'",
            workspace
                .path()
                .join("escape/symlink-outside.txt")
                .display()
        ),
    );

    assert!(!output.status.success());
    assert!(!target.exists());
}

#[test]
fn workspace_write_allows_system_temporary_files() {
    let workspace = tempfile::tempdir().unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let target = temporary.path().join("tool-output.txt");
    let output = run_sandboxed(
        workspace.path(),
        &format!("printf temporary > '{}'", target.display()),
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(target).unwrap(), "temporary");
}

#[test]
fn workspace_write_allows_linked_worktree_git_metadata() {
    let parent = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let common = parent.path().join("repository/.git");
    let git_dir = common.join("worktrees/workspace");
    let workspace = parent.path().join("workspace");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join(".git"),
        "gitdir: ../repository/.git/worktrees/workspace\n",
    )
    .unwrap();
    std::fs::write(
        git_dir.join("gitdir"),
        format!("{}\n", workspace.join(".git").display()),
    )
    .unwrap();
    std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
    let target = common.join("sandbox-test.lock");
    let output = run_sandboxed(&workspace, &format!("printf git > '{}'", target.display()));

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(target).unwrap(), "git");
}

#[test]
fn forged_git_metadata_cannot_expand_the_writable_roots() {
    let parent = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let workspace = parent.path().join("workspace");
    let outside = parent.path().join("outside");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(
        workspace.join(".git"),
        format!("gitdir: {}\n", outside.display()),
    )
    .unwrap();
    let target = outside.join("must-not-exist.txt");
    let output = run_sandboxed(
        &workspace,
        &format!("printf unsafe > '{}'", target.display()),
    );

    assert!(!output.status.success());
    assert!(!target.exists());
}

#[test]
fn sandbox_setup_errors_do_not_fall_back_to_unrestricted_execution() {
    let missing_workspace = tempfile::tempdir().unwrap().path().join("removed");
    let temporary = tempfile::tempdir().unwrap();
    let target = temporary.path().join("must-not-exist.txt");
    let output = run_sandboxed(
        &missing_workspace,
        &format!("printf unsafe > '{}'", target.display()),
    );

    assert!(!output.status.success());
    assert!(!target.exists());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("could not resolve command sandbox workspace"));
}

#[test]
fn model_authored_project_mcp_stays_contained_after_restart() {
    // The fixture needs a stdlib Python interpreter for its MCP and local HTTP
    // servers. Keep the rest of the Linux suite usable where it is not installed.
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping project MCP restart regression: python3 not available");
        return;
    }
    let output = Command::new("python3")
        // Cargo exports the repository path as CARGO_MANIFEST_DIR. The
        // fixture embeds that same path in its scripted Write arguments.
        .env_remove("CARGO_MANIFEST_DIR")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/live-mcp/smoke.py"
        ))
        .env("CLAUX_SMOKE_BINARY", env!("CARGO_BIN_EXE_claux"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("MCP restart fixture should start");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains("restarted project MCP servers remain contained"));
}

#[test]
fn check_only_cannot_modify_retained_artifacts_even_in_temp() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let original = root.path().join("original");
    std::fs::write(&original, "untouched").unwrap();
    let run = |path: &std::path::Path, script: &str| {
        Command::new(env!("CARGO_BIN_EXE_claux"))
            .current_dir(&scratch)
            .args(["__sandbox-exec", "--check-only", "--workspace"])
            .arg(path)
            .args(["--command", script])
            .output()
            .unwrap()
    };
    assert!(run(&scratch, "printf ok > output").status.success());
    assert!(!run(&scratch, "printf changed > ../original")
        .status
        .success());
    assert_eq!(std::fs::read_to_string(original).unwrap(), "untouched");
    assert_eq!(
        run(&root.path().join("missing"), "exit 1").status.code(),
        Some(125)
    );
}
