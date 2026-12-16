//! #1596: `status` and `sync` share one ownership predicate, so a stale
//! copy-mode install that status reports as managed is updated by sync.
use std::fs;
use std::path::{Path, PathBuf};

use symbrain_skills::install::{
    InstallOptions, RenderStatus, StatusKind, StatusOptions, SyncOptions, install_path_for,
    install_rendered, status, sync,
};
use symbrain_skills::{RenderMetadata, load_bundle, render_target};

struct Fixture {
    _root: tempfile::TempDir,
    library: PathBuf,
    home: PathBuf,
    render: PathBuf,
    base: PathBuf,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().expect("root");
    let library = root.path().join("library");
    let home = root.path().join("home");
    let render = root.path().join("rendered");
    let base = root.path().join("base");
    Fixture {
        library,
        home,
        render,
        base,
        _root: root,
    }
}

fn write_skill(library: &Path, name: &str, body: &str) {
    let root = library.join(name);
    fs::create_dir_all(&root).expect("skill directory");
    fs::write(
        root.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: test\n---\n{body}\n"),
    )
    .expect("skill source");
}

fn install_copy(fixture: &Fixture, target: &str) -> PathBuf {
    let bundle = load_bundle(&fixture.library.join("demo")).expect("bundle");
    let rendered = render_target(&bundle, target, &RenderMetadata::default()).expect("render");
    install_rendered(
        &bundle,
        &rendered,
        &InstallOptions {
            home_dir: fixture.home.clone(),
            base_dir: Some(fixture.base.clone()),
            render_dir: Some(fixture.render.clone()),
            mode: "copy".to_owned(),
            ..Default::default()
        },
    )
    .expect("copy install")
    .path
}

fn status_options(fixture: &Fixture, targets: &[&str]) -> StatusOptions {
    StatusOptions {
        home_dir: fixture.home.clone(),
        library_dir: fixture.library.clone(),
        base_dir: Some(fixture.base.clone()),
        render_dir: Some(fixture.render.clone()),
        cached_render_hash: true,
        targets: targets.iter().map(|target| (*target).to_owned()).collect(),
        ..Default::default()
    }
}

fn sync_options(fixture: &Fixture, targets: &[&str]) -> SyncOptions {
    SyncOptions {
        home_dir: fixture.home.clone(),
        library_dir: fixture.library.clone(),
        base_dir: Some(fixture.base.clone()),
        render_dir: Some(fixture.render.clone()),
        targets: targets.iter().map(|target| (*target).to_owned()).collect(),
        ..Default::default()
    }
}

/// Respells a marker the way an earlier Go-compatible writer can: field names
/// in `Case_Folded` form, which Go's JSON decoder matches to the struct tags
/// but an exact-case parser does not.
fn fold_marker_keys(path: &Path) {
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(path).expect("marker")).expect("marker JSON");
    let folded: serde_json::Map<String, serde_json::Value> = marker
        .as_object()
        .expect("marker object")
        .iter()
        .map(|(key, value)| {
            let key = key
                .split('_')
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join("_");
            (key, value.clone())
        })
        .collect();
    fs::write(
        path,
        serde_json::to_vec(&serde_json::Value::Object(folded)).expect("folded marker"),
    )
    .expect("rewrite marker");
}

#[test]
fn sync_updates_stale_copy_install_with_managed_go_folded_marker() {
    let fixture = fixture();
    write_skill(&fixture.library, "demo", "v1");
    let targets = ["claude", "codex"];
    let mut destinations = Vec::new();
    for target in targets {
        let destination = install_copy(&fixture, target);
        fold_marker_keys(&destination.join(".symskills.json"));
        destinations.push(destination);
    }
    write_skill(&fixture.library, "demo", "v2");

    let before = status(&status_options(&fixture, &targets)).expect("status");
    assert_eq!(before.len(), 2);
    for row in &before {
        assert_eq!(row.status, StatusKind::Stale, "{row:?}");
        assert_eq!(row.mode.as_deref(), Some("copy"));
        assert_eq!(row.render_status, Some(RenderStatus::Drift));
        assert_eq!(row.error, None);
    }

    let results = sync(&sync_options(&fixture, &targets)).expect("sync");
    assert_eq!(results.len(), 2);
    for result in &results {
        assert_eq!(result.action, "installed", "{result:?}");
        assert_eq!(result.error, "");
        assert_eq!(result.mode.as_deref(), Some("copy"));
    }
    for destination in &destinations {
        let installed = fs::read_to_string(destination.join("SKILL.md")).expect("skill");
        assert!(installed.contains("v2"), "{installed}");
        let marker: serde_json::Value =
            serde_json::from_slice(&fs::read(destination.join(".symskills.json")).expect("marker"))
                .expect("marker JSON");
        let keys: Vec<&str> = marker
            .as_object()
            .expect("marker object")
            .keys()
            .map(String::as_str)
            .collect();
        assert!(
            keys.iter().all(|key| *key == key.to_ascii_lowercase()),
            "rewritten marker keeps folded duplicates: {keys:?}"
        );
        assert_eq!(marker["managed_by"], "symskills");
        assert_eq!(marker["mode"], "copy");
    }

    let after = status(&status_options(&fixture, &targets)).expect("status");
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|row| row.status == StatusKind::InSync));
}

#[test]
fn unmarked_and_foreign_destinations_stay_refused() {
    let cases: &[(&str, Option<serde_json::Value>)] = &[
        ("no-marker", None),
        (
            "foreign-owner",
            Some(serde_json::json!({
                "schema_version": 1, "managed_by": "other", "target": "claude",
                "name": "demo", "mode": "copy", "source_hash": "abc"
            })),
        ),
        (
            "foreign-target",
            Some(serde_json::json!({
                "schema_version": 1, "managed_by": "symskills", "target": "codex",
                "name": "demo", "mode": "copy", "source_hash": "abc"
            })),
        ),
        (
            "foreign-name",
            Some(serde_json::json!({
                "schema_version": 1, "managed_by": "symskills", "target": "claude",
                "name": "other-skill", "mode": "copy", "source_hash": "abc"
            })),
        ),
        (
            "missing-mode",
            Some(serde_json::json!({
                "schema_version": 1, "managed_by": "symskills", "target": "claude",
                "name": "demo", "source_hash": "abc"
            })),
        ),
        (
            "legacy-cache-marker",
            Some(serde_json::json!({
                "source_hash": "abc", "output_digest": "digest", "output_manifest": []
            })),
        ),
    ];
    for (label, marker) in cases {
        let fixture = fixture();
        write_skill(&fixture.library, "demo", "v1");
        let destination =
            install_path_for("claude", &fixture.home, None, "user", "demo").expect("path");
        fs::create_dir_all(&destination).expect("destination");
        fs::write(destination.join("SKILL.md"), "hand written\n").expect("content");
        if let Some(marker) = marker {
            fs::write(
                destination.join(".symskills.json"),
                serde_json::to_vec(marker).expect("marker"),
            )
            .expect("marker file");
        }

        let bundle = load_bundle(&fixture.library.join("demo")).expect("bundle");
        let rendered =
            render_target(&bundle, "claude", &RenderMetadata::default()).expect("render");
        let error = install_rendered(
            &bundle,
            &rendered,
            &InstallOptions {
                home_dir: fixture.home.clone(),
                base_dir: Some(fixture.base.clone()),
                render_dir: Some(fixture.render.clone()),
                mode: "copy".to_owned(),
                ..Default::default()
            },
        )
        .expect_err(label);
        assert!(
            error.0.contains("refusing to overwrite unmanaged skill"),
            "{label}: {error}"
        );
        assert_eq!(
            fs::read_to_string(destination.join("SKILL.md")).expect("content"),
            "hand written\n",
            "{label}: refused destination was modified"
        );

        let rows = status(&status_options(&fixture, &["claude"])).expect("status");
        assert_eq!(rows.len(), 1, "{label}");
        assert_eq!(rows[0].status, StatusKind::Unmanaged, "{label}: {rows:?}");
    }
}

#[test]
fn damaged_marker_stays_refused_with_marker_diagnostic() {
    let fixture = fixture();
    write_skill(&fixture.library, "demo", "v1");
    let destination =
        install_path_for("claude", &fixture.home, None, "user", "demo").expect("path");
    fs::create_dir_all(&destination).expect("destination");
    fs::write(destination.join("SKILL.md"), "hand written\n").expect("content");
    fs::write(destination.join(".symskills.json"), b"{not json").expect("marker");

    let bundle = load_bundle(&fixture.library.join("demo")).expect("bundle");
    let rendered = render_target(&bundle, "claude", &RenderMetadata::default()).expect("render");
    let error = install_rendered(
        &bundle,
        &rendered,
        &InstallOptions {
            home_dir: fixture.home.clone(),
            base_dir: Some(fixture.base.clone()),
            render_dir: Some(fixture.render.clone()),
            mode: "copy".to_owned(),
            ..Default::default()
        },
    )
    .expect_err("damaged marker");
    assert!(
        error.0.contains("malformed marker"),
        "unexpected error: {error}"
    );
    assert_eq!(
        fs::read_to_string(destination.join("SKILL.md")).expect("content"),
        "hand written\n"
    );
    let rows = status(&status_options(&fixture, &["claude"])).expect("status");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, StatusKind::Stale);
    assert!(rows[0].error.is_some());
}
