//! Two single-use managed tasks. The second is reserved until an operator
//! authorizes the handoff. Nothing polls, retries, or advances in the background.
use super::*;
use crate::{checkpoint::PendingCheckpoint, permissions::PermissionMode, tools::ObjectiveAccess};

mod evidence;
mod review;
use evidence::Check;

#[derive(Subcommand)]
pub enum Operation {
    /// Run from a clean Git root. Repeat --file for up to eight existing files.
    Start {
        objective: String,
        #[arg(long = "file", required = true)]
        files: Vec<String>,
        #[arg(long)]
        acceptance: PathBuf,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        verifier: Option<String>,
        /// Per-stage turn timeout in seconds
        #[arg(long, default_value_t=300, value_parser=clap::value_parser!(u64).range(1..=3600))]
        timeout: u64,
    },
    /// Inspect both task receipts, reports and current evidence
    Status { id: String },
    /// Inspect the review and exact identities as formatted JSON
    Review { id: String },
    /// Record a local human decision. This never applies the candidate.
    Accept {
        id: String,
        #[arg(long)]
        candidate: String,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Preserve a rejection with its reason. No repair is scheduled.
    Reject {
        id: String,
        #[arg(long)]
        candidate: String,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        reason: String,
    },
    /// Authorize independent verification of the inspected candidate once
    Resume {
        id: String,
        #[arg(long)]
        candidate: String,
    },
    /// Stop the objective and request cooperative worker cancellation
    Cancel { id: String },
}

#[derive(Serialize, Deserialize)]
pub(super) struct Stage {
    pub objective_id: String,
    environment: std::collections::HashSet<String>,
    #[serde(default)]
    pub files: Vec<String>,
    pub expected: String,
    rules: config::PermissionRulesConfig,
    mode: PermissionMode,
    rounds: u32,
    tokens: u32,
}

impl Stage {
    pub fn restrict(&self, config: &mut config::Config, verify: bool) -> Result<()> {
        ensure!(
            config.plugins.is_empty(),
            "Objective workers cannot skip hooks"
        );
        ensure!(
            self.mode == config.permission_mode && self.rules == config.permissions,
            "Permission policy changed"
        );
        config
            .environment
            .allow
            .retain(|name| self.environment.contains(name));
        config.max_rounds = config.max_rounds.min(self.rounds);
        config.max_tokens = config.max_tokens.min(self.tokens);
        config.mcp_servers.clear();
        config.managed_read_only = true; // disable secret tools and live MCP
        config.strip_agent_sockets = true;
        config.native_tool_filesystem_policy =
            crate::sandbox::NativeToolFilesystemPolicy::WorkspaceOnly;
        config.bash_filesystem_policy =
            crate::command_sandbox::BashFilesystemPolicy::WorkspaceWrite;
        config.objective_access = Some(if verify {
            ObjectiveAccess::Verify(task_dir(&self.objective_id)?.join("baseline"))
        } else {
            ObjectiveAccess::Implement(self.files.clone())
        });
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Objective {
    schema_version: u8,
    objective: String,
    revision: String,
    files: Vec<String>,
    baseline_id: String,
    checks: Vec<Check>,
    implementation: String,
    verification: String,
    acceptance: verification::Plan,
    timeout: u64,
}

async fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new("git")
        .env_clear()
        .envs(crate::command_sandbox::sanitized_environment())
        .current_dir(cwd)
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut output = String::new();
    tokio::time::timeout(Duration::from_secs(15), async {
        child
            .stdout
            .take()
            .context("missing git output")?
            .take(4096)
            .read_to_string(&mut output)
            .await?;
        ensure!(
            child.wait().await?.success() && output.len() < 4096,
            "Git preflight failed. Use a clean repository and a tracked file"
        );
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(output.trim().to_owned())
}

fn materialize(snapshot: &PendingCheckpoint, path: &Path) -> Result<()> {
    fs::create_dir(path)?;
    snapshot.export_files(path)?;
    ensure!(
        PendingCheckpoint::artifact(path)?.content_id() == snapshot.content_id(),
        "Cannot reproduce the full source snapshot in a disposable workspace"
    );
    Ok(())
}

fn validate_file(file: &str) -> Result<()> {
    ensure!(
        !file.is_empty()
            && file.len() <= 512
            && file.split('/').all(|part| !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))),
        "Use a plain relative file path without hidden components"
    );
    Ok(())
}

fn reserve(
    config: &config::Config,
    resolved: &config::ResolvedModel,
    obj: &Objective,
    verify: bool,
    expected: String,
) -> Result<Task> {
    let id = if verify {
        &obj.verification
    } else {
        &obj.implementation
    };
    let dir = root()?.join(id);
    fs::create_dir(&dir)?;
    private_dir(&dir)?;
    let mut options = vec!["claux".into()];
    if let Some(path) = &config.config_source {
        options.extend([
            "--config".into(),
            path.to_str().context("Non-UTF8 configuration path")?.into(),
        ]);
    }
    let (_, session, _writer) = session::create_session_at(resolved, &dir.join("workspace"))?;
    let task = Task {
        schema_version: 1,
        id: id.clone(),
        cwd: dir.join("workspace"),
        session,
        binding: resolved.binding.clone(),
        options,
        timeout: obj.timeout,
        branch: None,
        structured_report: true,
        model_restrictions: None,
        acceptance: verify.then(|| obj.acceptance.clone()),
        objective: Some(Stage {
            objective_id: obj.implementation.clone(),
            environment: config.environment.allow.clone(),
            files: obj.files.clone(),
            expected,
            rules: config.permissions.clone(),
            mode: config.permission_mode,
            rounds: config.max_rounds,
            tokens: config.max_tokens,
        }),
    };
    write_json(&dir.join("state.json"), &json!({"status":"reserved"}))?;
    write_json(&dir.join("task.json"), &task)?;
    Ok(task)
}

impl Objective {
    fn prompt(&self, candidate: Option<&str>) -> String {
        let instructions = match candidate {
            Some(id)=>format!("Independently compare baseline and candidate {id}. Call Read on every scoped path twice using artifact baseline and candidate, exact relative paths. Report findings for each 1-based criterion, with inspection observations, 1-based references to planned checks and limitations. Checks run separately after the report. Report readiness for human review, never claim to have run the checks."),
            None=>"Implement the objective. Edit only the named files using their exact relative paths. Report changes and gaps. Do not claim checks ran.".into()
        };
        format!("{instructions}\nOriginal objective: {}\nAuthorized files: {:?}\nBase revision: {}\nBaseline: {}\nCriteria: {:?}\nPinned checks: {:?}",self.objective,self.files,self.revision,self.baseline_id,self.acceptance.criteria,self.checks)
    }
}

fn json_file(path: &Path) -> Result<Value> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

pub(super) fn digest(value: &Value) -> String {
    verification::output_digest(&value.to_string())
}

// Task files are immutable for both roles. Hash the serialized JSON records,
// including provider bindings, permissions, sessions and workspace locations.
fn spec_id(dir: &Path, obj: &Objective) -> Result<String> {
    Ok(digest(&json!([
        json_file(&dir.join("objective.json"))?,
        json_file(&dir.join("task.json"))?,
        json_file(&task_dir(&obj.verification)?.join("task.json"))?
    ])))
}

fn specification(dir: &Path) -> Result<(Objective, String)> {
    let obj: Objective = serde_json::from_reader(File::open(dir.join("objective.json"))?)?;
    ensure!(
        obj.schema_version == 2 && task_dir(&obj.implementation)? == dir,
        "Invalid objective"
    );
    let hash = spec_id(dir, &obj)?;
    ensure!(
        json_file(&dir.join("spec-id.json"))? == hash,
        "Specification or stage settings changed"
    );
    ensure!(
        PendingCheckpoint::artifact(&dir.join("baseline"))?.content_id() == obj.baseline_id,
        "Baseline unavailable or changed"
    );
    Ok((obj, hash))
}

fn handoff(dir: &Path, obj: &Objective, spec: &str) -> Result<Value> {
    let result = json_file(&dir.join("result.json"))?;
    let candidate = result["candidate"]["content_id"]
        .as_str()
        .context("Missing candidate")?;
    ensure!(
        PendingCheckpoint::artifact(&dir.join("workspace"))?.content_id() == candidate,
        "Candidate drift"
    );
    Ok(
        json!({"objective":obj.implementation,"spec_id":spec,"candidate":candidate,
        "baseline":obj.baseline_id,"implementation_result":digest(&result),"verifier":obj.verification}),
    )
}

impl Stage {
    pub(super) fn snapshot(&self, task: &Task) -> Result<PendingCheckpoint> {
        let dir = task_dir(&self.objective_id)?;
        let (obj, spec) = specification(&dir)?;
        let snapshot = PendingCheckpoint::artifact(&task.cwd)?;
        if task.id == obj.verification {
            let expected = handoff(&dir, &obj, &spec)?;
            ensure!(
                json_file(&dir.join("authorization.json"))? == expected
                    && expected["candidate"] == snapshot.content_id(),
                "Missing or stale verification authorization"
            );
        } else {
            ensure!(
                task.id == obj.implementation && snapshot.content_id() == self.expected,
                "Implementation workspace changed"
            );
        }
        Ok(snapshot)
    }
}

fn intact_output(dir: &Path, check: &Value) -> bool {
    use std::io::Read;
    let Some(name) = check["artifact"].as_str() else {
        return false;
    };
    if !name.starts_with("check-") || name.contains(['/', '\\']) {
        return false;
    }
    let path = dir.join(name);
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    File::open(path)
        .ok()
        .and_then(|f| serde_json::from_reader::<_, String>(f.take(4 * 1024 * 1024)).ok())
        .is_some_and(|output| check["output_sha256"] == verification::output_digest(&output))
}

pub(super) fn task_evidence(stage: &Stage, mut value: Value) -> Value {
    let current =
        task_dir(&stage.objective_id).and_then(|dir| review::current(&dir, &stage.objective_id));
    if !current
        .is_ok_and(|v| v["evidence_id"].is_string() && v["verification"]["evidence"] == value)
    {
        value["status"] = json!("stale");
    }
    value
}

fn stage(id: &str) -> Result<Value> {
    let dir = task_dir(id)?;
    let task = read_task(&dir)?;
    let mut record = status(&dir)?;
    record["provider"] = json!(task.binding.provider);
    record["profile"] = json!(task.binding.profile);
    if record["status"] == "reserved" && task.cwd.exists() {
        // A coordinator may have stopped during staging. Never reuse partial files.
        record["stage"] = json!("interrupted");
    }
    if let Ok(bytes) = fs::read(dir.join("result.json")) {
        let result: Value = serde_json::from_slice(&bytes)?;
        record["evidence"] = result["verification"].clone();
        for key in [
            "usage",
            "candidate",
            "outcome",
            "duration_ms",
            "provider_calls",
            "input_id",
        ] {
            record[key] = result[key].clone();
        }
        if record["status"] == "idle"
            && task.acceptance.is_none()
            && record["stage"] == "ready_for_review"
            && !PendingCheckpoint::artifact(&task.cwd)
                .is_ok_and(|snapshot| record["candidate"]["content_id"] == snapshot.content_id())
        {
            record["stage"] = json!("missing_or_changed_candidate");
        }
    } else if record["status"] == "idle" {
        record["stage"] = json!("missing_result");
    }
    Ok(record)
}

fn disposition(
    cancelled: bool,
    implementation: &Value,
    verification: &Value,
) -> (&'static str, &'static str) {
    if cancelled {
        if [implementation, verification]
            .iter()
            .any(|s| s["stage"] == "working")
        {
            return ("cancel_requested", "Wait for the active worker to stop");
        }
        return ("cancelled", "Inspect worker receipts. No continuation.");
    }
    for (record, working, failed) in [
        (implementation, "implementing", "implementation_stopped"),
        (verification, "verifying", "verification_stopped"),
    ] {
        match record["stage"].as_str() {
            Some("working") => return (working, "Wait or cancel"),
            Some("reserved") if working == "verifying" => {
                return (
                    "awaiting_verification",
                    "Inspect the candidate and checks, then authorize resume with its content ID",
                )
            }
            Some("ready_for_review") if record["status"] == "idle" => {}
            Some("needs_input" | "waiting") => {
                return ("needs_input", "Review the report. No automatic retry.")
            }
            Some("cancelled") => return ("cancelled", "Inspect partial work"),
            _ => {
                return (
                    failed,
                    "Inspect the stage, checkpoint and artifacts before starting new work",
                )
            }
        }
    }
    match verification["evidence"]["status"].as_str() {
        Some("passed") => (
            "awaiting_human_review",
            "Review findings and checks, then accept or reject these IDs.",
        ),
        Some("failed") => ("verification_failed", "Inspect failed check artifacts"),
        Some("blocked") => (
            "blocked",
            "Review permissions or sandbox availability. No automatic retry.",
        ),
        _ => (
            "inconclusive",
            "Inspect missing, changed or incomplete evidence",
        ),
    }
}

pub(super) async fn handle(args: &cli::Cli, command: &Operation) -> Result<()> {
    let id = match command {
        Operation::Start {
            objective,
            files,
            acceptance,
            model,
            verifier,
            timeout,
        } => {
            ensure!(
                (1..=8).contains(&files.len()),
                "Expected one to eight files"
            );
            let mut seen = std::collections::HashSet::new();
            for file in files {
                validate_file(file)?;
                ensure!(seen.insert(file), "Duplicate file");
            }
            crate::command_sandbox::CommandSandbox::isolated_check(&std::env::current_dir()?)?;
            ensure!(
                !objective.trim().is_empty() && objective.len() <= 8192,
                "Expected a 1–8192 byte objective"
            );
            ensure!(
                !args.trust_project
                    && args.permission_mode.is_none()
                    && args.base_url.is_none()
                    && args.protocol.is_none()
                    && args.reasoning_effort.is_none()
                    && args.model.is_none(),
                "Use configured profiles and permission policy for objectives"
            );
            let config = args.load_config()?;
            ensure!(
                config.plugins.is_empty() && config.permission_mode != PermissionMode::Bypass,
                "Objectives require hook-free configuration without bypass"
            );
            crate::secrets::load(&config)?;
            let (plan, checks) = evidence::load(acceptance)?;
            ensure!(
                plan.repairs == 0,
                "Objective stages cannot automatically repair"
            );
            let mut clean = serde_json::to_string(&(objective, &plan))?;
            let original = clean.clone();
            crate::secrets::current().scrub(&mut clean);
            ensure!(
                clean == original,
                "Remove secrets from objective and acceptance plan"
            );
            let maker = match model {
                Some(name) => config.resolve_model(name)?,
                None => config.default_resolved_model()?,
            };
            let reviewer = verifier
                .as_ref()
                .map(|name| config.resolve_model(name))
                .transpose()?;
            let cwd = std::env::current_dir()?;
            ensure!(
                git(&cwd, &["rev-parse", "--show-prefix"]).await?.is_empty(),
                "Run from the repository root"
            );
            for file in files {
                git(&cwd, &["ls-files", "--error-unmatch", "--", file]).await?;
            }
            for file in files {
                let mut path = cwd.clone();
                for part in file.split('/') {
                    path.push(part);
                    ensure!(
                        !path.symlink_metadata()?.is_symlink(),
                        "Symlink traversal is unsupported"
                    );
                }
                ensure!(path.is_file(), "Scope must contain regular files");
            }
            let revision = git(&cwd, &["rev-parse", "--verify", "HEAD"]).await?;

            ensure!(
                git(&cwd, &["status", "--porcelain", "--untracked-files=all"])
                    .await?
                    .is_empty(),
                "A clean, stable Git revision is required"
            );
            let snapshot = PendingCheckpoint::capture()?;
            ensure!(
                git(&cwd, &["rev-parse", "HEAD"]).await? == revision
                    && git(&cwd, &["status", "--porcelain", "--untracked-files=all"])
                        .await?
                        .is_empty(),
                "Source changed during capture"
            );
            ensure!(
                snapshot.contains_files(files),
                "All authorized paths must be tracked regular files"
            );
            let obj = Objective {
                schema_version: 2,
                objective: objective.clone(),
                files: files.clone(),
                baseline_id: snapshot.content_id(),
                checks,
                revision,
                implementation: uuid::Uuid::new_v4().simple().to_string(),
                verification: uuid::Uuid::new_v4().simple().to_string(),
                acceptance: plan,
                timeout: *timeout,
            };
            private_dir(&root()?)?;
            let task = reserve(&config, &maker, &obj, false, snapshot.content_id())?;
            materialize(&snapshot, &task.cwd)?;
            materialize(&snapshot, &task_dir(&task.id)?.join("baseline"))?;
            reserve(
                &config,
                reviewer.as_ref().unwrap_or(&maker),
                &obj,
                true,
                String::new(),
            )?;
            let dir = task_dir(&task.id)?;
            let _lock = control_lock(&dir)?;
            write_json(&dir.join("objective.json"), &obj)?;
            write_json(&dir.join("spec-id.json"), &spec_id(&dir, &obj)?)?;
            dispatch(&dir, &obj.prompt(None))
                .with_context(|| format!("Inspect objective {}", task.id))?;
            task.id
        }
        Operation::Status { id }
        | Operation::Review { id }
        | Operation::Accept { id, .. }
        | Operation::Reject { id, .. }
        | Operation::Resume { id, .. }
        | Operation::Cancel { id } => id.clone(),
    };
    let dir = task_dir(&id)?;
    let _lock = control_lock(&dir)?;
    review::operate(&dir, &id, command, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_scope_is_a_single_plain_relative_path() {
        assert!(validate_file("src/a-b.rs").is_ok());
        for path in [
            "",
            "../out",
            "/etc/hosts",
            "a//b",
            ".git/config",
            "dir/.claux.toml",
            r"C:\x",
            "*.rs",
            "foo/./bar",
        ] {
            assert!(validate_file(path).is_err(), "{path}");
        }
    }

    #[test]
    fn completion_alone_is_never_acceptance() {
        let ready = json!({"stage":"ready_for_review","status":"idle"});
        assert_eq!(disposition(false, &ready, &ready).0, "inconclusive");
        assert_eq!(
            disposition(true, &ready, &json!({"stage":"reserved"})).0,
            "cancelled"
        );
        for stage in ["unavailable", "interrupted", "failed", "authorized"] {
            assert_eq!(
                disposition(false, &ready, &json!({"stage":stage})).0,
                "verification_stopped"
            );
        }
    }
}
