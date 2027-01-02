mod api;
mod auth;
mod bootstrap;
mod checkpoint;
mod cli;
mod command_sandbox;
mod commands;
mod compact;
mod config;
mod context;
mod cost;
mod db;
mod diagnostics;
#[cfg(test)]
mod evals;
mod image_input;
#[cfg(test)]
mod large_context_tests;
mod lifecycle;
mod logging;
mod managed;
mod migration;
mod model;
mod model_catalog;
mod onboarding;
mod output;
mod permission_gate;
mod permissions;
mod plugin;
mod providers;
mod query;
mod repl;
mod sandbox;
mod secrets;
mod session;
mod shutdown;
mod terminal_input;
#[cfg(test)]
mod test_support;
mod theme;
mod tokenizer_fingerprint;
mod tools;
mod tui;
mod updates;
mod usage;
mod utils;
mod voice;

use anyhow::Result;
use clap::Parser;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // Keep the CLI dispatch future off the runtime stack. Windows executables
    // reserve 1 MiB for the main thread, including in unoptimized test builds.
    match Box::pin(run()).await {
        Ok(code) => code,
        Err(error) => {
            use std::io::Write;
            // A terminal disconnect also makes stderr unwritable. Do not panic
            // while reporting the error after TUI/session cleanup has finished.
            let _ = writeln!(std::io::stderr(), "Error: {error:?}");
            std::process::ExitCode::from(1)
        }
    }
}

async fn run() -> Result<std::process::ExitCode> {
    use std::process::ExitCode;
    let args = cli::Cli::parse();
    if let Some(cli::CliCommand::Migrate {
        mcp,
        apply,
        project,
    }) = &args.command
    {
        migration::run(project, *mcp, *apply).await?;
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(cli::CliCommand::SandboxExec {
        workspace,
        command,
        inherit_env,
        check_only,
    }) = &args.command
    {
        let result = command_sandbox::run_helper(workspace, command, inherit_env, *check_only);
        if *check_only && result.is_err() {
            // Reserve an infrastructure exit distinct from expected test failures.
            return Ok(ExitCode::from(125));
        }
        return result.map(|()| ExitCode::SUCCESS);
    }
    if matches!(args.command, Some(cli::CliCommand::SandboxProbe)) {
        return command_sandbox::run_probe().map(|()| ExitCode::SUCCESS);
    }

    let _diagnostics = match diagnostics::start() {
        Ok(guard) => Some(guard),
        Err(error) => {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "Runtime diagnostics unavailable: {:?}",
                error.kind()
            );
            None
        }
    };

    // Init logging
    let filter = if args.debug {
        "claux=debug"
    } else if args.verbose {
        "claux=info"
    } else {
        "claux=warn"
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(logging::writer)
        .init();

    if let Some(command) = &args.command {
        match command {
            cli::CliCommand::Update { check } => {
                updates::run(&args.load_config()?.updates, *check).await?;
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::Task { command } => {
                managed::handle(&args, command).await?;
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::Archive { session: prefix } => {
                let (_, path) = session::find_session(prefix)?
                    .ok_or_else(|| anyhow::anyhow!("Session not found: {prefix}"))?;
                let archive = session::load_archive(&path)?;
                serde_json::to_writer_pretty(std::io::stdout().lock(), &archive)?;
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::Decide {
                input,
                model,
                endpoint,
                api_key_env,
            } => {
                anyhow::ensure!(
                    args.base_url.is_none() && args.protocol.is_none(),
                    "Use --endpoint and --api-key-env for a custom decision endpoint"
                );
                let result = api::decisions::run(
                    input,
                    model.as_deref(),
                    endpoint.as_deref(),
                    api_key_env.as_deref(),
                )
                .await;
                match result {
                    Ok(value) => {
                        serde_json::to_writer(std::io::stdout().lock(), &value)?;
                        println!();
                        return Ok(ExitCode::SUCCESS);
                    }
                    Err(error) => {
                        let kind = error
                            .downcast_ref::<api::ApiFailure>()
                            .map_or(api::ApiFailureKind::Other, |failure| failure.kind);
                        eprintln!(
                            "{}",
                            serde_json::json!({"error":{"kind":kind,"message":error.to_string()}})
                        );
                        return Ok(ExitCode::from(kind.exit_code()));
                    }
                }
            }
            cli::CliCommand::Auth { command } => {
                match command {
                    cli::AuthCommand::Login {
                        provider,
                        headless,
                        no_browser,
                    } => {
                        let descriptor = provider.0.descriptor();
                        match descriptor.auth {
                            providers::AuthFlow::OpenRouterPkce => {
                                auth::login_openrouter(*headless, *no_browser).await?
                            }
                            providers::AuthFlow::ApiKey => {
                                auth::login_api_key(descriptor.id, descriptor.label)?
                            }
                            providers::AuthFlow::None => {
                                anyhow::bail!("provider has no login integration")
                            }
                        }
                    }
                    cli::AuthCommand::Status { provider } => {
                        let descriptor = provider.0.descriptor();
                        auth::status_provider(descriptor.id, descriptor.label)?;
                    }
                    cli::AuthCommand::Logout { provider } => {
                        let descriptor = provider.0.descriptor();
                        auth::logout_provider(descriptor.id, descriptor.label)?;
                    }
                    cli::AuthCommand::Token { provider } => {
                        let descriptor = provider.0.descriptor();
                        auth::print_provider_token(descriptor.id, descriptor.label)?;
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::Config {
                command:
                    cli::ConfigCommand::Init {
                        provider,
                        model,
                        force,
                    },
            } => {
                let path = if let Some(path) = args.config_path() {
                    onboarding::init_config_at(&path, *provider, model.as_deref(), *force)?
                } else {
                    onboarding::init_config(*provider, model.as_deref(), *force)?
                };
                println!("Created {}", path.display());
                println!("Run `claux doctor` to verify the setup.");
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::Doctor { offline } => {
                let config = args.load_config()?;
                let report = onboarding::doctor(&config, *offline).await;
                print!("{}", report.text);
                if !report.healthy {
                    anyhow::bail!("doctor found configuration errors");
                }
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::Usage { command } => {
                match command {
                    cli::UsageCommand::Status { provider, json } => {
                        usage::status(provider.as_deref(), *json).await?
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::TokenizerFingerprint {
                models,
                format,
                json,
                report_output,
                resume_fingerprint,
            } => {
                let format = if *json {
                    cli::TokenizerOutputFormat::Json
                } else {
                    format.unwrap_or_default()
                };
                tokenizer_fingerprint::run(
                    models,
                    format,
                    report_output.as_deref(),
                    *resume_fingerprint,
                )
                .await?;
                return Ok(ExitCode::SUCCESS);
            }
            cli::CliCommand::SandboxExec { .. }
            | cli::CliCommand::SandboxProbe
            | cli::CliCommand::Migrate { .. } => {
                unreachable!("handled before logging")
            }
        }
    }

    // Load config (global + project)
    let mut config = args.load_config()?;
    command_sandbox::configure_child_environment(
        &config.environment,
        args.prompt.is_none(),
        config
            .sensitive_environment_names()
            .into_iter()
            .chain(secrets::load(&config)?),
        config.strip_agent_sockets,
    );
    if let Some(ref mode) = args.permission_mode {
        config.permission_mode = serde_json::from_value(serde_json::Value::String(mode.clone()))
            .map_err(|_| {
                anyhow::anyhow!(
                    "Invalid permission mode {mode:?}; expected default, accept-edits, auto, bypass, or plan"
                )
            })?;
    }

    // Build plugin registry
    let mut plugin_registry = plugin::PluginRegistry::new();
    for plugin_config in &config.plugins {
        plugin_registry.add(Box::new(plugin::CommandPlugin::new(
            &plugin_config.name,
            &plugin_config.command,
            &plugin_config.args,
            plugin_config.trigger.clone(),
        )));
    }
    if !plugin_registry.is_empty() {
        tracing::info!(
            "Loaded {} plugin(s): {} context, {} tool-start, {} tool-complete, {} session-start, {} turn-end, {} permission-request, {} permission-check",
            plugin_registry.len(),
            plugin_registry.get_by_trigger(&config::HookTrigger::OnContextBuild),
            plugin_registry.get_by_trigger(&config::HookTrigger::OnToolStart),
            plugin_registry.get_by_trigger(&config::HookTrigger::OnToolComplete),
            plugin_registry.get_by_trigger(&config::HookTrigger::OnSessionStart),
            plugin_registry.get_by_trigger(&config::HookTrigger::OnTurnEnd),
            plugin_registry.get_by_trigger(&config::HookTrigger::OnPermissionRequest),
            plugin_registry.get_by_trigger(&config::HookTrigger::OnPermissionCheck),
        );
    }
    let plugin_registry = Arc::new(plugin_registry);

    let requested_model = match args.model.as_deref() {
        Some(model) => config.resolve_model(model)?,
        None => config.default_resolved_model()?,
    };

    tracing::debug!(model = %config.model, "Config loaded");

    // One-shot mode: --print / -p
    if let Some(ref prompt) = args.prompt {
        if args.permission_gate.is_some() {
            anyhow::ensure!(config.plugins.is_empty() && config.mcp_servers.is_empty(), "required permission gate cannot be combined with plugins or configured MCP servers");
            anyhow::ensure!(
                !(config.is_project_trusted() && std::path::Path::new(".mcp.json").exists()),
                "required permission gate cannot be combined with project MCP servers"
            );
        }
        let mut resolved = requested_model.clone();
        let mut saved_session = None;
        let mut history = None;
        if let Some(prefix) = args.resume.as_deref() {
            anyhow::ensure!(
                args.model.is_none(),
                "--model cannot override a resumed one-shot session"
            );
            let (id, path) = session::find_session(prefix)?
                .ok_or_else(|| anyhow::anyhow!("Session not found: {prefix}"))?;
            let writer = session::lock_session(&id)?;
            let (meta, messages) = session::load_session(&path)?;
            anyhow::ensure!(
                meta.recovered_messages == 0,
                "session contains unreadable messages; inspect it before headless continuation"
            );
            resolved = match meta.model_binding.as_ref() {
                Some(binding) => {
                    config.resolve_resume_binding(binding, args.accept_endpoint_change)?
                }
                None => config.resolve_model(&meta.model).map_err(|error| {
                    anyhow::anyhow!("session {} model cannot be resolved: {error}", meta.id)
                })?,
            };
            let archive = session::load_archive(&path)?;
            history = Some((messages, archive));
            saved_session = Some((id, path, writer));
        } else if args.persist_session {
            saved_session = Some(session::create_session_with_model(&resolved)?);
        }
        let mut engine = build_engine(&config, &resolved, plugin_registry.clone()).await?;
        if let Some(path) = args.permission_gate.as_ref() {
            let path = path.canonicalize()?;
            anyhow::ensure!(path.is_file(), "permission gate must be a file");
            engine.set_permission_gate(path);
        }
        if let Some((messages, archive)) = history {
            engine.set_messages(messages);
            engine
                .prepare_context_estimate(&tokio_util::sync::CancellationToken::new())
                .await?;
            engine.set_archive(archive);
        }

        let system_prompt = context::build_system_prompt_for_model(
            &resolved.binding.model,
            Some(&plugin_registry),
            &config::HookTrigger::OnContextBuild,
            resolved.binding.provider_kind == config::ProviderKind::Anthropic,
            config.is_project_trusted(),
        )
        .await?;
        engine.set_system_prompt(system_prompt);
        if let Some(path) = args.transcript.as_ref() {
            engine.set_transcript_checkpoint(path.clone());
        }

        let events = if let Some(path) = args.event_log.as_deref() {
            let log = Arc::new(lifecycle::LifecycleLog::create(path)?);
            if let Some(transcript) = args.transcript.as_ref() {
                if let (Ok(event_path), Ok(transcript_path)) =
                    (path.canonicalize(), transcript.canonicalize())
                {
                    anyhow::ensure!(
                        event_path != transcript_path,
                        "event log and transcript must be different files"
                    );
                }
            }
            log.started()?;
            Some(log)
        } else {
            None
        };

        let cancel = shutdown::one_shot_cancellation_token()?;
        let response = if let Some(events) = events.as_ref() {
            let message = if args.image.is_empty() {
                api::types::Message::user(prompt)
            } else {
                let images = image_input::load_images(&args.image)?;
                api::types::Message::user_with_images(prompt, images)
            };
            engine
                .submit_observed(message, cancel.clone(), events.clone())
                .await
        } else if args.image.is_empty() {
            engine.submit(prompt, cancel.clone()).await
        } else {
            let images = image_input::load_images(&args.image)?;
            engine
                .submit_message(
                    api::types::Message::user_with_images(prompt, images),
                    cancel.clone(),
                )
                .await
        };
        let response = shutdown::classify_one_shot_response(response, cancel.is_cancelled());
        // Classify the failure for the transcript, the JSON output, and the
        // exit code. Cancellation wins because the engine reports a clean
        // interrupt rather than an error.
        let failure: Option<query::FailureRecord> = if response.is_ok() {
            None
        } else if cancel.is_cancelled() {
            Some(query::FailureRecord::cancelled(
                engine.last_failure().map(|f| f.attempts).unwrap_or(1),
            ))
        } else {
            Some(
                engine
                    .last_failure()
                    .cloned()
                    .unwrap_or_else(query::FailureRecord::unclassified),
            )
        };
        let mut artifact_errors = Vec::new();
        if let Some(path) = args.transcript.as_deref() {
            let error = response.as_ref().err().map(ToString::to_string);
            let outcome = match (&response, &error) {
                (Ok(result), _) => output::TranscriptOutcome::Completed { result },
                (Err(_), Some(message)) => output::TranscriptOutcome::Error {
                    message,
                    failure: failure.as_ref(),
                },
                (Err(_), None) => unreachable!("errors always render a message"),
            };
            let transcript = output::OneShotTranscript::new(
                engine.model(),
                &engine.cost,
                engine.messages(),
                engine.tool_trace(),
                engine.execution_timing(),
                outcome,
            )
            .with_archive(engine.archive());
            if let Err(error) = output::write_transcript(path, &transcript) {
                artifact_errors.push(format!("Transcript failed: {error:#}"));
            }
        }
        if let Some((_, path, _)) = saved_session.as_ref() {
            if let Err(error) = session::save_engine(path, &engine) {
                let recovery = match session::write_engine_recovery(path, &engine) {
                    Ok(path) => format!("Recovery written to {}", path.display()),
                    Err(error) => format!("Recovery failed: {error}"),
                };
                artifact_errors.push(format!("Session save failed: {error}. {recovery}"));
            }
        }
        if let Some(events) = events.as_ref() {
            if let Err(error) = events.finished(response.is_ok()) {
                artifact_errors.push(format!("Lifecycle log failed: {error}"));
            }
        }
        for error in &artifact_errors {
            eprintln!("{error}. Inspect tool effects before retrying.");
        }
        let saved_ok = artifact_errors.is_empty();
        let json = matches!(
            args.output_format.unwrap_or_default(),
            cli::OutputFormat::Json
        );
        if !json {
            if let Some((id, _, _)) = saved_session.as_ref() {
                eprintln!("Session: {id}");
            }
        }
        match response {
            Ok(response) => {
                if json {
                    let mut output =
                        output::OneShotOutput::new(&response, engine.model(), &engine.cost)
                            .with_session(saved_session.as_ref().map(|(id, _, _)| id.as_str()));
                    output.artifact_errors = artifact_errors;
                    serde_json::to_writer(std::io::stdout().lock(), &output)?;
                    println!();
                } else {
                    print!("{response}");
                }
                return Ok(if saved_ok {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                });
            }
            Err(error) => {
                let message = error.to_string();
                let failure = failure.expect("failed responses are classified");
                if json {
                    // Always give supervisors a machine-readable outcome, not
                    // just a stderr string and exit status.
                    let mut output = output::OneShotOutput::failed(
                        engine.model(),
                        &engine.cost,
                        &message,
                        Some(&failure),
                    )
                    .with_session(saved_session.as_ref().map(|(id, _, _)| id.as_str()));
                    output.artifact_errors = artifact_errors;
                    serde_json::to_writer(std::io::stdout().lock(), &output)?;
                    println!();
                }
                eprintln!("Error: {error:?}");
                return Ok(ExitCode::from(failure.kind.exit_code()));
            }
        }
    }

    let _update_check = updates::start(&config.updates);

    // Run session-start hooks
    plugin::PluginRegistry::execute_side_effects(
        &plugin_registry,
        &config::HookTrigger::OnSessionStart,
        None,
    )
    .await?;

    if args.tui {
        let mut models = config.selectable_models()?;
        if let Some(cli_model) = args.model.as_deref() {
            models.retain(|configured| {
                configured.binding.profile != cli_model && configured.binding.model != cli_model
            });
            models.insert(0, requested_model.clone());
        }
        return tui::run(&config, plugin_registry, models, &args)
            .await
            .map(|()| ExitCode::SUCCESS);
    }

    // Resume a previous session if requested. The matched id is handed to
    // the REPL so it continues that session instead of forking a new one.
    let mut resumed_id = None;
    let mut resolved_model = requested_model;
    let mut resumed_messages = None;
    if let Some(ref session_id) = args.resume {
        match session::find_session(session_id)? {
            Some((sid, path)) => {
                let writer = session::lock_session(&sid)?;
                let (meta, messages) = session::load_session(&path)?;
                if meta.recovered_messages > 0 {
                    eprintln!("Warning: recovered session with {} unreadable message(s) replaced by placeholders; original rows retained in the database.", meta.recovered_messages);
                }
                resolved_model = match meta.model_binding.as_ref() {
                    Some(binding) => {
                        config.resolve_resume_binding(binding, args.accept_endpoint_change)?
                    }
                    None => config.resolve_model(&meta.model).map_err(|error| {
                        anyhow::anyhow!(
                            "Session {} uses legacy model '{}', which cannot be resolved: {error}. \
                             Add a matching model profile or start a new session.",
                            meta.id,
                            meta.model
                        )
                    })?,
                };
                eprintln!(
                    "Resumed session {} ({}, {} messages, {})",
                    meta.id,
                    meta.model,
                    messages.len(),
                    meta.cwd
                );
                resumed_messages = Some(messages);
                resumed_id = Some((sid, writer));
            }
            None => {
                anyhow::bail!("Session not found: {session_id}");
            }
        }
    }

    let mut engine = build_engine(&config, &resolved_model, plugin_registry.clone()).await?;
    if let Some(messages) = resumed_messages {
        engine.set_messages(messages);
        engine
            .prepare_context_estimate(&tokio_util::sync::CancellationToken::new())
            .await?;
        if let Some((id, _)) = resumed_id.as_ref() {
            engine.set_archive(session::load_archive(&std::path::PathBuf::from(format!(
                "sqlite://{id}"
            )))?);
        }
    }
    repl::run(engine, &config, plugin_registry, resumed_id, resolved_model)
        .await
        .map(|()| ExitCode::SUCCESS)
}

async fn build_engine(
    config: &config::Config,
    resolved: &config::ResolvedModel,
    plugins: Arc<plugin::PluginRegistry>,
) -> Result<query::Engine> {
    let model = &resolved.binding.model;
    let metadata = model_catalog::resolve(resolved).await;
    let provider = build_provider(resolved)?;
    tracing::info!(
        "Provider: {} ({}, profile {})",
        provider.name(),
        model,
        resolved.binding.profile
    );

    let resolved_for_factory = resolved.clone();
    let agent_factory: tools::agent::ProviderFactory = Box::new(move || {
        build_provider(&resolved_for_factory).expect("failed to build agent provider")
    });
    let sandbox_policy = Arc::new(sandbox::SandboxPolicy::from_native_tool_policy(
        config.native_tool_filesystem_policy,
        std::env::current_dir()?,
    )?);
    let command_sandbox = Arc::new(command_sandbox::CommandSandbox::new(
        config.bash_filesystem_policy,
        std::env::current_dir()?,
    )?);
    let permission_policy =
        permissions::PermissionPolicy::new(config.permission_mode, config.permission_rules()?);
    let mut tool_registry = tools::ToolRegistry::new_with_agent_factory(
        agent_factory,
        model.clone(),
        metadata,
        permission_policy.clone(),
        config.is_project_trusted(),
        sandbox_policy,
        command_sandbox.clone(),
    );
    tool_registry.configure_managed_tasks(config, resolved)?;
    if config.is_project_trusted()
        && !config.managed_read_only
        && !secrets::current().requests.is_empty()
    {
        tool_registry.add_tools(vec![Box::new(tools::secret_fetch::SecretFetch(
            secrets::current(),
        ))])?;
    }
    tool_registry.add_tools(bootstrap::connect_mcp_tools(config, &command_sandbox).await)?;
    if !config.managed_read_only {
        tool_registry.configure_live_mcp(config);
    }

    let permission_checker = permission_policy.checker();
    let discovery = config
        .model_profiles
        .get(&resolved.binding.profile)
        .and_then(|profile| profile.tool_discovery)
        .unwrap_or(config.tool_discovery);
    tool_registry.configure_discovery(discovery, &permission_checker);
    let mut engine = query::Engine::new(provider, tool_registry, permission_checker, model);
    engine.chat_settings().trusted = config.is_project_trusted();
    engine.set_model_binding(resolved.binding.clone());
    engine.set_plugins(plugins);
    engine.set_auto_compact_threshold(config.auto_compact_threshold);
    engine.set_max_tokens(config.max_tokens);
    engine.set_max_rounds(config.max_rounds);
    engine.set_model_metadata(metadata);
    Ok(engine)
}

/// Build a provider from config.
fn build_provider(resolved: &config::ResolvedModel) -> Result<Box<dyn api::Provider>> {
    let binding = &resolved.binding;
    let api_key = resolved.resolve_api_key().unwrap_or_default();
    if api_key.is_empty() && resolved.requires_api_key() {
        let login_hint = providers::for_binding(binding)
            .filter(|descriptor| descriptor.auth != providers::AuthFlow::None)
            .map(|descriptor| format!(" or run `claux auth login {}`", descriptor.id))
            .unwrap_or_default();
        anyhow::bail!(
            "No API key found for profile '{}' (provider '{}'). Set {}{} or update \
             ~/.config/claux/config.toml.",
            binding.profile,
            binding.provider_name,
            binding.api_key_env,
            login_hint,
        );
    }
    match binding.provider_kind {
        config::ProviderKind::Openai => {
            let base_url = binding.base_url.as_deref().ok_or_else(|| {
                anyhow::anyhow!("saved provider '{}' has no base URL", binding.provider)
            })?;
            match binding.protocol {
                config::OpenAIProtocol::ChatCompletions | config::OpenAIProtocol::OpenRouter => {
                    Ok(Box::new(
                        api::OpenAICompatProvider::new(
                            base_url,
                            &api_key,
                            &binding.model,
                            &binding.provider_name,
                            binding.reasoning_effort.as_deref(),
                        )
                        .with_openrouter_compat(
                            binding.protocol == config::OpenAIProtocol::OpenRouter,
                        )
                        .with_timeouts(binding.timeouts)
                        .with_prompt_caching(binding.prompt_caching)
                        .with_reasoning_content_replay(binding.replay_reasoning_content)
                        .with_eof_without_finish_reason(binding.allow_eof_without_finish_reason),
                    ))
                }
                config::OpenAIProtocol::Responses => Ok(Box::new(
                    api::OpenAIResponsesProvider::new(
                        base_url,
                        &api_key,
                        &binding.model,
                        &binding.provider_name,
                        binding.reasoning_effort.as_deref(),
                    )
                    .with_timeouts(binding.timeouts),
                )),
            }
        }
        config::ProviderKind::Anthropic => {
            if binding.reasoning_effort.is_some() {
                tracing::warn!(profile = %binding.profile,
                    "reasoning_effort is not supported by the Anthropic adapter and will be ignored");
            }
            if api_key.is_empty() {
                anyhow::bail!(
                    "No authentication found for profile '{}'. Set {}.",
                    binding.profile,
                    binding.api_key_env
                );
            }
            let key = config::AnthropicApiKey::new(api_key);
            Ok(Box::new(
                (match binding.base_url.as_deref() {
                    Some(base_url) => {
                        api::AnthropicProvider::with_base_url(key, &binding.model, base_url)
                    }
                    None => api::AnthropicProvider::new(key, &binding.model),
                })
                .with_timeouts(binding.timeouts),
            ))
        }
    }
}
