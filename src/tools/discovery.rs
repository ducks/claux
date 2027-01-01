//! Schema visibility is independent of authorization. The normal dispatcher
//! checks every MCP invocation, including exact names supplied from history.
use super::ToolRegistry;
use crate::api::ToolDefinition;
use crate::config::ToolDiscovery;
use crate::permissions::{PermissionChecker, PermissionResult};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_ACTIVE: usize = 16;
const MAX_MATCHES: usize = 5;

#[derive(Default)]
pub(super) struct Catalog {
    mode: Option<ToolDiscovery>,
    entries: BTreeMap<String, String>,
    servers: BTreeSet<String>,
    active: VecDeque<String>,
    deferred: bool,
}

impl Catalog {
    pub(super) fn visible(&self, name: &str) -> bool {
        self.mode.is_none()
            || (self.entries.contains_key(name)
                && (!self.deferred || self.active.iter().any(|n| n == name)))
    }

    pub(super) fn definition(&self) -> Option<ToolDefinition> {
        if !self.deferred {
            return None;
        }
        let names = self
            .servers
            .iter()
            .take(12)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        Some(ToolDefinition {
            name: "ToolSearch".into(),
            description: format!("Search {} connected MCP tools by keywords or exact name. Up to five matching schemas become available next round. Activation grants no permissions. Servers include {names}.",self.entries.len()),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "query":{"type":"string","maxLength":256},
                    "page":{"type":"integer","minimum":1}
                },
                "required":["query"],"additionalProperties":false
            }),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    page: Option<usize>,
}

impl ToolRegistry {
    pub(crate) fn configure_discovery(
        &mut self,
        mode: ToolDiscovery,
        permissions: &PermissionChecker,
    ) {
        self.discovery.mode = Some(mode);
        self.rebuild_catalog(permissions);
    }

    pub(crate) fn rebuild_catalog(&mut self, permissions: &PermissionChecker) {
        let Some(mode) = self.discovery.mode else {
            return;
        };
        let allowed = |name: &str| {
            !matches!(
                permissions.check(name, &Value::Null, true),
                PermissionResult::Deny(_)
            )
        };
        let mut bytes = 0usize;
        let mut entries = BTreeMap::new();
        self.discovery.servers.clear();
        for tool in &self.tools {
            let Some(server) = tool.mcp_server() else {
                continue;
            };
            if !allowed(tool.name()) {
                continue;
            }
            self.discovery.servers.insert(server.to_owned());
            let mut description = tool.description().to_owned();
            crate::secrets::current().scrub(&mut description);
            bytes += tool.name().len() + description.len() + tool.input_schema().to_string().len();
            entries.insert(tool.name().to_owned(), description);
        }
        let deferred = !entries.is_empty()
            && allowed("ToolSearch")
            && match mode {
                ToolDiscovery::Eager => false,
                ToolDiscovery::Deferred => true,
                ToolDiscovery::Auto => entries.len() > 24 || bytes > 32 * 1024,
            };
        self.discovery
            .active
            .retain(|n| deferred && entries.contains_key(n));
        self.discovery.entries = entries;
        self.discovery.deferred = deferred;
    }

    pub(crate) fn reset_discovery(&mut self, permissions: &PermissionChecker) {
        self.discovery.active.clear();
        self.rebuild_catalog(permissions);
    }

    pub(crate) fn is_context_tool(&self, name: &str) -> bool {
        (name == "ToolSearch" && self.discovery.deferred) || (name == "Recall" && self.recall)
    }

    pub(crate) fn catalog_status(&self) -> String {
        let catalog = &self.discovery;
        let mut text = format!(
            "MCP catalog · {} available · {}",
            catalog.entries.len(),
            if catalog.deferred {
                "deferred"
            } else {
                "eager"
            }
        );
        for name in catalog.entries.keys() {
            text.push_str(if catalog.visible(name) {
                "\nactive    "
            } else {
                "\ndeferred  "
            });
            text.push_str(name);
        }
        text
    }

    pub(crate) fn discover(&mut self, input: Value) -> Result<(String, bool)> {
        let Search { query, page } = serde_json::from_value(input)?;
        let input_name = query.trim();
        let query = input_name.to_lowercase();
        ensure!(
            !query.is_empty() && query.len() <= 256,
            "Supply 1–256 bytes of search terms"
        );
        let catalog = &mut self.discovery;
        let exact = catalog.entries.contains_key(input_name);
        let terms = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect::<BTreeSet<_>>();
        ensure!(
            exact || (!terms.is_empty() && terms.len() <= 16),
            "Use an exact exposed name or 1–16 keywords"
        );
        let mut ranked = Vec::new();
        let suffix = format!("__{query}");
        for (name, description) in &catalog.entries {
            if exact && name != input_name {
                continue;
            }
            let normalized = name.to_lowercase();
            let desc = description.to_lowercase();
            let mut score = if normalized == query {
                1000
            } else if normalized.ends_with(&suffix) {
                500
            } else {
                0
            };
            for term in &terms {
                score += if normalized.split(['_', '-']).any(|part| part == *term) {
                    10
                } else if normalized.contains(term) {
                    5
                } else if desc.contains(term) {
                    1
                } else {
                    0
                };
            }
            if score > 0 {
                ranked.push((std::cmp::Reverse(score), name, description));
            }
        }
        ranked.sort_unstable();
        if ranked.is_empty() {
            return Ok((
                "No matching MCP tools. Try a server name or fewer keywords.".into(),
                false,
            ));
        }
        let pages = ranked.len().div_ceil(MAX_MATCHES);
        let page = page.unwrap_or(1);
        ensure!(
            (1..=pages).contains(&page),
            "Choose a page from 1 to {pages}"
        );
        let before = catalog.active.iter().cloned().collect::<BTreeSet<_>>();
        let mut result = Vec::new();
        for (_, name, desc) in ranked
            .into_iter()
            .skip((page - 1) * MAX_MATCHES)
            .take(MAX_MATCHES)
        {
            catalog.active.retain(|n| n != name);
            catalog.active.push_back(name.clone());
            if catalog.active.len() > MAX_ACTIVE {
                catalog.active.pop_front();
            }
            result.push(json!({"name":name,"description":crate::utils::truncate_str(desc,180)}));
        }
        let changed = before != catalog.active.iter().cloned().collect();
        Ok((
            json!({"activated":result,"page":page,"pages":pages}).to_string(),
            changed,
        ))
    }
}
