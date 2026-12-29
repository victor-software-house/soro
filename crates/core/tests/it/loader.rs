//! Tests for loading, imports, cycles, and duplicate repo keys.

use std::path::PathBuf;

use ctl_fixture::{fixture, fixtures, suite};
use rstest::rstest;
use soro_core::{
    CheckoutMode, ConcurrencyConfig, MirrorConfig, TaskCommand, discover_catalog, load_catalog,
    parse_catalog_str,
};

#[rstest]
#[case::yaml("catalog.yaml")]
#[case::toml("catalog.toml")]
#[case::json("catalog.json")]
#[case::jsonc("catalog.jsonc")]
fn loads_equivalent_catalog_across_all_four_formats(#[case] filename: &str) {
    let suite = suite!();
    let root = suite.scenario(filename).seed(fixtures!("formats"));
    let resolved = load_catalog(&root.path().join(filename)).expect("catalog loads");

    assert_eq!(resolved.manifest.catalog.dir, "repos", "catalog dir");
    assert_eq!(
        resolved.manifest.catalog.checkout,
        CheckoutMode::Submodule,
        "default checkout mode"
    );
    assert_eq!(
        resolved.manifest.mirror.org.as_deref(),
        Some("acme-mirrors"),
        "mirror org"
    );
    assert_eq!(
        resolved.manifest.mirror.name_pattern, "hub.{name}",
        "mirror name pattern"
    );
    assert!(
        resolved.manifest.mirror.releases.enabled,
        "releases enabled"
    );
    assert_eq!(resolved.manifest.mirror.releases.limit, 5, "releases limit");
    assert_eq!(resolved.repos.len(), 2, "repo count");
    assert_eq!(
        resolved.repos["demo"].rel_path,
        PathBuf::from("repos/demo"),
        "demo checkout path"
    );
    assert_eq!(
        resolved.repos["demo"].entry.pin, "latest",
        "default pin tracks latest"
    );
    assert!(resolved.repos["demo"].entry.sync, "sync defaults to true");
}

#[rstest]
fn discovers_nearest_catalog_walking_upward() {
    let suite = suite!();
    let root = suite.scenario("discover").seed(fixtures!("discover"));
    let nested = root.path().join("packages/sub");

    let located = discover_catalog(&nested)
        .expect("discovery succeeds")
        .expect("catalog located");
    assert_eq!(
        located.path().file_name().and_then(|n| n.to_str()),
        Some("catalog.toml"),
        "discovered .config/catalog.toml"
    );
    assert_eq!(located.root(), root.path(), "project root strips .config");
}

#[rstest]
fn resolves_three_level_imports_and_per_file_paths() {
    let suite = suite!();
    let root = suite.scenario("imports").seed(fixtures!("imports"));
    let resolved = load_catalog(&root.path().join("catalog.yaml")).expect("3-level imports load");

    assert_eq!(resolved.loaded_files.len(), 3, "loaded all 3 files");
    assert_eq!(
        resolved.repos["root-tool"].rel_path,
        PathBuf::from("root-tool"),
        "root repo relative to root"
    );
    assert_eq!(
        resolved.repos["alpha-cli"].rel_path,
        PathBuf::from("workspaces/alpha/alpha-cli"),
        "workspace repo relative to workspace file"
    );
    assert_eq!(
        resolved.repos["core-lib"].rel_path,
        PathBuf::from("workspaces/alpha/groups/core/lib"),
        "group repo relative to group file"
    );
    assert_eq!(
        resolved.repos["core-lib"].checkout,
        CheckoutMode::Bare,
        "repo checkout override preserved"
    );
    assert_eq!(
        resolved.repos["core-lib"].mirror.name_pattern, "custom.{repo}",
        "partial mirror override applied"
    );
    assert_eq!(
        resolved.repos["core-lib"].mirror.org.as_deref(),
        Some("acme-mirrors"),
        "inherited mirror org preserved"
    );
}

#[rstest]
fn rejects_import_cycles_and_duplicate_repo_keys() {
    let suite = suite!();
    let cycle_root = suite.scenario("cycle").seed(fixtures!("cycle"));
    let cycle_err = load_catalog(&cycle_root.path().join("a.yaml")).expect_err("cycle fails");
    assert_eq!(cycle_err.code(), "soro.core.import_cycle", "cycle code");

    let dup_root = suite.scenario("duplicate").seed(fixtures!("duplicate"));
    let dup_err = load_catalog(&dup_root.path().join("root.yaml")).expect_err("duplicate fails");
    assert_eq!(
        dup_err.code(),
        "soro.core.duplicate_repo",
        "duplicate repo code"
    );
}

#[rstest]
fn rejects_unknown_fields_and_bad_schema_with_spans() {
    let bad_yaml = fixture!("invalid/unknown_field.yaml").text();
    let err = parse_catalog_str("unknown_field.yaml", &bad_yaml, &ctl_input::YAML)
        .expect_err("unknown key rejected");
    assert_eq!(err.code(), "soro.core.input", "input parse code");

    let bad_toml = fixture!("invalid/bad_schema.toml").text();
    let bad_schema = parse_catalog_str("bad_schema.toml", &bad_toml, &ctl_input::TOML)
        .expect_err("bad schema rejected");
    assert_eq!(
        bad_schema.code(),
        "soro.core.invalid_manifest",
        "invalid manifest code"
    );
}

#[rstest]
fn adaptive_concurrency_and_custom_property_defaults() {
    let two_core = ConcurrencyConfig::default().resolved(2);
    assert_eq!(two_core.network, 6, "2-core network floor is 6");
    assert_eq!(two_core.per_host, 6, "default per-host cap is 6");
    assert_eq!(two_core.local, 2, "2-core local pool matches cores");

    let big = ConcurrencyConfig::default().resolved(16);
    assert_eq!(big.network, 16, "network pool clamps at 16");
    assert_eq!(big.local, 16, "local pool matches cores");

    let props = MirrorConfig::default().effective_custom_properties();
    assert_eq!(
        props.get("mirror").map(String::as_str),
        Some("true"),
        "mirror=true defaults on"
    );
    assert_eq!(
        MirrorConfig::default().tags,
        vec!["**".to_owned()],
        "default tag filter matches slash-containing tags"
    );
}

#[rstest]
fn rejects_path_traversal_path_collision_and_missing_file() {
    let suite = suite!();
    let root = suite.scenario("invalid").seed(fixtures!("invalid"));

    let escape_err =
        load_catalog(&root.path().join("path_escape.yaml")).expect_err("path escape rejected");
    assert_eq!(
        escape_err.code(),
        "soro.core.invalid_manifest",
        "path escape error code"
    );

    let collision_err = load_catalog(&root.path().join("path_collision.yaml"))
        .expect_err("path collision rejected");
    assert_eq!(
        collision_err.code(),
        "soro.core.invalid_manifest",
        "path collision error code"
    );

    let missing_err =
        load_catalog(&root.path().join("does-not-exist.yaml")).expect_err("missing file fails");
    assert_eq!(missing_err.code(), "soro.core.io", "missing file io code");
}

#[rstest]
fn parses_task_command_as_shell_string_or_argv_list() {
    let raw = fixture!("formats/argv_task.yaml").text();
    let parsed =
        parse_catalog_str("argv_task.yaml", &raw, &ctl_input::YAML).expect("argv task parses");
    assert_eq!(
        parsed.tasks["shell_task"].cmd,
        TaskCommand::Shell("git status -sb".to_owned()),
        "shell task parsed"
    );
    assert_eq!(
        parsed.tasks["argv_task"].cmd,
        TaskCommand::Argv(vec![
            "git".to_owned(),
            "status".to_owned(),
            "-sb".to_owned()
        ]),
        "argv task parsed"
    );
}
