//! GDScript (Godot 4) extraction, indexing, reconciliation, and autodiscovery.

use akashic_embedding::OfflineEmbeddingProvider;
use akashic_engine::*;
use akashic_sanitize::CodeProfile;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "game";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/godot_project")
}

fn fixture(rel: &str) -> String {
    std::fs::read_to_string(fixture_dir().join(rel)).unwrap()
}

fn extract(rel: &str) -> ExtractedFileGraph {
    extract_file_graph(REPO, rel, &fixture(rel), "rev", &CodeProfile::new()).unwrap()
}

fn has_edge(edges: &[CodeEdge], source: &str, target: &str, edge_type: &str) -> bool {
    edges.iter().any(|e| e.source_id == source && e.target_id == target && e.edge_type == edge_type)
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
}

/// Copies the fixture project to `<tmp>/engine/prototype-1/` in a new git repository, so that
/// `res://` paths are relative to a subdirectory, as in `~/GameStudio`.
fn fixture_repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("engine/prototype-1");
    std::fs::create_dir_all(project.join("systems")).unwrap();
    for rel in ["project.godot", "systems/health.gd", "systems/player.gd", "systems/game_state.gd", "systems/base_enemy.gd", "systems/goblin.gd"] {
        std::fs::copy(fixture_dir().join(rel), project.join(rel)).unwrap();
    }
    git(tmp.path(), &["init", "-q"]);
    git(tmp.path(), &["config", "user.name", "Test"]);
    git(tmp.path(), &["config", "user.email", "test@example.com"]);
    git(tmp.path(), &["add", "."]);
    git(tmp.path(), &["commit", "-q", "-m", "init"]);
    (tmp, project)
}

fn engine() -> CodeGraphEngine<CodeProfile, OfflineEmbeddingProvider> {
    CodeGraphEngine::new(EngineConfig::default(), CodeProfile::new(), OfflineEmbeddingProvider::default())
}

#[test]
fn gd_files_use_the_gdscript_parser() {
    assert_eq!(SupportedLanguage::from_path("systems/player.gd"), Some(SupportedLanguage::GDScript));
    assert_eq!(SupportedLanguage::from_name("gdscript"), Some(SupportedLanguage::GDScript));
    assert!(EngineConfig::default().languages.contains(&"gdscript".to_string()));
}

#[test]
fn extracts_named_script_class_members_and_edges() {
    let graph = extract("systems/player.gd");
    let file = "game::systems/player.gd::";
    let player = format!("{file}Player");

    let sym = |id: &str| graph.symbols.iter().find(|s| s.id == id).unwrap_or_else(|| panic!("missing symbol {id}"));
    let class = sym(&player);
    assert_eq!(class.kind, "class_name_statement");
    assert_eq!(class.signature, "class_name Player extends CharacterBody2D");
    assert_eq!(sym(&format!("{file}Player.defeated")).kind, "signal_statement");
    assert_eq!(sym(&format!("{file}Player.HealthScript")).kind, "const_statement");
    assert_eq!(sym(&format!("{file}Player.State")).kind, "enum_definition");

    let ready = sym(&format!("{file}Player._ready()#0"));
    assert_eq!(ready.kind, "function_definition");
    assert_eq!(ready.visibility, "private");
    assert_eq!(ready.signature, "func _ready() -> void");
    let take_hit = format!("{file}Player.take_hit(int)#1");
    assert_eq!(sym(&take_hit).visibility, "public");

    // Inner class members are prefixed with the inner class; untyped and `:=` parameters are Variant.
    assert_eq!(sym(&format!("{file}Inventory")).kind, "class_definition");
    sym(&format!("{file}Inventory.add(Variant,Variant)#2"));

    let edges = &graph.edges;
    assert!(has_edge(edges, &player, "CharacterBody2D", "INHERITS"));
    assert!(has_edge(edges, &format!("{file}Inventory"), "RefCounted", "INHERITS"));
    assert!(has_edge(edges, &player, "res://systems/health.gd", "IMPORTS"), "preload in a class-level const");
    assert!(has_edge(edges, &format!("{file}Player._ready()#0"), "Health", "CALLS"), "Health.new()");
    assert!(has_edge(edges, &format!("{file}Player._ready()#0"), "connect", "CALLS"));
    assert!(has_edge(edges, &take_hit, "damage", "CALLS"));
    assert!(has_edge(edges, &take_hit, "record_hit", "CALLS"));
    assert!(has_edge(edges, &format!("{file}Player._on_died()#0"), "defeated", "EMITS"));
    assert!(has_edge(edges, &format!("{file}Inventory.add(Variant,Variant)#2"), "append", "CALLS"));
}

#[test]
fn signal_emits_are_emits_edges_not_calls() {
    let graph = extract("systems/health.gd");
    let damage = "game::systems/health.gd::Health.damage(int)#1";
    assert!(has_edge(&graph.edges, damage, "health_changed", "EMITS"));
    assert!(has_edge(&graph.edges, damage, "died", "EMITS"));
    assert!(has_edge(&graph.edges, damage, "max", "CALLS"));
    assert!(!graph.edges.iter().any(|e| e.target_id == "emit"));
}

#[test]
fn anonymous_script_is_named_by_file_stem_and_extends_by_path() {
    let graph = extract("systems/goblin.gd");
    let goblin = "game::systems/goblin.gd::goblin";
    let class = graph.symbols.iter().find(|s| s.id == goblin).unwrap();
    assert_eq!(class.kind, "script");
    assert_eq!(class.signature, "script goblin extends res://systems/base_enemy.gd");
    assert!(has_edge(&graph.edges, goblin, "res://systems/base_enemy.gd", "INHERITS"));
    assert!(has_edge(&graph.edges, "game::systems/goblin.gd::goblin._physics_process(float)#1", "attack", "CALLS"));
}

#[test]
fn indexing_resolves_res_paths_and_supports_blast_radius() {
    let (tmp, _project) = fixture_repo();
    let engine = engine();
    let store = engine.open_in_memory_store().unwrap();

    engine.index_repository(&store, tmp.path(), REPO, "HEAD").unwrap();
    let scripts = store.get_symbols_by_repo(REPO).unwrap().into_iter().filter(|s| matches!(s.kind.as_str(), "class_name_statement" | "script")).count();
    assert_eq!(scripts, 5, "one script class per .gd file");

    let p = "game::engine/prototype-1/systems";
    let edges = store.get_edges_by_repo(REPO).unwrap();
    assert!(has_edge(&edges, &format!("{p}/player.gd::Player"), &format!("{p}/health.gd::Health"), "IMPORTS"), "res:// preload resolves below the repo root");
    assert!(has_edge(&edges, &format!("{p}/goblin.gd::goblin"), &format!("{p}/base_enemy.gd::BaseEnemy"), "INHERITS"), "res:// extends resolves");

    let damage = format!("{p}/health.gd::Health.damage(int)#1");
    let br = engine.blast_radius(&store, REPO, &[damage], 3).unwrap();
    let upstream: Vec<&str> = br.upstream_callers.iter().map(|s| s.symbol_name.as_str()).collect();
    assert!(upstream.contains(&"take_hit"), "Player.take_hit calls Health.damage: {upstream:?}");
    assert!(upstream.contains(&"attack"), "BaseEnemy.attack calls take_hit (depth 2): {upstream:?}");

    let hits = store.fts_search("take_hit", Some(REPO), 10).unwrap();
    assert!(hits.iter().any(|s| s.file_path.ends_with("systems/player.gd")));
}

#[test]
fn reconcile_skips_body_only_edits_and_indexes_new_functions() {
    let (tmp, project) = fixture_repo();
    let engine = engine();
    let store = engine.open_in_memory_store().unwrap();
    engine.index_repository(&store, tmp.path(), REPO, "HEAD").unwrap();

    // Body-only edit: same symbols, same edges.
    let health = project.join("systems/health.gd");
    let src = std::fs::read_to_string(&health).unwrap();
    std::fs::write(&health, src.replace("current - amount, 0", "current - amount * 1, 0")).unwrap();
    git(tmp.path(), &["commit", "-q", "-am", "tweak"]);
    let report = engine.reconcile_incremental(&store, tmp.path(), REPO, "HEAD~1", "HEAD").unwrap();
    assert_eq!(report.files_skipped_impl_only, 1);
    assert_eq!(report.files_indexed, 0);

    // A new function is a structural change.
    let src = std::fs::read_to_string(&health).unwrap();
    std::fs::write(&health, format!("{src}\n\nfunc is_dead() -> bool:\n\treturn current == 0\n")).unwrap();
    git(tmp.path(), &["commit", "-q", "-am", "add is_dead"]);
    let report = engine.reconcile_incremental(&store, tmp.path(), REPO, "HEAD~1", "HEAD").unwrap();
    assert_eq!(report.files_indexed, 1);
    let id = "game::engine/prototype-1/systems/health.gd::Health.is_dead()#0";
    assert!(store.get_symbol_by_id(id).unwrap().is_some());
}

#[test]
fn godot_cache_directory_is_excluded() {
    let verdict = evaluate_file_significance("engine/prototype-1/.godot/editor/x.gd", None, None);
    assert!(matches!(verdict, SignificanceVerdict::ExcludedPath));
}

#[test]
fn autodiscovery_registers_the_godot_project() {
    let (tmp, _project) = fixture_repo();
    let (repo, packages) = scan_repository(tmp.path()).unwrap();
    let godot = packages.iter().find(|p| p.source_type == "godot_project").expect("godot_project entry");
    assert_eq!(godot.package_id, "prototype-one");
    assert!(godot.is_primary_app);
    assert!(godot.module_gradle_path.ends_with("engine/prototype-1/project.godot"));
    assert_eq!(repo.primary_app_id, "prototype-one");
    assert_eq!(repo.vault_partition, "akashic/prototype-one");
}

#[test]
fn godot_project_id_requires_application_name() {
    assert_eq!(godot_project_id("[application]\nconfig/name=\"My  Game 2!\"\n").as_deref(), Some("my-game-2"));
    assert_eq!(godot_project_id("[rendering]\nconfig/name=\"Not It\"\n"), None);
    assert_eq!(godot_project_id("[application]\nrun/main_scene=\"res://m.tscn\"\n"), None);
}

#[test]
fn type_annotations_are_references_edges() {
    let player = extract("systems/player.gd");
    let p = "game::systems/player.gd::";
    assert!(has_edge(&player.edges, &format!("{p}Player"), "Health", "REFERENCES"), "var health: Health");
    assert!(!player.edges.iter().any(|e| e.edge_type == "REFERENCES" && e.target_id == "CharacterBody2D"), "extends is INHERITS only");
    assert!(!player.edges.iter().any(|e| e.edge_type == "REFERENCES" && matches!(e.target_id.as_str(), "int" | "float" | "void")));

    let enemy = extract("systems/base_enemy.gd");
    assert!(has_edge(&enemy.edges, "game::systems/base_enemy.gd::BaseEnemy.attack(Player)#1", "Player", "REFERENCES"));
}

#[test]
fn blast_radius_of_a_class_includes_code_typed_against_it() {
    let (tmp, _project) = fixture_repo();
    let engine = engine();
    let store = engine.open_in_memory_store().unwrap();
    engine.index_repository(&store, tmp.path(), REPO, "HEAD").unwrap();

    let player = "game::engine/prototype-1/systems/player.gd::Player".to_string();
    let br = engine.blast_radius(&store, REPO, &[player], 1).unwrap();
    let upstream: Vec<&str> = br.upstream_callers.iter().map(|s| s.symbol_name.as_str()).collect();
    assert!(upstream.contains(&"attack"), "attack(target: Player): {upstream:?}");
}

#[test]
fn res_path_shared_by_two_projects_stays_unresolved() {
    let script = |file: &str| CodeSymbol {
        id: format!("game::{file}::x"),
        repo_name: REPO.into(),
        file_path: file.into(),
        symbol_name: "x".into(),
        kind: "script".into(),
        signature: String::new(),
        visibility: "public".into(),
        start_line: 1,
        end_line: 1,
        doc_comment: String::new(),
        community_id: None,
        commit_sha: String::new(),
    };
    let symbols = vec![script("a/systems/x.gd"), script("b/systems/x.gd"), script("b/only.gd")];
    let edge = |target: &str| CodeEdge {
        source_id: "s".into(),
        target_id: target.into(),
        edge_type: "IMPORTS".into(),
        confidence_tier: ConfidenceTier::Extracted,
        confidence_score: 1.0,
        evidence: String::new(),
    };
    let mut edges = vec![edge("res://systems/x.gd"), edge("res://only.gd"), edge("res://a/systems/x.gd")];
    resolve_intra_repo_edges(&symbols, &mut edges);
    assert_eq!(edges[0].target_id, "res://systems/x.gd", "ambiguous suffix");
    assert_eq!(edges[1].target_id, "game::b/only.gd::x");
    assert_eq!(edges[2].target_id, "game::a/systems/x.gd::x", "full path is unique");
}
