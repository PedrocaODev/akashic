//! `akashic rca to-ticket`: crystallized RCA investigation -> OKF v0.2 `ready-for-agent` ticket.

use akashic_rca::curation::CurationVerdict;
use akashic_rca::pipeline::{ConductorPipeline, PipelineInput};
use akashic_rca::stage4::{CandidateFinding, FindingOutcome, MockStage4Executor};
use akashic_rca::store::StateStore;
use akashic_rca::{build_agent_ticket, RcaError};
use akashic_vault::VaultGraph;
use std::path::PathBuf;

const CRASH_LOG: &str = r#"
2026-10-19 12:00:00 [DEBUG] Device IMEI: 352099001761482
2026-10-19 12:00:01 [INFO] Caller: +1-555-123-4567 email: dev@example.com
2026-10-19 12:00:02 [ERROR] java.lang.NullPointerException: Attempt to read from null object
    at com.example.camera3.CameraDeviceClient.notifyError(CameraDeviceClient.java:412)
    at com.example.camera3.feature.Mode$1.execute(Mode.kt:88)
    at android.hardware.camera2.CameraDevice.notify(CameraDevice.java:102)
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    vault: PathBuf,
    store: StateStore,
    pipeline: ConductorPipeline<MockStage4Executor>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let store = StateStore::open(dir.path().join("rca.db")).unwrap();
    let pipeline = ConductorPipeline::new(store.clone(), MockStage4Executor::new());
    Fixture { _dir: dir, vault, store, pipeline }
}

fn prepare(f: &Fixture, run_id: &str) -> String {
    let input = PipelineInput {
        run_id: Some(run_id.to_string()),
        legacy_session_id: None,
        jira_key: "CAM-9301".to_string(),
        app_id: "com.example.camera3".to_string(),
        device: "falcon".to_string(),
        android_version: "14".to_string(),
        raw_logs: CRASH_LOG.to_string(),
        vault_path: f.vault.clone(),
        graph_store: None,
        prior_resolution_id: None,
        policy_path: None,
    };
    let (_ctx, packet) = f.pipeline.prepare_investigation(input).unwrap();
    packet.unwrap().symbolication.faulting_symbol.map(|s| s.symbol).unwrap_or_default()
}

fn finding(run_id: &str, outcome: FindingOutcome, symbol: &str) -> CandidateFinding {
    CandidateFinding {
        candidate_id: Some(format!("cand-{run_id}")),
        agent_id: Some("agent-1".to_string()),
        run_id: Some(run_id.to_string()),
        storm_candidate_id: None,
        outcome,
        primary_hypothesis: format!("Null session in {symbol} after camera close; reported by ops@example.com"),
        falsification_attempts: vec!["Forced close before notifyError; crash reproduced".to_string()],
        invalidated_hypotheses: vec!["Binder disconnect causes the crash".to_string()],
        failed_attempts: vec!["Retrying open() does not help".to_string()],
        confidence_score: 0.93,
        remediation_proposal: format!("Guard {symbol} against a closed session"),
        remediation_type: Some("permanent_fix".to_string()),
        hold_for_curation: false,
        affected_symbols: vec![symbol.to_string()],
        supersedes_resolution_id: None,
    }
}

fn crystallize(f: &Fixture, run_id: &str, outcome: FindingOutcome) {
    let symbol = prepare(f, run_id);
    let (_ctx, report) = f.pipeline.submit_finding(run_id, &finding(run_id, outcome, &symbol), &f.vault).unwrap();
    assert_eq!(report.verdict, CurationVerdict::Approved);
}

#[test]
fn ticket_is_an_okf_node_with_a_sanitized_agent_brief() {
    let f = fixture();
    crystallize(&f, "run-ticket-001", FindingOutcome::Resolved);

    let ticket = build_agent_ticket(&f.store, "run-ticket-001", "2026-12-07").unwrap();
    assert_eq!(ticket.id, "ticket-rca-run-ticket-001");
    assert_eq!(ticket.resolution_node_id, "RES-CAM-9301-01");
    assert_eq!(ticket.candidate_id, "cand-run-ticket-001");
    let md = &ticket.markdown;

    for expected in [
        "artifact: ticket",
        "status: active",
        "valid_from: 2026-12-07",
        "- ready-for-agent",
        "**Status:** ready-for-agent",
        "## Agent Brief",
        "**Category:** bug",
        "**Acceptance criteria:**",
        "**Out of scope:**",
        "Invalidated hypothesis: Binder disconnect causes the crash",
        "Failed attempt: Retrying open() does not help",
        "com.example.camera3.CameraDeviceClient.notifyError",
        "Resolution Node `RES-CAM-9301-01`",
    ] {
        assert!(md.contains(expected), "ticket is missing {expected:?}:\n{md}");
    }

    // Only sanitized data: no raw PII from the log or from agent-written text.
    for secret in ["352099001761482", "dev@example.com", "555-123-4567", "ops@example.com"] {
        assert!(!md.contains(secret), "ticket leaks {secret:?}:\n{md}");
    }
}

#[test]
fn ticket_written_into_the_vault_passes_strict_lint() {
    let f = fixture();
    crystallize(&f, "run-ticket-002", FindingOutcome::Resolved);
    let ticket = build_agent_ticket(&f.store, "run-ticket-002", "2026-12-07").unwrap();

    let tickets = f.vault.join("tickets");
    std::fs::create_dir_all(&tickets).unwrap();
    std::fs::write(tickets.join(format!("{}.md", ticket.id)), &ticket.markdown).unwrap();

    let graph = VaultGraph::from_dir(&f.vault).unwrap();
    let node = graph.get_node(&ticket.id).expect("ticket parses as a Vault Node");
    assert_eq!(node.frontmatter.relations[0].target, "RES-CAM-9301-01");

    let config = akashic_lint::LintConfig { strict: true, ..Default::default() };
    let report = akashic_lint::lint_vault_with_config(&graph, &config);
    let errors: Vec<_> = report.issues.iter().filter(|i| i.severity == akashic_lint::Severity::Error).collect();
    assert!(errors.is_empty(), "lint errors: {errors:#?}");
}

#[test]
fn inconclusive_and_uncrystallized_runs_are_refused() {
    let f = fixture();
    crystallize(&f, "run-ticket-003", FindingOutcome::Inconclusive);
    let err = build_agent_ticket(&f.store, "run-ticket-003", "2026-12-07").unwrap_err();
    assert!(matches!(err, RcaError::Curation(_)), "{err}");

    // A fresh store: the same crash signature would be deduplicated by the storm gate.
    let f = fixture();
    prepare(&f, "run-ticket-004");
    let err = build_agent_ticket(&f.store, "run-ticket-004", "2026-12-07").unwrap_err();
    assert!(err.to_string().contains("no crystallized Resolution Node"), "{err}");

    let err = build_agent_ticket(&f.store, "run-missing", "2026-12-07").unwrap_err();
    assert!(err.to_string().contains("not found"), "{err}");
}
