use clap::Parser;
use deepseek::cli::Cli;
use deepseek::client::AppError;
use deepseek::client::http::DeepSeekClient;
use deepseek::config::{
    SystemPromptConfig, eprint_verbose_info, format_api_key_display, load,
};
use deepseek::execute::{ExecuteOptions, execute};
use deepseek::message::Message;
use deepseek::prompt::resolve_prompt_from_stdin;
use deepseek::record::{Record, RecordConfig, append_record, show_system_prompt};
use deepseek::run::{RunOptions, run_with};
use std::io::IsTerminal;
use std::process;

fn handle_error_and_exit(err: AppError, verbose: bool) -> ! {
    // A closed downstream pipe (`deepseek ... | head -n 5`) is user intent, not
    // an error: exit quietly so the pipeline does not print noise.
    if err.is_broken_pipe() {
        process::exit(0);
    }
    let (code, message) = err.classify();
    if verbose {
        eprintln!("Error: {}", err);
        let mut source = std::error::Error::source(&err);
        while let Some(cause) = source {
            eprintln!("  caused by: {}", cause);
            source = cause.source();
        }
    } else {
        eprintln!("{}", message);
    }
    process::exit(code);
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let verbose = cli.verbose;

    let effective_config = load(
        cli.config.as_deref(),
        cli.provider.as_deref(),
        cli.model.as_deref(),
        verbose,
        // A plain `--dry-run` needs no key, but `--execute --dry-run` still
        // calls the API to generate the command, so the key stays required.
        cli.dry_run && !cli.execute,
    )
    .unwrap_or_else(|e| {
        let message = e.to_string();
        eprintln!("Config error: {}", message);
        if verbose {
            let mut source = std::error::Error::source(&e);
            while let Some(cause) = source {
                let cause_message = cause.to_string();
                // Parse/read errors already include their source in the
                // top-level message; don't print the same text twice.
                if !message.contains(&cause_message) {
                    eprintln!("  caused by: {}", cause_message);
                }
                source = cause.source();
            }
        }
        process::exit(1);
    });

    // Merge config-file prompt sources with CLI flags once; all three scenes
    // (chat, -e generation, -e describe) consume the same spec.
    let system = SystemPromptConfig::from_sources(
        &effective_config.prompts,
        cli.system_prompt.as_deref(),
        &cli.append_system_prompt,
    );

    // With `--execute`, `--dry-run` means "generate the command but do not run
    // it", which requires an API call — so the config-only early exit below is
    // skipped in that mode.
    if cli.dry_run && !cli.execute {
        // Diagnostics go to stderr so `deepseek ... > out.txt` stays clean.
        eprintln!("Effective config:");
        eprintln!("  Provider:  {}", effective_config.provider);
        eprintln!("  BaseURL:   {}", effective_config.base_url);
        eprintln!("  Model:     {}", effective_config.model);
        eprintln!(
            "  API Key:   {}",
            format_api_key_display(&effective_config.api_key)
        );
        // Report the effective prompt (replacement + appends), not just the
        // replace segment, so this line agrees with `--show-system-prompt` and
        // with what would actually be sent when appends are configured.
        let dry_system = system.compose(None);
        if let Some(ref s) = dry_system {
            eprintln!("  System:    <{} chars>", s.chars().count());
        }
        if cli.show_system_prompt {
            let _ = show_system_prompt(dry_system.as_deref(), &mut std::io::stderr().lock());
        }
        eprintln!(
            "Dry run: request would be sent to {} (model: {})",
            effective_config.base_url, effective_config.model
        );
        process::exit(0);
    }

    if verbose && let Some(ref key) = effective_config.api_key {
        // Report the effective prompt (replacement + appends), matching
        // `--dry-run` and `--show-system-prompt`.
        let verbose_system = system.compose(None);
        eprint_verbose_info(
            key,
            &effective_config.base_url,
            &effective_config.model,
            verbose_system.as_deref(),
        );
    }

    let record_config = cli.record.then(|| RecordConfig::new(!cli.no_record_reasoning));

    let prompt = resolve_prompt_from_stdin(cli.prompt.clone())
        .unwrap_or_else(|e| handle_error_and_exit(AppError::Prompt(e), verbose));

    let Some(api_key) = effective_config.api_key else {
        eprintln!("Config error: api_key not configured");
        process::exit(1);
    };
    let client = match DeepSeekClient::new(effective_config.base_url, api_key) {
        Ok(client) => client,
        Err(e) => handle_error_and_exit(e, verbose),
    };

    if cli.execute {
        // Interactive confirmation is only safe when all three streams are
        // terminals: stdin for the single-key menu, stdout for the command's
        // own output, and stderr for the command text and menu itself. If
        // stderr is redirected (e.g. `2>/dev/null`) the user would confirm a
        // command they cannot see, so fall back to printing it without running.
        let interactive = std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal();
        let color = std::io::stderr().is_terminal();
        let decision = match execute(
            &client,
            ExecuteOptions {
                model: &effective_config.model,
                prompt,
                system: &system,
                disable_thinking: cli.no_thinking,
                stream: !cli.no_stream,
                dry_run: cli.dry_run,
                interactive,
                color,
                show_system_prompt: cli.show_system_prompt,
                record: record_config.clone(),
            },
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        )
        .await
        {
            Ok(decision) => decision,
            Err(e) => handle_error_and_exit(e, verbose),
        };
        process::exit(decision.exit_code());
    }

    // Assemble the message list here — the only place that knows the CLI
    // shape (optional system + one user prompt). The runner, client and wire
    // layer all consume a generic message list, so a future session/tool loop
    // only needs to build a longer list at this boundary.
    // In plain chat there is no built-in base: replace (if any) and appends
    // are assembled directly into the system message.
    let chat_system = system.compose(None);
    let mut messages = Vec::new();
    if cli.show_system_prompt {
        let _ = show_system_prompt(chat_system.as_deref(), &mut std::io::stderr().lock());
    }
    if let Some(sys) = chat_system.as_deref() {
        messages.push(Message::system(sys));
    }
    messages.push(Message::user(&prompt));

    let options = RunOptions {
        model: &effective_config.model,
        messages,
        disable_thinking: cli.no_thinking,
        stream: !cli.no_stream,
        // ANSI colour is only ever emitted on stderr, and only for a human at
        // a terminal. stdout stays byte-clean for pipes and redirection.
        color: std::io::stderr().is_terminal(),
    };
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let result = run_with(&client, &options, stdout.lock(), stderr.lock()).await;
    match result {
        Ok(outcome) => {
            if let Some(cfg) = &record_config {
                let system = chat_system.as_deref().unwrap_or("");
                let reasoning = if cfg.log_reasoning {
                    outcome.reasoning.as_str()
                } else {
                    ""
                };
                let record = Record::new(
                    "chat",
                    &effective_config.model,
                    system,
                    &prompt,
                    reasoning,
                    &outcome.answer,
                    None,
                    None,
                    None,
                );
                if let Err(e) = append_record(&cfg.path, &record) {
                    eprintln!("Warning: could not write record: {e}");
                }
            }
        }
        Err(e) => handle_error_and_exit(e, verbose),
    }
}
