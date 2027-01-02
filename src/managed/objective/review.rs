//! All transitions are serialized by the implementation task's control lock.
//! Status derives current eligibility from the retained inputs and results.
use super::*;

fn receipt(dir: &Path) -> Result<Value> {
    let inputs = inbox(dir)?;
    ensure!(
        inputs.len() == 1 && inputs[0].phase == "finished",
        "Missing finished input"
    );
    let result = json_file(&dir.join("result.json"))?;
    ensure!(
        result["input_id"] == inputs[0].id
            && result["task_report"] == json_file(&dir.join("report.json"))?
            && result == json_file(&dir.join(format!("result-{}.json", inputs[0].id)))?
            && json_file(&dir.join("result-id.json"))? == digest(&result),
        "Inconsistent result receipt"
    );
    Ok(result)
}

fn proof(dir: &Path, obj: &Objective, spec: &str) -> Result<String> {
    let authorization = handoff(dir, obj, spec)?;
    let vdir = task_dir(&obj.verification)?;
    ensure!(
        json_file(&dir.join("authorization.json"))? == authorization,
        "Authorization drift"
    );
    let task = read_task(&vdir)?;
    let result = receipt(&vdir)?;
    let ev = &result["verification"];
    ensure!(
        ev["candidate"] == authorization["candidate"]
            && ev["baseline"] == obj.baseline_id
            && ev["spec_id"] == spec
            && ev["input_id"] == result["input_id"]
            && ev["session"] == json!(task.session)
            && ev["candidate"] == PendingCheckpoint::artifact(&task.cwd)?.content_id(),
        "Verification drift"
    );
    let checks = ev["checks"].as_array().context("Missing check records")?;
    ensure!(checks.len() == obj.checks.len(), "Incomplete checks");
    if ev["status"] == "passed" {
        evidence::validate_pass(obj, ev)?;
    }
    for (index, check) in checks.iter().enumerate() {
        let target = check["target"].as_str().context("Missing target")?;
        ensure!(
            target == obj.checks[index].target
                && check["expected_exit"] == obj.checks[index].expected_exit
                && check["content_id"] == authorization[target]
                && check["id"] == index + 1
                && check["command"] == obj.acceptance.checks[index],
            "Check identity mismatch"
        );
        if ev["status"] == "passed" {
            ensure!(
                check["status"] == "passed" && check["exit_code"] == check["expected_exit"],
                "Incomplete review"
            );
        }
        if check["status"] != "not_executed" {
            ensure!(
                intact_output(&vdir, check),
                "Missing or changed check output"
            );
        }
    }
    Ok(digest(&json!([authorization, result])))
}

fn inspect(id: &str) -> Value {
    stage(id).unwrap_or_else(
        |_| json!({"id":id,"stage":"unavailable","status":"missing_or_invalid_record"}),
    )
}

pub(super) fn current(dir: &Path, id: &str) -> Result<Value> {
    let decision = dir.join("decision.json");
    let marker = dir.join("decision-intent.json");
    let historical = json_file(&decision).ok();
    let started = decision.try_exists()? || marker.try_exists()?;
    let mut view = json!({"id":id,"state":"stale","human_accepted":false,"decision":historical,
        "decision_current":false,"can_accept":false,"can_reject":false,"can_authorize_verification":false,"next":"Inspect historical records. Do not advance."});
    let Ok((obj, spec)) = specification(dir) else {
        view["issue"]=json!("Missing or changed specification, task binding or baseline. Legacy v1 records are inspection-only.");
        view["implementation"] = inspect(id);
        view["request"] = json_file(&dir.join("objective.json")).unwrap_or(Value::Null);
        return Ok(view);
    };
    let maker = inspect(id);
    let verifier = inspect(&obj.verification);
    let cancelled = dir.join("objective-cancel").try_exists()?;
    let (mut state, mut next) = disposition(cancelled, &maker, &verifier);
    let mut evidence = None;
    if state == "awaiting_verification" && dir.join("authorization.json").try_exists()? {
        state = "verification_stopped";
        next = "An authorization already exists. Inspect the interrupted handoff.";
    }
    if matches!(
        state,
        "awaiting_verification"
            | "awaiting_human_review"
            | "inconclusive"
            | "verification_failed"
            | "blocked"
    ) {
        if receipt(dir).is_err() {
            state = "stale";
            next = "Implementation receipt is incomplete or inconsistent";
        } else if state != "awaiting_verification" {
            match proof(dir, &obj, &spec) {
                Ok(hash) => evidence = Some(hash),
                Err(_) => {
                    state = "inconclusive";
                    next = "Inspect missing, stale or inconsistent verification artifacts";
                    view["issue"] = json!("Evidence is not current");
                }
            }
        }
    }
    let candidate = &maker["candidate"]["content_id"];
    if started {
        let record = &view["decision"];
        let valid = evidence.is_some()
            && record["evidence_id"] == json!(evidence)
            && record["candidate"] == *candidate
            && record["objective_id"] == id
            && record["spec_id"] == spec
            && json_file(&marker).ok() == Some(json!(digest(record)));
        match record["decision"].as_str() {
            Some("accepted") if valid && state == "awaiting_human_review" => state = "accepted",
            Some("rejected") if valid => state = "rejected",
            _ => state = "stale",
        }
        next = if state == "stale" {
            "Historical or interrupted decision. Withhold acceptance and inspect artifacts."
        } else {
            "Terminal decision. No integration or delivery authorized."
        };
    }
    let size = walkdir::WalkDir::new(dir)
        .into_iter()
        .chain(walkdir::WalkDir::new(task_dir(&obj.verification)?))
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum::<u64>();
    let summary = json!({"spec_id":spec,"request":obj,"baseline_path":dir.join("baseline"),"candidate_id":candidate,
        "evidence_id":evidence,"state":state,"next":next,"can_authorize_verification":state=="awaiting_verification",
        "can_accept":state=="awaiting_human_review","can_reject":!started && evidence.is_some(),
        "decision_current":matches!(state,"accepted"|"rejected"),"human_accepted":state=="accepted",
        "implementation":maker,"verification":verifier,"artifact_bytes":size});
    view.as_object_mut()
        .unwrap()
        .extend(summary.as_object().unwrap().clone());
    Ok(view)
}

fn once(path: &Path, value: &Value) -> Result<()> {
    let dir = path.parent().context("No task parent")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, value)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn decide(
    dir: &Path,
    view: &Value,
    candidate: &str,
    evidence: &str,
    reason: Option<&str>,
    accept: bool,
) -> Result<()> {
    ensure!(
        view[if accept { "can_accept" } else { "can_reject" }] == true
            && view["candidate_id"] == candidate
            && view["evidence_id"] == evidence,
        "Decision not eligible or candidate/evidence mismatch"
    );
    if let Some(reason) = reason {
        ensure!(
            !reason.trim().is_empty() && reason.len() <= 2048,
            "Supply a reason of 1–2048 bytes"
        );
        let mut clean = reason.to_owned();
        crate::secrets::current().scrub(&mut clean);
        ensure!(clean == reason, "Remove sensitive data from the reason");
    }
    let record = json!({"objective_id":view["id"],"candidate":candidate,"evidence_id":evidence,
        "spec_id":view["spec_id"],"baseline":view["request"]["baseline_id"],
        "decision":if accept {"accepted"} else {"rejected"},"reason":reason,
        "at":chrono::Utc::now().to_rfc3339(),"authority":"explicit local CLI invocation",
        "review_state":view["state"],"findings":view["verification"]["evidence"]["findings"]});
    // Once intent is durable a crash can only leave a held decision, never
    // an implicit acceptance or an invitation to overwrite a prior decision.
    once(&dir.join("decision-intent.json"), &json!(digest(&record)))?;
    once(&dir.join("decision.json"), &record)
}

pub(super) fn operate(dir: &Path, id: &str, command: &Operation, args: &cli::Cli) -> Result<()> {
    let mut view = current(dir, id)?;
    match command {
        Operation::Resume { candidate, .. } => {
            ensure!(
                view["can_authorize_verification"] == true && view["candidate_id"] == *candidate,
                "Objective cannot advance or candidate mismatch"
            );
            let (obj, spec) = specification(dir)?;
            let vdir = task_dir(&obj.verification)?;
            let _verifier = control_lock(&vdir)?;
            let authorization = handoff(dir, &obj, &spec)?;
            let snapshot = PendingCheckpoint::artifact(&dir.join("workspace"))?;
            ensure!(
                authorization["candidate"] == *candidate && snapshot.content_id() == *candidate,
                "Candidate changed"
            );
            materialize(&snapshot, &read_task(&vdir)?.cwd)?;
            once(&dir.join("authorization.json"), &authorization)?;
            write_json(&vdir.join("state.json"), &json!({"status":"authorized"}))?;
            dispatch(&vdir, &obj.prompt(Some(candidate)))?;
        }
        Operation::Cancel { .. } => {
            ensure!(
                matches!(
                    view["state"].as_str(),
                    Some("implementing" | "verifying" | "awaiting_verification")
                ),
                "No active or pending stage"
            );
            let vdir = task_dir(
                view["verification"]["id"]
                    .as_str()
                    .context("Missing verifier")?,
            )?;
            let _verifier = control_lock(&vdir)?;
            private_file(&dir.join("objective-cancel"))?;
            private_file(&dir.join("cancel"))?;
            private_file(&vdir.join("cancel"))?;
        }
        Operation::Accept {
            candidate,
            evidence,
            reason,
            ..
        } => {
            crate::secrets::load(&args.load_config()?)?;
            decide(dir, &view, candidate, evidence, reason.as_deref(), true)?;
        }
        Operation::Reject {
            candidate,
            evidence,
            reason,
            ..
        } => {
            crate::secrets::load(&args.load_config()?)?;
            decide(dir, &view, candidate, evidence, Some(reason), false)?;
        }
        _ => {}
    }
    if matches!(
        command,
        Operation::Resume { .. }
            | Operation::Cancel { .. }
            | Operation::Accept { .. }
            | Operation::Reject { .. }
    ) {
        view = current(dir, id)?;
    }
    if matches!(command, Operation::Review { .. }) {
        // Omit duplicated model prose. Full task receipts remain in status.
        for role in ["implementation", "verification"] {
            if let Some(stage) = view[role].as_object_mut() {
                stage.remove("outcome");
            }
        }
        println!("{}", serde_json::to_string_pretty(&view)?);
    } else {
        println!("{view}");
    }
    Ok(())
}
