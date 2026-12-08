pub use akashic_daemon as daemon;
pub use akashic_embedding as embedding;
pub use akashic_engine as engine;
pub use akashic_lint as lint;
pub use akashic_rca as rca;
pub use akashic_sanitize as sanitize;
pub use akashic_vault as vault;

pub mod mcp;

use std::path::{Path, PathBuf};
use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG_PATH: &str = "config/akashic.toml";
pub const DEFAULT_REPO_NAME: &str = "default";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SanitizeConfig {
    pub enabled: bool,
    pub custom_patterns: Vec<String>,
}

impl Default for SanitizeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            custom_patterns: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AkashicConfig {
    pub default_repo: Option<String>,
    pub vault: vault::VaultConfig,
    pub lint: lint::LintConfig,
    pub embedding: embedding::EmbeddingConfig,
    pub engine: engine::EngineConfig,
    pub rca: rca::RcaConfig,
    pub daemon: daemon::DaemonConfig,
    pub sanitize: SanitizeConfig,
}

fn merge_toml_tables(base: &mut toml::Table, patch: toml::Table) {
    for (k, v) in patch {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b_tab)), toml::Value::Table(p_tab)) => {
                merge_toml_tables(b_tab, p_tab);
            }
            (_, patch_val) => {
                base.insert(k, patch_val);
            }
        }
    }
}

impl AkashicConfig {
    pub fn from_toml_str(raw: &str) -> anyhow::Result<Self> {
        let default_val = toml::Value::try_from(Self::default())?;
        let mut default_tab = match default_val {
            toml::Value::Table(t) => t,
            _ => toml::Table::new(),
        };

        let custom_field_rules = lint::parse_custom_field_rules_from_toml(raw).unwrap_or_default();

        if !raw.trim().is_empty() {
            let patch_val: toml::Value = toml::from_str(raw)?;
            if let toml::Value::Table(patch_tab) = patch_val {
                merge_toml_tables(&mut default_tab, patch_tab);
            }
        }

        if let Some(toml::Value::Table(lint_tab)) = default_tab.get_mut("lint") {
            if let Some(toml::Value::Table(cf_tab)) = lint_tab.get_mut("custom_fields") {
                cf_tab.retain(|_, v| matches!(v, toml::Value::String(_)));
            }
        }

        let merged_val = toml::Value::Table(default_tab);
        let mut config: Self = merged_val.try_into()?;

        config.lint.custom_field_rules = custom_field_rules;
        for (k, v) in &config.lint.custom_fields {
            config.lint.custom_field_rules.entry(k.clone()).or_insert_with(|| {
                lint::CustomFieldRule {
                    field_type: v.clone(),
                    ..Default::default()
                }
            });
        }

        Ok(config)
    }

    pub fn from_file(path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    pub fn load(explicit_path: Option<&Path>) -> anyhow::Result<Self> {
        if let Some(path) = explicit_path {
            Self::from_file(path)
        } else {
            let default_path = Path::new(DEFAULT_CONFIG_PATH);
            if default_path.exists() {
                Self::from_file(default_path)
            } else {
                Ok(Self::default())
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct CliRuntimeContext {
    pub config_path: PathBuf,
    pub config: AkashicConfig,
}

impl CliRuntimeContext {
    pub fn load(explicit_config: Option<&Path>) -> anyhow::Result<Self> {
        let config = AkashicConfig::load(explicit_config)?;
        let config_path = explicit_config
            .unwrap_or_else(|| Path::new(DEFAULT_CONFIG_PATH))
            .to_path_buf();
        Ok(Self {
            config_path,
            config,
        })
    }

    pub fn from_config(config: AkashicConfig) -> Self {
        Self {
            config_path: PathBuf::from(DEFAULT_CONFIG_PATH),
            config,
        }
    }

    pub fn resolve_vault_path(&self, cli_override: Option<&Path>) -> PathBuf {
        cli_override
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(&self.config.vault.path))
    }

    pub fn resolve_vault_config(&self, cli_override: Option<&Path>) -> vault::VaultConfig {
        let mut cfg = self.config.vault.clone();
        if let Some(path) = cli_override {
            cfg.path = path.to_string_lossy().to_string();
        }
        cfg
    }

    pub fn resolve_repo_name<'a>(&'a self, cli_override: Option<&'a str>) -> &'a str {
        if let Some(r) = cli_override {
            r
        } else if let Some(ref r) = self.config.default_repo {
            r.as_str()
        } else {
            DEFAULT_REPO_NAME
        }
    }
}

// ---------------------------------------------------------------------------
// Vault Plan & Apply Orchestration Gate
// ---------------------------------------------------------------------------

pub fn collect_custom_field_rules(
    root: &Path,
    config: Option<&AkashicConfig>,
) -> std::collections::BTreeMap<String, lint::CustomFieldRule> {
    let mut rules = config
        .map(|c| {
            let mut r = c.lint.custom_field_rules.clone();
            for (k, v) in &c.lint.custom_fields {
                r.entry(k.clone()).or_insert_with(|| lint::CustomFieldRule {
                    field_type: v.clone(),
                    ..Default::default()
                });
            }
            r
        })
        .unwrap_or_default();

    let mut candidates = vec![
        root.join("akashic.toml"),
        root.join("config/akashic.toml"),
    ];
    if let Some(parent) = root.parent() {
        candidates.push(parent.join("akashic.toml"));
        candidates.push(parent.join("config/akashic.toml"));
    }

    for candidate in candidates {
        if candidate.exists() && candidate.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&candidate) {
                if let Ok(file_rules) = lint::parse_custom_field_rules_from_toml(&raw) {
                    for (k, rule) in file_rules {
                        rules.entry(k).or_insert(rule);
                    }
                    break;
                }
            }
        }
    }

    rules
}

pub fn vault_apply_plan_with_config(
    root: &Path,
    plan: &vault::migrator::MigrationPlan,
    config: Option<&AkashicConfig>,
) -> anyhow::Result<usize> {
    let count = vault::migrator::apply_plan_with_validator(root, plan, |preview_graph| {
        let custom_rules = collect_custom_field_rules(root, config);
        let report = lint::lint_vault_with_rules(preview_graph, &custom_rules);
        if !report.valid || report.error_count > 0 {
            let diagnostics: Vec<String> = report
                .issues
                .iter()
                .filter(|i| i.severity == lint::Severity::Error)
                .map(|i| format!("[{}] {}: {}", i.severity, i.code, i.message))
                .collect();
            return Err(vault::VaultError::Migration(format!(
                "Pre-apply lint gate failed with {} error(s):\n{}",
                report.error_count,
                diagnostics.join("\n")
            )));
        }
        Ok(())
    })?;
    Ok(count)
}

/// Writes one Markdown file into the vault through the lint-gated Plan-then-Apply path (ADR 0004).
///
/// `rel_path` is relative to `root`. The file is created, or replaced when `overwrite` is set.
/// The vault, including the new content, must pass `akashic-lint` with zero errors before
/// anything is written; a replaced file is backed up under `<root>/.akashic/backups/`.
pub fn vault_write_file(
    root: &Path,
    rel_path: &str,
    content: &str,
    overwrite: bool,
    config: Option<&AkashicConfig>,
) -> anyhow::Result<()> {
    use vault::migrator::{generate_unified_diff, sha256_hex, ChangeAction, MigrationPlan, PlannedFileChange};

    let target = root.join(rel_path);
    let (action, before) = if target.exists() {
        if !overwrite {
            anyhow::bail!("'{}' exists. Use --force to overwrite it", target.display());
        }
        (ChangeAction::Modify, std::fs::read_to_string(&target)?)
    } else {
        (ChangeAction::Create, String::new())
    };
    let plan = MigrationPlan {
        plan_version: "1.0.0".to_string(),
        vault_root: root.to_string_lossy().to_string(),
        changes: vec![PlannedFileChange {
            path: rel_path.to_string(),
            before_sha256: sha256_hex(before.as_bytes()),
            after_sha256: sha256_hex(content.as_bytes()),
            action,
            diff: generate_unified_diff(rel_path, &before, content),
            new_content: Some(content.to_string()),
        }],
    };
    vault_apply_plan_with_config(root, &plan, config)?;
    Ok(())
}

pub fn vault_apply_plan(
    root: &Path,
    plan: &vault::migrator::MigrationPlan,
) -> anyhow::Result<usize> {
    vault_apply_plan_with_config(root, plan, None)
}

pub fn vault_apply(
    root: &Path,
    plan_path: Option<&Path>,
    config: Option<&AkashicConfig>,
) -> anyhow::Result<usize> {
    let plan_file = match plan_path {
        Some(p) if !p.as_os_str().is_empty() && !p.to_string_lossy().trim().is_empty() => p,
        _ => {
            anyhow::bail!(
                "Missing required `--plan <path>` argument. Direct implicit vault mutation is prohibited; run `akashic vault plan --output <plan.json>` first, then execute `akashic vault apply --plan <plan.json>`."
            );
        }
    };

    let plan_json = std::fs::read_to_string(plan_file)?;
    let plan: vault::migrator::MigrationPlan = serde_json::from_str(&plan_json)?;
    vault_apply_plan_with_config(root, &plan, config)
}

/// Parses a scope filter given as JSON (`{"env":"production"}`) or as `key=value` pairs
/// separated by commas (`env=production,system=payments`).
pub fn parse_scope(scope_str: Option<&str>) -> vault::Scope {
    let mut scope = vault::Scope::new();
    if let Some(raw) = scope_str {
        if let Ok(map) = serde_json::from_str::<vault::Scope>(raw) {
            return map;
        }
        for part in raw.split(',') {
            if let Some((k, v)) = part.trim().split_once('=') {
                scope.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    scope
}

/// Runs a vault query for the CLI and the MCP server.
///
/// `mode` is `current`, `lineage`, `impact`, or `historical` (case-insensitive). With a seed
/// node, the result is that mode's context packet. Without a seed, only `current` is
/// allowed: the result is every node in effect for `scope` ([`vault::query::list_current`]),
/// with superseded nodes excluded even when their status still says `current` or `active`.
pub fn vault_query_json(
    graph: &vault::VaultGraph,
    mode: &str,
    node_id: Option<&str>,
    scope: &vault::Scope,
    as_of: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    let mode = match mode.to_ascii_lowercase().as_str() {
        "current" => vault::QueryMode::Current,
        "lineage" => vault::QueryMode::Lineage,
        "impact" => vault::QueryMode::Impact,
        "historical" => vault::QueryMode::Historical,
        other => anyhow::bail!("Unsupported query mode '{}'. Use current, lineage, impact, or historical", other),
    };
    let Some(seed) = node_id.filter(|s| !s.trim().is_empty()) else {
        if mode != vault::QueryMode::Current {
            anyhow::bail!("--node-id is required for mode '{}'", mode);
        }
        return Ok(serde_json::to_value(vault::query::list_current(graph, Some(scope)))?);
    };
    if graph.get_node(seed).is_none() {
        anyhow::bail!("Vault Node '{}' not found", seed);
    }
    Ok(serde_json::to_value(vault::query::query(graph, mode, seed, Some(scope), as_of)?)?)
}

#[derive(Parser, Debug, PartialEq)]
#[command(
    name = "akashic",
    version,
    about = "Unified Akashic Knowledge Graph, Code Graph, and RCA CLI"
)]
pub struct Cli {
    #[arg(short, long, global = true, help = "Path to configuration file")]
    pub config: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum Commands {
    /// Vault management and mutation operations
    Vault {
        #[command(subcommand)]
        command: VaultCommands,
    },
    /// Vault schema and custom field rule verification
    Lint(LintArgs),
    /// Code Graph extraction, analysis, and visualization
    Graph {
        #[command(subcommand)]
        command: GraphCommands,
    },
    /// Local-Host RCA Conductor investigation and triage
    Rca {
        #[command(subcommand)]
        command: RcaCommands,
    },
    /// Gerrit event streaming and background reconciliation
    Daemon {
        #[command(subcommand)]
        command: DaemonCommands,
    },
    /// Embedding sidecar lifecycle and status diagnostics
    Embedding {
        #[command(subcommand)]
        command: EmbeddingCommands,
    },
    /// Code and log sanitization filter testing
    Sanitize(SanitizeArgs),
    /// Run Model Context Protocol (MCP) server over standard I/O
    Mcp(McpArgs),
}

// ---------------------------------------------------------------------------
// Vault Command Specs
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug, PartialEq)]
pub enum VaultCommands {
    Init(VaultInitArgs),
    Query(VaultQueryArgs),
    Inspect(VaultInspectArgs),
    Plan(VaultPlanArgs),
    Apply(VaultApplyArgs),
    Reindex(VaultReindexArgs),
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct VaultInitArgs {
    #[arg(long)]
    pub path: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct VaultQueryArgs {
    #[arg(long, default_value = "current")]
    pub mode: String,
    #[arg(long)]
    pub scope: Option<String>,
    #[arg(long, alias = "note-id")]
    pub node_id: Option<String>,
    #[arg(long)]
    pub query: Option<String>,
    /// Evaluation date (YYYY-MM-DD) for `--mode historical`.
    #[arg(long)]
    pub as_of: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct VaultInspectArgs {
    #[arg(long, alias = "note-id")]
    pub node_id: Option<String>,
    #[arg(value_name = "NODE_ID")]
    pub positional_node_id: Option<String>,
}

impl VaultInspectArgs {
    pub fn node_id(&self) -> Option<&str> {
        self.node_id.as_deref().or(self.positional_node_id.as_deref())
    }
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct VaultPlanArgs {
    #[arg(long, alias = "output", short = 'o')]
    pub out: Option<String>,
    #[arg(long)]
    pub path: Option<String>,
    #[arg(value_name = "VAULT_PATH")]
    pub positional_path: Option<String>,
}

impl VaultPlanArgs {
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref().or(self.positional_path.as_deref())
    }
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct VaultApplyArgs {
    #[arg(long)]
    pub plan: Option<String>,
    #[arg(long)]
    pub path: Option<String>,
    #[arg(value_name = "VAULT_PATH")]
    pub positional_path: Option<String>,
}

impl VaultApplyArgs {
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref().or(self.positional_path.as_deref())
    }
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct VaultReindexArgs {
    #[arg(long)]
    pub path: Option<String>,
}

// ---------------------------------------------------------------------------
// Lint Command Specs
// ---------------------------------------------------------------------------

#[derive(Args, Debug, PartialEq, Default)]
pub struct LintArgs {
    #[arg(long, alias = "path")]
    pub vault: Option<String>,
    #[arg(long)]
    pub strict: bool,
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Graph Command Specs
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug, PartialEq)]
pub enum GraphCommands {
    Index(GraphIndexArgs),
    Reconcile(GraphReconcileArgs),
    Query(GraphQueryArgs),
    Path(GraphPathArgs),
    Explain(GraphExplainArgs),
    Communities(GraphCommunitiesArgs),
    GodNodes(GraphGodNodesArgs),
    Surprising(GraphSurprisingArgs),
    BlastRadius(GraphBlastRadiusArgs),
    Report(GraphReportArgs),
    Wiki(GraphWikiArgs),
    Discover(GraphDiscoverArgs),
    Symbol(GraphSymbolArgs),
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphIndexArgs {
    #[arg(long)]
    pub commit: Option<String>,
    #[arg(long)]
    pub repo_path: Option<String>,
    #[arg(long)]
    pub repo_name: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphReconcileArgs {
    #[arg(long)]
    pub old_rev: Option<String>,
    #[arg(long)]
    pub new_rev: Option<String>,
    #[arg(long)]
    pub repo_path: Option<String>,
    #[arg(long)]
    pub repo_name: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphQueryArgs {
    pub query: String,
    #[arg(long)]
    pub repo_name: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphPathArgs {
    pub source: String,
    pub target: String,
    #[arg(long)]
    pub repo_name: Option<String>,
    #[arg(long)]
    pub max_hops: Option<usize>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphExplainArgs {
    pub symbol: String,
    #[arg(long)]
    pub repo_name: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphCommunitiesArgs {
    #[arg(long)]
    pub repo_name: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphGodNodesArgs {
    #[arg(long)]
    pub repo_name: Option<String>,
    #[arg(long)]
    pub top_n: Option<usize>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphSurprisingArgs {
    #[arg(long)]
    pub repo_name: Option<String>,
    #[arg(long)]
    pub top_n: Option<usize>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphBlastRadiusArgs {
    pub symbol_or_diff: String,
    #[arg(long)]
    pub repo_name: Option<String>,
    #[arg(long)]
    pub max_depth: Option<usize>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphReportArgs {
    #[arg(long, default_value = "md")]
    pub format: String,
    #[arg(long)]
    pub repo_name: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphWikiArgs {
    #[arg(long)]
    pub repo_name: Option<String>,
    #[arg(long)]
    pub out_dir: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphDiscoverArgs {
    #[arg(long)]
    pub path: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct GraphSymbolArgs {
    pub query: String,
}

// ---------------------------------------------------------------------------
// RCA Command Specs
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug, PartialEq)]
pub enum RcaCommands {
    Run(RcaRunArgs),
    Prepare(RcaRunArgs),
    Context(RcaContextArgs),
    SubmitFinding(RcaSubmitFindingArgs),
    Resume(RcaResumeArgs),
    Status(RcaStatusArgs),
    Symbolicate(RcaSymbolicateArgs),
    Crystallize(RcaCrystallizeArgs),
    Curate(RcaCurateArgs),
    Supersede(RcaSupersedeArgs),
    Start(RcaStartArgs),
    Triage,
    /// Export a crystallized investigation as an OKF v0.2 `ready-for-agent` ticket (Agent Brief).
    ToTicket(RcaToTicketArgs),
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaRunArgs {
    #[arg(long)]
    pub app_id: Option<String>,
    #[arg(long)]
    pub raw_log: Option<String>,
    #[arg(long)]
    pub log_file: Option<String>,
    #[arg(long)]
    pub jira_key: Option<String>,
    #[arg(long)]
    pub trigger_id: Option<String>,
    #[arg(long)]
    pub two_phase: bool,
    #[arg(long)]
    pub prepare_only: bool,
    #[arg(long)]
    pub finding_file: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaContextArgs {
    #[arg(long)]
    pub run_id: String,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaSubmitFindingArgs {
    #[arg(long)]
    pub run_id: String,
    #[arg(long)]
    pub finding_file: String,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaResumeArgs {
    pub investigation_id: String,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaStatusArgs {
    pub investigation_id: String,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaSymbolicateArgs {
    #[arg(long)]
    pub app_id: Option<String>,
    #[arg(long)]
    pub raw_log: Option<String>,
    #[arg(long)]
    pub log_file: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaCrystallizeArgs {
    #[arg(long)]
    pub run_id: String,
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(long)]
    pub finding_file: Option<String>,
    #[arg(long)]
    pub outcome: Option<String>,
    #[arg(long)]
    pub remediation: Option<String>,
    #[arg(long)]
    pub confidence: Option<f64>,
    #[arg(long)]
    pub hold_for_curation: bool,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaCurateArgs {
    #[arg(long)]
    pub run_id: String,
    #[arg(long)]
    pub candidate_id: String,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaSupersedeArgs {
    #[arg(long)]
    pub old_id: String,
    #[arg(long)]
    pub new_id: String,
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaToTicketArgs {
    #[arg(long)]
    pub run_id: String,
    /// File to write. Without it, the ticket is printed to stdout.
    #[arg(long, alias = "output", short = 'o')]
    pub out: Option<String>,
    /// Overwrite an existing `--out` file.
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct RcaStartArgs {
    pub trigger_id: String,
}

// ---------------------------------------------------------------------------
// Daemon Command Specs
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug, PartialEq)]
pub enum DaemonCommands {
    Start,
    Stop,
    Status,
    Catchup(DaemonCatchupArgs),
    Discover(DaemonDiscoverArgs),
    ServeA2a(DaemonServeA2aArgs),
    Run,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct DaemonCatchupArgs {
    #[arg(long)]
    pub stream: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct DaemonDiscoverArgs {
    #[arg(long)]
    pub workspace: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct DaemonServeA2aArgs {
    #[arg(long)]
    pub bind: Option<String>,
    #[arg(long)]
    pub db: Option<String>,
    #[arg(long)]
    pub vault: Option<String>,
    #[arg(long)]
    pub graph_store: Option<String>,
}

// ---------------------------------------------------------------------------
// Embedding Command Specs
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug, PartialEq)]
pub enum EmbeddingCommands {
    Start,
    Stop,
    Status,
    Benchmark(EmbeddingBenchmarkArgs),
    StartSidecar,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct EmbeddingBenchmarkArgs {
    #[arg(long, default_value = "10")]
    pub count: usize,
}

// ---------------------------------------------------------------------------
// Sanitize Command Specs
// ---------------------------------------------------------------------------

#[derive(Args, Debug, PartialEq, Default)]
pub struct SanitizeArgs {
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(short, long)]
    pub input: Option<String>,
    #[command(subcommand)]
    pub command: Option<SanitizeCommands>,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum SanitizeCommands {
    TestCode(SanitizeTestCodeArgs),
    TestLog(SanitizeTestLogArgs),
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct SanitizeTestCodeArgs {
    #[arg(short, long)]
    pub input: Option<String>,
}

#[derive(Args, Debug, PartialEq, Default)]
pub struct SanitizeTestLogArgs {
    #[arg(short, long)]
    pub input: Option<String>,
}

// ---------------------------------------------------------------------------
// MCP Command Specs
// ---------------------------------------------------------------------------

#[derive(Args, Debug, PartialEq, Default)]
pub struct McpArgs {
    #[arg(long)]
    pub vault: Option<String>,
    #[arg(long)]
    pub workspace: Option<String>,
}

// ---------------------------------------------------------------------------
// Unit tests for CLI parsing
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vault_write_file_is_lint_gated() {
        let dir = tempfile::tempdir().unwrap();
        let ok = "---\nid: t1\ntitle: T1\ntype: architecture\nstatus: active\nvalid_from: \"2026-01-01\"\n---\n# T1\n";
        vault_write_file(dir.path(), "tickets/t1.md", ok, false, None).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("tickets/t1.md")).unwrap(), ok);

        let err = vault_write_file(dir.path(), "tickets/t1.md", ok, false, None).unwrap_err();
        assert!(err.to_string().contains("--force"), "{err}");

        // A broken relation target fails L004, so nothing reaches disk.
        let broken = "---\nid: t2\ntitle: T2\ntype: architecture\nstatus: active\nvalid_from: \"2026-01-01\"\nrelations:\n  - type: supported_by\n    target: RES-MISSING\n---\n# T2\n";
        let err = vault_write_file(dir.path(), "tickets/t2.md", broken, false, None).unwrap_err();
        assert!(err.to_string().contains("lint gate"), "{err}");
        assert!(!dir.path().join("tickets/t2.md").exists());
    }

    #[test]
    fn test_vault_query_json_honors_mode_scope_and_seedless_current() {
        let dir = tempfile::tempdir().unwrap();
        let note = |id: &str, status: &str, extra: &str| {
            format!("---\nid: {id}\ntitle: {id}\ntype: decision\nstatus: {status}\nvalid_from: \"2026-01-01\"\n{extra}---\n# {id}\n")
        };
        std::fs::write(dir.path().join("old.md"), note("old", "current", "")).unwrap();
        std::fs::write(
            dir.path().join("new.md"),
            note("new", "active", "relations:\n  - type: supersedes\n    target: old\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join("eu.md"), note("eu", "active", "scope:\n  region: eu\n")).unwrap();
        let graph = vault::VaultGraph::from_dir(dir.path()).unwrap();

        let all = vault_query_json(&graph, "current", None, &parse_scope(None), None).unwrap();
        let current: Vec<&str> = all["current"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(current, vec!["eu", "new"]);
        assert_eq!(all["stale"][0]["node"]["id"], "old");

        let us = vault_query_json(&graph, "CURRENT", None, &parse_scope(Some("region=us")), None).unwrap();
        assert_eq!(us["current"].as_array().unwrap().len(), 1);
        let us_json = vault_query_json(&graph, "current", None, &parse_scope(Some(r#"{"region":"us"}"#)), None).unwrap();
        assert_eq!(us, us_json);

        let lineage = vault_query_json(&graph, "lineage", Some("old"), &parse_scope(None), None).unwrap();
        assert_eq!(lineage["mode"], "lineage");
        let err = vault_query_json(&graph, "lineage", None, &parse_scope(None), None).unwrap_err();
        assert!(err.to_string().contains("--node-id is required"));
        let err = vault_query_json(&graph, "current", Some("missing"), &parse_scope(None), None).unwrap_err();
        assert!(err.to_string().contains("Vault Node 'missing' not found"));
        assert!(vault_query_json(&graph, "bogus", None, &parse_scope(None), None).is_err());
    }

    #[test]
    fn test_vault_subcommands_parsing() {
        let cli = Cli::try_parse_from(["akashic", "vault", "query", "--mode", "lineage", "--scope", "repo=demo"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Query(args)
            } if args.mode == "lineage" && args.scope.as_deref() == Some("repo=demo")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "query", "--node-id", "INC-123"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Query(args)
            } if args.node_id.as_deref() == Some("INC-123")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "query", "--note-id", "INC-123"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Query(args)
            } if args.node_id.as_deref() == Some("INC-123")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "inspect", "INC-123"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Inspect(args)
            } if args.node_id() == Some("INC-123")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "inspect", "--node-id", "INC-123"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Inspect(args)
            } if args.node_id() == Some("INC-123")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "inspect", "--note-id", "INC-123"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Inspect(args)
            } if args.node_id() == Some("INC-123")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "plan", "--out", "plan.json"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Plan(args)
            } if args.out.as_deref() == Some("plan.json")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "apply", "--plan", "plan.json"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Apply(args)
            } if args.plan.as_deref() == Some("plan.json")
        ));

        let cli = Cli::try_parse_from(["akashic", "vault", "reindex"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Vault {
                command: VaultCommands::Reindex(VaultReindexArgs::default())
            }
        );
    }

    #[test]
    fn test_config_and_context() {
        let toml_data = r#"
            default_repo = "custom_repo"

            [vault]
            path = "my_vault"
            db_path = "custom/vault_index.db"

            [engine]
            db_path = "custom/code_graph.db"

            [rca]
            db_path = "custom/rca_state.db"
        "#;
        let config = AkashicConfig::from_toml_str(toml_data).unwrap();
        assert_eq!(config.default_repo.as_deref(), Some("custom_repo"));
        assert_eq!(config.vault.path, "my_vault");
        assert_eq!(config.vault.db_path, "custom/vault_index.db");
        assert_eq!(config.engine.db_path, "custom/code_graph.db");
        assert_eq!(config.rca.db_path, "custom/rca_state.db");

        // Defaults should be retained for omitted fields
        assert_eq!(config.vault.okf_version, "0.2");
        assert_eq!(config.engine.languages, vec!["java", "kotlin", "cpp", "rust", "python", "go", "typescript", "gdscript"]);
        assert_eq!(config.engine.god_node_degree_threshold, 25);

        let ctx = CliRuntimeContext::from_config(config);
        assert_eq!(ctx.resolve_vault_path(None), PathBuf::from("my_vault"));
        assert_eq!(ctx.resolve_vault_path(Some(Path::new("override_vault"))), PathBuf::from("override_vault"));
        assert_eq!(ctx.resolve_repo_name(None), "custom_repo");
        assert_eq!(ctx.resolve_repo_name(Some("cli_repo")), "cli_repo");

        let vc = ctx.resolve_vault_config(None);
        assert_eq!(vc.path, "my_vault");
        assert_eq!(vc.db_path, "custom/vault_index.db");
    }

    #[test]
    fn test_lint_subcommand_parsing() {
        let cli = Cli::try_parse_from(["akashic", "lint"]).unwrap();
        assert!(matches!(cli.command, Commands::Lint(args) if args.vault.is_none()));

        let cli = Cli::try_parse_from(["akashic", "lint", "--vault", "vault", "--strict", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Lint(args) if args.vault.as_deref() == Some("vault") && args.strict && args.json
        ));

        let cli = Cli::try_parse_from(["akashic", "lint", "--path", "vault"]).unwrap();
        assert!(matches!(cli.command, Commands::Lint(args) if args.vault.as_deref() == Some("vault")));
    }

    #[test]
    fn test_graph_subcommands_parsing() {
        let cli = Cli::try_parse_from(["akashic", "graph", "index", "--commit", "abcdef1"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::Index(args)
            } if args.commit.as_deref() == Some("abcdef1")
        ));

        let cli = Cli::try_parse_from(["akashic", "graph", "reconcile", "--old-rev", "a", "--new-rev", "b"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::Reconcile(args)
            } if args.old_rev.as_deref() == Some("a") && args.new_rev.as_deref() == Some("b")
        ));

        let cli = Cli::try_parse_from(["akashic", "graph", "query", "MySymbol"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::Query(args)
            } if args.query == "MySymbol"
        ));

        let cli = Cli::try_parse_from(["akashic", "graph", "path", "SymA", "SymB"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::Path(args)
            } if args.source == "SymA" && args.target == "SymB"
        ));

        let cli = Cli::try_parse_from(["akashic", "graph", "blast-radius", "MySymbol"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::BlastRadius(args)
            } if args.symbol_or_diff == "MySymbol"
        ));

        let cli = Cli::try_parse_from(["akashic", "graph", "communities"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::Communities(GraphCommunitiesArgs::default())
            }
        );

        let cli = Cli::try_parse_from(["akashic", "graph", "god-nodes"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::GodNodes(GraphGodNodesArgs::default())
            }
        );

        let cli = Cli::try_parse_from(["akashic", "graph", "report", "--format", "wiki"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Graph {
                command: GraphCommands::Report(args)
            } if args.format == "wiki"
        ));
    }

    #[test]
    fn test_rca_subcommands_parsing() {
        let cli = Cli::try_parse_from(["akashic", "rca", "run", "--app-id", "com.demo"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Run(args)
            } if args.app_id.as_deref() == Some("com.demo")
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "start", "T1001"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Start(args)
            } if args.trigger_id == "T1001"
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "resume", "INV-42"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Resume(args)
            } if args.investigation_id == "INV-42"
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "status", "INV-42"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Status(args)
            } if args.investigation_id == "INV-42"
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "crystallize", "--run-id", "RUN-1"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Crystallize(args)
            } if args.run_id == "RUN-1"
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "prepare"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Prepare(_)
            }
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "context", "--run-id", "RUN-1"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Context(args)
            } if args.run_id == "RUN-1"
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "submit-finding", "--run-id", "RUN-1", "--finding-file", "finding.json"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::SubmitFinding(args)
            } if args.run_id == "RUN-1" && args.finding_file == "finding.json"
        ));

        let cli = Cli::try_parse_from(["akashic", "rca", "curate", "--run-id", "RUN-1", "--candidate-id", "CAND-1"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Rca {
                command: RcaCommands::Curate(args)
            } if args.run_id == "RUN-1" && args.candidate_id == "CAND-1"
        ));
    }

    #[test]
    fn test_daemon_subcommands_parsing() {
        let cli = Cli::try_parse_from(["akashic", "daemon", "start"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Daemon {
                command: DaemonCommands::Start
            }
        );

        let cli = Cli::try_parse_from(["akashic", "daemon", "status"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Daemon {
                command: DaemonCommands::Status
            }
        );

        let cli = Cli::try_parse_from(["akashic", "daemon", "catchup", "--stream", "default"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Daemon {
                command: DaemonCommands::Catchup(args)
            } if args.stream.as_deref() == Some("default")
        ));
    }

    #[test]
    fn test_embedding_subcommands_parsing() {
        let cli = Cli::try_parse_from(["akashic", "embedding", "status"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Embedding {
                command: EmbeddingCommands::Status
            }
        );

        let cli = Cli::try_parse_from(["akashic", "embedding", "start"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Embedding {
                command: EmbeddingCommands::Start
            }
        );

        let cli = Cli::try_parse_from(["akashic", "embedding", "benchmark", "--count", "50"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Embedding {
                command: EmbeddingCommands::Benchmark(args)
            } if args.count == 50
        ));
    }

    #[test]
    fn test_sanitize_subcommands_parsing() {
        let cli = Cli::try_parse_from(["akashic", "sanitize", "--profile", "code", "--input", "code snippet"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Sanitize(args) if args.profile.as_deref() == Some("code") && args.input.as_deref() == Some("code snippet")
        ));

        let cli = Cli::try_parse_from(["akashic", "sanitize", "test-code", "--input", "code snippet"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Sanitize(args) if matches!(&args.command, Some(SanitizeCommands::TestCode(tc)) if tc.input.as_deref() == Some("code snippet"))
        ));
    }

    #[test]
    fn test_mcp_subcommand_parsing() {
        let cli = Cli::try_parse_from(["akashic", "mcp"]).unwrap();
        assert_eq!(cli.command, Commands::Mcp(McpArgs::default()));

        let cli = Cli::try_parse_from(["akashic", "mcp", "--vault", "vault_dir", "--workspace", "ws_dir"]).unwrap();
        assert_eq!(
            cli.command,
            Commands::Mcp(McpArgs {
                vault: Some("vault_dir".to_string()),
                workspace: Some("ws_dir".to_string()),
            })
        );
    }
}
