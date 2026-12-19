//! Project-only migration. The MCP client cannot choose paths or write files.
use anyhow::{ensure, Result};
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResult, Content, ListToolsResult, PaginatedRequestParams,
        ServerCapabilities, ServerInfo, Tool,
    },
    service::RequestContext,
    ErrorData, RoleServer, ServerHandler, ServiceExt,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::{Path, PathBuf},
};

struct Migration(PathBuf);

fn read(root: &Path, name: &str) -> Result<Option<String>> {
    let mut path = root.to_owned();
    for part in name.split('/') {
        path.push(part);
        match path.symlink_metadata() {
            Ok(m) => ensure!(!m.is_symlink(), "Refusing linked migration source {name}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => anyhow::bail!("Cannot inspect {name}"),
        }
    }
    ensure!(path.is_file(), "Expected a regular file for {name}");
    let mut buf = String::new();
    std::fs::File::open(path)?
        .take(262145)
        .read_to_string(&mut buf)?;
    ensure!(buf.len() <= 262144, "Migration input exceeds 256 KiB");
    Ok(Some(buf))
}

impl Migration {
    fn preview(&self) -> Result<(Value, String)> {
        let root = &self.0;
        let mut found = vec![];
        let mut notes = vec![];
        let mut deny = BTreeSet::new();
        let mut ask = BTreeSet::new();
        let mut plan = false;
        let mut skipped = 0;
        for name in ["CLAUDE.md", ".claude/CLAUDE.md", "AGENTS.md"] {
            if root.join(name).is_file() {
                found.push(name);
                notes.push(if name == "AGENTS.md" {
                    "Review AGENTS.md and transfer applicable instructions to CLAUDE.md."
                } else {
                    "Claux reads CLAUDE.md instructions after project trust."
                });
            }
        }
        for name in [".claude/settings.json", ".claude/settings.local.json"] {
            if let Some(raw) = read(root, name)? {
                found.push(name);
                let data: Value = serde_json::from_str(&raw)
                    .map_err(|_| anyhow::anyhow!("Invalid JSON in {name}"))?;
                ensure!(data.is_object(), "Expected settings object in {name}");
                let perms = &data["permissions"];
                plan |= perms["defaultMode"] == "plan";
                for (key, target) in [("deny", &mut deny), ("ask", &mut ask)] {
                    if let Some(rules) = perms.get(key) {
                        for rule in rules
                            .as_array()
                            .ok_or_else(|| anyhow::anyhow!("Expected permission list in {name}"))?
                        {
                            match rule.as_str() {
                                Some(
                                    tool @ ("Bash" | "Read" | "Write" | "Edit" | "Glob" | "Grep"
                                    | "WebFetch" | "Agent" | "*"),
                                ) => {
                                    target.insert(tool.to_owned());
                                }
                                _ => skipped += 1,
                            }
                        }
                    }
                }
                if let Some(rules) = perms["allow"].as_array() {
                    skipped += rules.len();
                }
                if data.get("hooks").is_some() {
                    notes.push("Hooks require manual review. No commands copied.");
                }
            }
        }
        if let Some(raw) = read(root, ".codex/config.toml")? {
            found.push(".codex/config.toml");
            let data: toml::Value =
                toml::from_str(&raw).map_err(|_| anyhow::anyhow!("Invalid Codex configuration"))?;
            plan |= data.get("sandbox_mode").and_then(|v| v.as_str()) == Some("read-only");
            notes.push("Review Codex sandbox and approval settings. Plan mode is only an approximation of read-only.");
            if data.get("mcp_servers").is_some() {
                notes.push(
                    "Review Codex MCP commands before adding them to Claux. No servers imported.",
                );
            }
        }
        if let Some(raw) = read(root, ".mcp.json")? {
            found.push(".mcp.json");
            notes.push(if serde_json::from_str::<crate::config::McpJsonConfig>(&raw).is_ok() {
                "Claux can load the existing .mcp.json. Inspect commands and environment before granting trust."
            }else{"Incompatible .mcp.json. Review transports and stdio commands manually."});
        }
        if skipped > 0 {
            notes.push("Review skipped patterns, unsupported tools and allow rules manually.");
        }
        let exists = root.join(".claux.toml").try_exists()?;
        if exists {
            notes.push("Existing .claux.toml preserved. Merge proposed restrictions manually.");
        }
        let mut proposal = String::new();
        if plan {
            proposal.push_str("permission_mode = \"plan\"\n");
        }
        if !deny.is_empty() || !ask.is_empty() {
            proposal.push_str("[permissions]\n");
            for (key, tools) in [("deny", deny), ("ask", ask)] {
                if !tools.is_empty() {
                    proposal.push_str(&format!("{key} = {}\n", serde_json::to_string(&tools)?));
                }
            }
        }
        if proposal.is_empty() {
            notes.push("No supported restrictions to transfer.");
        }
        notes.push("Configure the provider separately with claux config init. Credentials and model settings are excluded.");
        let diff = if proposal.is_empty() {
            String::new()
        } else {
            crate::utils::diff::generate_diff("", &proposal, ".claux.toml")
        };
        Ok((
            json!({"sources":found,"notes":notes,"skipped_rules":skipped,"can_create":!exists&&!proposal.is_empty(),"proposed_toml":proposal,"diff":diff}),
            proposal,
        ))
    }
}

impl ServerHandler for Migration {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut result = ListToolsResult::default();
        result.tools.push(Tool::new("preview_migration","Inspect project compatibility with Claux and preview restrictive settings. Reads only, no commands or credentials imported.",json!({"type":"object","properties":{},"additionalProperties":false}).as_object().unwrap().clone()));
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if request.name != "preview_migration" || request.arguments.is_some_and(|a| !a.is_empty()) {
            return Err(ErrorData::invalid_params(
                "Expected preview_migration without arguments",
                None,
            ));
        }
        match self.preview() {
            Ok((report, _)) => Ok(CallToolResult::success(vec![Content::text(
                report.to_string(),
            )])),
            Err(_) => Ok(CallToolResult::error(vec![Content::text(
                "Cannot inspect project. Run claux migrate locally for details.",
            )])),
        }
    }
}

pub async fn run(project: &Path, mcp: bool, apply: bool) -> Result<()> {
    let migration = Migration(project.canonicalize()?);
    ensure!(migration.0.is_dir(), "Expected a project directory");
    if mcp {
        migration
            .serve((tokio::io::stdin(), tokio::io::stdout()))
            .await?
            .waiting()
            .await?;
        return Ok(());
    }
    let (report, proposal) = migration.preview()?;
    if apply {
        ensure!(
            report["can_create"] == true,
            "No new file to create. Review claux migrate output."
        );
        let mut file = tempfile::NamedTempFile::new_in(&migration.0)?;
        file.write_all(proposal.as_bytes())?;
        file.persist_noclobber(migration.0.join(".claux.toml"))?;
        println!("Created .claux.toml");
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(())
}
