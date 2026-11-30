//! Sample-games verification (Phase 1, item 1).
//!
//! Each sample under `samples/` must: load through the engine-core
//! project format, contain at least one When/If/Do event row and at
//! least one physics-enabled object, and advance under real physics
//! for a fixed number of ticks without errors.

use engine_core::Project;
use physics::PhysicsWorld;
use std::path::PathBuf;

fn samples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("samples")
}

fn load_sample(dir: &str) -> Project {
    let path = samples_dir().join(dir).join("project.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let project = Project::from_json(&text)
        .unwrap_or_else(|e| panic!("sample {dir} does not load as a project: {e}"));
    assert_eq!(
        project.format, "stanbeyond-1",
        "sample {dir} has wrong format tag"
    );
    assert!(!project.scenes.is_empty(), "sample {dir} has no scenes");
    let scene = &project.scenes[0];
    assert!(!scene.events.is_empty(), "sample {dir} has no event rows");
    assert!(
        scene.objects.iter().any(|o| o.physics.enabled),
        "sample {dir} has no physics-enabled object"
    );
    assert!(
        scene
            .objects
            .iter()
            .any(|o| !o.physics.is_static && o.physics.enabled),
        "sample {dir} has no dynamic physics object"
    );
    project
}

fn step_project(project: &Project, ticks: usize) -> engine_core::Scene {
    let mut scene = project.scenes[0].clone();
    let mut world = PhysicsWorld::from_scene(&scene);
    assert!(world.body_count() > 0, "no physics bodies built for sample");
    for _ in 0..ticks {
        world.step_tick();
    }
    world.sync_to_scene(&mut scene);
    scene
}

#[test]
fn coin_rush_loads_and_hero_lands_on_ground() {
    let project = load_sample("coin-rush");
    assert_eq!(project.name, "Coin Rush");
    assert_eq!(project.scenes[0].objects.len(), 7);
    assert_eq!(project.scenes[0].events.len(), 2);
    let before = project.scenes[0]
        .objects
        .iter()
        .find(|o| o.name == "Hero")
        .unwrap()
        .position
        .y;
    let starts: Vec<(String, f32)> = project.scenes[0]
        .objects
        .iter()
        .filter(|o| o.name.starts_with("Coin"))
        .map(|o| (o.name.clone(), o.position.y))
        .collect();
    let scene = step_project(&project, 120);
    let hero = scene.objects.iter().find(|o| o.name == "Hero").unwrap();
    // Hero starts at y=0, ground top is y=-2, hero half-height 0.5:
    // rest is y=-1.5. It must have fallen and come to rest.
    assert!(
        hero.position.y < before,
        "hero never fell (y={})",
        hero.position.y
    );
    assert!(
        (hero.position.y - (-1.5)).abs() < 0.1,
        "hero rest y={} (expected ~-1.5)",
        hero.position.y
    );
    // Every coin fell at least 1 unit from its start. (Coin 3 lands
    // on the floating platform at y=0.6, not the ground — that is
    // correct physics, not a failure, so the check is "fell", not
    // "reached the ground".)
    for (name, start_y) in &starts {
        let coin = scene.objects.iter().find(|o| &o.name == name).unwrap();
        assert!(
            coin.position.y < start_y - 1.0,
            "coin {name} did not fall: y={} (started at {start_y})",
            coin.position.y
        );
    }
}

#[test]
fn grove_explorer_loads_and_hero_lands_on_3d_ground() {
    let project = load_sample("grove-explorer");
    assert_eq!(project.name, "Grove Explorer");
    assert_eq!(project.scenes[0].objects.len(), 5);
    let scene = step_project(&project, 180);
    let hero = scene.objects.iter().find(|o| o.name == "Hero").unwrap();
    // Hero drops from y=3 onto ground top y=0; capsule scale 1 -> rest ~0.5.
    assert!(
        hero.position.y < 2.0,
        "hero never fell in 3D: y={}",
        hero.position.y
    );
    assert!(
        (hero.position.y - 0.5).abs() < 0.15,
        "hero rest y={} (expected ~0.5)",
        hero.position.y
    );
    // Static objects never moved.
    let tree = scene.objects.iter().find(|o| o.name == "Oak Tree").unwrap();
    assert_eq!(tree.position.y, 1.0);
}

#[test]
fn asteroid_alley_loads_and_top_down_holds_position() {
    let project = load_sample("asteroid-alley");
    assert_eq!(project.name, "Asteroid Alley");
    assert_eq!(project.scenes[0].objects.len(), 5);
    assert_eq!(project.scenes[0].events.len(), 2);
    // Top-down: gravity_scale 0 everywhere, so 120 ticks must not
    // move anything — the scene advances (ticks run, no errors) but
    // positions hold.
    let scene = step_project(&project, 120);
    for (name, x, y) in [
        ("Ship", 0.0, -3.0),
        ("Asteroid 1", -3.0, 2.0),
        ("Asteroid 2", 0.0, 4.0),
        ("Asteroid 3", 3.5, 1.0),
        ("Bullet", 0.0, -2.0),
    ] {
        let obj = scene.objects.iter().find(|o| o.name == name).unwrap();
        assert!(
            (obj.position.x - x).abs() < 0.001 && (obj.position.y - y).abs() < 0.001,
            "{name} moved under zero gravity: ({}, {})",
            obj.position.x,
            obj.position.y
        );
    }
}

#[test]
fn every_sample_has_a_readme() {
    for dir in ["coin-rush", "grove-explorer", "asteroid-alley"] {
        let readme = samples_dir().join(dir).join("README.md");
        let text = std::fs::read_to_string(&readme)
            .unwrap_or_else(|e| panic!("sample {dir} has no README: {e}"));
        assert!(
            text.to_ascii_lowercase().contains("remix"),
            "sample {dir} README must say what to remix"
        );
    }
}
