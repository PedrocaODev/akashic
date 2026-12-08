//! Converts a crystallized RCA investigation into an OKF v0.2 `ready-for-agent` ticket.
//!
//! The ticket is a Vault Node (`artifact: ticket`) whose body is an Agent Brief: the contract an
//! autonomous coding loop works from. It holds only sanitized data:
//!
//! - The log excerpt is the Stage 2 `LogProfile` output stored in the Investigation Context
//!   Packet. It is not sanitized again, because `LogProfile` pseudonymization is not idempotent
//!   (a second pass changes pseudonymized values). The unsanitized `PipelineContext.raw_logs`
//!   is never read.
//! - Agent-written text (hypotheses, remediation, failed attempts) goes through `LogProfile`
//!   once.

use crate::curation::InvestigationContextPacket;
use crate::pipeline::PipelineContext;
use crate::stage4::{CandidateFinding, FindingOutcome};
use crate::store::StateStore;
use crate::RcaError;
use akashic_engine::slugify;
use akashic_sanitize::{LogProfile, SanitizerProfile};
use akashic_vault::frontmatter::{Frontmatter, NodeStatus, NodeType, Relation, RelationType, Scope};
use akashic_vault::parser::serialize_document;
use std::fmt::Write as _;

/// Maximum number of sanitized log lines copied into the ticket.
pub const LOG_EXCERPT_MAX_LINES: usize = 60;
/// Maximum number of blast-radius callers and dependencies listed in the ticket.
const BLAST_RADIUS_MAX_ITEMS: usize = 10;

/// A rendered `ready-for-agent` ticket.
#[derive(Debug, Clone)]
pub struct AgentTicket {
    pub id: String,
    pub title: String,
    pub run_id: String,
    pub candidate_id: String,
    pub resolution_node_id: String,
    /// The complete Markdown document: OKF v0.2 frontmatter and the Agent Brief body.
    pub markdown: String,
}

/// Builds the ticket for `run_id` from the RCA state store.
///
/// The run must be crystallized with a Resolution Node, and must have exactly one `ACCEPTED`
/// candidate finding with outcome `RESOLVED`. `valid_from` is the ticket date (`YYYY-MM-DD`).
///
/// # Errors
///
/// Returns [`RcaError::Session`] when the run or its context packet does not exist, and
/// [`RcaError::Curation`] when the run is not crystallized, is inconclusive, or has no accepted
/// finding.
pub fn build_agent_ticket(store: &StateStore, run_id: &str, valid_from: &str) -> Result<AgentTicket, RcaError> {
    let run = store
        .get_workflow_run(run_id)?
        .ok_or_else(|| RcaError::Session(format!("Investigation '{}' not found", run_id)))?;
    let context: PipelineContext = serde_json::from_str(&run.context_json)?;
    let resolution_node_id = context.resolution_node_id.clone().ok_or_else(|| {
        RcaError::Curation(format!(
            "Run '{}' (status '{}') has no crystallized Resolution Node. A ticket needs an approved finding with outcome RESOLVED",
            run_id, run.status
        ))
    })?;

    let packet_json = run
        .context_packet_json
        .as_deref()
        .ok_or_else(|| RcaError::Session(format!("Investigation context packet for '{}' not found", run_id)))?;
    let packet: InvestigationContextPacket = serde_json::from_str(packet_json)?;

    let accepted: Vec<_> = store
        .list_candidate_findings(run_id)?
        .into_iter()
        .filter(|c| c.status == "ACCEPTED")
        .collect();
    let record = match accepted.as_slice() {
        [one] => one,
        [] => return Err(RcaError::Curation(format!("Run '{}' has no ACCEPTED candidate finding", run_id))),
        many => {
            return Err(RcaError::Curation(format!(
                "Run '{}' has {} ACCEPTED candidate findings; adjudicate with 'akashic rca curate' first",
                run_id,
                many.len()
            )))
        }
    };
    let finding: CandidateFinding = serde_json::from_str(&record.finding_json)?;
    if finding.outcome != FindingOutcome::Resolved {
        return Err(RcaError::Curation(format!(
            "Run '{}' finding '{}' is INCONCLUSIVE; there is no verified root cause to hand to an agent",
            run_id, record.candidate_id
        )));
    }

    Ok(render_agent_ticket(
        &packet,
        &finding,
        &record.candidate_id,
        context.incident_node_id.as_deref(),
        &resolution_node_id,
        valid_from,
    )?)
}

/// Returns the local date as `YYYY-MM-DD`, for the ticket `valid_from`.
pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// Renders the ticket document. Pure: the inputs are already validated by [`build_agent_ticket`].
pub fn render_agent_ticket(
    packet: &InvestigationContextPacket,
    finding: &CandidateFinding,
    candidate_id: &str,
    incident_node_id: Option<&str>,
    resolution_node_id: &str,
    valid_from: &str,
) -> Result<AgentTicket, akashic_vault::VaultError> {
    let scrubber = LogProfile::default();
    let scrub = |text: &str| scrubber.sanitize(text).sanitized_content;
    let scrub_all = |items: &[String]| items.iter().map(|s| scrub(s)).filter(|s| !s.trim().is_empty()).collect::<Vec<_>>();

    let hypothesis = scrub(&finding.primary_hypothesis);
    let remediation = scrub(&finding.remediation_proposal);
    let summary = first_line(&hypothesis, 100);
    let label = if packet.jira_key.is_empty() { packet.run_id.as_str() } else { packet.jira_key.as_str() };
    let title = format!("RCA {}: {}", label, summary);
    let id = format!("ticket-rca-{}", slugify(&packet.run_id));

    let frontmatter = ticket_frontmatter(packet, &id, &title, incident_node_id, resolution_node_id, valid_from);

    let symbols = if finding.affected_symbols.is_empty() { packet.resolved_symbol_ids() } else { scrub_all(&finding.affected_symbols) };
    let ruled_out: Vec<String> = scrub_all(&finding.invalidated_hypotheses)
        .into_iter()
        .chain(packet.historical_invalidated_hypotheses.iter().cloned())
        .collect();
    let failed: Vec<String> = scrub_all(&finding.failed_attempts)
        .into_iter()
        .chain(packet.historical_failed_attempts.iter().cloned())
        .collect();

    let mut b = String::new();
    let _ = writeln!(b, "# {}\n", title);
    let _ = writeln!(b, "**Status:** ready-for-agent\n");
    let _ = writeln!(b, "## Agent Brief\n");
    let _ = writeln!(b, "**Category:** bug");
    let _ = writeln!(b, "**Summary:** {}\n", summary);

    let _ = writeln!(b, "**Current behavior:**");
    let mut environment = vec![format!("app `{}`", packet.app_id)];
    if !packet.device.is_empty() {
        environment.push(format!("device `{}`", packet.device));
    }
    if !packet.android_version.is_empty() {
        environment.push(format!("Android {}", packet.android_version));
    }
    let _ = writeln!(b, "The crash with signature `{}` occurs on {}.", packet.crash_signature, environment.join(", "));
    if let Some(ref fault) = packet.symbolication.faulting_symbol {
        let _ = writeln!(b, "The faulting symbol is `{}` in repository `{}`.", fault.symbol, fault.repo_name);
    }
    let lines: Vec<&str> = packet.sanitized_logs.lines().collect();
    if !lines.is_empty() {
        let shown = lines.len().min(LOG_EXCERPT_MAX_LINES);
        let _ = writeln!(
            b,
            "\nSanitized log excerpt ({} of {} lines, `LogProfile`, {} redactions):\n\n```text\n{}\n```",
            shown,
            lines.len(),
            packet.redactions_count,
            lines[..shown].join("\n")
        );
    }

    let _ = writeln!(b, "\n**Verified root cause:**\n{}\n", hypothesis);
    let _ = writeln!(b, "**Desired behavior:**\n{}", remediation);
    if let Some(ref kind) = finding.remediation_type {
        let _ = writeln!(b, "\nRemediation type: `{}`.", kind);
    }

    let _ = writeln!(b, "\n**Key interfaces:**");
    if symbols.is_empty() {
        let _ = writeln!(b, "- No symbol was resolved. Start from the faulting frame in the log excerpt.");
    }
    for s in &symbols {
        let _ = writeln!(b, "- `{}`", s);
    }
    if let Some(ref br) = packet.blast_radius {
        list_section(&mut b, "Upstream callers (must keep their behavior)", &br.upstream_callers);
        list_section(&mut b, "Downstream dependencies", &br.downstream_dependencies);
    }

    if !ruled_out.is_empty() || !failed.is_empty() {
        let _ = writeln!(b, "\n**Ruled out (do not retry):**");
        for h in &ruled_out {
            let _ = writeln!(b, "- Invalidated hypothesis: {}", h);
        }
        for f in &failed {
            let _ = writeln!(b, "- Failed attempt: {}", f);
        }
    }

    let _ = writeln!(b, "\n**Acceptance criteria:**");
    let _ = writeln!(b, "- [ ] The crash with signature `{}` no longer occurs on the failing path in the log excerpt.", packet.crash_signature);
    let regression = match symbols.first() {
        Some(s) => format!("exercises `{}` on", s),
        None => "reproduces".to_string(),
    };
    let _ = writeln!(b, "- [ ] A regression test {} the failing path and fails without the fix.", regression);
    let _ = writeln!(b, "- [ ] The fix implements the desired behavior above.");
    if packet.blast_radius.as_ref().is_some_and(|br| !br.upstream_callers.is_empty()) {
        let _ = writeln!(b, "- [ ] The upstream callers listed above keep their current behavior.");
    }
    let _ = writeln!(b, "- [ ] The project verification gate (tests, linters) passes.");

    let _ = writeln!(b, "\n**Out of scope:**");
    let _ = writeln!(b, "- Investigating the hypotheses and attempts listed under \"Ruled out\" again.");
    let _ = writeln!(b, "- Refactoring outside the key interfaces and their blast radius.");

    let _ = writeln!(b, "\n**Provenance:** RCA run `{}`, candidate finding `{}`, Resolution Node `{}`.", packet.run_id, candidate_id, resolution_node_id);

    let markdown = serialize_document(&frontmatter, &format!("\n{}", b))?;
    Ok(AgentTicket {
        id,
        title,
        run_id: packet.run_id.clone(),
        candidate_id: candidate_id.to_string(),
        resolution_node_id: resolution_node_id.to_string(),
        markdown,
    })
}

/// Builds the OKF v0.2 ticket frontmatter, following the `to-tickets` local ticket template.
fn ticket_frontmatter(
    packet: &InvestigationContextPacket,
    id: &str,
    title: &str,
    incident_node_id: Option<&str>,
    resolution_node_id: &str,
    valid_from: &str,
) -> Frontmatter {
    let relations = std::iter::once(resolution_node_id)
        .chain(incident_node_id)
        .map(|target| Relation {
            target: target.to_string(),
            relation_type: RelationType::SupportedBy,
            evidence: None,
            scope: Scope::new(),
        })
        .collect();
    let mut scope = Scope::new();
    if !packet.app_id.is_empty() {
        scope.insert("system".to_string(), packet.app_id.clone());
    }
    let mut frontmatter = Frontmatter {
        id: id.to_string(),
        title: title.to_string(),
        node_type: NodeType::Architecture,
        status: NodeStatus::Active,
        valid_from: Some(valid_from.to_string()),
        scope,
        tags: vec!["ticket".to_string(), "rca".to_string(), "ready-for-agent".to_string()],
        relations,
        crash_signature: Some(packet.crash_signature.clone()).filter(|s| !s.is_empty()),
        ..Default::default()
    };
    frontmatter.custom.insert("artifact".to_string(), "ticket".into());
    frontmatter
}

fn list_section(b: &mut String, heading: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(b, "- {}:", heading);
    for item in items.iter().take(BLAST_RADIUS_MAX_ITEMS) {
        let _ = writeln!(b, "  - `{}`", item);
    }
    if items.len() > BLAST_RADIUS_MAX_ITEMS {
        let _ = writeln!(b, "  - ... and {} more", items.len() - BLAST_RADIUS_MAX_ITEMS);
    }
}

/// Returns the first line of `text`, cut at a character boundary to at most `max_chars`.
fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if line.chars().count() <= max_chars {
        line.to_string()
    } else {
        format!("{}...", line.chars().take(max_chars).collect::<String>().trim_end())
    }
}
