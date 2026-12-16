//! Select fixed commands from project markers before the model can edit them.
//! Never interpolate manifest values into a shell command.
use super::Plan;
use std::path::Path;

fn small_file(path: &Path) -> Option<String> {
    use std::io::Read;
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(256 * 1024 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= 256 * 1024).then_some(text)
}

pub(crate) fn discover(root: &Path) -> Plan {
    let mut checks = Vec::new();
    let mut criteria = Vec::new();
    let mut add = |command: &str, criterion: &str| {
        checks.push(command.to_owned());
        criteria.push(criterion.to_owned());
    };
    let make = small_file(&root.join("Makefile")).unwrap_or_default();
    let target = |name: &str| {
        make.lines().any(|line| {
            !line.starts_with(['\t', '#'])
                && line
                    .split_once(':')
                    .is_some_and(|(targets, _)| targets.split_whitespace().any(|t| t == name))
        })
    };
    if target("check") {
        add("make check", "The project's check target succeeds");
    } else if target("test") {
        add("make test", "The project's test suite passes");
    } else {
        if root.join("Cargo.toml").is_file() {
            add("cargo test", "Rust tests pass");
        }
        if root.join("go.mod").is_file() {
            add("go test ./...", "All Go packages pass their tests");
        }
        if root.join("pytest.ini").is_file()
            || small_file(&root.join("pyproject.toml")).is_some_and(|s| s.contains("[tool.pytest"))
            || (root.join("tests").is_dir() && root.join("pyproject.toml").is_file())
        {
            add("python -m pytest", "Python tests pass");
        }
        if let Some(package) = small_file(&root.join("package.json"))
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        {
            if package["scripts"]["test"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && !s.contains("no test specified"))
            {
                let command = if root.join("pnpm-lock.yaml").is_file() {
                    "pnpm test"
                } else if root.join("yarn.lock").is_file() {
                    "yarn test"
                } else {
                    "npm test"
                };
                add(command, "The package test script passes");
            }
        }
    }
    Plan {
        criteria,
        checks,
        repairs: 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_pins_fixed_commands_and_prefers_project_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"some arbitrary script"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        let pinned = discover(root);
        std::fs::write(root.join("Makefile"), "test:\ncheck: test\n").unwrap();
        assert_eq!(discover(root).checks, ["make check"]);
        assert_eq!(pinned.checks, ["pnpm test"]);
    }
    #[test]
    fn unsupported_projects_have_no_fallback_shell_command() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Makefile"), "deploy:\n\tcheck: false\n").unwrap();
        assert!(discover(tmp.path()).checks.is_empty());
    }
}
