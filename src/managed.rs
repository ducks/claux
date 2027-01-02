//! Experimental local task supervisor. File locks, not saved PIDs, own workers.
use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use crate::{cli, config, query::StreamEvent, session};
mod objective;
pub(crate) mod verification;

#[derive(Subcommand)]
pub enum TaskCommand {
    /// Bounded implementation and evidence-bound review
    Objective {
        #[command(subcommand)]
        command: objective::Operation,
    },
    /// Start an experimental background task; prints a JSON task record
    Start {
        prompt: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Create an isolated worktree and branch from HEAD
        #[arg(long)]
        worktree: bool,
        /// Enable TaskReport handoffs (waiting, needs_input, ready_for_review, failed)
        #[arg(long)]
        structured_report: bool,
        /// Pin criteria and Bash checks from a TOML file. Enables structured reports.
        #[arg(long, value_name = "FILE")]
        acceptance: Option<PathBuf>,
        /// Discover project checks before the worker starts.
        #[arg(long, conflicts_with = "acceptance")]
        auto_verify: bool,
        /// Named model profile, resolved and pinned when the task is created
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value_t = 900, value_parser = clap::value_parser!(u64).range(1..=3600))]
        timeout: u64,
        #[arg(long, default_value = "default", value_parser = ["default", "accept-edits", "auto", "bypass", "plan"])]
        permission_mode: String,
        #[arg(long)]
        trust_project: bool,
    },
    /// List task records as JSON
    List,
    /// Inspect a task and its worker liveness
    Status { id: String },
    /// Replay JSON events; --follow streams until the worker exits
    Attach {
        id: String,
        #[arg(long)]
        follow: bool,
    },
    /// Continue an idle task in the same conversation
    Send { id: String, prompt: String },
    /// Resume queued follow-ups after a report handoff or cancellation
    Resume { id: String },
    /// Retry a launch that failed before a turn began (never replays an evaluated turn)
    Retry { id: String },
    /// Mark an inspected interrupted input abandoned; queued work remains stopped
    Recover {
        id: String,
        /// Exact interrupted input ID, after inspecting its effects and checkpoint
        #[arg(long)]
        abandon: String,
    },
    /// Cooperatively cancel the current turn; does not delete worktrees
    Cancel { id: String },
    /// Wait for the current turn and print its versioned JSON result
    Wait {
        id: String,
        #[arg(long, default_value_t = 3600, value_parser = clap::value_parser!(u64).range(1..=86400))]
        timeout: u64,
    },
    #[command(hide = true)]
    Worker { id: String },
}

#[derive(Serialize, Deserialize)]
struct Task {
    #[serde(default)]
    objective: Option<objective::Stage>,
    #[serde(default)]
    acceptance: Option<verification::Plan>,
    schema_version: u8,
    #[serde(default)]
    structured_report: bool,
    #[serde(default)]
    model_restrictions: Option<config::PermissionRulesConfig>,
    id: String,
    cwd: PathBuf,
    session: PathBuf,
    binding: config::ModelBinding,
    // Only public CLI settings. Credentials are resolved anew by the worker.
    options: Vec<String>,
    timeout: u64,
    branch: Option<String>,
}

// One atomic snapshot owns queue transitions. Claimed inputs are never replayed.
#[derive(Clone, Serialize, Deserialize)]
struct Input {
    id: String,
    prompt: String,
    phase: String,
}

fn inbox(dir: &Path) -> Result<Vec<Input>> {
    let path = dir.join("inbox.json");
    if path.exists() {
        return Ok(serde_json::from_reader(File::open(path)?)?);
    }
    // Read old tasks without modifying them. The first queue write migrates them.
    if dir.join("pending.json").exists() {
        let pending: Value = serde_json::from_reader(File::open(dir.join("pending.json"))?)?;
        return Ok(vec![Input {
            id: "legacy".into(),
            prompt: pending["prompt"]
                .as_str()
                .context("missing pending prompt")?
                .into(),
            phase: "queued".into(),
        }]);
    }
    Ok(Vec::new())
}

fn save_inbox(dir: &Path, inputs: &[Input]) -> Result<()> {
    write_json(&dir.join("inbox.json"), &inputs)?;
    // inbox.json becomes authoritative before removing the legacy pending file.
    if dir.join("pending.json").exists() {
        fs::remove_file(dir.join("pending.json"))?;
    }
    Ok(())
}

fn claim_input(dir: &Path) -> Result<Input> {
    let mut inputs = inbox(dir)?;
    ensure!(
        !inputs.iter().any(|i| i.phase == "claimed"),
        "previous turn may have run; inspect checkpoint before recovery"
    );
    let input = inputs
        .iter_mut()
        .find(|i| i.phase == "queued")
        .context("no queued input")?;
    input.phase = "claimed".into();
    let claimed = input.clone();
    save_inbox(dir, &inputs)?;
    Ok(claimed)
}

fn finish_input(dir: &Path, id: &str) -> Result<()> {
    let mut inputs = inbox(dir)?;
    let input = inputs
        .iter_mut()
        .find(|i| i.id == id && i.phase == "claimed")
        .context("missing claimed input")?;
    input.phase = "finished".into();
    save_inbox(dir, &inputs)
}

// Called with the control lock held after confirming the worker is inactive.
fn abandon_interrupted(dir: &Path, id: &str) -> Result<()> {
    let mut inputs = inbox(dir)?;
    let claimed: Vec<_> = inputs
        .iter()
        .filter(|input| input.phase == "claimed")
        .collect();
    ensure!(
        claimed.len() == 1 && claimed[0].id == id,
        "expected the exact ID of the interrupted input"
    );
    // If interrupted between writes, the remaining claim still blocks dispatch.
    write_json(&dir.join("state.json"), &json!({"status":"cancelled"}))?;
    inputs
        .iter_mut()
        .find(|input| input.id == id && input.phase == "claimed")
        .expect("claim checked above")
        .phase = "abandoned".into();
    save_inbox(dir, &inputs)
}

fn report(structured: bool, value: Option<crate::tools::task_report::Report>) -> Value {
    if !structured {
        return json!({"state":"waiting", "summary":"Turn ended; no structured task report requested", "advisory":true});
    }
    value.map(|report| report.handoff()).unwrap_or_else(|| json!({"state":"needs_input", "summary":"Worker ended without calling TaskReport; inspect result.json", "question":"Review the worker result before resuming queued work", "invalid_report":true,"missing_report":true,"advisory":true}))
}

const REPORT_INSTRUCTIONS: &str = "\n\nManaged task report contract: Finish this worker turn by calling TaskReport alone after your other tools finish. Use state waiting, needs_input (with a concrete question), ready_for_review, or failed, and a factual summary. You may explain your work normally, but prose or JSON in your answer does not create a handoff. A successful TaskReport call ends the turn. Reporting readiness never certifies verification or grants permissions to publish.";

fn root() -> Result<PathBuf> {
    Ok(dirs::data_local_dir()
        .context("no local data directory")?
        .join("claux/tasks"))
}

fn task_dir(id: &str) -> Result<PathBuf> {
    ensure!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected an exact task ID"
    );
    let dir = root()?.join(id);
    ensure!(dir.join("task.json").is_file(), "task not found");
    Ok(dir)
}

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn read_task(dir: &Path) -> Result<Task> {
    Ok(serde_json::from_reader(File::open(dir.join("task.json"))?)?)
}

fn lock_is_contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error
            .raw_os_error()
            .is_some_and(|code| Some(code) == fs2::lock_contended_error().raw_os_error())
}

fn worker_active(dir: &Path) -> Result<bool> {
    let file = private_file(&dir.join("worker.lock"))?;
    match FileExt::try_lock_shared(&file) {
        Ok(()) => Ok(false), // close releases the probe lock
        Err(e) if lock_is_contended(&e) => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn status(dir: &Path) -> Result<Value> {
    let task = read_task(dir)?;
    let state: Value = serde_json::from_reader(File::open(dir.join("state.json"))?)?;
    let active = worker_active(dir)?;
    let inputs = inbox(dir)?;
    let queued = inputs.iter().filter(|i| i.phase == "queued").count();
    let claimed = inputs.iter().any(|i| i.phase == "claimed");
    let report = dir.join("report.json");
    let report: Value = if report.exists() {
        serde_json::from_reader(File::open(report)?)?
    } else {
        Value::Null
    };
    let starting = state["status"] == "starting"
        && state["started_at_ms"].as_i64().is_some_and(|start| {
            chrono::Utc::now().timestamp_millis().saturating_sub(start) < 10_000
        });
    let interrupted = !active
        && !starting
        && (claimed || matches!(state["status"].as_str(), Some("starting" | "running")));
    Ok(json!({"schema_version":1, "id":task.id, "cwd":task.cwd,
        "objective_id":task.objective.as_ref().map(|s| &s.objective_id),
        "failure_step":state.get("failure_step"),
        "model":task.binding.model, "branch":task.branch,
        "session":task.session, "worker_active":active,
        "status":if interrupted { json!("interrupted") } else {state["status"].clone()},
        "queued_inputs":queued, "report":report,
        "inputs":inputs.iter().map(|i| json!({"id":i.id,"phase":i.phase})).collect::<Vec<_>>(),
        "stage":if interrupted { json!("interrupted") }
            else if active || starting { json!("working") }
            else if matches!(state["status"].as_str(), Some("failed" | "cancelled" | "reserved" | "authorized")) {state["status"].clone()}
            else {report.get("state").cloned().unwrap_or(json!("waiting"))},
        "artifacts":dir}))
}

/// Snapshot tasks for the interactive attention queue. A damaged task record
/// must not hide other tasks or prevent the TUI from opening.
pub(crate) fn attention_snapshot() -> Result<(Vec<Value>, usize)> {
    let root = root()?;
    if !root.exists() {
        return Ok((Vec::new(), 0));
    }
    let mut tasks = Vec::new();
    let mut unavailable = 0;
    for entry in fs::read_dir(root)? {
        match entry {
            Ok(entry) if entry.path().join("task.json").is_file() => match status(&entry.path()) {
                Ok(record) => tasks.push(record),
                Err(_) => unavailable += 1,
            },
            Ok(_) => {}
            Err(_) => unavailable += 1,
        }
    }
    Ok((tasks, unavailable))
}

fn event(dir: &Path, kind: &str, data: Value) -> Result<()> {
    let mut file = private_file(&dir.join("events.jsonl"))?;
    ensure!(
        file.metadata()?.len() < 32 * 1024 * 1024,
        "task event log reached 32 MiB limit"
    );
    file.seek(std::io::SeekFrom::End(0))?;
    serde_json::to_writer(
        &mut file,
        &json!({"schema_version":1,
        "time":chrono::Utc::now().to_rfc3339(), "type":kind, "data":data}),
    )?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}

fn spawn_worker(dir: &Path, id: &str) -> Result<()> {
    let log = private_file(&dir.join("worker.log"))?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["task", "worker", id])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no Rust state after fork.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid()
                    .map(|_| ())
                    .map_err(std::io::Error::from)
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000200 | 0x08000000); // new process group, no console
    }
    command.spawn()?;
    Ok(())
}

fn enqueue(dir: &Path, prompt: &str) -> Result<()> {
    ensure!(
        read_task(dir)?.objective.is_none(),
        "Objective stages are single-use"
    );
    dispatch(dir, prompt)
}

fn dispatch(dir: &Path, prompt: &str) -> Result<()> {
    ensure!(
        !prompt.trim().is_empty() && prompt.len() <= 40_000,
        "prompt must contain 1–40000 bytes"
    );
    let active = worker_active(dir)?;
    let state = status(dir)?;
    ensure!(
        state["status"] != "interrupted",
        "previous worker was interrupted; recover its checkpoint before continuing"
    );
    let mut inputs = inbox(dir)?;
    ensure!(
        !inputs.iter().any(|i| i.phase == "claimed") || active,
        "previous turn may have run; inspect checkpoint before recovery"
    );
    ensure!(
        inputs.iter().filter(|i| i.phase == "queued").count() < 32,
        "task inbox has 32 queued inputs; wait for work to finish"
    );
    ensure!(
        inputs.len() < 256,
        "task reached 256 input receipts; create a new task"
    );
    let mut prompt = prompt.to_owned();
    crate::secrets::current().scrub(&mut prompt);
    inputs.push(Input {
        id: uuid::Uuid::new_v4().simple().to_string(),
        prompt,
        phase: "queued".into(),
    });
    save_inbox(dir, &inputs)?;
    if active || state["status"] == "starting" {
        return Ok(());
    }
    launch_queued(dir)
}

fn start_queued(dir: &Path) -> Result<()> {
    ensure!(
        read_task(dir)?.objective.is_none(),
        "Objective stages cannot be replayed"
    );
    launch_queued(dir)
}

fn launch_queued(dir: &Path) -> Result<()> {
    let inputs = inbox(dir)?;
    ensure!(
        !inputs.iter().any(|i| i.phase == "claimed"),
        "turn already began; inspect the checkpoint instead of replaying it"
    );
    ensure!(
        inputs.iter().any(|i| i.phase == "queued"),
        "no queued inputs"
    );
    let _ = fs::remove_file(dir.join("cancel"));
    write_json(
        &dir.join("state.json"),
        &json!({"status":"starting", "started_at_ms":chrono::Utc::now().timestamp_millis()}),
    )?;
    launch(dir)
}

fn launch(dir: &Path) -> Result<()> {
    if let Err(error) = spawn_worker(dir, &read_task(dir)?.id) {
        write_json(
            &dir.join("state.json"),
            &json!({"status":"failed", "reason":"spawn_failed"}),
        )?;
        return Err(error);
    }
    Ok(())
}

fn worker_slot(root: &Path) -> Result<File> {
    let slots = root.join("worker-slots");
    private_dir(&slots)?;
    for index in 0..4 {
        let lock = private_file(&slots.join(format!("{index}.lock")))?;
        match FileExt::try_lock_exclusive(&lock) {
            Ok(()) => return Ok(lock),
            Err(error) if lock_is_contended(&error) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("four managed workers already active; retry after one finishes")
}

fn control_lock(dir: &Path) -> Result<File> {
    let file = private_file(&dir.join("control.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(file),
            Err(error) if lock_is_contended(&error) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error).context("could not acquire task control lock"),
        }
    }
}

/// Start a workspace-scoped, read-only worker for a model tool invocation.
pub(crate) fn start_model_task(
    config: &config::Config,
    resolved: &config::ResolvedModel,
    cwd: &Path,
    prompt: &str,
) -> Result<Value> {
    ensure!(
        !config
            .plugins
            .iter()
            .any(|plugin| plugin.trigger == config::HookTrigger::OnPermissionCheck),
        "Model-launched tasks are unavailable when permission-check hooks are configured"
    );
    ensure!(
        !prompt.trim().is_empty() && prompt.len() <= 40_000,
        "prompt must contain 1–40000 bytes"
    );
    let cwd = cwd.canonicalize()?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    private_dir(&root()?)?;
    let dir = root()?.join(&id);
    private_dir(&dir)?;
    let mut options = vec!["claux".to_string()];
    if let Some(path) = &config.config_source {
        options.extend([
            "--config".into(),
            path.to_str()
                .context("configuration path must be UTF-8")?
                .into(),
        ]);
    }
    for (flag, value) in [
        ("--base-url", &config.transport_overrides.base_url),
        ("--protocol", &config.transport_overrides.protocol),
        (
            "--reasoning-effort",
            &config.transport_overrides.reasoning_effort,
        ),
    ] {
        if let Some(value) = value {
            options.extend([flag.into(), value.clone()]);
        }
    }
    options.extend([
        "--native-fs-policy".into(),
        "workspace_only".into(),
        "--permission-mode".into(),
        "plan".into(),
    ]);
    let (_, session, _) = session::create_session_with_model(resolved)?;
    let task = Task {
        objective: None,
        acceptance: None,
        schema_version: 1,
        structured_report: true,
        model_restrictions: Some(config::PermissionRulesConfig {
            allow: Vec::new(),
            deny: config.permissions.deny.clone(),
            ask: config.permissions.ask.clone(),
        }),
        id,
        cwd,
        session,
        binding: resolved.binding.clone(),
        options,
        timeout: 900,
        branch: None,
    };
    write_json(&dir.join("task.json"), &task)?;
    write_json(&dir.join("state.json"), &json!({"status":"idle"}))?;
    let _control = control_lock(&dir)?;
    enqueue(&dir, prompt)?;
    status(&dir)
}

pub(crate) fn model_task_status(id: &str) -> Result<Value> {
    let dir = task_dir(id)?;
    let mut state = status(&dir)?;
    // Only a bounded result is sent back to the model. The complete result
    // remains available to the user via the task UI and artifacts.
    let path = dir.join("result.json");
    if path.exists() {
        use std::io::Read;
        let mut bytes = Vec::new();
        File::open(path)?.take(32 * 1024).read_to_end(&mut bytes)?;
        if let Ok(result) = serde_json::from_slice::<Value>(&bytes) {
            let text = result["result"].as_str().unwrap_or("");
            state["latest_result"] = json!(text.chars().take(8000).collect::<String>());
        }
    }
    Ok(state)
}

pub(crate) fn model_task_send(id: &str, prompt: &str) -> Result<Value> {
    let dir = task_dir(id)?;
    let _control = control_lock(&dir)?;
    enqueue(&dir, prompt)?;
    status(&dir)
}

pub(crate) fn model_task_cancel(id: &str) -> Result<Value> {
    let dir = task_dir(id)?;
    let _control = control_lock(&dir)?;
    ensure!(
        worker_active(&dir)? || inbox(&dir)?.iter().any(|i| i.phase == "queued"),
        "task has no active turn"
    );
    private_file(&dir.join("cancel"))?;
    if !worker_active(&dir)? && status(&dir)?["status"] != "starting" {
        write_json(&dir.join("state.json"), &json!({"status":"cancelled"}))?;
    }
    Ok(json!({"id":id,"status":"cancel_requested"}))
}

pub async fn handle(args: &cli::Cli, command: &TaskCommand) -> Result<()> {
    // Task CLI entry points return before the interactive initialization.
    if matches!(
        command,
        TaskCommand::Start { .. } | TaskCommand::Send { .. }
    ) {
        crate::secrets::load(&args.load_config()?)?;
    }
    match command {
        TaskCommand::Objective { command } => objective::handle(args, command).await?,
        TaskCommand::Start {
            acceptance,
            auto_verify,
            prompt,
            cwd,
            worktree,
            structured_report,
            model,
            timeout,
            permission_mode,
            trust_project,
        } => {
            ensure!(
                !prompt.trim().is_empty() && prompt.len() <= 40_000,
                "prompt must contain 1–40000 bytes"
            );
            let acceptance = acceptance
                .as_ref()
                .map(verification::Plan::load)
                .transpose()?;
            let cwd = cwd.as_deref().unwrap_or(Path::new(".")).canonicalize()?;
            ensure!(cwd.is_dir(), "working directory is not a directory");
            // Resolve relative config paths before changing to the task worktree.
            let config_path = args.config_path().map(fs::canonicalize).transpose()?;
            let id = uuid::Uuid::new_v4().simple().to_string();
            private_dir(&root()?)?;
            let dir = root()?.join(&id);
            private_dir(&dir)?;
            let mut branch = None;
            let cwd = if *worktree {
                let name = format!("claux-task/{id}");
                let path = dir.join("worktree");
                let output = Command::new("git")
                    .env_clear()
                    .envs(crate::command_sandbox::sanitized_environment())
                    .current_dir(&cwd)
                    .args(["worktree", "add", "-b", &name])
                    .arg(&path)
                    .arg("HEAD")
                    .output()?;
                ensure!(
                    output.status.success(),
                    "git worktree creation failed; inspect repository state"
                );
                branch = Some(name);
                path
            } else {
                cwd
            };
            // Resolve project configuration in the actual task workspace.
            std::env::set_current_dir(&cwd)?;
            let mut options = vec!["claux".into()];
            for (flag, value) in [
                ("--base-url", args.base_url.as_ref()),
                ("--protocol", args.protocol.as_ref()),
                ("--reasoning-effort", args.reasoning_effort.as_ref()),
                ("--native-fs-policy", args.native_fs_policy.as_ref()),
                ("--bash-fs-policy", args.bash_fs_policy.as_ref()),
                ("--model", model.as_ref()),
            ] {
                if let Some(value) = value {
                    options.extend([flag.into(), value.clone()]);
                }
            }
            if let Some(path) = config_path {
                options.extend([
                    "--config".into(),
                    path.to_str()
                        .context("configuration path must be UTF-8")?
                        .into(),
                ]);
            }
            options.extend(["--permission-mode".into(), permission_mode.clone()]);
            if *trust_project || args.trust_project {
                options.push("--trust-project".into());
            }
            let cli = cli::Cli::try_parse_from(&options)?;
            let config = cli.load_config()?;
            let acceptance = if *auto_verify {
                let plan = verification::discover(&cwd);
                ensure!(
                    !plan.checks.is_empty(),
                    "No project checks found. Supply --acceptance FILE."
                );
                Some(plan)
            } else {
                acceptance
            };
            let resolved = match model {
                Some(m) => config.resolve_model(m)?,
                None => config.default_resolved_model()?,
            };
            let (_, session, _) = session::create_session_with_model(&resolved)?;
            let task = Task {
                objective: None,
                schema_version: 1,
                structured_report: *structured_report || acceptance.is_some(),
                acceptance,
                model_restrictions: None,
                id,
                cwd,
                session,
                binding: resolved.binding,
                options,
                timeout: *timeout,
                branch,
            };
            write_json(&dir.join("task.json"), &task)?;
            write_json(&dir.join("state.json"), &json!({"status":"idle"}))?;
            let _control = control_lock(&dir)?;
            enqueue(&dir, prompt)?;
            println!("{}", status(&dir)?);
        }
        TaskCommand::List => {
            let mut records = Vec::new();
            if root()?.exists() {
                for entry in fs::read_dir(root()?)? {
                    let dir = entry?.path();
                    if dir.join("task.json").is_file() {
                        records.push(status(&dir)?);
                    }
                }
            }
            records.sort_by_key(|record| record["id"].as_str().unwrap_or_default().to_owned());
            println!("{}", serde_json::to_string(&records)?);
        }
        TaskCommand::Status { id } => {
            let dir = task_dir(id)?;
            let mut state = status(&dir)?;
            let task = read_task(&dir)?;
            if let Some(plan) = task.acceptance {
                let inputs = inbox(&dir)?;
                state["objective"] = json!(inputs.first().map(|i| &i.prompt));
                state["acceptance"] = json!(plan);
                state["verification"] = json!({"status":"not_run"});
                if state["status"] == "idle" && state["worker_active"] == false {
                    let result: Value =
                        serde_json::from_reader(File::open(dir.join("result.json"))?)?;
                    state["verification"] = match task.objective.as_ref() {
                        Some(stage) => {
                            objective::task_evidence(stage, result["verification"].clone())
                        }
                        None => verification::current(&task.cwd, result["verification"].clone()),
                    };
                }
            }
            println!("{state}");
        }
        TaskCommand::Send { id, prompt } => {
            let dir = task_dir(id)?;
            let _control = control_lock(&dir)?;
            enqueue(&dir, prompt)?;
            println!("{}", status(&dir)?);
        }
        TaskCommand::Retry { id } => {
            let dir = task_dir(id)?;
            let _control = control_lock(&dir)?;
            ensure!(!worker_active(&dir)?, "task worker is active");
            let state = status(&dir)?;
            ensure!(
                state["status"] == "failed" || state["status"] == "interrupted",
                "only failed or interrupted launches can be retried"
            );
            start_queued(&dir)?;
            println!("{}", status(&dir)?);
        }
        TaskCommand::Recover { id, abandon } => {
            let dir = task_dir(id)?;
            let _control = control_lock(&dir)?;
            ensure!(!worker_active(&dir)?, "task worker is active");
            ensure!(
                status(&dir)?["status"] == "interrupted",
                "task is not interrupted"
            );
            ensure!(
                read_task(&dir)?.objective.is_none(),
                "Inspect interrupted objective before starting new work"
            );
            abandon_interrupted(&dir, abandon)?;
            println!("{}", status(&dir)?);
        }
        TaskCommand::Resume { id } => {
            let dir = task_dir(id)?;
            let _control = control_lock(&dir)?;
            ensure!(!worker_active(&dir)?, "task worker is active");
            ensure!(
                !matches!(
                    status(&dir)?["status"].as_str(),
                    Some("interrupted" | "starting")
                ),
                "task is starting or interrupted; inspect its status before resuming"
            );
            start_queued(&dir)?;
            println!("{}", status(&dir)?);
        }
        TaskCommand::Cancel { id } => {
            let dir = task_dir(id)?;
            let _control = control_lock(&dir)?;
            ensure!(
                worker_active(&dir)? || inbox(&dir)?.iter().any(|i| i.phase == "queued"),
                "task has no active turn"
            );
            private_file(&dir.join("cancel"))?;
            if !worker_active(&dir)? && status(&dir)?["status"] != "starting" {
                write_json(&dir.join("state.json"), &json!({"status":"cancelled"}))?;
            }
            println!("{}", json!({"id":id,"status":"cancel_requested"}));
        }
        TaskCommand::Attach { id, follow } => {
            let dir = task_dir(id)?;
            let mut reader = BufReader::new(private_file(&dir.join("events.jsonl"))?);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? > 0 {
                    print!("{line}");
                    std::io::stdout().flush()?;
                    continue;
                }
                if !follow || (!worker_active(&dir)? && status(&dir)?["status"] != "starting") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        TaskCommand::Wait { id, timeout } => {
            let dir = task_dir(id)?;
            let deadline = Instant::now() + Duration::from_secs(*timeout);
            loop {
                let state = status(&dir)?;
                if !worker_active(&dir)? && state["status"] != "starting" {
                    ensure!(
                        state["status"] == "idle",
                        "task did not complete; inspect task status and events"
                    );
                    let mut result: Value =
                        serde_json::from_reader(File::open(dir.join("result.json"))?)?;
                    if let Some(evidence) = result.get_mut("verification") {
                        let task = read_task(&dir)?;
                        *evidence = match task.objective.as_ref() {
                            Some(stage) => objective::task_evidence(stage, evidence.take()),
                            None => verification::current(&task.cwd, evidence.take()),
                        };
                    }
                    println!("{result}");
                    break;
                }
                ensure!(
                    Instant::now() < deadline,
                    "wait timed out; task continues in background"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        TaskCommand::Worker { id } => {
            let dir = task_dir(id)?;
            let lock = private_file(&dir.join("worker.lock"))?;
            // Brief status probes must not make a newly spawned worker fail.
            // A duplicate worker waits, then exits if the first consumed the turn.
            FileExt::lock_exclusive(&lock)?;
            {
                let _control = control_lock(&dir)?;
                let state: Value = serde_json::from_reader(File::open(dir.join("state.json"))?)?;
                if state["status"] != "starting" {
                    return Ok(());
                }
            }
            loop {
                {
                    let _control = control_lock(&dir)?;
                    if dir.join("cancel").exists() {
                        write_json(&dir.join("state.json"), &json!({"status":"cancelled"}))?;
                        drop(lock);
                        return Ok(());
                    }
                    if !inbox(&dir)?.iter().any(|i| i.phase == "queued") {
                        drop(lock);
                        return Ok(());
                    }
                }
                if let Err(error) = work(&dir).await {
                    let _control = control_lock(&dir)?;
                    // Only fixed labels may cross the worker boundary. Provider and
                    // configuration errors can contain sensitive data.
                    let step = error
                        .downcast_ref::<WorkerStep>()
                        .map(|step| step.0)
                        .unwrap_or("worker");
                    write_json(
                        &dir.join("state.json"),
                        &json!({"status":"failed","failure_step":step}),
                    )?;
                    let _ = event(
                        &dir,
                        "failed",
                        json!({"message":"worker failed; inspect configuration or checkpoint"}),
                    );
                    anyhow::bail!("background worker failed; inspect task state and checkpoint");
                }
                // Release worker ownership while still holding control, so send cannot
                // enqueue between the final empty check and worker shutdown.
                let _control = control_lock(&dir)?;
                let state: Value = serde_json::from_reader(File::open(dir.join("state.json"))?)?;
                if state["status"] != "idle" {
                    drop(lock);
                    return Ok(());
                }
                let handoff: Value = serde_json::from_reader(File::open(dir.join("report.json"))?)?;
                if matches!(
                    handoff["state"].as_str(),
                    Some("needs_input" | "ready_for_review" | "failed")
                ) || !inbox(&dir)?.iter().any(|i| i.phase == "queued")
                {
                    drop(lock);
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct WorkerStep(&'static str);
impl std::fmt::Display for WorkerStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

async fn work(dir: &Path) -> Result<()> {
    let _slot = worker_slot(&root()?)?;
    let task = read_task(dir)?;
    std::env::set_current_dir(&task.cwd)?;
    let args = cli::Cli::try_parse_from(&task.options)?;
    let mut config = args.load_config().context(WorkerStep("configuration"))?;
    if let Some(stage) = &task.objective {
        stage
            .restrict(&mut config, task.acceptance.is_some())
            .context(WorkerStep("policy"))?;
    } else {
        config.permission_mode = serde_json::from_value(json!(args.permission_mode))?;
    }
    if let Some(restrictions) = &task.model_restrictions {
        ensure!(
            !config
                .plugins
                .iter()
                .any(|plugin| plugin.trigger == config::HookTrigger::OnPermissionCheck),
            "Model-launched tasks cannot bypass permission-check hooks"
        );
        // Never allow later config changes to loosen a model-launched worker.
        config.managed_read_only = true;
        config.permission_mode = crate::permissions::PermissionMode::Plan;
        config.permissions.allow.clear();
        config.permissions.deny.extend(restrictions.deny.clone());
        config.permissions.ask.extend(restrictions.ask.clone());
        config.native_tool_filesystem_policy =
            crate::sandbox::NativeToolFilesystemPolicy::WorkspaceOnly;
        config.plugins.clear();
        config.mcp_servers.clear();
    }
    crate::command_sandbox::configure_child_environment(
        &config.environment,
        false,
        config
            .sensitive_environment_names()
            .into_iter()
            .chain(crate::secrets::load(&config)?),
        config.strip_agent_sockets,
    );
    let _writer = session::lock_session(&session::extract_session_id(&task.session))?;
    let (meta, messages) = session::load_session(&task.session)?;
    ensure!(
        meta.model_binding.as_ref() == Some(&task.binding),
        "Task session binding changed. Create a new task."
    );
    ensure!(
        task.objective.is_none() || messages.is_empty(),
        "Objective stages require a fresh session"
    );
    let resolved = config
        .resolve_binding(&task.binding)
        .context(WorkerStep("provider_binding"))?;
    ensure!(
        resolved.binding == task.binding,
        "task provider settings changed; create a new task"
    );
    let mut plugins = crate::plugin::PluginRegistry::new();
    for plugin in &config.plugins {
        plugins.add(Box::new(crate::plugin::CommandPlugin::new(
            &plugin.name,
            &plugin.command,
            &plugin.args,
            plugin.trigger.clone(),
        )));
    }
    let plugins = Arc::new(plugins);
    let mut engine = crate::build_engine(&config, &resolved, plugins.clone())
        .await
        .context(WorkerStep("provider_or_sandbox"))?;
    let mut system_prompt = crate::context::build_system_prompt_for_model(
        &resolved.binding.model,
        Some(&plugins),
        &config::HookTrigger::OnContextBuild,
        resolved.binding.provider_kind == config::ProviderKind::Anthropic,
        config.is_project_trusted(),
    )
    .await?;
    if task.structured_report {
        engine.enable_task_report();
        system_prompt.push_str(REPORT_INSTRUCTIONS);
    }
    if let Some(plan) = &task.acceptance {
        ensure!(
            task.model_restrictions.is_none(),
            "Read-only research workers cannot run acceptance checks"
        );
        system_prompt.push_str(&format!("\nAcceptance criteria: {:?}. The coordinator will run {:?} when you report ready_for_review. Address all criteria and identify any remaining manual review in your report.",plan.criteria,plan.checks));
    }
    engine.set_system_prompt(system_prompt);
    engine.set_messages(messages);
    engine
        .prepare_context_estimate(&tokio_util::sync::CancellationToken::new())
        .await?;
    engine.set_archive(session::load_archive(&task.session)?);
    engine.set_transcript_checkpoint(dir.join("checkpoint.json"));
    let input = {
        let _control = control_lock(dir)?;
        if dir.join("cancel").exists() {
            write_json(&dir.join("state.json"), &json!({"status":"cancelled"}))?;
            return Ok(());
        }
        let input = claim_input(dir)?;
        write_json(&dir.join("state.json"), &json!({"status":"running"}))?;
        input
    };
    let prompt = &input.prompt;
    event(
        dir,
        "turn_started",
        json!({"model":engine.model(),"input_id":input.id}),
    )?;
    let cancel = crate::shutdown::one_shot_cancellation_token()?;
    if dir.join("cancel").exists() {
        cancel.cancel();
    }
    let monitor_cancel = cancel.clone();
    let monitor_dir = dir.to_owned();
    let timeout = task.timeout;
    let monitor = tokio::spawn(async move {
        let deadline = Instant::now() + Duration::from_secs(timeout);
        loop {
            if monitor_dir.join("cancel").exists() || Instant::now() >= deadline {
                monitor_cancel.cancel();
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let baseline = if let Some(stage) = &task.objective {
        Some(
            stage
                .snapshot(&task)
                .context(WorkerStep("artifact_identity"))?,
        )
    } else {
        task.acceptance
            .as_ref()
            .and_then(|_| crate::checkpoint::PendingCheckpoint::capture().ok())
    };
    let turn_started = Instant::now();
    let mut next = prompt.clone();
    let mut attempts = Vec::new();
    let mut evidence = json!({"status":"not_run"});
    let (response, collected) = loop {
        let (tx, rx) = tokio::sync::mpsc::channel(256);
        let outcome = tokio::join!(
            engine.submit_streaming_as(
                &next,
                tx,
                cancel.clone(),
                (!attempts.is_empty()).then_some(crate::api::types::Origin::Harness)
            ),
            collect_events(dir.to_owned(), rx, cancel.clone())
        );
        let Some(plan) = &task.acceptance else {
            break outcome;
        };
        if outcome.0.is_err()
            || outcome.1.is_err()
            || cancel.is_cancelled()
            || !verification::ready(&engine)
        {
            break outcome;
        }
        if let Some(stage) = &task.objective {
            evidence = stage
                .verify(&task, dir, &input.id, &mut engine, &cancel)
                .await?;
            break outcome;
        }
        let (record, repair) = verification::run(
            dir,
            &input.id,
            plan,
            &mut engine,
            &cancel,
            attempts.len() as u8,
            None,
        )
        .await?;
        attempts.push(record.clone());
        let Some(message) = repair.filter(|_| !cancel.is_cancelled()) else {
            evidence = record;
            break outcome;
        };
        event(dir, "repair_started", json!({"attempt":attempts.len()}))?;
        next = message;
    };
    monitor.abort();
    session::save_engine(&task.session, &engine).inspect_err(|_| {
        let _ = session::write_engine_recovery(&task.session, &engine);
    })?;
    collected?;
    let completed = response.is_ok() && !cancel.is_cancelled();
    let result = if completed {
        crate::output::OneShotOutput::new("", engine.model(), &engine.cost)
    } else {
        crate::output::OneShotOutput::failed(
            engine.model(),
            &engine.cost,
            if cancel.is_cancelled() {
                "turn cancelled or deadline reached"
            } else {
                "turn failed"
            },
            engine.last_failure(),
        )
    };
    // Final response text is reconstructed from stream events, with retry resets.
    let mut value = serde_json::to_value(result)?;
    if completed {
        let text = final_text(dir)?;
        value["result"] = json!(text);
        value["outcome"]["result"] = value["result"].clone();
    }
    let handoff = if completed {
        report(task.structured_report, engine.task_report())
    } else {
        json!({"state":"failed", "summary":"Turn failed or was cancelled; inspect the original outcome", "advisory":true})
    };
    value["task_report"] = handoff.clone();
    value["input_id"] = json!(input.id);
    if task.objective.is_some() {
        value["duration_ms"] = json!(turn_started.elapsed().as_millis());
        value["provider_calls"] = json!(engine.cost.rounds);
    }
    if let Some(stage) = task
        .objective
        .as_ref()
        .filter(|_| task.acceptance.is_none())
    {
        if let Some((content_id, mut diff)) = baseline.and_then(|b| b.candidate(&stage.files).ok())
        {
            crate::secrets::current().scrub(&mut diff);
            value["candidate"] = json!({"content_id":content_id,"diff":diff});
        }
    } else if task.acceptance.is_some() {
        if cancel.is_cancelled() {
            evidence["status"] = json!("cancelled");
        }
        evidence["attempts"] = json!(attempts);
        evidence["input_id"] = json!(input.id);
        if task.objective.is_none() {
            evidence["diff"] = json!(baseline.and_then(|b| b.finish().ok()).map(|c| c.diff()));
        }
        value["verification"] = evidence;
    }
    write_json(&dir.join(format!("result-{}.json", input.id)), &value)?;
    write_json(&dir.join("result.json"), &value)?;
    if task.objective.is_some() {
        write_json(&dir.join("result-id.json"), &objective::digest(&value))?;
    }
    write_json(&dir.join("report.json"), &handoff)?;
    event(
        dir,
        if completed {
            "turn_completed"
        } else {
            "turn_failed"
        },
        json!({"usage":engine.cost.usage_summary()}),
    )?;
    let _control = control_lock(dir)?;
    write_json(
        &dir.join("state.json"),
        &json!({"status":if completed {"idle"} else if cancel.is_cancelled() {"cancelled"} else {"failed"}}),
    )?;
    // A crash between these writes leaves a claimed input, which recovery can
    // resolve explicitly, rather than a running state with no claimed input.
    finish_input(dir, &input.id)?;
    Ok(())
}

async fn collect_events(
    dir: PathBuf,
    mut rx: tokio::sync::mpsc::Receiver<StreamEvent>,
    cancel: CancellationToken,
) -> Result<()> {
    while let Some(item) = rx.recv().await {
        let (kind, data) = match item {
            StreamEvent::Text(text) => ("text", json!({"text":text})),
            StreamEvent::Retry(_) => ("retry", json!({})),
            StreamEvent::ModelRequest => ("model_request", json!({})),
            StreamEvent::ToolStart { name, .. } => ("tool_started", json!({"name":name})),
            StreamEvent::ToolFinished {
                index, is_error, ..
            } => ("tool_finished", json!({"index":index,"is_error":is_error})),
            StreamEvent::PermissionRequest { respond, .. } => {
                let _ = respond.send(crate::permissions::PermissionResponse::Deny);
                (
                    "permission_denied",
                    json!({"reason":"background task cannot prompt; configure permission rules explicitly"}),
                )
            }
            StreamEvent::Interrupted => ("interrupted", json!({})),
            StreamEvent::Error(_) => ("error", json!({"message":"engine reported an error"})),
            _ => continue,
        };
        if let Err(error) = event(&dir, kind, data) {
            cancel.cancel();
            return Err(error);
        }
    }
    Ok(())
}

fn final_text(dir: &Path) -> Result<String> {
    let mut text = String::new();
    let mut attempt_start = 0;
    for line in BufReader::new(File::open(dir.join("events.jsonl"))?).lines() {
        let event: Value = serde_json::from_str(&line?)?;
        match event["type"].as_str() {
            Some("turn_started" | "repair_started") => {
                text.clear();
                attempt_start = 0;
            }
            Some("model_request") => attempt_start = text.len(),
            Some("retry") => text.truncate(attempt_start),
            Some("text") => text.push_str(event["data"]["text"].as_str().unwrap_or_default()),
            _ => {}
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_lock_waits_for_a_concurrent_command() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let lock = control_lock(dir.path())?;
        let path = dir.path().to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let result = control_lock(&path);
            tx.send(result.is_ok()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(lock);
        assert!(rx.recv_timeout(Duration::from_secs(2))?);
        waiter.join().unwrap();
        Ok(())
    }

    #[test]
    fn inbox_claims_are_durable_and_never_automatically_replayed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let inputs = vec![
            Input {
                id: "a".into(),
                prompt: "first".into(),
                phase: "queued".into(),
            },
            Input {
                id: "b".into(),
                prompt: "second".into(),
                phase: "queued".into(),
            },
        ];
        save_inbox(dir.path(), &inputs)?;
        assert_eq!(claim_input(dir.path())?.id, "a");
        // Simulate a new worker opening persisted state after a crash.
        assert!(claim_input(dir.path()).is_err());
        assert_eq!(inbox(dir.path())?[1].phase, "queued");
        finish_input(dir.path(), "a")?;
        assert_eq!(claim_input(dir.path())?.id, "b");
        Ok(())
    }

    #[test]
    fn recovery_requires_exact_claim_and_preserves_queued_inputs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        save_inbox(
            dir.path(),
            &[
                Input {
                    id: "a".into(),
                    prompt: "first".into(),
                    phase: "claimed".into(),
                },
                Input {
                    id: "b".into(),
                    prompt: "second".into(),
                    phase: "queued".into(),
                },
            ],
        )?;
        assert!(abandon_interrupted(dir.path(), "b").is_err());
        assert_eq!(inbox(dir.path())?[0].phase, "claimed");
        abandon_interrupted(dir.path(), "a")?;
        let inputs = inbox(dir.path())?;
        assert_eq!(inputs[0].phase, "abandoned");
        assert_eq!(inputs[1].phase, "queued");
        assert_eq!(claim_input(dir.path())?.id, "b");
        Ok(())
    }

    #[test]
    fn legacy_pending_migration_cannot_duplicate_an_input() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write_json(
            &dir.path().join("pending.json"),
            &json!({"prompt":"legacy"}),
        )?;
        assert_eq!(claim_input(dir.path())?.prompt, "legacy");
        // A crash after committing the inbox but before deleting pending.json
        // must still treat inbox.json as authoritative.
        write_json(
            &dir.path().join("pending.json"),
            &json!({"prompt":"legacy"}),
        )?;
        assert!(claim_input(dir.path()).is_err());
        assert_eq!(inbox(dir.path())?.len(), 1);
        Ok(())
    }

    #[test]
    fn reports_require_a_typed_handoff_and_keep_neutral_mode() {
        assert_eq!(report(true, None)["missing_report"], true);
        assert_eq!(report(false, None)["state"], "waiting");
        let value: crate::tools::task_report::Report = serde_json::from_value(
            json!({"state":"needs_input","summary":"Need a target","question":"Which target?"}),
        )
        .unwrap();
        assert_eq!(report(true, Some(value))["question"], "Which target?");
    }

    #[test]
    fn recognizes_platform_lock_contention_without_masking_other_errors() {
        assert!(lock_is_contended(&fs2::lock_contended_error()));
        assert!(!lock_is_contended(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "permission denied",
        )));
        #[cfg(windows)]
        assert!(lock_is_contended(&std::io::Error::from_raw_os_error(33)));
    }

    #[test]
    fn lock_tracks_liveness_without_pid_reuse() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert!(!worker_active(dir.path())?);
        let lock = private_file(&dir.path().join("worker.lock"))?;
        FileExt::try_lock_exclusive(&lock)?;
        assert!(worker_active(dir.path())?);
        drop(lock);
        assert!(!worker_active(dir.path())?);
        Ok(())
    }

    #[test]
    fn worker_capacity_releases_slots_on_exit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut slots = Vec::new();
        for _ in 0..4 {
            slots.push(worker_slot(root.path())?);
        }
        assert!(worker_slot(root.path()).is_err());
        slots.pop();
        assert!(worker_slot(root.path()).is_ok());
        Ok(())
    }

    #[test]
    fn output_resets_on_retry_and_followup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        event(dir.path(), "text", json!({"text":"old turn"}))?;
        event(dir.path(), "turn_started", json!({}))?;
        event(dir.path(), "text", json!({"text":"prior round "}))?;
        event(dir.path(), "model_request", json!({}))?;
        event(dir.path(), "text", json!({"text":"rejected"}))?;
        event(dir.path(), "retry", json!({}))?;
        event(dir.path(), "text", json!({"text":"accepted"}))?;
        assert_eq!(final_text(dir.path())?, "prior round accepted");
        Ok(())
    }

    #[tokio::test]
    async fn background_permissions_are_denied() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let (respond, response) = tokio::sync::oneshot::channel();
        tx.send(StreamEvent::PermissionRequest {
            tool_name: "Bash".into(),
            summary: "test".into(),
            diff: None,
            input: json!({}),
            respond,
        })
        .await?;
        drop(tx);
        collect_events(dir.path().to_owned(), rx, CancellationToken::new()).await?;
        assert_eq!(
            response.await?,
            crate::permissions::PermissionResponse::Deny
        );
        Ok(())
    }

    #[test]
    fn rejects_non_exact_ids() {
        for id in ["../outside", "", "short", "/tmp/a"] {
            assert!(task_dir(id).is_err());
        }
    }

    #[test]
    fn parses_task_commands_and_bounds() {
        assert!(cli::Cli::try_parse_from([
            "claux",
            "task",
            "start",
            "hello",
            "--worktree",
            "--model",
            "test"
        ])
        .is_ok());
        assert!(
            cli::Cli::try_parse_from(["claux", "task", "start", "hello", "--timeout", "0"])
                .is_err()
        );
    }
}
