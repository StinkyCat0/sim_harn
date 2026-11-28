//! `sim_harn` — init, run, eval, inspect, SIM, providers, tool server, daemon.
//! Exit codes: 0 ok, 2 usage, 3 run failed, 4 guard denied, 5 approval
//! required.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use harness_core::{Clock, Config, StatePaths, SystemClock};
use harness_eval::SplitName;
use harness_loop::RunContext;
use harness_provider::subscription_login::{ChatGptBrowserLogin, ChatGptDeviceLogin, ClaudeLogin};
use harness_provider::{ProviderConfig, Subscription};
use harness_schema::{
    schema_document, validate, Budget, BundleId, EvalCase, EvalReport, PolicyRef, ProblemId, RunId,
    RunManifest, RunStatus, SimRecord, Split,
};
use harness_sim::{Evaluator, RoundConfig, RoundError, RoundEval, RoundSummary};

// A closed pipe (`sim_harn inspect <run> | head`) is not a harness failure.
macro_rules! println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}
macro_rules! print {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = write!(std::io::stdout(), $($arg)*);
    }};
}

const HELP: &str = "\
sim_harn — a verbose coding-agent harness

USAGE
  sim_harn init [--id <bundleId>] [--domain <domain>]
  sim_harn chat [--harness <name>] [--session <id>]
  sim_harn run --task <text> --harness <path> [--policy scripted|model]
               [--split none|evolve|heldOut] [--workspace <dir>]
  sim_harn eval --split evolve|heldOut [--policy scripted|model]
  sim_harn improve --harness <path> [--rounds <n>] [--k <n>]
                   [--split evolve|heldOut] [--selector model|rule]
                   [--run <runId>] [--sim <path>]
  sim_harn inspect <runId>
  sim_harn sim show <runId>
  sim_harn sim continue --from <runId> --harness <path> --domain <domain>
  sim_harn provider show|test|set [flags]
  sim_harn login anthropic|openai [--device]
  sim_harn logout anthropic|openai
  sim_harn tool-serve --provider builtin|echo
  sim_harn serve
  sim_harn desktop

ENV
  SIM_HARN_PORT          serve port (default 7411)
  SIM_HARN_BROWSER       browser command for desktop mode
  OPENAI_API_KEY         openai preset key
  DEEPSEEK_API_KEY       deepseek preset key
  ANTHROPIC_API_KEY      anthropic preset key
";

const USING_USAGE: u8 = 2;
const RUN_FAILED: u8 = 3;
const GUARD_DENIED: u8 = 4;
const APPROVAL_REQUIRED: u8 = 5;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Some("init") => init(&args[1..]),
        Some("chat") => chat(&args[1..]),
        Some("run") => run(&args[1..]),
        Some("eval") => eval(&args[1..]),
        Some("improve") => improve(&args[1..]),
        Some("inspect") => inspect(&args[1..]),
        Some("sim") => sim(&args[1..]),
        Some("provider") => provider(&args[1..]),
        Some("login") => login(&args[1..]),
        Some("logout") => logout(&args[1..]),
        Some("tool-serve") => tool_serve(&args[1..]),
        Some("serve") => daemon_serve(),
        Some("desktop") => daemon_desktop(&args[1..]),
        Some(other) => {
            eprintln!("sim_harn: unknown argument `{other}`\n");
            print!("{HELP}");
            ExitCode::from(USING_USAGE)
        }
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].as_str())
}

fn cwd() -> Result<PathBuf, ExitCode> {
    std::env::current_dir().map_err(|error| {
        eprintln!("sim_harn: {error}");
        ExitCode::from(RUN_FAILED)
    })
}

fn init(args: &[String]) -> ExitCode {
    let id = flag(args, "--id").unwrap_or("coding-default");
    let domain = flag(args, "--domain").unwrap_or("coding_source");
    let Ok(id) = BundleId::parse(id) else {
        eprintln!("sim_harn init: invalid bundle id `{id}`");
        return ExitCode::from(USING_USAGE);
    };
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    match harness_artifact::bundle_layout::init_bundle(&root, &id, domain) {
        Ok(path) => match harness_artifact::digest_bundle(&path) {
            Ok(digest) => {
                println!("{}  {}", path.display(), digest);
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("sim_harn init: {error}");
                ExitCode::from(RUN_FAILED)
            }
        },
        Err(error) => {
            eprintln!("sim_harn init: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

fn split_from(raw: &str) -> Option<Split> {
    match raw {
        "none" => Some(Split::None),
        "evolve" => Some(Split::Evolve),
        "heldOut" | "heldout" => Some(Split::HeldOut),
        _ => None,
    }
}

fn policy_label(kind: harness_provider::ProviderKind, model: &str) -> PolicyRef {
    let provider = match kind {
        harness_provider::ProviderKind::OpenAi => "openai",
        harness_provider::ProviderKind::Anthropic => "anthropic",
        harness_provider::ProviderKind::Gemini => "gemini",
        harness_provider::ProviderKind::OpenAiCodex => "openai-codex",
    };
    PolicyRef {
        provider: provider.to_string(),
        model: model.to_string(),
    }
}

fn run(args: &[String]) -> ExitCode {
    let Some(task) = flag(args, "--task") else {
        eprintln!("sim_harn run: --task is required");
        return ExitCode::from(USING_USAGE);
    };
    let Some(harness_path) = flag(args, "--harness") else {
        eprintln!("sim_harn run: --harness is required");
        return ExitCode::from(USING_USAGE);
    };
    let split = match split_from(flag(args, "--split").unwrap_or("none")) {
        Some(split) => split,
        None => {
            eprintln!("sim_harn run: --split must be none, evolve, or heldOut");
            return ExitCode::from(USING_USAGE);
        }
    };
    let policy_kind = flag(args, "--policy").unwrap_or("scripted");
    if !matches!(policy_kind, "scripted" | "model") {
        eprintln!("sim_harn run: --policy must be scripted or model");
        return ExitCode::from(USING_USAGE);
    }
    let workspace = match flag(args, "--workspace") {
        Some(path) => PathBuf::from(path),
        None => match cwd() {
            Ok(root) => root,
            Err(code) => return code,
        },
    };
    let harness = PathBuf::from(harness_path);
    let bundle = match harness_artifact::load(&harness) {
        Ok(bundle) => bundle,
        Err(error) => {
            eprintln!("sim_harn run: {error}");
            return ExitCode::from(USING_USAGE);
        }
    };
    let profile = match harness_artifact::load_profile(&harness) {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("sim_harn run: {error}");
            return ExitCode::from(USING_USAGE);
        }
    };
    let digest = match harness_artifact::digest_bundle(&harness) {
        Ok(digest) => digest,
        Err(error) => {
            eprintln!("sim_harn run: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };

    let run_id = harness_eval::suite::new_run_id();
    let paths = StatePaths::new(&workspace);
    if let Err(error) = paths.ensure() {
        eprintln!("sim_harn run: {error}");
        return ExitCode::from(RUN_FAILED);
    }
    let run_dir = paths.run_dir(run_id.as_str());
    let dispatcher = match harness_tools::BuiltinProvider::with_descriptors_at(
        &workspace,
        profile.tools.clone(),
    ) {
        Ok(provider) => provider,
        Err(error) => {
            eprintln!("sim_harn run: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let sandbox = dispatcher.sandbox_arc();

    let model_config = if policy_kind == "model" {
        match harness_provider::resolve() {
            Some(resolved) => Some(resolved.config),
            None => {
                eprintln!(
                    "sim_harn run: no model configured (provider.json or OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY)"
                );
                return ExitCode::from(RUN_FAILED);
            }
        }
    } else {
        None
    };
    let label = match &model_config {
        Some(config) => policy_label(config.kind, &config.model),
        None => PolicyRef {
            provider: "scripted".into(),
            model: "scripted".into(),
        },
    };

    let mut ctx = match RunContext::new(
        run_id.clone(),
        workspace.clone(),
        Box::new(dispatcher),
        sandbox,
        Arc::new(SystemClock) as Arc<dyn Clock>,
        &run_dir,
        label.clone(),
    ) {
        Ok(ctx) => ctx,
        Err(error) => {
            eprintln!("sim_harn run: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    // The bundle sets the harness's context ceiling; a model run is also held
    // to the model's own window, with its reply ceiling kept free.
    let (budget_tokens, reserve_tokens) = match &model_config {
        Some(config) => config.fit_window(profile.context_budget_tokens),
        None => (profile.context_budget_tokens, profile.reserve_tokens),
    };
    ctx.config = Config {
        system_prompt: profile.system_prompt.clone(),
        budget_tokens,
        reserve_tokens,
        max_tool_tokens: ((budget_tokens - reserve_tokens) / 16).max(2000),
        summarize_batch: 6,
        summary_max_tokens: 300,
        keep_recent: 6,
        ..Config::default()
    };
    ctx.budget = profile.budget.clone();
    if let Some(max_turns) = flag(args, "--max-turns").and_then(|value| value.parse().ok()) {
        ctx.budget.max_turns = max_turns;
    }
    ctx.guard.soft_guard = profile.soft_guard;
    ctx.redact_patterns = profile.redaction_patterns.clone();
    ctx.trace
        .set_redaction_patterns(profile.redaction_patterns.clone());
    ctx.domain = bundle.domain.clone();
    ctx.benchmark = "local_coding_v1".into();

    let manifest = RunManifest {
        v: 1,
        run_id: run_id.clone(),
        created_at: now_ms(),
        task: task.to_string(),
        domain: bundle.domain.clone(),
        benchmark: "local_coding_v1".into(),
        split,
        policy: label,
        harness_digest: digest,
        budget: ctx.budget.clone(),
        workspace_root: workspace.display().to_string(),
        parent_run_id: None,
        sim_path: Some(
            harness_sim::sim_path_for(&workspace, &run_id)
                .display()
                .to_string(),
        ),
    };
    if let Err(error) = write_manifest(&run_dir, &manifest) {
        eprintln!("sim_harn run: {error}");
        return ExitCode::from(RUN_FAILED);
    }
    let sim_path = harness_sim::sim_path_for(&workspace, &run_id);
    if !sim_path.exists() {
        if let Err(error) = harness_sim::save_record(&sim_path, &SimRecord::empty()) {
            eprintln!("sim_harn run: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    }

    let mut policy: Box<dyn harness_loop::Policy> = match model_config {
        Some(config) => Box::new(harness_loop::ModelPolicy::new(config)),
        None => Box::new(
            harness_loop::ScriptedPolicy::new(vec![
                harness_loop::PolicyAction::Call {
                    tool: "list_dir".into(),
                    arguments: serde_json::json!({"path": ".", "depth": 1}),
                },
                harness_loop::PolicyAction::Stop {
                    reason: "scripted run complete".into(),
                },
            ])
            .closing("scripted run complete"),
        ),
    };
    let task_prompt = profile.task_prompt(task);
    let report = harness_loop::run_loop(&task_prompt, &mut ctx, policy.as_mut());

    let report_path = run_dir.join("report.json");
    if let Ok(encoded) = serde_json::to_vec_pretty(&report) {
        let _ = std::fs::write(&report_path, encoded);
    }
    println!(
        "{}  status={}  turns={}  tools={}  trace={}",
        report.run_id,
        serde_json::to_value(report.status)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| format!("{:?}", report.status)),
        report.turns,
        report.tool_calls,
        report.trace_path.display()
    );
    println!("{}", report.reason);

    if report.status == RunStatus::Error {
        ExitCode::from(RUN_FAILED)
    } else if report.approvals_required > 0 {
        ExitCode::from(APPROVAL_REQUIRED)
    } else if report.blocked > 0 {
        ExitCode::from(GUARD_DENIED)
    } else {
        ExitCode::SUCCESS
    }
}

fn write_manifest(run_dir: &Path, manifest: &RunManifest) -> Result<(), String> {
    std::fs::create_dir_all(run_dir).map_err(|error| error.to_string())?;
    let value = serde_json::to_value(manifest).map_err(|error| error.to_string())?;
    let schema =
        schema_document::document("harness/run-manifest.schema.json").expect("run manifest schema");
    if let Err(errors) = validate(&schema, &value) {
        return Err(format!("run manifest: {errors:?}"));
    }
    let bytes = serde_json::to_vec_pretty(manifest).map_err(|error| error.to_string())?;
    std::fs::write(run_dir.join("manifest.json"), bytes).map_err(|error| error.to_string())
}

fn load_chat_history(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn save_chat_history(path: &Path, history: &[String]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut text = history.join("\n");
    text.push('\n');
    if std::fs::write(path, text).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
}

/// Interactive coding session. One process, one conversation; `/new` starts a
/// fresh transcript, `--session` resumes a stored one.
fn chat(args: &[String]) -> ExitCode {
    let harness = flag(args, "--harness");
    let mut session = flag(args, "--session").map(str::to_string);
    let mut last_files: Vec<String> = Vec::new();
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    let history_path = root.join(".sim_harn").join("chat_history");
    let mut history = load_chat_history(&history_path);
    match harness_provider::resolve() {
        Some(resolved) => println!(
            "sim_harn chat · {:?} · {} · /help for commands",
            resolved.config.kind, resolved.config.model
        ),
        None => println!(
            "sim_harn chat · no provider configured · save a key in the Provider tab, export OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY, or run `sim_harn login anthropic|openai`"
        ),
    }
    if !root.join("harness").is_dir() {
        println!("no harness yet; the first turn creates harness/coding-default");
    }

    loop {
        print!("you> ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line);
        match read {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                eprintln!("\nsim_harn chat: {error}");
                return ExitCode::from(RUN_FAILED);
            }
        }
        let raw = line.trim();
        if raw.is_empty() {
            continue;
        }
        let prompt = if raw == "!!" {
            match history.last() {
                Some(last) => last.clone(),
                None => {
                    println!("no previous input");
                    continue;
                }
            }
        } else if let Some(index) = raw
            .strip_prefix('!')
            .and_then(|value| value.parse::<usize>().ok())
        {
            match index.checked_sub(1).and_then(|index| history.get(index)) {
                Some(entry) => entry.clone(),
                None => {
                    println!("history entry {index} does not exist");
                    continue;
                }
            }
        } else {
            raw.to_string()
        };
        if raw != "!!" && !raw.starts_with('!') {
            history.push(prompt.clone());
            if history.len() > 500 {
                history.drain(..history.len() - 500);
            }
            save_chat_history(&history_path, &history);
        }
        match prompt.as_str() {
            "/exit" | "/quit" => break,
            "/history" => {
                let start = history.len().saturating_sub(20);
                for (index, entry) in history.iter().enumerate().skip(start) {
                    println!("{:>4}  {entry}", index + 1);
                }
                continue;
            }
            "/help" => {
                println!(
                    "commands: /help, /new, /session, /model, /sim, /history, /approve <prefix>, /undo, /files, /exit\n\
                     `!!` repeats the last input and `!N` repeats history entry N.\n\
                     anything else is sent to the agent with tools enabled."
                );
                continue;
            }
            "/new" => {
                session = None;
                println!("new session");
                continue;
            }
            "/session" => {
                println!("{}", session.as_deref().unwrap_or("(not started)"));
                continue;
            }
            "/sim" => {
                let Some(id) = session.as_deref() else {
                    println!("no session yet");
                    continue;
                };
                let path = root
                    .join(".sim_harn")
                    .join("sim")
                    .join(format!("{id}.json"));
                match harness_sim::load_record(&path) {
                    Ok(record) => print_sim(&record),
                    Err(error) => println!("no session SIM yet: {error}"),
                }
                continue;
            }
            p if p.starts_with("/approve ") => {
                let Some(id) = session.as_deref() else {
                    println!("no session yet");
                    continue;
                };
                let prefix = p.trim_start_matches("/approve ").trim();
                if prefix.is_empty() {
                    println!("usage: /approve <tool name or command prefix>");
                    continue;
                }
                match harness_daemon::chat::approve_session(&root, id, prefix) {
                    Ok(grants) => {
                        println!("approved {:?}; grants: {:?}", prefix, grants);
                        println!("resend the request to use the grant");
                    }
                    Err(error) => println!("approve failed: {error}"),
                }
                continue;
            }
            "/undo" => {
                let Some(id) = session.as_deref() else {
                    println!("no session yet");
                    continue;
                };
                match harness_daemon::chat::undo_session(&root, id) {
                    Ok(snapshot) => {
                        println!("restored snapshot {snapshot}");
                        last_files.clear();
                    }
                    Err(error) => println!("undo failed: {error}"),
                }
                continue;
            }
            "/files" => {
                if last_files.is_empty() {
                    println!("no file changes recorded in the last turn");
                } else {
                    for path in &last_files {
                        println!("{path}");
                    }
                }
                continue;
            }
            "/model" => {
                match harness_provider::resolve() {
                    Some(resolved) => println!(
                        "{:?} · {} · {}",
                        resolved.config.kind, resolved.config.model, resolved.config.base_url
                    ),
                    None => println!("no provider configured"),
                }
                continue;
            }
            _ => {}
        }

        match harness_daemon::chat_once(&root, &prompt, session.as_deref(), harness, true) {
            Ok(outcome) => {
                session = Some(outcome.session_id.clone());
                match &outcome.text {
                    Some(text) => println!("\n{text}\n"),
                    None => println!("\n{}\n", outcome.reason),
                }
                let failed_steps: Vec<_> = outcome.steps.iter().filter(|step| !step.ok).collect();
                println!(
                    "[{} · {} turn(s) · {} tool call(s) · {} step(s){}]",
                    outcome.status,
                    outcome.turns,
                    outcome.tool_calls,
                    outcome.steps.len(),
                    if failed_steps.is_empty() {
                        String::new()
                    } else {
                        format!(" · {} failed", failed_steps.len())
                    }
                );
                for step in &outcome.steps {
                    if matches!(step.kind.as_str(), "tool" | "guard" | "verify") {
                        println!(
                            "  {:<6} {:<8} {}",
                            if step.ok { "ok" } else { "FAIL" },
                            step.kind,
                            step.label
                        );
                    }
                }
                println!("  trace: {}\n", outcome.trace_path);
                println!("  sim:   {}\n", outcome.sim_path);
                last_files = outcome.files_changed.clone();
                if !last_files.is_empty() {
                    println!("  changed: {}", last_files.join(", "));
                }
                if let Some(snapshot) = &outcome.snapshot {
                    println!("  undo: /undo (snapshot {snapshot})");
                }
            }
            Err(harness_daemon::ChatError::NoProvider) => {
                eprintln!("sim_harn chat: no provider configured");
                return ExitCode::from(RUN_FAILED);
            }
            Err(error) => {
                eprintln!("sim_harn chat: {error}");
            }
        }
    }
    ExitCode::SUCCESS
}

fn eval(args: &[String]) -> ExitCode {
    let split = flag(args, "--split").unwrap_or("evolve");
    let split = match split {
        "evolve" => SplitName::Evolve,
        "heldout" | "heldOut" => SplitName::HeldOut,
        other => {
            eprintln!("sim_harn eval: unknown split `{other}`");
            return ExitCode::from(USING_USAGE);
        }
    };
    let policy = flag(args, "--policy").unwrap_or("scripted");
    if !matches!(policy, "scripted" | "model") {
        eprintln!("sim_harn eval: --policy must be scripted or model");
        return ExitCode::from(USING_USAGE);
    }
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    let report = if policy == "model" {
        let Some(resolved) = harness_provider::resolve() else {
            eprintln!("sim_harn eval: no provider configured");
            return ExitCode::from(RUN_FAILED);
        };
        println!("model eval: this uses the provider and costs tokens");
        harness_eval::run_model_split_with_harness(
            &root,
            split,
            Some(&root.join("harness").join("coding-default")),
            &ModelCases {
                config: resolved.config,
            },
        )
    } else {
        harness_eval::run_split(&root, split, &harness_eval::ScriptedCases)
    };
    match report {
        Ok(report) => {
            println!(
                "{}/{}  score {:.2}",
                report.passed, report.total, report.score
            );
            if report.passed == report.total {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(RUN_FAILED)
            }
        }
        Err(error) => {
            eprintln!("sim_harn eval: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

/// The real model case policy: every eval case runs through the provider with
/// the same harness bundle, rather than a scripted transcript.
struct ModelCases {
    config: ProviderConfig,
}

impl harness_eval::CasePolicy for ModelCases {
    fn for_case(&self, _case: &EvalCase) -> Box<dyn harness_loop::Policy> {
        Box::new(harness_loop::ModelPolicy::new(self.config.clone()))
    }
}

/// Evaluate a candidate harness with model-driven cases and report it in the
/// shape the SIM round machinery expects.
struct HarnessEvaluator {
    config: ProviderConfig,
    split: SplitName,
}

impl Evaluator for HarnessEvaluator {
    fn evaluate(&self, harness: &Path, config: &RoundConfig) -> Result<RoundEval, RoundError> {
        let report = harness_eval::run_split_with_harness(
            &config.project_root,
            self.split,
            Some(harness),
            &ModelCases {
                config: self.config.clone(),
            },
        )
        .map_err(|error| RoundError::Io(error.to_string()))?;
        let mut passed_cases = Vec::new();
        let mut failed_cases = Vec::new();
        for case in &report.cases {
            if case.passed {
                passed_cases.push(case.id.clone());
            } else {
                failed_cases.push(case.id.clone());
            }
        }
        let report_path = config
            .project_root
            .join(".sim_harn")
            .join("evals")
            .join("reports")
            .join(format!("{}.json", report.run_id));
        Ok(RoundEval {
            score: report.score,
            passed: report.passed,
            total: report.total,
            report_path,
            created_at: report.created_at,
            passed_cases,
            failed_cases,
        })
    }
}

fn feedback_from_report(report: &EvalReport, notes: String) -> harness_sim::Feedback {
    let mut failing = Vec::new();
    let mut passed = Vec::new();
    for case in &report.cases {
        if case.passed {
            passed.push(case.id.clone());
        } else {
            failing.push(case.id.clone());
        }
    }
    harness_sim::Feedback {
        failing,
        passed,
        score: report.score,
        notes,
    }
}

fn problem_prefix(attempt: &harness_schema::AttemptId) -> Option<ProblemId> {
    attempt
        .as_str()
        .split_once(':')
        .and_then(|(problem, _)| ProblemId::parse(problem).ok())
}

fn improve(args: &[String]) -> ExitCode {
    let Some(harness_raw) = flag(args, "--harness") else {
        eprintln!("sim_harn improve: --harness is required");
        return ExitCode::from(USING_USAGE);
    };
    let rounds: u32 = match flag(args, "--rounds").unwrap_or("1").parse() {
        Ok(rounds) if rounds >= 1 => rounds,
        _ => {
            eprintln!("sim_harn improve: --rounds must be a positive integer");
            return ExitCode::from(USING_USAGE);
        }
    };
    let k: usize = match flag(args, "--k").unwrap_or("2").parse() {
        Ok(k) if k >= 1 => k,
        _ => {
            eprintln!("sim_harn improve: --k must be a positive integer");
            return ExitCode::from(USING_USAGE);
        }
    };
    let split = match flag(args, "--split").unwrap_or("evolve") {
        "evolve" => SplitName::Evolve,
        "heldOut" | "heldout" => SplitName::HeldOut,
        other => {
            eprintln!("sim_harn improve: unknown split `{other}` (evolve, heldOut)");
            return ExitCode::from(USING_USAGE);
        }
    };
    let selector_kind = flag(args, "--selector").unwrap_or("model");
    if !matches!(selector_kind, "model" | "rule") {
        eprintln!("sim_harn improve: --selector must be model or rule");
        return ExitCode::from(USING_USAGE);
    }
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    let harness = PathBuf::from(harness_raw);

    // Fail early when the chosen harness cannot be executed. `load_profile`
    // proves the prompts and tool catalog resolve; `load` carries the domain
    // and `digest_bundle` the identity used by runs and continuation.
    let profile = match harness_artifact::load_profile(&harness) {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("sim_harn improve: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let bundle = match harness_artifact::load(&harness) {
        Ok(bundle) => bundle,
        Err(error) => {
            eprintln!("sim_harn improve: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let digest = match harness_artifact::digest_bundle(&harness) {
        Ok(digest) => digest,
        Err(error) => {
            eprintln!("sim_harn improve: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let Some(resolved) = harness_provider::resolve() else {
        eprintln!(
            "sim_harn improve: no model configured (provider.json or OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY)"
        );
        return ExitCode::from(RUN_FAILED);
    };
    let provider_config = resolved.config;
    let label = policy_label(provider_config.kind, &provider_config.model);

    let case_count = match harness_eval::split::load(&root, split) {
        Ok(cases) => cases.len(),
        Err(error) => {
            eprintln!("sim_harn improve: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    println!("model eval: {case_count} cases per candidate; this uses the provider");

    let cases = ModelCases {
        config: provider_config.clone(),
    };
    let baseline = match harness_eval::run_split_with_harness(&root, split, Some(&harness), &cases)
    {
        Ok(report) => report,
        Err(error) => {
            eprintln!("sim_harn improve: baseline eval: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let baseline_score = baseline.score;
    println!(
        "baseline {}/{}  score {:.2}",
        baseline.passed, baseline.total, baseline.score
    );
    let mut feedback =
        feedback_from_report(&baseline, format!("baseline score {:.2}", baseline.score));
    let mut current_score = baseline_score;

    let run_id = match flag(args, "--run") {
        Some(raw) => match RunId::parse(raw) {
            Ok(run_id) => run_id,
            Err(error) => {
                eprintln!("sim_harn improve: {error}");
                return ExitCode::from(USING_USAGE);
            }
        },
        None => harness_eval::suite::new_run_id(),
    };
    let sim_path = flag(args, "--sim")
        .map(PathBuf::from)
        .unwrap_or_else(|| harness_sim::sim_path_for(&root, &run_id));
    if !sim_path.exists() {
        if let Err(error) = harness_sim::save_record(&sim_path, &SimRecord::empty()) {
            eprintln!("sim_harn improve: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    }

    let manifest = RunManifest {
        v: 1,
        run_id: run_id.clone(),
        created_at: now_ms(),
        task: format!("improve harness {}", profile.bundle_id),
        domain: bundle.domain.clone(),
        benchmark: "local_coding_v1".into(),
        split: split.as_schema(),
        policy: label.clone(),
        harness_digest: digest,
        budget: Budget::default(),
        workspace_root: root.display().to_string(),
        parent_run_id: None,
        sim_path: Some(sim_path.display().to_string()),
    };
    let run_dir = root.join(".sim_harn").join("runs").join(run_id.as_str());
    if let Err(error) = write_manifest(&run_dir, &manifest) {
        eprintln!("sim_harn improve: {error}");
        return ExitCode::from(RUN_FAILED);
    }

    let selector: Box<dyn harness_sim::Selector> = match selector_kind {
        "model" => Box::new(harness_sim::ModelSelector {
            config: provider_config.clone(),
        }),
        _ => Box::new(harness_sim::RuleSelector),
    };
    let evaluator = HarnessEvaluator {
        config: provider_config.clone(),
        split,
    };
    let proposer = harness_sim::ModelProposer {
        config: provider_config.clone(),
    };

    let mut base_harness = harness;
    let mut history: Vec<RoundSummary> = Vec::new();
    for round in 1..=rounds {
        let round_config = RoundConfig {
            project_root: root.clone(),
            run_id: run_id.clone(),
            round,
            base_harness: base_harness.clone(),
            sim_path: sim_path.clone(),
            domain: bundle.domain.clone(),
            benchmark: "local_coding_v1".into(),
            policy: label.clone(),
            feedback: feedback.clone(),
            baseline_score: current_score,
            history: history.clone(),
            k,
        };
        let outcome =
            match harness_sim::run_round(&round_config, &proposer, selector.as_ref(), &evaluator) {
                Ok(outcome) => outcome,
                Err(error) => {
                    eprintln!("sim_harn improve: round {round}: {error}");
                    return ExitCode::from(RUN_FAILED);
                }
            };
        for candidate in &outcome.candidates {
            println!(
                "  candidate {} {}/{}  score {:.2}  files {}",
                candidate.index,
                candidate.passed,
                candidate.total,
                candidate.score,
                candidate.files_changed
            );
        }
        match outcome.selected {
            Some(index) => {
                let report_path = match outcome.eval_reports.get(index as usize) {
                    Some(path) => PathBuf::from(path),
                    None => {
                        eprintln!(
                            "sim_harn improve: round {round}: selected candidate has no eval report"
                        );
                        return ExitCode::from(RUN_FAILED);
                    }
                };
                let report_text = match std::fs::read_to_string(&report_path) {
                    Ok(text) => text,
                    Err(error) => {
                        eprintln!(
                            "sim_harn improve: round {round}: {}: {error}",
                            report_path.display()
                        );
                        return ExitCode::from(RUN_FAILED);
                    }
                };
                let report: EvalReport = match serde_json::from_str(&report_text) {
                    Ok(report) => report,
                    Err(error) => {
                        eprintln!(
                            "sim_harn improve: round {round}: {}: {error}",
                            report_path.display()
                        );
                        return ExitCode::from(RUN_FAILED);
                    }
                };
                feedback = feedback_from_report(
                    &report,
                    format!("round {round} selected candidate {index}"),
                );
                current_score = report.score;
                if let Some(candidate) = outcome
                    .candidates
                    .iter()
                    .find(|candidate| candidate.index == index)
                {
                    base_harness = PathBuf::from(&candidate.harness_path);
                }
                let problem = outcome.attempt.as_ref().and_then(problem_prefix);
                history.push(RoundSummary {
                    round,
                    score: current_score,
                    accepted: true,
                    problem,
                });
                println!(
                    "round {round}: selected candidate {index} {}/{} score {:.2}",
                    report.passed, report.total, report.score
                );
            }
            None => {
                history.push(RoundSummary {
                    round,
                    score: current_score,
                    accepted: false,
                    problem: None,
                });
                println!("round {round}: no candidate selected");
            }
        }
    }

    println!(
        "improved {run_id}: baseline {baseline_score:.2} -> best {current_score:.2}; sim {}",
        sim_path.display()
    );
    ExitCode::SUCCESS
}

fn inspect(args: &[String]) -> ExitCode {
    let Some(run_id) = args.first() else {
        eprintln!("sim_harn inspect: run id required");
        return ExitCode::from(USING_USAGE);
    };
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    let run_dir = root.join(".sim_harn").join("runs").join(run_id);
    let manifest = std::fs::read_to_string(run_dir.join("manifest.json"));
    match manifest {
        Ok(text) => {
            let value: serde_json::Value = match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("sim_harn inspect: {error}");
                    return ExitCode::from(RUN_FAILED);
                }
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
        }
        Err(error) => {
            eprintln!("sim_harn inspect: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    }
    if let Ok(trace) = std::fs::read_to_string(run_dir.join("trace.jsonl")) {
        for line in trace
            .lines()
            .rev()
            .take(10)
            .collect::<Vec<_>>()
            .iter()
            .rev()
        {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                println!(
                    "{:>6} {:>3} {}",
                    value["step"].as_u64().unwrap_or(0),
                    value["turn"].as_u64().unwrap_or(0),
                    value["type"].as_str().unwrap_or("?")
                );
            }
        }
    }
    ExitCode::SUCCESS
}

fn sim(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("show") => {
            let Some(run_id) = args.get(1) else {
                eprintln!("sim_harn sim show: run id required");
                return ExitCode::from(USING_USAGE);
            };
            let root = match cwd() {
                Ok(root) => root,
                Err(code) => return code,
            };
            let path = root
                .join(".sim_harn")
                .join("sim")
                .join(format!("{run_id}.json"));
            match harness_sim::load_record(&path) {
                Ok(sim) => {
                    print_sim(&sim);
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("sim_harn sim show: {error}");
                    ExitCode::from(RUN_FAILED)
                }
            }
        }
        Some("continue") => sim_continue(&args[1..]),
        other => {
            eprintln!(
                "sim_harn sim: unknown subcommand `{}`",
                other.unwrap_or("(none)")
            );
            ExitCode::from(USING_USAGE)
        }
    }
}

fn print_sim(sim: &SimRecord) {
    println!(
        "nextId={} problems={} aliases={}",
        sim.next_id,
        sim.problems.len(),
        sim.aliases.len()
    );
    if let Some(carried) = &sim.carried_from {
        println!(
            "carriedFrom arm={} domain={} into={}",
            carried.arm, carried.domain, carried.into
        );
    }
    for (from, to) in &sim.aliases {
        println!("alias {from} -> {to}");
    }
    for problem in &sim.problems {
        println!(
            "{} {} (opened round {})",
            problem.id, problem.name, problem.opened_round
        );
        for attempt in &problem.attempts {
            println!(
                "  {} round={} sample={} accepted={} passed={}/{}{}{}",
                attempt.attempt_id,
                attempt.round,
                attempt.sample,
                attempt.accepted,
                attempt.passed,
                attempt.total,
                if attempt.fixed.is_empty() {
                    String::new()
                } else {
                    format!(
                        " fixed={:?}",
                        attempt.fixed.iter().map(|c| c.as_str()).collect::<Vec<_>>()
                    )
                },
                if attempt.missed.is_empty() {
                    String::new()
                } else {
                    format!(
                        " missed={:?}",
                        attempt
                            .missed
                            .iter()
                            .map(|c| c.as_str())
                            .collect::<Vec<_>>()
                    )
                }
            );
        }
    }
}

fn sim_continue(args: &[String]) -> ExitCode {
    let Some(source_run) = flag(args, "--from") else {
        eprintln!("sim_harn sim continue: --from is required");
        return ExitCode::from(USING_USAGE);
    };
    let Some(harness) = flag(args, "--harness") else {
        eprintln!("sim_harn sim continue: --harness is required");
        return ExitCode::from(USING_USAGE);
    };
    let domain = flag(args, "--domain").unwrap_or("coding_target");
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    let harness_path = PathBuf::from(harness);
    let digest = match harness_artifact::load(&harness_path) {
        Ok(_) => match harness_artifact::digest_bundle(&harness_path) {
            Ok(digest) => digest,
            Err(error) => {
                eprintln!("sim_harn sim continue: {error}");
                return ExitCode::from(USING_USAGE);
            }
        },
        Err(error) => {
            eprintln!("sim_harn sim continue: {error}");
            return ExitCode::from(USING_USAGE);
        }
    };
    let Ok(source_run_id) = RunId::parse(source_run) else {
        eprintln!("sim_harn sim continue: `{source_run}` is not a run id");
        return ExitCode::from(USING_USAGE);
    };
    let source_path = root
        .join(".sim_harn")
        .join("sim")
        .join(format!("{source_run}.json"));
    let source = match harness_sim::load_record(&source_path) {
        Ok(sim) => sim,
        Err(error) => {
            eprintln!("sim_harn sim continue: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let source_domain = source
        .carried_from
        .as_ref()
        .map(|carried| carried.domain.clone())
        .or_else(|| {
            source
                .problems
                .iter()
                .flat_map(|problem| problem.attempts.iter())
                .next()
                .map(|attempt| attempt.domain.clone())
        })
        .unwrap_or_else(|| "coding_source".into());
    let target_run = harness_eval::suite::new_run_id();
    let continued = match harness_sim::continue_run(
        &source_path,
        &source_run_id,
        &source_domain,
        &target_run,
        domain,
    ) {
        Ok(record) => record,
        Err(error) => {
            eprintln!("sim_harn sim continue: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let target_path = harness_sim::sim_path_for(&root, &target_run);
    if let Err(error) = harness_sim::save_record(&target_path, &continued) {
        eprintln!("sim_harn sim continue: {error}");
        return ExitCode::from(RUN_FAILED);
    }
    let manifest = RunManifest {
        v: 1,
        run_id: target_run.clone(),
        created_at: now_ms(),
        task: format!("continued from {source_run}"),
        domain: domain.to_string(),
        benchmark: "local_coding_v1".into(),
        split: Split::None,
        policy: PolicyRef {
            provider: "scripted".into(),
            model: "scripted".into(),
        },
        harness_digest: digest,
        budget: Budget::default(),
        workspace_root: root.display().to_string(),
        parent_run_id: Some(source_run_id),
        sim_path: Some(target_path.display().to_string()),
    };
    let target_run_dir = root
        .join(".sim_harn")
        .join("runs")
        .join(target_run.as_str());
    if let Err(error) = write_manifest(&target_run_dir, &manifest) {
        eprintln!("sim_harn sim continue: {error}");
        return ExitCode::from(RUN_FAILED);
    }
    println!("{}  {}", target_run, target_path.display());
    ExitCode::SUCCESS
}

fn provider(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("show") => {
            match harness_provider::resolve() {
                Some(resolved) => {
                    println!("source: {:?}", resolved.source);
                    println!("preset: {}", resolved.config.preset);
                    println!("kind: {:?}", resolved.config.kind);
                    println!("model: {}", resolved.config.model);
                    println!("baseUrl: {}", resolved.config.base_url);
                    println!("contextWindow: {}", resolved.config.context_window);
                    println!("maxTokens: {}", resolved.config.max_tokens);
                    match Subscription::for_config(&resolved.config) {
                        Some(subscription) => {
                            println!("auth: {} subscription", subscription.label())
                        }
                        None => println!("hasKey: {}", !resolved.config.api_key.is_empty()),
                    }
                }
                None => println!("no provider configured (provider.json or environment)"),
            }
            for subscription in Subscription::ALL {
                let status = harness_provider::subscription::status(subscription);
                match (status.logged_in, status.email) {
                    (true, Some(email)) => println!("login {}: {email}", status.id),
                    (true, None) => println!("login {}: yes", status.id),
                    (false, _) => println!("login {}: no", status.id),
                }
            }
            ExitCode::SUCCESS
        }
        Some("test") => {
            let Some(resolved) = harness_provider::resolve() else {
                eprintln!("sim_harn provider test: no provider configured");
                return ExitCode::from(RUN_FAILED);
            };
            let started = std::time::Instant::now();
            match harness_provider::complete(
                &resolved.config,
                "Reply with the single word: ok",
                &[],
            ) {
                Ok(reply) => {
                    println!(
                        "ok  latency={}ms  text={}",
                        started.elapsed().as_millis(),
                        reply.text.trim()
                    );
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("sim_harn provider test: {error}");
                    ExitCode::from(RUN_FAILED)
                }
            }
        }
        Some("set") => provider_set(&args[1..]),
        _ => {
            eprintln!("sim_harn provider: use show, test, or set");
            ExitCode::from(USING_USAGE)
        }
    }
}

fn provider_set(args: &[String]) -> ExitCode {
    let existing = harness_provider::load();
    let preset = flag(args, "--preset");
    let mut config = preset
        .and_then(ProviderConfig::from_preset)
        .or_else(|| existing.clone())
        .unwrap_or_else(|| ProviderConfig::defaults(harness_provider::ProviderKind::OpenAi));
    if let Some(base) = flag(args, "--base-url") {
        config.base_url = base.to_string();
    }
    if let Some(model) = flag(args, "--model") {
        config.model = model.to_string();
    }
    if let Some(key) = flag(args, "--key") {
        config.api_key = key.to_string();
    }
    if let Some(max) = flag(args, "--max-tokens").and_then(|value| value.parse().ok()) {
        config.max_tokens = max;
    }
    if let Some(window) = flag(args, "--context-window").and_then(|value| value.parse().ok()) {
        config.context_window = window;
    }
    if let Err(error) = config.validate() {
        eprintln!("sim_harn provider set: {error}");
        return ExitCode::from(USING_USAGE);
    }
    match harness_provider::save(&config) {
        Ok(()) => {
            println!("saved {}", harness_provider::config_path().display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sim_harn provider set: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

/// Attach a Claude Pro/Max or ChatGPT Plus/Pro subscription: OAuth login,
/// tokens to `auth.json`, then select the subscription preset unless
/// `provider.json` holds an API key the switch would discard.
fn login(args: &[String]) -> ExitCode {
    let Some(subscription) = args.first().and_then(|id| Subscription::parse(id)) else {
        eprintln!("sim_harn login: use `login anthropic` (Claude Pro/Max) or `login openai` (ChatGPT Plus/Pro)");
        return ExitCode::from(USING_USAGE);
    };
    let device = args.iter().any(|arg| arg == "--device");
    let tokens = match subscription {
        Subscription::Claude => login_claude(),
        Subscription::ChatGpt if device => login_chatgpt_device(),
        Subscription::ChatGpt => login_chatgpt_browser(),
    };
    let tokens = match tokens {
        Ok(tokens) => tokens,
        Err(error) => {
            eprintln!("sim_harn login: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    if let Err(error) = harness_provider::subscription::store(subscription, &tokens) {
        eprintln!("sim_harn login: saving tokens: {error}");
        return ExitCode::from(RUN_FAILED);
    }
    println!(
        "logged in to {}{} · tokens in {}",
        subscription.label(),
        tokens
            .email
            .as_deref()
            .map(|email| format!(" as {email}"))
            .unwrap_or_default(),
        harness_provider::subscription::auth_path().display()
    );

    let existing = harness_provider::load();
    if let Some(existing) = &existing {
        if Subscription::for_config(existing) == Some(subscription) {
            println!("provider.json already uses this subscription");
            return ExitCode::SUCCESS;
        }
        if !existing.api_key.trim().is_empty() {
            println!(
                "provider.json keeps its {} API key; switch with `sim_harn provider set --preset {}`",
                if existing.preset.is_empty() { "current" } else { &existing.preset },
                subscription.preset()
            );
            return ExitCode::SUCCESS;
        }
    }
    let config = ProviderConfig::from_preset(subscription.preset())
        .expect("every subscription has a preset");
    match harness_provider::save(&config) {
        Ok(()) => {
            println!(
                "provider.json now uses preset {} · model {}",
                config.preset, config.model
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sim_harn login: saving provider.json: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

fn login_claude() -> Result<harness_provider::Tokens, String> {
    let login = ClaudeLogin::start()?;
    println!("Open this URL, sign in with your Claude Pro/Max account, and authorize:\n");
    println!("  {}\n", login.url);
    print!("Paste the code shown after authorizing: ");
    let _ = std::io::stdout().flush();
    let mut pasted = String::new();
    std::io::stdin()
        .read_line(&mut pasted)
        .map_err(|error| format!("reading the code: {error}"))?;
    login.finish(&pasted, &harness_provider::Http)
}

fn login_chatgpt_browser() -> Result<harness_provider::Tokens, String> {
    let login = ChatGptBrowserLogin::start()?;
    println!("Open this URL in a browser on this machine and sign in to ChatGPT:\n");
    println!("  {}\n", login.url);
    println!("Waiting for the browser to return to localhost:1455 … (Ctrl-C to abort)");
    login.finish()
}

fn login_chatgpt_device() -> Result<harness_provider::Tokens, String> {
    let login = ChatGptDeviceLogin::start(&harness_provider::Http)?;
    println!(
        "On any device, open {} and enter the code:\n\n  {}\n",
        login.verification_url, login.user_code
    );
    println!("Waiting for approval … (Ctrl-C to abort)");
    login.finish(&harness_provider::Http)
}

fn logout(args: &[String]) -> ExitCode {
    let Some(subscription) = args.first().and_then(|id| Subscription::parse(id)) else {
        eprintln!("sim_harn logout: use `logout anthropic` or `logout openai`");
        return ExitCode::from(USING_USAGE);
    };
    match harness_provider::subscription::remove(subscription) {
        Ok(true) => {
            println!("logged out of {}", subscription.label());
            if harness_provider::load()
                .is_some_and(|config| Subscription::for_config(&config) == Some(subscription))
            {
                println!("provider.json still selects it; choose another with `sim_harn provider set --preset <id>`");
            }
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("not logged in to {}", subscription.label());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sim_harn logout: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

fn tool_serve(args: &[String]) -> ExitCode {
    let provider = flag(args, "--provider").unwrap_or("builtin");
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let result = match provider {
        "echo" => {
            let mut provider = harness_protocol::echo::EchoProvider;
            harness_protocol::serve(&mut provider, stdin.lock(), stdout.lock())
        }
        "builtin" => {
            let root = match cwd() {
                Ok(root) => root,
                Err(code) => return code,
            };
            let mut provider = match harness_tools::BuiltinProvider::new(root)
                .map(|provider| provider.with_guard(Default::default()))
            {
                Ok(provider) => provider,
                Err(error) => {
                    eprintln!("sim_harn tool-serve: {error}");
                    return ExitCode::from(RUN_FAILED);
                }
            };
            harness_protocol::serve(&mut provider, stdin.lock(), stdout.lock())
        }
        other => {
            eprintln!("sim_harn tool-serve: unknown provider `{other}` (builtin, echo)");
            return ExitCode::from(USING_USAGE);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sim_harn tool-serve: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

fn daemon_serve() -> ExitCode {
    let port = std::env::var("SIM_HARN_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(7411);
    match harness_daemon::serve_blocking(port) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sim_harn serve: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

fn daemon_desktop(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "--browser") {
        return desktop_browser();
    }
    let Some(binary) = desktop_binary() else {
        eprintln!("sim_harn desktop: sim_harn-desktop is not installed; using the browser");
        return desktop_browser();
    };
    match std::process::Command::new(&binary).status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!(
                "sim_harn desktop: {} exited with {status}",
                binary.display()
            );
            ExitCode::from(RUN_FAILED)
        }
        Err(error) => {
            eprintln!(
                "sim_harn desktop: cannot launch {}: {error}",
                binary.display()
            );
            eprintln!("sim_harn desktop: retry with `sim_harn desktop --browser`");
            ExitCode::from(RUN_FAILED)
        }
    }
}

fn desktop_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        let candidate = exe.with_file_name("sim_harn-desktop");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("sim_harn-desktop"))
        .find(|candidate| candidate.is_file())
}

fn desktop_browser() -> ExitCode {
    match harness_daemon::desktop_blocking() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sim_harn desktop: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
