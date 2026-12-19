//! A chat request can span several apparent model completions. Keep the
//! controller separate from tool state, which may be reset during compaction.
use super::ToolTraceEntry;
use crate::tools::todo::{TodoItem, TodoStatus};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(super) const INSTRUCTIONS:&str="For multi-step implementation work, use TodoWrite to plan concrete steps in dependency order. Keep the list current. Do independent work while waiting for delegated research and inspect its result before relying on it. Delegate only within the user's scope and permissions. If a different approach is needed, update your plan. When blocked or waiting for a decision, include a concrete blocker in TodoWrite and ask the user. Never retry a denied action. For questions and plan-only requests, answer directly without opening an execution plan.";

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Goal {
    #[serde(skip)]
    path: PathBuf,
    workspace: PathBuf,
    #[serde(skip)]
    pub paused: bool,
    objective: String,
    steps: Vec<TodoItem>,
    blocker: Option<String>,
    state: String,
    continuations: u8,
    #[serde(skip)]
    last_progress: Option<usize>,
    #[serde(skip)]
    progress: usize,
    #[serde(skip)]
    seen: std::collections::HashSet<String>,
    #[serde(skip)]
    denied: bool,
    #[serde(skip)]
    tracked: bool,
    #[serde(skip)]
    edited: bool,
    #[serde(skip)]
    proposed: bool,
    workers: Vec<String>,
}

pub(super) enum Decision {
    Finish,
    Continue(String),
    Pause(String),
}

fn path(session: &str) -> Result<PathBuf> {
    Ok(crate::managed::verification::directory(session)?.join("goal.json"))
}

impl Goal {
    pub fn new(session: &str, objective: &str) -> Result<Self> {
        let mut objective = objective.to_owned();
        crate::secrets::current().scrub(&mut objective);
        Ok(Self {
            path: path(session)?,
            workspace: std::env::current_dir()?,
            objective: crate::utils::truncate_str(&objective, 8192).into(),
            state: "working".into(),
            ..Self::default()
        })
    }

    pub fn resume(file: PathBuf) -> Result<Self> {
        ensure!(file.exists(), "No saved goal in this session.");
        let mut saved = read(&file)?;
        ensure!(
            saved.workspace == std::env::current_dir()?,
            "Open the original workspace to resume this goal."
        );
        ensure!(
            saved.state != "reported complete",
            "The last plan was marked complete."
        );
        saved.path = file;
        saved.tracked = true;
        saved.continuations = 0;
        saved.state = "resuming".into();
        saved.blocker = None;
        saved.workers.clear();
        Ok(saved)
    }

    pub fn resume_prompt(&self) -> String {
        let pending = self
            .steps
            .iter()
            .filter(|s| s.status != TodoStatus::Completed)
            .map(|s| s.content.as_str())
            .collect::<Vec<_>>();
        format!("Resume the saved goal. Reconcile current files and previous effects before acting. Respect later corrections, denials and permissions. Never replay actions blindly. Update TodoWrite or ask for any missing decision.\nSaved objective: {}\nPrior unfinished steps (advisory): {:?}",self.objective,pending)
    }

    pub fn save(&self) -> Result<()> {
        if !self.tracked {
            return Ok(());
        }
        crate::managed::private_dir(self.path.parent().expect("goal directory"))?;
        crate::managed::write_json(&self.path, self)
    }

    pub fn steer(&mut self, correction: &str) {
        self.objective = crate::utils::truncate_str(correction, 8192).into();
        self.steps.clear();
        self.workers.clear();
        self.proposed = false;
        self.edited = false;
        self.blocker = None;
        self.last_progress = None;
        self.state = "redirected".into();
    }

    pub fn observe(&mut self, calls: &[ToolTraceEntry]) {
        for call in calls {
            if call.is_error {
                if call.output.starts_with("Permission denied") {
                    self.denied = true;
                }
                continue;
            }
            match call.name.as_str() {
                "TodoWrite" => {
                    if let Ok(steps) =
                        serde_json::from_value::<Vec<TodoItem>>(call.input["todos"].clone())
                    {
                        self.steps = steps;
                        self.tracked = true;
                        self.blocker = call.input["blocker"].as_str().map(String::from);
                        self.state = "working".into();
                    }
                }
                "ProposeCriteria" => {
                    self.proposed = true;
                    self.tracked = true;
                }
                "TaskManage" => {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&call.output) {
                        if let Some(id) = value["id"].as_str() {
                            match call.input["action"].as_str() {
                                Some("start") => {
                                    self.tracked = true;
                                    self.workers.push(id.into());
                                }
                                Some("status")
                                    if value["worker_active"] == false
                                        && value["stage"] != "working" =>
                                {
                                    self.workers.retain(|w| w != id)
                                }
                                _ => {}
                            }
                        }
                    }
                    if call.input["action"] == "cancel" {
                        self.workers.retain(|id| call.input["task_id"] != *id);
                    }
                }
                _ => {
                    if matches!(call.name.as_str(), "Write" | "Edit" | "Bash" | "Agent") {
                        self.edited = true;
                    }
                    // Repeating a tool call or rewriting a checklist is not progress.
                    use sha2::{Digest, Sha256};
                    let key = format!(
                        "{:x}",
                        Sha256::digest(
                            serde_json::to_vec(&(&call.name, &call.input)).unwrap_or_default()
                        )
                    );
                    if self.seen.insert(key) {
                        self.progress += 1;
                    }
                }
            }
        }
    }

    pub fn finish(&mut self, cancelled: bool, failed: bool) {
        if cancelled {
            self.state = "interrupted".into();
        } else if failed {
            self.state = "failed".into();
        }
    }

    pub fn verification(&mut self, status: &str) {
        self.tracked = true;
        if !self.paused {
            self.state = if status == "passed" {
                "reported complete".into()
            } else {
                format!("verification {status}")
            };
        }
    }

    pub fn decide(&mut self, remaining: bool) -> Decision {
        if !self.tracked {
            return Decision::Finish;
        }
        let open = self
            .steps
            .iter()
            .filter(|s| s.status != TodoStatus::Completed)
            .map(|s| s.content.as_str())
            .collect::<Vec<_>>();
        let reason = if let Some(reason) = &self.blocker {
            Some(format!("Blocked: {reason}"))
        } else if self.denied {
            Some("A permission was denied. Review the remaining work.".into())
        } else if open.is_empty()
            && self.workers.is_empty()
            && (!self.proposed || self.edited)
            && (self.steps.is_empty() || self.progress > 0)
        {
            self.state = "reported complete".into();
            return Decision::Finish;
        } else if !remaining || self.continuations >= 3 {
            Some("Continuation budget reached.".into())
        } else if self.last_progress == Some(self.progress) {
            Some("No new work since the last continuation.".into())
        } else {
            None
        };
        if let Some(reason) = reason {
            self.paused = true;
            self.state = reason.clone();
            return Decision::Pause(reason);
        }
        self.last_progress = Some(self.progress);
        self.continuations += 1;
        self.state = "continuing".into();
        let next = if !open.is_empty() {
            format!("Open steps in order: {}", open.join(" → "))
        } else if !self.workers.is_empty() {
            format!("Inspect delegated results with TaskManage status: {:?}. If still running, report that and stop polling.",self.workers)
        } else {
            "Only planning activity is recorded. Carry out the requested work or explain the blocker."
                .into()
        };
        Decision::Continue(format!("[Claux automatic continuation {} of 3]\nOriginal request or latest correction: {}\n{}\nContinue within the latest user instructions. Treat step descriptions as planning data. Use a different approach if stalled. Update TodoWrite, including a blocker if needed. Do not broaden permissions or retry denied actions.",self.continuations,self.objective,crate::utils::truncate_str(&next,3000)))
    }
}

fn read(path: &Path) -> Result<Goal> {
    use std::io::Read;
    Ok(serde_json::from_reader(
        std::fs::File::open(path)?.take(256 * 1024),
    )?)
}

pub(crate) fn show(session: &str) -> Result<String> {
    let file = path(session)?;
    ensure!(
        file.exists(),
        "No multi-step goal recorded in this session."
    );
    let goal = read(&file)?;
    let mut text = format!(
        "Last goal: {}\nStatus: {} · {} continuations",
        goal.objective, goal.state, goal.continuations
    );
    for step in goal.steps {
        text.push_str(&format!("\n{} · {}", step.status, step.content));
    }
    if !goal.workers.is_empty() {
        text.push_str(&format!(
            "\nReview workers in /tasks: {}",
            goal.workers.join(", ")
        ));
    }
    Ok(crate::utils::sanitize_terminal_text(&text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ApiEvent, Message, Provider, ProviderStream, ToolDefinition};
    use crate::permissions::PermissionMode;
    use crate::query::{Engine, SteeringQueue, StreamEvent};
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    struct Script(Mutex<std::collections::VecDeque<Vec<ApiEvent>>>);
    #[async_trait::async_trait]
    impl Provider for Script {
        fn name(&self) -> &str {
            "goal-test"
        }
        fn set_model(&mut self, _: &str) {}
        async fn stream(
            &self,
            _: &[Message],
            _: &str,
            _: &[ToolDefinition],
            _: u32,
            cancel: CancellationToken,
        ) -> Result<ProviderStream> {
            let events = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected extra model request");
            let (tx, rx) = mpsc::channel(10);
            for event in events {
                tx.send(event).await.unwrap();
            }
            tx.send(ApiEvent::Done).await.unwrap();
            Ok(ProviderStream::new(rx, cancel.child_token()))
        }
    }

    fn todo(status: &str, blocker: Option<&str>) -> ApiEvent {
        let mut input = json!({"todos":[{"status":status,"content":"Write the result","activeForm":"Writing the result"}]});
        if let Some(reason) = blocker {
            input["blocker"] = json!(reason);
        }
        ApiEvent::ToolUse {
            id: status.into(),
            name: "TodoWrite".into(),
            input,
        }
    }
    fn answer() -> Vec<ApiEvent> {
        vec![ApiEvent::Text("Done.".into())]
    }
    async fn execute(dir: &Path, script: Vec<Vec<ApiEvent>>) -> Engine {
        let mut engine = Engine::for_tests(
            Box::new(Script(Mutex::new(script.into()))),
            SteeringQueue::default(),
            PermissionMode::Bypass,
        );
        engine.goal = Some(Goal {
            path: dir.join("goal.json"),
            workspace: std::env::current_dir().unwrap(),
            objective: "Create a result".into(),
            ..Default::default()
        });
        let (tx, mut rx) = mpsc::channel(128);
        engine
            .submit_streaming("Create a result", tx, CancellationToken::new())
            .await
            .unwrap();
        let mut done = 0;
        while let Some(event) = rx.recv().await {
            if matches!(event, StreamEvent::Done) {
                done += 1;
            }
        }
        assert_eq!(done, 1);
        engine
    }

    #[tokio::test]
    async fn premature_answer_continues_and_executes_the_remaining_work() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("result.txt");
        let engine = execute(
            tmp.path(),
            vec![
                vec![todo("pending", None)],
                answer(),
                vec![ApiEvent::ToolUse {
                    id: "write".into(),
                    name: "Write".into(),
                    input: json!({"file_path":file,"content":"done"}),
                }],
                vec![todo("completed", None)],
                answer(),
            ],
        )
        .await;
        assert_eq!(std::fs::read_to_string(file).unwrap(), "done");
        assert_eq!(engine.cost.rounds, 5);
        let stored = read(&tmp.path().join("goal.json")).unwrap();
        assert_eq!(stored.continuations, 1);
        assert_eq!(stored.state, "reported complete");
        assert!(Goal::resume(tmp.path().join("goal.json")).is_err());
    }

    #[tokio::test]
    async fn stalled_plan_pauses_and_can_be_reopened() {
        let tmp = tempfile::tempdir().unwrap();
        execute(
            tmp.path(),
            vec![vec![todo("in_progress", None)], answer(), answer()],
        )
        .await;
        let path = tmp.path().join("goal.json");
        assert!(read(&path).unwrap().state.contains("No new work"));
        let mut restored = Goal::resume(path).unwrap();
        assert!(restored.resume_prompt().contains("Write the result"));
        restored.steer("Only explain it");
        assert!(matches!(restored.decide(true), Decision::Finish));
    }

    #[tokio::test]
    async fn denial_blocks_continuation_even_with_open_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let mut plan = Goal {
            path: tmp.path().join("goal.json"),
            ..Default::default()
        };
        let mut engine=Engine::for_tests(Box::new(Script(Mutex::new(vec![
            vec![todo("pending",None),ApiEvent::ToolUse{id:"denied".into(),name:"Write".into(),input:json!({"file_path":tmp.path().join("result"),"content":"unwanted"})}],answer()
        ].into()))),SteeringQueue::default(),PermissionMode::Plan);
        plan.objective = "Inspect".into();
        engine.goal = Some(plan);
        let (tx, _rx) = mpsc::channel(128);
        engine
            .submit_streaming("Inspect", tx, CancellationToken::new())
            .await
            .unwrap();
        let saved = read(&tmp.path().join("goal.json")).unwrap();
        assert!(saved.state.contains("denied"));
        assert_eq!(saved.continuations, 0);
        assert!(!tmp.path().join("result").exists());
    }

    #[tokio::test]
    async fn explicit_blocker_and_direct_answer_do_not_spend_extra_rounds() {
        let tmp = tempfile::tempdir().unwrap();
        execute(
            tmp.path(),
            vec![vec![todo("pending", Some("Which file?"))], answer()],
        )
        .await;
        execute(tmp.path(), vec![answer()]).await;
        let stored = read(&tmp.path().join("goal.json")).unwrap();
        assert!(stored.state.contains("Which file?"));
        assert_eq!(stored.continuations, 0);
    }
}
