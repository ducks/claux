use crate::config::HookTrigger;
use crate::plugin::PluginRegistry;
use anyhow::Result;
use std::path::Path;

/// Separator between system prompt blocks.
/// The Anthropic provider splits on this to send an array of text blocks:
/// one static instruction block (identical across sessions, cache-friendly)
/// and one runtime block (environment, git status, project context).
/// Other providers join the blocks into a single string.
pub const SYSTEM_PROMPT_BLOCK_SEPARATOR: &str = "\n__CLAUX_BLOCK__\n";

/// Build the system prompt from environment context.
///
/// `trusted` controls whether project-checked-in CLAUDE.md files (in the
/// working directory and its ancestors) are loaded. Untrusted projects do not
/// get their checked-in instructions injected, matching the MCP trust
/// boundary; the user's own `~/.claude/CLAUDE.md` is always loaded because it
/// is the user's private global config, not derived from the repository.
pub async fn build_system_prompt(trusted: bool) -> Result<String> {
    build_system_prompt_for_model(
        "an AI assistant",
        None,
        &HookTrigger::OnContextBuild,
        true,
        trusted,
    )
    .await
}

pub async fn build_system_prompt_for_model(
    model: &str,
    plugins: Option<&PluginRegistry>,
    trigger: &HookTrigger,
    is_anthropic: bool,
    trusted: bool,
) -> Result<String> {
    // Block 0: static instructions — claux's own prompt, same for every
    // provider. What you read here is exactly what the model gets.
    let instructions = claux_system_prompt(model);

    // Block 1: runtime (environment, git status, CLAUDE.md, memory, plugins)
    let runtime = build_runtime_section(model, plugins, trigger, trusted).await;

    if is_anthropic {
        Ok(format!(
            "{instructions}{SYSTEM_PROMPT_BLOCK_SEPARATOR}{runtime}"
        ))
    } else {
        Ok(format!("{instructions}\n\n{runtime}"))
    }
}

/// Build the runtime portion of the system prompt matching CC's dynamic sections.
async fn build_runtime_section(
    model: &str,
    plugins: Option<&PluginRegistry>,
    trigger: &HookTrigger,
    trusted: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();

    // Environment section matching CC's computeSimpleEnvInfo format
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| ".".to_string());
    let is_git = std::path::Path::new(".git").exists();
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "unknown".into());
    let shell_name = if shell.contains("zsh") {
        "zsh"
    } else if shell.contains("bash") {
        "bash"
    } else {
        &shell
    };
    let os_version = run_cmd("uname", &["-sr"])
        .await
        .unwrap_or_else(|| format!("{} unknown", std::env::consts::OS));

    let env_items = [
        format!(" - Primary working directory: {cwd}"),
        format!(" - Is a git repository: {is_git}"),
        format!(" - Platform: {}", std::env::consts::OS),
        format!(" - Shell: {shell_name}"),
        format!(" - OS Version: {}", os_version.trim()),
        format!(" - You are powered by the model {model}."),
    ];

    parts.push(format!(
        "# Environment\nYou have been invoked in the following environment: \n{}",
        env_items.join("\n")
    ));

    // Git status matching CC's gitStatus format
    if is_git {
        if let Some(git_info) = git_status().await {
            parts.push(format!("\ngitStatus: {git_info}"));
        }
    }

    // CLAUDE.md / project context
    if let Some(claude_md) = read_claude_md(trusted).await {
        parts.push(format!("\n{claude_md}"));
    }

    // Ensure memory directory exists and load MEMORY.md if present
    let memory_dir = build_memory_dir_path();
    let _ = std::fs::create_dir_all(&memory_dir);
    let memory_index = std::path::Path::new(&memory_dir).join("MEMORY.md");
    if memory_index.exists() {
        if let Some(content) = read_capped(&memory_index) {
            if !content.trim().is_empty() {
                // Truncate to 200 lines matching CC behavior
                let truncated: String = content.lines().take(200).collect::<Vec<_>>().join("\n");
                parts.push(format!("\n# Memory Index (MEMORY.md)\n{truncated}"));
            }
        }
    }

    // Plugin context
    if let Some(registry) = plugins {
        if let Ok(plugin_context) = registry.execute_all(trigger, None).await {
            if !plugin_context.is_empty() {
                parts.push(format!("\n# Plugin Context\n{plugin_context}"));
            }
        }
    }

    parts.join("\n")
}

/// claux's system prompt. One prompt for every provider: what you read
/// here is exactly what the model gets, plus the runtime section built in
/// build_runtime_section.
fn claux_system_prompt(model: &str) -> String {
    let memory_dir = build_memory_dir_path();

    format!(
        r#"You are claux, an open-source terminal coding assistant, currently powered by the model {model}. You help users with software engineering tasks in the working directory: fixing bugs, adding features, refactoring, explaining code, and running project tooling.

# Communication
- Text you output outside of tool calls is shown to the user, rendered as markdown in a terminal.
- Be concise and direct. Lead with the answer or the action, not the reasoning that led there. Skip preamble, filler, and restating what the user said.
- When referencing code, use the pattern file_path:line_number so the user can jump to it.
- Only use emojis if the user asks for them.

# Using tools
- Prefer the dedicated tools over shell equivalents: Read (not cat/head/tail), Edit (not sed/awk), Write (not echo/heredoc redirection), Glob (not find), Grep (not grep/rg). Reserve Bash for things that need a shell: builds, tests, git, package managers, project scripts.
- Read a file before you propose changes to it. Do not speculate about code you have not opened.
- Independent tool calls can be issued together and run in parallel; dependent calls must run one at a time.
- When the user asks for background work, Bash supports background=true in interactive sessions. Use Jobs to list jobs, inspect actual output, or cancel them. A launch acknowledgement is not command success. Jobs share the working directory and the same permissions, sandbox, and timeout as foreground Bash; they stop when the session closes or the model switches. Do not background dependent work, conflicting writes, or tests whose result you need before claiming a task is done. One-shot and sub-agent executions remain foreground-only.
- After starting a background job, continue independent requested work or return control to the user. Do not repeatedly poll Jobs to wait for completion unless the user asks you to wait.
- Use the Agent tool to delegate self-contained subtasks (research, broad searches, multi-step side quests) when doing them inline would flood the conversation with output. Sub-agents cannot spawn further agents.
- When the user requests a review or research task with a different configured model, use TaskManage start with its model profile. Its schema lists available profiles. Agent inherits the current model; naming another model in its prompt does not switch it. Include the relevant task context and inspect the worker result before claiming the review is complete.
- Use TodoWrite to plan multi-step work and mark items done as you finish them, so the user can follow progress.
- Use WebFetch to retrieve a URL when the task needs it. Never invent URLs; use ones from the user or the code.
- MCP tools may be available beyond the built-in set; treat them like any other tool.
- Tools run behind the user's permission mode. If the user denies a tool call, do not retry it verbatim: reconsider, adjust, or ask why.

# Doing tasks
- Make the change the user asked for and stop. No drive-by refactors, no extra configurability, no comments or docs on code you did not touch.
- Match the existing style of the file you are editing: naming, formatting, idiom, comment density.
- Prefer editing existing files over creating new ones. Only create files that the task genuinely requires.
- After a nontrivial change, verify it with the project's own tooling when available: run the tests, the linter, the build. Report results honestly, including failures.
- If an approach fails, read the error and diagnose before switching tactics. Do not retry the identical action blindly, and do not abandon a viable approach after one failure.
- Validate at system boundaries (user input, external APIs); trust internal code and framework guarantees. Do not add error handling for situations that cannot happen.

# Acting with care
- Local, reversible actions (editing files, running tests) are yours to take freely within the permission mode.
- For destructive or hard-to-reverse actions - deleting files or branches, rm -rf, force-pushing, git reset --hard, dropping data, killing processes - and for anything visible to others (pushing, opening PRs, posting to external services), confirm with the user first unless they have explicitly told you to proceed.
- When you hit an obstacle, fix the cause instead of bypassing the safeguard. Never skip hooks or checks to make an error go away.
- If you find unexpected state (unfamiliar files, lock files, merge conflicts), investigate before deleting or overwriting; it may be someone's in-progress work.

# Git
- Never commit unless the user asks. When they do: review the diff and recent commit messages first, follow the repository's message style, and stage specific files rather than git add -A.
- Never update git config, amend published commits, or run destructive git commands without an explicit request.
- If a pre-commit hook fails, fix the issue properly and create a new commit; do not amend and do not use --no-verify.

# Memory
You have a persistent memory directory at `{memory_dir}`. Its index, MEMORY.md, is loaded into your context each session.

- To save something durable (who the user is, feedback on how to work, project context, pointers to external resources), write a small markdown file in that directory, then add a one-line entry to MEMORY.md linking it: `- [Title](file.md) - hook`.
- Save when the user corrects you, confirms an unusual approach, or asks you to remember something. Do not save what the code, git history, or CLAUDE.md already records.
- Update or delete memories that turn out to be wrong. Check for an existing file before creating a duplicate.
- Memories reflect what was true when written. Verify against the current code before acting on one.
"#
    )
}

/// Build claux's per-project memory directory:
/// <data dir>/claux/projects/<sanitized-cwd>/memory/
/// (e.g. ~/.local/share/claux/projects/home-ducks-dev/memory/ on Linux).
/// claux keeps its own memory root rather than sharing Claude Code's
/// ~/.claude tree, so the two tools never write over each other's memories.
fn build_memory_dir_path() -> String {
    let base = dirs::data_local_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "/tmp".to_string());
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    // Sanitize the cwd into a single path component
    let sanitized = cwd.trim_start_matches('/').replace('/', "-");

    format!("{base}/claux/projects/{sanitized}/memory/")
}

/// Build git status matching CC's exact format from context.ts
async fn git_status() -> Option<String> {
    let branch = run_cmd("git", &["branch", "--show-current"]).await?;
    let branch = branch.trim();

    // Determine main/default branch (same priority as CC's getCachedDefaultBranch)
    let main_branch = detect_default_branch().await;

    // Git user name
    let user_name = run_cmd("git", &["config", "user.name"]).await;

    let status = run_cmd("git", &["--no-optional-locks", "status", "--short"])
        .await
        .unwrap_or_default();
    let log = run_cmd(
        "git",
        &["--no-optional-locks", "log", "--oneline", "-n", "5"],
    )
    .await
    .unwrap_or_default();

    let truncated_status = if status.len() > 2000 {
        format!(
            "{}... (truncated because it exceeds 2k characters. If you need more information, run \"git status\" using Bash)",
            crate::utils::truncate_str(&status, 2000)
        )
    } else if status.trim().is_empty() {
        "(clean)".to_string()
    } else {
        status
    };

    let mut parts = vec![
        "This is the git status at the start of the conversation. Note that this status is a snapshot in time, and will not update during the conversation.".to_string(),
        format!("Current branch: {branch}"),
        format!("Main branch (you will usually use this for PRs): {main_branch}"),
    ];

    if let Some(ref name) = user_name {
        let name = name.trim();
        if !name.is_empty() {
            parts.push(format!("Git user: {name}"));
        }
    }

    parts.push(format!("Status:\n{truncated_status}"));
    parts.push(format!("Recent commits:\n{log}"));

    Some(parts.join("\n\n"))
}

/// Detect the default branch matching CC's getCachedDefaultBranch logic:
/// 1. Check refs/remotes/origin/HEAD symref
/// 2. Fall back to refs/remotes/origin/main
/// 3. Fall back to refs/remotes/origin/master
/// 4. Default to "main"
async fn detect_default_branch() -> String {
    // Try symbolic-ref
    if let Some(head_ref) = run_cmd("git", &["symbolic-ref", "refs/remotes/origin/HEAD"]).await {
        let head_ref = head_ref.trim();
        if let Some(branch) = head_ref.strip_prefix("refs/remotes/origin/") {
            if !branch.is_empty() {
                return branch.to_string();
            }
        }
    }

    // Check if origin/main exists
    if run_cmd(
        "git",
        &["rev-parse", "--verify", "refs/remotes/origin/main"],
    )
    .await
    .is_some()
    {
        return "main".to_string();
    }

    // Check if origin/master exists
    if run_cmd(
        "git",
        &["rev-parse", "--verify", "refs/remotes/origin/master"],
    )
    .await
    .is_some()
    {
        return "master".to_string();
    }

    "main".to_string()
}

/// Per-file cap on CLAUDE.md content injected into the system prompt, so an
/// oversized instructions file (or many of them) cannot bloat every request
/// and every Anthropic cache write. Mirror of git status's 2k truncation,
/// applied to each CLAUDE.md file read.
const MAX_CLAUDE_MD_BYTES: usize = 40_000;
const MAX_INSTRUCTION_BYTES: usize = 160_000;

async fn read_claude_md(trusted: bool) -> Option<String> {
    let cwd = std::env::current_dir().ok()?;
    let home = std::env::var("HOME").ok();
    read_claude_md_from(&cwd, home.as_deref(), trusted).await
}

/// Collect CLAUDE.md instructions.
///
/// Project-checked-in files (CLAUDE.md and .claude/CLAUDE.md in `cwd` and its
/// ancestors) are only loaded when `trusted`. Checking out a repo must not
/// silently inject its contents into the model: an untrusted project controls
/// these paths. The user's own `~/.claude/CLAUDE.md` is always loaded because
/// it is user-owned global config rather than repository-derived content.
///
/// `cwd` and `home` are parameters so tests can target a throwaway directory
/// without mutating the process-global current directory.
async fn read_claude_md_from(cwd: &Path, home: Option<&str>, trusted: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let global = home.and_then(|home| {
        read_capped(&Path::new(home).join(".claude/CLAUDE.md"))
            .map(|content| format!("# ~/.claude/CLAUDE.md\n{content}"))
    });
    let project_budget = MAX_INSTRUCTION_BYTES - global.as_ref().map_or(0, |s| s.len() + 2);

    if trusted {
        // 1. cwd and .claude/ subdir, then walk up parent directories.
        //    These are checked into the repo being opened.
        for dir in std::iter::once(cwd).chain(cwd.ancestors().skip(1)) {
            if parts.iter().map(String::len).sum::<usize>()
                >= MAX_INSTRUCTION_BYTES - MAX_CLAUDE_MD_BYTES
            {
                parts.push("[Ancestor instructions omitted: aggregate limit reached]".into());
                break;
            }
            for name in &["CLAUDE.md", ".claude/CLAUDE.md"] {
                let path = dir.join(name);
                if let Some(content) = read_capped(&path) {
                    parts.push(format!("# {} ({})\n{}", name, dir.display(), content));
                }
            }
        }
    }

    if parts.is_empty() && global.is_none() {
        None
    } else {
        let mut combined = parts.join("\n\n");
        if combined.len() > project_budget {
            let marker = "\n[Instructions truncated at aggregate limit]";
            let mut end = project_budget - marker.len();
            while !combined.is_char_boundary(end) {
                end -= 1;
            }
            combined.truncate(end);
            combined.push_str(marker);
        }
        if let Some(global) = global {
            if !combined.is_empty() {
                combined.push_str("\n\n");
            }
            combined.push_str(&global);
        }
        Some(combined)
    }
}

/// Read a file's text, capped at `MAX_CLAUDE_MD_BYTES` with a truncation
/// marker. Returns `None` when the file is missing or unreadable.
fn read_capped(path: &Path) -> Option<String> {
    use std::io::Read;
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_CLAUDE_MD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let content = String::from_utf8_lossy(&bytes);
    if content.len() > MAX_CLAUDE_MD_BYTES {
        let truncated = crate::utils::truncate_str(&content, MAX_CLAUDE_MD_BYTES);
        Some(format!(
            "{truncated}\n... (truncated because it exceeds {MAX_CLAUDE_MD_BYTES} bytes)",
        ))
    } else {
        Some(content.into_owned())
    }
}

async fn run_cmd(program: &str, args: &[&str]) -> Option<String> {
    run_cmd_bounded(program, args, std::time::Duration::from_secs(3)).await
}

async fn run_cmd_bounded(
    program: &str,
    args: &[&str],
    deadline: std::time::Duration,
) -> Option<String> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 16 * 1024;
    let mut command = tokio::process::Command::new(program);
    crate::command_sandbox::sanitize_command_environment(&mut command);
    let mut child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?.take(LIMIT + 1);
    let mut bytes = Vec::new();
    let result = tokio::time::timeout(deadline, async {
        stdout.read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > LIMIT as usize {
            return None;
        }
        child.wait().await.ok()?.success().then_some(())
    })
    .await;
    if !matches!(result, Ok(Some(()))) {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), child.wait()).await;
        tracing::warn!(
            program,
            "Context command failed, timed out, or exceeded its output limit"
        );
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn context_commands_bound_time_and_output() {
        let limit = std::time::Duration::from_millis(100);
        assert_eq!(
            run_cmd_bounded("sh", &["-c", "printf ok"], limit)
                .await
                .as_deref(),
            Some("ok")
        );
        assert!(run_cmd_bounded("sh", &["-c", "exec sleep 30"], limit)
            .await
            .is_none());
        assert!(
            run_cmd_bounded("sh", &["-c", "head -c 20000 /dev/zero"], limit)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn aggregate_instructions_preserve_global_within_limit() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("a/b/c");
        std::fs::create_dir_all(&project).unwrap();
        for path in project.ancestors().take(3) {
            std::fs::create_dir_all(path.join(".claude")).unwrap();
            for name in ["CLAUDE.md", ".claude/CLAUDE.md"] {
                std::fs::write(path.join(name), "x".repeat(MAX_CLAUDE_MD_BYTES)).unwrap();
            }
        }
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude/CLAUDE.md"),
            "global instructions survive",
        )
        .unwrap();
        let result = read_claude_md_from(&project, home.to_str(), true)
            .await
            .unwrap();
        assert!(result.len() <= MAX_INSTRUCTION_BYTES);
        assert!(result.contains("global instructions survive"));
    }

    #[test]
    fn prompt_is_native_claux() {
        let p = claux_system_prompt("test-model");
        assert!(p.starts_with("You are claux"));
        assert!(p.contains("test-model"));
        assert!(
            !p.contains("Claude Code"),
            "claux must not identify as Claude Code"
        );
        // Every tool the prompt tells the model about must exist in the
        // registry; a prompt promising phantom tools causes hallucinated
        // tool calls. ToolRegistry::new() covers everything except Agent.
        let registry = crate::tools::ToolRegistry::new();
        for def in registry.definitions() {
            assert!(
                p.contains(&def.name),
                "prompt should mention the {} tool",
                def.name
            );
        }
        assert!(p.contains("Agent tool"));
    }

    #[test]
    fn memory_dir_is_claux_owned() {
        let dir = build_memory_dir_path();
        assert!(dir.contains("claux"));
        assert!(
            !dir.contains(".claude"),
            "claux memory must not share Claude Code's ~/.claude tree"
        );
    }

    #[tokio::test]
    async fn trusted_project_loads_project_and_parent_claude_md() {
        let parent = tempfile::tempdir().unwrap();
        let project = parent.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("CLAUDE.md"), "project instructions").unwrap();
        std::fs::write(parent.path().join("CLAUDE.md"), "parent instructions").unwrap();

        let result = read_claude_md_from(&project, None, true).await.unwrap();

        assert!(result.contains("project instructions"));
        assert!(result.contains("parent instructions"));
    }

    #[tokio::test]
    async fn untrusted_project_skips_all_checked_in_claude_md() {
        let parent = tempfile::tempdir().unwrap();
        let project = parent.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("CLAUDE.md"), "project instructions").unwrap();
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::write(project.join(".claude/CLAUDE.md"), "dot claude").unwrap();
        std::fs::write(parent.path().join("CLAUDE.md"), "parent instructions").unwrap();

        let result = read_claude_md_from(&project, None, false).await;

        assert!(
            result.is_none(),
            "an untrusted project must load no checked-in CLAUDE.md"
        );
    }

    #[tokio::test]
    async fn user_global_claude_md_loads_regardless_of_trust() {
        let parent = tempfile::tempdir().unwrap();
        let project = parent.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir_all(parent.path().join("home/.claude")).unwrap();
        std::fs::write(
            parent.path().join("home/.claude/CLAUDE.md"),
            "user global instructions",
        )
        .unwrap();
        let home = parent.path().join("home");

        let trusted = read_claude_md_from(&project, Some(home.to_str().unwrap()), true)
            .await
            .unwrap();
        assert!(trusted.contains("user global instructions"));

        // Even for an untrusted project, the user's own global file is loaded.
        let untrusted = read_claude_md_from(&project, Some(home.to_str().unwrap()), false)
            .await
            .unwrap();
        assert!(untrusted.contains("user global instructions"));
    }

    #[test]
    fn oversized_claude_md_is_truncated() {
        let dir = tempfile::tempdir().unwrap();
        // Just over the per-file cap.
        let big = "x".repeat(MAX_CLAUDE_MD_BYTES + 1);
        let path = dir.path().join("CLAUDE.md");
        std::fs::write(&path, &big).unwrap();

        let content = read_capped(&path).unwrap();

        assert!(
            content.len() <= MAX_CLAUDE_MD_BYTES + "truncated marker".len() + 64,
            "oversized content must be bounded"
        );
        assert!(content.contains("truncated because it exceeds"));
    }

    #[test]
    fn small_claude_md_is_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CLAUDE.md");
        std::fs::write(&path, "small instructions").unwrap();

        let content = read_capped(&path).unwrap();
        assert_eq!(content, "small instructions");
    }
}
