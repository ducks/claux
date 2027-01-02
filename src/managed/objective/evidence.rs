//! A flat list of artifact-specific expectations. The worker never supplies commands.
use super::*;
use crate::query::Engine;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    command: String,
    pub(super) target: String,
    #[serde(default)]
    pub(super) expected_exit: u8,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Command(String),
    Target(Check),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputPlan {
    criteria: Vec<String>,
    checks: Vec<Entry>,
    #[serde(default)]
    repairs: u8,
}

pub(super) fn load(path: &Path) -> Result<(verification::Plan, Vec<Check>)> {
    use std::io::Read;
    let mut bytes = Vec::new();
    File::open(path)?.take(16385).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16384, "Acceptance file exceeds 16 KiB");
    let raw:InputPlan=toml::from_str(std::str::from_utf8(&bytes)?).map_err(|_|anyhow::anyhow!("Invalid objective plan. Use criteria and checks with command, target and expected_exit"))?;
    let checks: Vec<_> = raw
        .checks
        .into_iter()
        .map(|entry| match entry {
            Entry::Command(command) => Check {
                command,
                target: "candidate".into(),
                expected_exit: 0,
            },
            Entry::Target(check) => check,
        })
        .collect();
    let plan = verification::Plan {
        criteria: raw.criteria,
        checks: checks.iter().map(|c| c.command.clone()).collect(),
        repairs: raw.repairs,
    };
    plan.validate()?;
    for check in &checks {
        ensure!(
            matches!(check.target.as_str(), "baseline" | "candidate") && check.expected_exit < 125,
            "Expected baseline or candidate and exit code 0–124"
        );
        ensure!(
            !check
                .command
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|s| s == "git"),
            "History-dependent commands are unsupported in snapshot checks"
        );
    }
    ensure!(
        checks.iter().any(|c| c.target == "candidate"),
        "Require at least one candidate check"
    );
    Ok((plan, checks))
}

fn findings(obj: &Objective, engine: &Engine) -> (Vec<Value>, bool) {
    let entries = engine
        .task_report()
        .and_then(|r| r.findings)
        .unwrap_or_default();
    let mut complete = entries.len() == obj.acceptance.criteria.len();
    let mut rows = Vec::with_capacity(obj.acceptance.criteria.len());
    for (index, text) in obj.acceptance.criteria.iter().enumerate() {
        let id = index + 1;
        let mut matching = entries.iter().filter(|f| f.criterion == id);
        let finding = matching.next();
        let disposition = if let Some(f) = finding {
            let valid = matching.next().is_none()
                && !f.observation.trim().is_empty()
                && !f.checks.is_empty()
                && f.checks.iter().all(|n| (1..=obj.checks.len()).contains(n))
                && matches!(
                    f.disposition.as_str(),
                    "satisfied" | "not_satisfied" | "partial" | "inconclusive"
                );
            if valid {
                f.disposition.as_str()
            } else {
                "invalid"
            }
        } else {
            "not_evaluated"
        };
        complete &= disposition == "satisfied";
        rows.push(json!({
            "criterion":id,"text":text,"disposition":disposition,
            "finding":finding,"files":obj.files
        }));
    }
    (rows, complete)
}

pub(super) fn validate_pass(obj: &Objective, ev: &Value) -> Result<()> {
    // Older receipts allowed zero-line reads. Their missing_reads list alone
    // cannot establish that any content reached the verifier.
    let reads = ev["reads"]
        .as_array()
        .context("Missing inspection receipts")?;
    ensure!(
        ev["complete_findings"] == true
            && ev["missing_reads"] == json!([])
            && reads.len() == obj.files.len() * 2,
        "Incomplete review"
    );
    for (file, pair) in obj.files.iter().zip(reads.as_chunks::<2>().0) {
        for (artifact, read) in ["baseline", "candidate"].into_iter().zip(pair) {
            ensure!(
                read["artifact"] == artifact
                    && read["file"] == *file
                    && read["output_bytes"].as_u64().is_some_and(|n| n > 0),
                "Missing inspection output"
            );
        }
    }
    Ok(())
}

impl Stage {
    pub(in crate::managed) async fn verify(
        &self,
        task: &Task,
        dir: &Path,
        input: &str,
        engine: &mut Engine,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let root = task_dir(&self.objective_id)?;
        let (obj, spec) = specification(&root)?;
        let candidate = self.snapshot(task)?;
        let baseline = PendingCheckpoint::artifact(&root.join("baseline"))?;
        let candidate_id = candidate.content_id();
        ensure!(baseline.content_id() == obj.baseline_id, "Baseline changed");
        let (rows, complete) = findings(&obj, engine);
        let mut missing = Vec::new();
        let mut reads = Vec::new();
        for file in &obj.files {
            for artifact in ["baseline", "candidate"] {
                if let Some(read) = engine.tool_trace().iter().find(|entry| {
                    entry.name == "Read"
                        && !entry.is_error
                        && !entry.output.is_empty()
                        && entry.input["file_path"] == *file
                        && entry.input["artifact"] == artifact
                }) {
                    reads.push(json!({
                        "artifact": artifact,
                        "file": file,
                        "output_bytes": read.output.len(),
                        "offset": read.input["offset"],
                        "limit": read.input["limit"]
                    }));
                } else {
                    missing.push(json!({"artifact":artifact,"file":file}));
                }
            }
        }
        let mut state = if missing.is_empty() {
            "passed"
        } else {
            "missing_inspection"
        };
        let mut records = Vec::new();
        for (index, check) in obj.checks.iter().enumerate() {
            let (snapshot, identity) = if check.target == "baseline" {
                (&baseline, &obj.baseline_id)
            } else {
                (&candidate, &candidate_id)
            };
            let mut record = json!({"id":index+1,"target":check.target,"content_id":identity,"command":check.command,"expected_exit":check.expected_exit,"status":"not_executed"});
            if state != "passed" || cancel.is_cancelled() {
                records.push(record);
                continue;
            }
            let scratch = tempfile::tempdir_in(dir)?;
            snapshot.export_files(scratch.path())?;
            ensure!(
                PendingCheckpoint::artifact(scratch.path())?.content_id() == *identity,
                "Check copy drifted"
            );
            event(
                dir,
                "check_started",
                json!({"index":index,"target":check.target,"content_id":identity}),
            )?;
            let start = Instant::now();
            let (code, output, outcome) = match engine
                .acceptance_check_at(&check.command, cancel, None, Some(scratch.path()))
                .await
            {
                Ok((out, code)) => {
                    let outcome = match code {
                        Some(0) if out.is_error => "inconclusive",
                        Some(0) if check.expected_exit == 0 => "expected_success",
                        Some(0) => "unexpected_success",
                        Some(n) if n == i32::from(check.expected_exit) => "expected_failure",
                        Some(1..=124) => "unexpected_failure",
                        _ => "inconclusive",
                    };
                    (code, out.content, outcome)
                }
                Err(_) => (
                    None,
                    "Approval required, denied or sandbox unavailable".into(),
                    "blocked",
                ),
            };
            let artifact = format!("check-{input}-0-{index}.json");
            let duration = start.elapsed().as_millis();
            write_json(&dir.join(&artifact), &output)?;
            state = match outcome {
                "expected_success" | "expected_failure" => "passed",
                "unexpected_failure" | "unexpected_success" => "failed",
                other => other,
            };
            if cancel.is_cancelled() {
                state = "cancelled";
            }
            let observed = json!({"status":state,"classification":outcome,"exit_code":code,"duration_ms":duration,
                "artifact":artifact,"output_sha256":verification::output_digest(&output)});
            record
                .as_object_mut()
                .unwrap()
                .extend(observed.as_object().unwrap().clone());
            event(dir, "check_finished", record.clone())?;
            records.push(record);
        }
        if state == "passed" && !complete {
            state = "incomplete_findings";
        }
        Ok(
            json!({"status":state,"spec_id":spec,"candidate":candidate_id,"baseline":obj.baseline_id,
            "session":task.session,"provider":task.binding.provider,"profile":task.binding.profile,
            "input_id":input,"findings":rows,"complete_findings":complete,"reads":reads,"missing_reads":missing,"checks":records}),
        )
    }
}
