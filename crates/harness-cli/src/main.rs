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
use harness_provider::provider_config::tool_tokens;
use harness_provider::subscription_login::{ChatGptBrowserLogin, ChatGptDeviceLogin, ClaudeLogin};
use harness_provider::{ProviderConfig, Subscription};
use harness_schema::{
    schema_document, validate, Budget, BundleId, CaseId, EvalCase, EvalReport, PolicyRef,
    ProblemId, RunId, RunManifest, RunStatus, SimRecord, Split,
};
use harness_sim::{Evaluator, RoundConfig, RoundError, RoundEval, RoundSummary, VerifyResult};

use crate::progress::{Progress, ProgressProposer};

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

mod chat;
mod chat_tui;
mod markdown;
mod progress;
mod rich;
mod term;

const HELP: &str = "\
sim_harn — a verbose coding-agent harness

USAGE
  sim_harn init [--id <bundleId>] [--domain <domain>]
  sim_harn chat [--harness <name>] [--session <id>]
  sim_harn run --task <text> --harness <path> [--policy scripted|model]
               [--split none|evolve|heldOut] [--workspace <dir>]
  sim_harn eval --split evolve|heldOut [--policy scripted|model] [--harness <path>] [--repeat <n>]
  sim_harn improve --harness <path> [--rounds <n>] [--k <n>]
                   [--max-sessions <n>] [--split evolve] [--verify-heldout]
                   [--selector model|rule] [--run <runId>] [--sim <path>]
  sim_harn inspect <runId>
  sim_harn sim show <runId>
  sim_harn sim continue --from <runId> --harness <path> --domain <domain>
  sim_harn provider show|test|set [flags]
  sim_harn login anthropic|openai [--device]
  sim_harn logout anthropic|openai
  sim_harn tool-serve --provider builtin|echo
  sim_harn serve
  sim_harn desktop

IMPROVE
  --verify-heldout re-evaluates the kept candidate on heldOut and refuses a
  regression, at extra session cost.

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
        Some("chat") => chat::run(&args[1..]),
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
    // to the model's own window, with its reply ceiling kept free and the
    // tool schemas subtracted from the prompt budget.
    let fitted = model_config
        .as_ref()
        .map(|config| config.fit(profile.context_budget_tokens, tool_tokens(&profile.tools)));
    // `budget_tokens` includes the reply; the planner's effective prompt is
    // the window minus the reply and the tool-schema cost.
    let (budget_tokens, reserve_tokens, max_tool_tokens) = match fitted {
        Some(fitted) => (
            fitted.prompt.saturating_add(fitted.reply),
            fitted.reply,
            (fitted.prompt / 8).max(512),
        ),
        None => {
            let prompt = profile
                .context_budget_tokens
                .saturating_sub(profile.reserve_tokens);
            (
                profile.context_budget_tokens,
                profile.reserve_tokens,
                (prompt / 16).max(2000),
            )
        }
    };
    ctx.config = Config {
        system_prompt: profile.system_prompt.clone(),
        budget_tokens,
        reserve_tokens,
        max_tool_tokens,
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
        Some(mut config) => {
            if let Some(fitted) = fitted {
                config.max_tokens = fitted.reply;
            }
            Box::new(harness_loop::ModelPolicy::new(config))
        }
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
    let policy_kind = flag(args, "--policy").unwrap_or("scripted");
    if !matches!(policy_kind, "scripted" | "model") {
        eprintln!("sim_harn eval: --policy must be scripted or model");
        return ExitCode::from(USING_USAGE);
    }
    let repeat: u32 = match flag(args, "--repeat").unwrap_or("1").parse() {
        Ok(repeat) if repeat >= 1 => repeat,
        _ => {
            eprintln!("sim_harn eval: --repeat must be a positive integer");
            return ExitCode::from(USING_USAGE);
        }
    };
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    // A model needs a real prompt and tool catalog, so a model run without
    // `--harness` uses the default bundle.
    let harness = match flag(args, "--harness") {
        Some(path) => Some(PathBuf::from(path)),
        None if policy_kind == "model" => Some(root.join("harness").join("coding-default")),
        None => None,
    };
    let harness_profile = match &harness {
        Some(path) => match harness_artifact::load_profile(path) {
            Ok(profile) => Some(profile),
            Err(error) => {
                eprintln!("sim_harn eval: {error}");
                return ExitCode::from(RUN_FAILED);
            }
        },
        None => None,
    };
    let policy: Box<dyn harness_eval::CasePolicy> = if policy_kind == "model" {
        let Some(resolved) = harness_provider::resolve() else {
            eprintln!(
                "sim_harn eval: no model configured (provider.json or OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY)"
            );
            return ExitCode::from(RUN_FAILED);
        };
        let Some(profile) = harness_profile.as_ref() else {
            eprintln!("sim_harn eval: a model run needs a harness bundle");
            return ExitCode::from(RUN_FAILED);
        };
        println!("model eval: this uses the provider and costs tokens");
        Box::new(ModelCases::new(resolved.config, profile))
    } else {
        Box::new(harness_eval::ScriptedCases)
    };

    let legacy = repeat == 1 && policy_kind == "scripted" && harness.is_none();
    let progress = Progress::stdout();
    let mut reports = Vec::with_capacity(repeat as usize);
    for run in 1..=repeat {
        if !legacy && repeat > 1 {
            progress.line(&heading(format!("run {run}/{repeat}")));
        }
        let mut observe = |event: harness_eval::CaseEvent<'_>| progress.case(event);
        let result = if legacy {
            harness_eval::run_split_with_harness(&root, split, harness.as_deref(), &*policy)
        } else if policy_kind == "model" {
            // Model runs score coding quality only; guard, approval,
            // unknown-tool, and timeout cases stay in the scripted suite.
            harness_eval::run_model_split_observed(
                &root,
                split,
                harness.as_deref(),
                &*policy,
                &mut observe,
            )
        } else {
            harness_eval::run_split_observed(
                &root,
                split,
                harness.as_deref(),
                &*policy,
                &mut observe,
            )
        };
        match result {
            Ok(report) => reports.push(report),
            Err(error) => {
                eprintln!("sim_harn eval: {error}");
                return ExitCode::from(RUN_FAILED);
            }
        }
    }
    let all_passed = reports.iter().all(|report| report.passed == report.total);

    if legacy {
        let report = &reports[0];
        println!(
            "{}/{}  score {:.2}",
            report.passed, report.total, report.score
        );
    } else {
        println!(
            "{}",
            eval_summary(&root, &reports).ansi(&rich::Palette::stdout())
        );
    }
    if all_passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(RUN_FAILED)
    }
}

/// Repeated eval runs: per-case pass counts with the distinct failing check
/// ids, the totals and mean score, then each run's report path.
fn eval_summary(root: &Path, reports: &[EvalReport]) -> rich::Rich {
    use rich::{ratio_tone, Rich, Tone};
    let mut out = Rich::default();
    let runs = reports.len() as u32;
    let cases = reports
        .first()
        .map(|report| report.cases.as_slice())
        .unwrap_or_default();
    for (index, first) in cases.iter().enumerate() {
        let mut passes = 0;
        let mut failed_checks: Vec<&str> = Vec::new();
        for case in reports.iter().filter_map(|report| report.cases.get(index)) {
            if case.passed {
                passes += 1;
                continue;
            }
            for check in case.checks.iter().filter(|check| !check.passed) {
                if !failed_checks.contains(&check.id.as_str()) {
                    failed_checks.push(check.id.as_str());
                }
            }
        }
        out.push(Tone::Id, first.id.as_str())
            .push(Tone::Plain, "  ")
            .push(ratio_tone(passes, runs), format!("{passes}/{runs}"));
        if passes < runs {
            out.sep()
                .push(Tone::Bad, format!("failed: {}", failed_checks.join(", ")));
        }
        out.newline();
    }
    let passed: u32 = reports.iter().map(|report| report.passed).sum();
    let total: u32 = reports.iter().map(|report| report.total).sum();
    let mean = reports.iter().map(|report| report.score).sum::<f64>() / f64::from(runs);
    out.push(Tone::Label, "total ")
        .push(ratio_tone(passed, total), format!("{passed}/{total}"))
        .push(Tone::Dim, " runs · mean score ")
        .push(Tone::Plain, format!("{mean:.2}"));
    for report in reports {
        out.newline()
            .push(Tone::Dim, report_path(root, report).display().to_string());
    }
    out
}

/// Where `run_split_with_harness` persists a report.
fn report_path(root: &Path, report: &EvalReport) -> PathBuf {
    root.join(".sim_harn")
        .join("evals")
        .join("reports")
        .join(format!("{}.json", report.run_id))
}

/// The real model case policy: every eval case runs through the provider with
/// the same harness bundle, rather than a scripted transcript. The provider
/// config is clamped once to the window fitted against that bundle's ceiling
/// and tool catalog, so requests send `max_tokens = fitted.reply`.
struct ModelCases {
    config: ProviderConfig,
    budget: harness_eval::case_runner::CaseBudget,
    label: PolicyRef,
}

impl ModelCases {
    fn new(mut config: ProviderConfig, profile: &harness_artifact::ExecutionProfile) -> Self {
        let fitted = config.fit(profile.context_budget_tokens, tool_tokens(&profile.tools));
        let label = policy_label(config.kind, &config.model);
        config.max_tokens = fitted.reply;
        Self {
            label,
            config,
            budget: harness_eval::case_runner::CaseBudget {
                prompt: fitted.prompt,
                reply: fitted.reply,
            },
        }
    }
}

impl harness_eval::CasePolicy for ModelCases {
    fn for_case(&self, _case: &EvalCase) -> harness_eval::case_runner::CaseRun {
        harness_eval::case_runner::CaseRun {
            policy: Box::new(harness_loop::ModelPolicy::new(self.config.clone())),
            budget: Some(self.budget),
            label: self.label.clone(),
        }
    }
}

/// The held-out verifier: the split to re-evaluate a kept candidate on and the
/// case ids that passed on the starting harness, so a candidate regresses none.
struct VerifySetup {
    split: SplitName,
    baseline: Vec<CaseId>,
}

/// Evaluate a candidate harness with model-driven cases and report it in the
/// shape the SIM round machinery expects, printing each case as it finishes.
struct HarnessEvaluator<'a> {
    config: ProviderConfig,
    split: SplitName,
    progress: &'a Progress,
    verify: Option<VerifySetup>,
}

impl Evaluator for HarnessEvaluator<'_> {
    fn evaluate(&self, harness: &Path, config: &RoundConfig) -> Result<RoundEval, RoundError> {
        use rich::{ratio_tone, Rich, Tone};
        // Candidates live at `rounds/<n>/candidates/<i>/harness`.
        let candidate = harness
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut title = Rich::default();
        title.push(Tone::Accent, format!("  candidate #{candidate}"));
        self.progress.line(&title);
        let profile = harness_artifact::load_profile(harness)
            .map_err(|error| RoundError::Io(error.to_string()))?;
        let cases = ModelCases::new(self.config.clone(), &profile);
        let report = harness_eval::run_model_split_observed(
            &config.project_root,
            self.split,
            Some(harness),
            &cases,
            &mut |event| self.progress.case(event),
        )
        .map_err(|error| RoundError::Io(error.to_string()))?;
        let delta = report.score - config.baseline_score;
        let mut result = Rich::default();
        result
            .push(Tone::Dim, format!("  candidate #{candidate} → "))
            .push(
                ratio_tone(report.passed, report.total),
                format!("{}/{}", report.passed, report.total),
            )
            .push(
                Tone::Dim,
                format!(
                    " · score {:.2} ({delta:+.2} vs {:.2})",
                    report.score, config.baseline_score
                ),
            );
        self.progress.line(&result);
        let mut passed_cases = Vec::new();
        let mut failed_cases = Vec::new();
        for case in &report.cases {
            if case.passed {
                passed_cases.push(case.id.clone());
            } else {
                failed_cases.push(case.id.clone());
            }
        }
        let report_path = report_path(&config.project_root, &report);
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

    /// Re-evaluate a kept candidate on the held-out split and veto it when it
    /// regresses any case the starting harness passed there.
    fn verify(
        &self,
        harness: &Path,
        config: &RoundConfig,
    ) -> Result<Option<VerifyResult>, RoundError> {
        let Some(setup) = &self.verify else {
            return Ok(None);
        };
        let profile = harness_artifact::load_profile(harness)
            .map_err(|error| RoundError::Io(error.to_string()))?;
        let cases = ModelCases::new(self.config.clone(), &profile);
        let report = harness_eval::run_model_split_observed(
            &config.project_root,
            setup.split,
            Some(harness),
            &cases,
            &mut |event| self.progress.case(event),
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
        let regressed = setup
            .baseline
            .iter()
            .filter(|id| failed_cases.contains(id))
            .cloned()
            .collect();
        Ok(Some(VerifyResult {
            eval: RoundEval {
                score: report.score,
                passed: report.passed,
                total: report.total,
                report_path: report_path(&config.project_root, &report),
                created_at: report.created_at,
                passed_cases,
                failed_cases,
            },
            regressed,
        }))
    }
}

/// Proposer feedback from an eval report: failing and passed ids, plus each
/// failing case's task, status, and failed checks. A case file that no longer
/// loads yields an empty task rather than aborting the loop.
fn feedback_from_report(root: &Path, report: &EvalReport, notes: String) -> harness_sim::Feedback {
    let mut failing = Vec::new();
    let mut passed = Vec::new();
    let mut failures = Vec::new();
    for case in &report.cases {
        if case.passed {
            passed.push(case.id.clone());
            continue;
        }
        failing.push(case.id.clone());
        let task =
            harness_eval::load_case(&harness_eval::eval_case::case_path(root, case.id.as_str()))
                .map(|loaded| loaded.task)
                .unwrap_or_default();
        failures.push(harness_sim::CaseFailure {
            id: case.id.clone(),
            status: case.status.clone(),
            task,
            failed_checks: case
                .checks
                .iter()
                .filter(|check| !check.passed)
                .map(|check| harness_sim::FailedCheck {
                    id: check.id.clone(),
                    detail: check.detail.clone(),
                })
                .collect(),
        });
    }
    harness_sim::Feedback {
        failing,
        passed,
        score: report.score,
        notes,
        failures,
    }
}

fn problem_prefix(attempt: &harness_schema::AttemptId) -> Option<ProblemId> {
    attempt
        .as_str()
        .split_once(':')
        .and_then(|(problem, _)| ProblemId::parse(problem).ok())
}

/// First unused round for a run: one past the largest round recorded either in
/// the SIM ledger or in the run's `rounds/` directory. Continuing a run must
/// not reuse numbers already present in either place.
fn next_round(project_root: &Path, run_id: &RunId, sim_path: &Path) -> u32 {
    let mut max_round = 0u32;
    if let Ok(record) = harness_sim::load_record(sim_path) {
        for problem in &record.problems {
            for attempt in &problem.attempts {
                max_round = max_round.max(attempt.round);
            }
        }
    }
    let rounds_dir = project_root
        .join(".sim_harn")
        .join("runs")
        .join(run_id.as_str())
        .join("rounds");
    if let Ok(entries) = std::fs::read_dir(&rounds_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if let Ok(round) = name.parse::<u32>() {
                    max_round = max_round.max(round);
                }
            }
        }
    }
    max_round.saturating_add(1).max(1)
}

/// How many accepted rounds a resumed proposer is shown. Scores trend, so the
/// recent tail is what a proposal should reason about; older rounds only add
/// prompt weight.
const MAX_HISTORY_ROUNDS: usize = 12;

/// Rebuilds the proposer's round history from the SIM ledger so a resumed
/// `--run`/`--sim` continues with the rounds already recorded instead of an
/// empty history that re-proposes work SIM can see was done. Only accepted
/// attempts are rounds the harness kept, matching the summaries `improve`
/// pushes while it runs.
fn history_from_record(record: &SimRecord) -> Vec<RoundSummary> {
    let mut rounds: Vec<RoundSummary> = Vec::new();
    for problem in &record.problems {
        for attempt in &problem.attempts {
            if !attempt.accepted {
                continue;
            }
            rounds.push(RoundSummary {
                round: attempt.round,
                score: 100.0 * attempt.passed as f64 / attempt.total.max(1) as f64,
                accepted: true,
                problem: Some(problem.id.clone()),
            });
        }
    }
    // A stable sort keeps attempt order within a round, so the last write for
    // a round wins the dedupe, as the during-run history would have it.
    rounds.sort_by_key(|summary| summary.round);
    let mut deduped: Vec<RoundSummary> = Vec::new();
    for summary in rounds {
        match deduped.last_mut() {
            Some(last) if last.round == summary.round => *last = summary,
            _ => deduped.push(summary),
        }
    }
    let keep = deduped.len().saturating_sub(MAX_HISTORY_ROUNDS);
    deduped.split_off(keep)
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
    let max_sessions: Option<u64> = match flag(args, "--max-sessions") {
        Some(raw) => match raw.parse() {
            Ok(max) if max >= 1 => Some(max),
            _ => {
                eprintln!("sim_harn improve: --max-sessions must be a positive integer");
                return ExitCode::from(USING_USAGE);
            }
        },
        None if args.iter().any(|arg| arg.as_str() == "--max-sessions") => {
            eprintln!("sim_harn improve: --max-sessions must be a positive integer");
            return ExitCode::from(USING_USAGE);
        }
        None => None,
    };
    // `improve` evolves a harness from feedback; heldOut is the verifier and
    // must never feed the optimizer.
    let split = match flag(args, "--split").unwrap_or("evolve") {
        "evolve" => SplitName::Evolve,
        "heldOut" | "heldout" => {
            eprintln!(
                "sim_harn improve: heldOut is the verifier, not the optimizer; run a round on evolve, then verify with `sim_harn eval --split heldOut --policy model --harness <kept>`"
            );
            return ExitCode::from(USING_USAGE);
        }
        other => {
            eprintln!("sim_harn improve: unknown split `{other}` (evolve)");
            return ExitCode::from(USING_USAGE);
        }
    };
    let verify_heldout = args.iter().any(|arg| arg.as_str() == "--verify-heldout");
    let selector_kind = flag(args, "--selector").unwrap_or("model");
    if !matches!(selector_kind, "model" | "rule") {
        eprintln!("sim_harn improve: --selector must be model or rule");
        return ExitCode::from(USING_USAGE);
    }
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    // The split manifest is the deterministic case set the baseline and every
    // candidate run come from, so the plan can be capped before the baseline
    // (and before any provider call). Model runs drop mechanism-only cases,
    // which makes this count an upper bound: "at most".
    if let Some(max) = max_sessions {
        let cases = match harness_eval::split::load(&root, split) {
            Ok(cases) => cases.len() as u64,
            Err(error) => {
                eprintln!("sim_harn improve: {error}");
                return ExitCode::from(RUN_FAILED);
            }
        };
        let planned = cases * (1 + rounds as u64 * k as u64);
        if planned > max {
            eprintln!(
                "sim_harn improve: plan needs at most {planned} sessions, --max-sessions is {max}; nothing was proposed"
            );
            return ExitCode::from(RUN_FAILED);
        }
    }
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

    println!("model eval: this uses the provider and costs tokens");

    let progress = Progress::stdout();
    // The verifier's baseline is the starting harness measured on heldOut
    // before any candidate exists; a candidate that fails one of these cases
    // is vetoed even when it wins on evolve.
    let verify_setup = if verify_heldout {
        progress.line(&heading("heldOut verifier"));
        let heldout_cases = ModelCases::new(provider_config.clone(), &profile);
        let heldout = match harness_eval::run_model_split_observed(
            &root,
            SplitName::HeldOut,
            Some(&harness),
            &heldout_cases,
            &mut |event| progress.case(event),
        ) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("sim_harn improve: heldOut verifier baseline: {error}");
                return ExitCode::from(RUN_FAILED);
            }
        };
        println!(
            "heldOut verifier baseline {}/{}",
            heldout.passed, heldout.total
        );
        println!(
            "verify-heldout: each kept candidate is re-evaluated on heldOut, adding about {} agent sessions per round",
            heldout.total
        );
        Some(VerifySetup {
            split: SplitName::HeldOut,
            baseline: heldout
                .cases
                .iter()
                .filter(|case| case.passed)
                .map(|case| case.id.clone())
                .collect(),
        })
    } else {
        None
    };
    progress.line(&heading("baseline"));
    let cases = ModelCases::new(provider_config.clone(), &profile);
    // Same case set and turn floor as `eval --policy model`: candidates are
    // scored on coding quality, not on the scripted mechanics cases.
    let baseline = match harness_eval::run_model_split_observed(
        &root,
        split,
        Some(&harness),
        &cases,
        &mut |event| progress.case(event),
    ) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("sim_harn improve: baseline eval: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let baseline_score = baseline.score;
    println!(
        "baseline {}/{}  score {:.2} · {} cases per candidate, about {} more agent sessions",
        baseline.passed,
        baseline.total,
        baseline.score,
        baseline.total,
        baseline.total as usize * rounds as usize * k
    );
    let mut feedback = feedback_from_report(
        &root,
        &baseline,
        format!("baseline score {:.2}", baseline.score),
    );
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

    let run_dir = root.join(".sim_harn").join("runs").join(run_id.as_str());
    // Resuming a run rewrites its manifest; keep the lineage and target domain
    // the first write recorded rather than orphaning the run from its parent.
    let existing_manifest = std::fs::read_to_string(run_dir.join("manifest.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<RunManifest>(&text).ok());
    let parent_run_id = existing_manifest
        .as_ref()
        .and_then(|manifest| manifest.parent_run_id.clone());
    let domain = existing_manifest
        .as_ref()
        .map(|manifest| manifest.domain.clone())
        .unwrap_or_else(|| bundle.domain.clone());
    let manifest = RunManifest {
        v: 1,
        run_id: run_id.clone(),
        created_at: now_ms(),
        task: format!("improve harness {}", profile.bundle_id),
        domain: domain.clone(),
        benchmark: "local_coding_v1".into(),
        split: split.as_schema(),
        policy: label.clone(),
        harness_digest: digest,
        budget: Budget::default(),
        workspace_root: root.display().to_string(),
        parent_run_id,
        sim_path: Some(sim_path.display().to_string()),
    };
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
        progress: &progress,
        verify: verify_setup,
    };
    let proposer = ProgressProposer {
        inner: harness_sim::ModelProposer {
            config: provider_config.clone(),
        },
        progress: &progress,
    };

    let mut base_harness = harness;
    // The ledger exists at this point (created above when absent); a missing or
    // unreadable one just starts the resumed history empty as before.
    let mut history = harness_sim::load_record(&sim_path)
        .map(|record| history_from_record(&record))
        .unwrap_or_default();
    let start = next_round(&root, &run_id, &sim_path);
    for round in start..start.saturating_add(rounds) {
        let title = if start == 1 {
            format!("round {round}/{rounds}")
        } else {
            format!("round {round}")
        };
        progress.line(&heading(title));
        let round_config = RoundConfig {
            project_root: root.clone(),
            run_id: run_id.clone(),
            round,
            base_harness: base_harness.clone(),
            sim_path: sim_path.clone(),
            domain: domain.clone(),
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
        let previous_score = current_score;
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
                    &root,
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
                let record = harness_sim::load_record(&sim_path).ok();
                let summary =
                    round_summary(&outcome, Some((&report, previous_score)), record.as_ref());
                progress.line(&summary);
            }
            None => {
                history.push(RoundSummary {
                    round,
                    score: current_score,
                    accepted: false,
                    problem: None,
                });
                progress.line(&round_summary(&outcome, None, None));
            }
        }
    }

    println!(
        "improved {run_id}: baseline {baseline_score:.2} -> best {current_score:.2}; sim {}",
        sim_path.display()
    );
    ExitCode::SUCCESS
}

/// A section title in progress output.
fn heading(text: impl AsRef<str>) -> rich::Rich {
    let mut out = rich::Rich::default();
    out.push(rich::Tone::Heading, text);
    out
}

/// One improve round in two or three lines. A kept candidate shows the SIM
/// problem it targets, the rationale, the harness files it edited, and which
/// predicted fixes held; otherwise the harness is unchanged.
fn round_summary(
    outcome: &harness_sim::RoundOutcome,
    kept: Option<(&EvalReport, f64)>,
    record: Option<&SimRecord>,
) -> rich::Rich {
    use rich::{ratio_tone, Rich, Tone};
    let mut out = Rich::default();
    out.push(Tone::Heading, format!("round {} ", outcome.round));
    let (Some(index), Some((report, previous))) = (outcome.selected, kept) else {
        // A selection the held-out verifier vetoed is not the same as a round
        // with no candidate: say so, and still show the verifier's score.
        let vetoed = outcome.selected.is_none() && outcome.verify.is_some();
        match outcome
            .candidates
            .iter()
            .map(|candidate| candidate.score)
            .reduce(f64::max)
        {
            Some(best) => {
                let label = if vetoed {
                    "■ verifier veto"
                } else {
                    "■ no candidate kept"
                };
                out.push(Tone::Warn, label).push(
                    Tone::Dim,
                    format!(
                        " · best of {} scored {best:.2} · harness unchanged",
                        outcome.candidates.len()
                    ),
                );
            }
            None => {
                out.push(Tone::Warn, "■ no candidate proposed")
                    .push(Tone::Dim, " · proposer returned none · harness unchanged");
            }
        }
        if let Some(eval) = &outcome.verify {
            out.push(
                Tone::Dim,
                format!(" · verify {}/{}", eval.passed, eval.total),
            );
        }
        return out;
    };
    let delta = report.score - previous;
    let delta_tone = if delta > 0.0 {
        Tone::Good
    } else if delta < 0.0 {
        Tone::Bad
    } else {
        Tone::Dim
    };
    out.push(Tone::Good, format!("✓ kept candidate {index}"))
        .push(Tone::Dim, format!(" of {}", outcome.candidates.len()))
        .sep()
        .push(
            ratio_tone(report.passed, report.total),
            format!("{}/{}", report.passed, report.total),
        )
        .push(Tone::Dim, " · score ")
        .push(Tone::Plain, format!("{:.2} ", report.score))
        .push(delta_tone, format!("({delta:+.2})"));
    if let Some(eval) = &outcome.verify {
        out.push(
            Tone::Dim,
            format!(" · verify {}/{}", eval.passed, eval.total),
        );
    }

    let found = outcome.attempt.as_ref().and_then(|attempt_id| {
        record?.problems.iter().find_map(|problem| {
            let attempt = problem
                .attempts
                .iter()
                .find(|attempt| &attempt.attempt_id == attempt_id)?;
            Some((problem, attempt))
        })
    });
    let Some((problem, attempt)) = found else {
        return out;
    };
    out.newline()
        .push(Tone::Plain, "  ")
        .push(Tone::Id, problem.id.as_str())
        .push(Tone::Plain, format!(" {}", problem.name));
    let what = chat::one_line(&attempt.what, 120);
    if !what.is_empty() {
        out.push(Tone::Dim, " — ").push(Tone::Plain, what);
    }
    out.newline().push(Tone::Label, "  edited ");
    if attempt.files.is_empty() {
        out.push(Tone::Dim, "no files");
    } else {
        out.push(Tone::Code, attempt.files.join(", "));
    }
    let ids = |ids: &[harness_schema::ids::CaseId]| {
        ids.iter()
            .map(harness_schema::ids::CaseId::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if attempt.predicted.is_empty() {
        out.sep().push(Tone::Dim, "no predicted fixes");
    }
    if !attempt.fixed.is_empty() {
        out.sep()
            .push(Tone::Label, "fixed ")
            .push(Tone::Good, ids(&attempt.fixed));
    }
    if !attempt.missed.is_empty() {
        out.sep()
            .push(Tone::Label, "missed ")
            .push(Tone::Bad, ids(&attempt.missed));
    }
    out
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
                    print!("{}", format_sim(&sim));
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

fn format_sim(sim: &SimRecord) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "nextId={} problems={} aliases={}",
        sim.next_id,
        sim.problems.len(),
        sim.aliases.len()
    );
    if let Some(carried) = &sim.carried_from {
        let _ = writeln!(
            out,
            "carriedFrom arm={} domain={} into={}",
            carried.arm, carried.domain, carried.into
        );
    }
    for (from, to) in &sim.aliases {
        let _ = writeln!(out, "alias {from} -> {to}");
    }
    for problem in &sim.problems {
        let _ = writeln!(
            out,
            "{} {} (opened round {})",
            problem.id, problem.name, problem.opened_round
        );
        for attempt in &problem.attempts {
            let _ = writeln!(
                out,
                "  {} round={} sample={} accepted={} passed={}/{}{}{} domain={} policy={}/{}",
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
                },
                attempt.domain,
                attempt.provenance.policy.provider,
                attempt.provenance.policy.model
            );
        }
    }
    // Cross-model evidence: every attempt's policy, benchmark, and domain in
    // one deterministic view. BTreeMap keeps the keys sorted.
    let mut policies: std::collections::BTreeMap<(String, String), (u32, u32, u32)> =
        std::collections::BTreeMap::new();
    let mut benchmarks: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    let mut domains: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    let mut attempts = 0u32;
    for problem in &sim.problems {
        for attempt in &problem.attempts {
            attempts += 1;
            let policy = (
                attempt.provenance.policy.provider.clone(),
                attempt.provenance.policy.model.clone(),
            );
            let entry = policies.entry(policy).or_insert((0, 0, 0));
            entry.0 += 1;
            entry.1 += attempt.passed;
            entry.2 += attempt.total;
            *benchmarks
                .entry(attempt.provenance.benchmark.clone())
                .or_insert(0) += 1;
            *domains.entry(attempt.domain.clone()).or_insert(0) += 1;
        }
    }
    if attempts > 0 {
        let _ = writeln!(out, "by policy:");
        for ((provider, model), (count, passed, total)) in &policies {
            let _ = writeln!(
                out,
                "  {provider}/{model}  attempts {count} · passed {passed} · total {total}"
            );
        }
        let _ = writeln!(out, "by benchmark:");
        for (benchmark, count) in &benchmarks {
            let _ = writeln!(out, "  {benchmark}  attempts {count}");
        }
        let _ = writeln!(out, "by domain:");
        for (domain, count) in &domains {
            let _ = writeln!(out, "  {domain}  attempts {count}");
        }
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use harness_sim::{CandidateOutcome, RoundOutcome};

    fn outcome(candidates: Vec<CandidateOutcome>) -> RoundOutcome {
        RoundOutcome {
            v: 1,
            run_id: RunId::parse("run-1700000000000-a1b2c3").unwrap(),
            round: 2,
            selected: None,
            attempt: None,
            sim_changed: false,
            candidates,
            eval_reports: Vec::new(),
            verify: None,
        }
    }

    #[test]
    fn an_empty_candidate_round_says_so_instead_of_nan() {
        let text = round_summary(&outcome(Vec::new()), None, None).text();
        assert!(text.contains("no candidate proposed"));
        assert!(!text.contains("NaN"));
    }

    #[test]
    fn a_rejected_candidate_round_reports_the_best_score() {
        let candidate = CandidateOutcome {
            index: 0,
            manifest_path: String::new(),
            harness_path: String::new(),
            score: 50.0,
            passed: 3,
            total: 6,
            files_changed: 1,
        };
        let text = round_summary(&outcome(vec![candidate]), None, None).text();
        assert!(text.contains("best of 1 scored 50.00"));
    }

    #[test]
    fn a_verifier_veto_replaces_no_candidate_kept_and_shows_the_verify_score() {
        let candidate = CandidateOutcome {
            index: 0,
            manifest_path: String::new(),
            harness_path: String::new(),
            score: 50.0,
            passed: 3,
            total: 6,
            files_changed: 1,
        };
        let mut outcome = outcome(vec![candidate]);
        outcome.verify = Some(RoundEval {
            score: 50.0,
            passed: 1,
            total: 2,
            report_path: PathBuf::from("/tmp/verify-report.json"),
            created_at: 0,
            passed_cases: Vec::new(),
            failed_cases: Vec::new(),
        });
        let text = round_summary(&outcome, None, None).text();
        assert!(text.contains("verifier veto"));
        assert!(!text.contains("no candidate kept"));
        assert!(text.contains("verify 1/2"));
    }

    fn next_round_temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "sim-harn-next-round-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn next_round_run_id() -> RunId {
        RunId::parse("run-1700000000000-a1b2c3").unwrap()
    }

    fn next_round_attempt(round: u32) -> serde_json::Value {
        serde_json::json!({
            "attemptId": format!("P1:a{round}"),
            "round": round,
            "sample": 0,
            "accepted": true,
            "backfilled": false,
            "what": "tighten the stop rule",
            "files": [],
            "predicted": [],
            "fixed": [],
            "missed": [],
            "passed": 1,
            "total": 1,
            "domain": "coding_source",
            "provenance": {
                "runId": "run-1700000000000-a1b2c3",
                "domain": "coding_source",
                "benchmark": "local_coding_v1",
                "policy": { "provider": "openai", "model": "gpt-4o-mini" },
                "harnessDigest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                "round": round
            }
        })
    }

    fn next_round_record(rounds: &[u32]) -> SimRecord {
        let attempts: Vec<_> = rounds
            .iter()
            .map(|round| next_round_attempt(*round))
            .collect();
        serde_json::from_value(serde_json::json!({
            "v": 1,
            "nextId": rounds.len() as u32 + 1,
            "aliases": {},
            "problems": [{
                "id": "P1",
                "name": "premature completion",
                "openedRound": 1,
                "attempts": attempts,
            }],
        }))
        .unwrap()
    }

    #[test]
    fn next_round_starts_at_one_for_empty_state() {
        let root = next_round_temp_root("empty");
        let run_id = next_round_run_id();
        let sim_path = harness_sim::sim_path_for(&root, &run_id);
        assert_eq!(next_round(&root, &run_id, &sim_path), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn next_round_follows_the_highest_ledger_attempt() {
        let root = next_round_temp_root("ledger");
        let run_id = next_round_run_id();
        let sim_path = harness_sim::sim_path_for(&root, &run_id);
        harness_sim::save_record(&sim_path, &next_round_record(&[1, 3])).unwrap();
        assert_eq!(next_round(&root, &run_id, &sim_path), 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn next_round_follows_the_highest_round_directory() {
        let root = next_round_temp_root("directory");
        let run_id = next_round_run_id();
        let sim_path = harness_sim::sim_path_for(&root, &run_id);
        std::fs::create_dir_all(
            root.join(".sim_harn")
                .join("runs")
                .join(run_id.as_str())
                .join("rounds")
                .join("2"),
        )
        .unwrap();
        assert_eq!(next_round(&root, &run_id, &sim_path), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn next_round_lets_the_directory_ahead_of_the_ledger_win() {
        let root = next_round_temp_root("both");
        let run_id = next_round_run_id();
        let sim_path = harness_sim::sim_path_for(&root, &run_id);
        harness_sim::save_record(&sim_path, &next_round_record(&[1])).unwrap();
        std::fs::create_dir_all(
            root.join(".sim_harn")
                .join("runs")
                .join(run_id.as_str())
                .join("rounds")
                .join("4"),
        )
        .unwrap();
        assert_eq!(next_round(&root, &run_id, &sim_path), 5);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sim_record_with_attempts(attempts: &[(u32, u32, u32, bool)]) -> SimRecord {
        let attempts: Vec<_> = attempts
            .iter()
            .enumerate()
            .map(|(index, &(round, passed, total, accepted))| {
                serde_json::json!({
                    "attemptId": format!("P1:a{}", index + 1),
                    "round": round,
                    "sample": index,
                    "accepted": accepted,
                    "backfilled": false,
                    "what": "tighten the stop rule",
                    "files": [],
                    "predicted": [],
                    "fixed": [],
                    "missed": [],
                    "passed": passed,
                    "total": total,
                    "domain": "coding_source",
                    "provenance": {
                        "runId": "run-1700000000000-a1b2c3",
                        "domain": "coding_source",
                        "benchmark": "local_coding_v1",
                        "policy": { "provider": "openai", "model": "gpt-4o-mini" },
                        "harnessDigest": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                        "round": round
                    }
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "v": 1,
            "nextId": attempts.len() as u32 + 1,
            "aliases": {},
            "problems": [{
                "id": "P1",
                "name": "premature completion",
                "openedRound": 1,
                "attempts": attempts,
            }],
        }))
        .unwrap()
    }

    #[test]
    fn history_from_record_keeps_accepted_rounds_sorted_and_deduped() {
        let record = sim_record_with_attempts(&[
            (3, 4, 4, true),
            (1, 2, 4, true),
            (2, 1, 4, true),
            (2, 3, 4, true),
            (3, 1, 4, false),
        ]);
        let history = history_from_record(&record);
        assert_eq!(
            history.iter().map(|s| s.round).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(history.iter().all(|s| s.accepted));
        let problem = ProblemId::parse("P1").unwrap();
        assert!(history.iter().all(|s| s.problem == Some(problem.clone())));
        assert_eq!(history[0].score, 50.0);
        // The later attempt in round 2 wins the dedupe.
        assert_eq!(history[1].score, 75.0);
        assert_eq!(history[2].score, 100.0);
    }

    #[test]
    fn history_from_record_caps_to_the_last_twelve_rounds() {
        let attempts: Vec<_> = (1..=14).map(|round| (round, 1, 1, true)).collect();
        let history = history_from_record(&sim_record_with_attempts(&attempts));
        assert_eq!(history.len(), 12);
        assert_eq!(history.first().unwrap().round, 3);
        assert_eq!(history.last().unwrap().round, 14);
    }

    #[test]
    fn format_sim_aggregates_attempts_by_policy_benchmark_and_domain() {
        let mut record = sim_record_with_attempts(&[(1, 1, 2, true), (2, 2, 2, true)]);
        let mut second = record.problems[0].clone();
        second.id = ProblemId::parse("P2").unwrap();
        for attempt in &mut second.attempts {
            attempt.domain = "coding_target".into();
            attempt.provenance.policy.model = "gpt-4o".into();
        }
        record.problems.push(second);
        let text = format_sim(&record);
        let gpt4o = text
            .find("openai/gpt-4o  attempts 2 · passed 3 · total 4")
            .unwrap();
        let gpt4o_mini = text
            .find("openai/gpt-4o-mini  attempts 2 · passed 3 · total 4")
            .unwrap();
        assert!(gpt4o < gpt4o_mini);
        assert!(text.contains("by benchmark:\n  local_coding_v1  attempts 4\n"));
        assert!(
            text.contains("by domain:\n  coding_source  attempts 2\n  coding_target  attempts 2\n")
        );
    }
}
