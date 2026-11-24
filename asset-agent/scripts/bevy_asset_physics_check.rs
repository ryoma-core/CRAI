use bevy::{app::ScheduleRunnerPlugin, prelude::*};
use std::time::{Duration, Instant};

// CRAI_PHYSICS_IMPORTS

#[derive(Resource)]
struct ColliderSpecs(Vec<ColliderSpec>);

#[derive(Clone)]
struct ColliderSpec {
    name: String,
    center: Vec3,
    half_extents: Vec3,
    rotation: Quat,
}

#[derive(Component)]
struct CraiPhysicsEntity;

#[derive(Resource)]
struct Started(Instant);

fn parse_specs(args: &[String]) -> Vec<ColliderSpec> {
    let mut specs = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        if args[index] == "--collider" {
            let name = args.get(index + 1).expect("--collider requires an entity name and ten comma-separated numbers").clone();
            let raw = args.get(index + 2).expect("--collider requires center, extents, and quaternion values");
            let values = raw.split(',').map(|part| part.parse::<f32>()).collect::<Result<Vec<_>, _>>()
                .expect("invalid collider numeric argument");
            assert_eq!(values.len(), 10, "collider requires center xyz, half-extents xyz, and Blender quaternion wxyz");
            assert!(values.iter().all(|value| value.is_finite()), "collider values must be finite");
            assert!(values[3..6].iter().all(|value| *value > 0.0), "collider half-extents must be positive");
            assert!(values[6..10].iter().map(|value| *value * *value).sum::<f32>() > 0.0, "collider rotation quaternion must be non-zero");
            let basis = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
            let blender_rotation = Quat::from_xyzw(values[7], values[8], values[9], values[6]);
            let gltf_rotation = basis * blender_rotation * basis.inverse();
            specs.push(ColliderSpec {
                name,
                center: Vec3::new(values[0], values[2], -values[1]),
                half_extents: Vec3::new(values[3], values[5], values[4]),
                rotation: gltf_rotation,
            });
            index += 3;
        } else {
            index += 1;
        }
    }
    specs
}

fn spawn_physics_entities(mut commands: Commands, specs: Res<ColliderSpecs>) {
    for spec in &specs.0 {
        // CRAI_PHYSICS_ENTITY
    }
}

fn verify_physics_entities(
    query: Query<&Name, With<CraiPhysicsEntity>>,
    specs: Res<ColliderSpecs>,
    started: Res<Started>,
) {
    let actual_names = query.iter().map(|name| name.as_str().to_string()).collect::<std::collections::HashSet<_>>();
    let expected_names = specs.0.iter().map(|spec| spec.name.clone()).collect::<std::collections::HashSet<_>>();
    let count = actual_names.len();
    if count == specs.0.len() && actual_names == expected_names && count > 0 {
        println!("CRAI_BEVY_PHYSICS_ENTITIES_OK count={count}");
        std::process::exit(0);
    }
    if started.0.elapsed() > Duration::from_secs(30) {
        eprintln!("CRAI_BEVY_PHYSICS_ENTITIES_FAILED expected={} actual={count} names_match={}", specs.0.len(), actual_names == expected_names);
        std::process::exit(2);
    }
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let specs = parse_specs(&args);
    assert!(!specs.is_empty(), "physics check requires at least one collision metadata entry");
    App::new()
        .insert_resource(ColliderSpecs(specs))
        .insert_resource(Started(Instant::now()))
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin { primary_window: None, ..default() })
                .set(ScheduleRunnerPlugin::run_loop(Duration::from_millis(16))),
        )
        // CRAI_PHYSICS_PLUGIN
        .add_systems(Startup, spawn_physics_entities)
        .add_systems(Update, verify_physics_entities)
        .run();
}
