use bevy::{app::ScheduleRunnerPlugin, gltf::Gltf, prelude::*};
use bevy::scene::{InstanceId, SceneSpawner};
use std::time::{Duration, Instant};

#[derive(Resource)]
struct TargetAsset(String);

#[derive(Resource)]
struct PendingGltf {
    handle: Handle<Gltf>,
    started: Instant,
}

#[derive(Resource)]
struct PendingScene {
    instance: InstanceId,
    started: Instant,
    gltf_mesh_count: usize,
    animation_clip_count: usize,
}

fn begin_load(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    target: Res<TargetAsset>,
) {
    let handle = asset_server.load::<Gltf>(target.0.clone());
    commands.insert_resource(PendingGltf {
        handle,
        started: Instant::now(),
    });
}

fn verify_load(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    mut scene_spawner: ResMut<SceneSpawner>,
    pending: Res<PendingGltf>,
    pending_scene: Option<Res<PendingScene>>,
) {
    if pending_scene.is_some() {
        return;
    }
    if let Some(LoadState::Failed(error)) = asset_server.get_load_state(pending.handle.id()) {
        eprintln!("CRAI_BEvy_RELOAD_FAILED: {error}");
        std::process::exit(1);
    }

    if asset_server.is_loaded_with_dependencies(pending.handle.id()) {
        let Some(gltf) = gltfs.get(&pending.handle) else {
            eprintln!("CRAI_BEvy_RELOAD_FAILED: GLB load completed without a Gltf asset");
            std::process::exit(1);
        };
        let gltf_mesh_count = gltf.meshes.len();
        let animation_clip_count = gltf.animations.len();
        if gltf_mesh_count == 0 {
            eprintln!("CRAI_BEVY_RELOAD_FAILED: GLB contains no mesh assets");
            std::process::exit(1);
        }
        let scene_handle = gltf.default_scene.clone()
            .or_else(|| gltf.scenes.first().cloned());
        let Some(scene_handle) = scene_handle else {
            eprintln!("CRAI_BEvy_RELOAD_FAILED: GLB contains no spawnable scene");
            std::process::exit(1);
        };
        let instance = scene_spawner.spawn(scene_handle);
        commands.insert_resource(PendingScene {
            instance,
            started: Instant::now(),
            gltf_mesh_count,
            animation_clip_count,
        });
        return;
    }

    if pending.started.elapsed() > Duration::from_secs(120) {
        eprintln!("CRAI_BEvy_RELOAD_TIMEOUT: GLB dependency loading timed out");
        std::process::exit(2);
    }
}

fn verify_scene(
    scene_spawner: Res<SceneSpawner>,
    pending: Option<Res<PendingScene>>,
    transforms: Query<&Transform>,
) {
    let Some(pending) = pending else {
        return;
    };
    if scene_spawner.instance_is_ready(pending.instance.clone()) {
        let entities: Vec<Entity> = scene_spawner.iter_instance_entities(pending.instance.clone()).collect();
        let transformed_entities = entities.iter()
            .filter(|entity| transforms.get(**entity).is_ok())
            .count();
        let invalid_transform_entities = entities.iter()
            .filter_map(|entity| transforms.get(*entity).ok())
            .filter(|transform| {
                !transform.translation.to_array().iter().all(|value| value.is_finite())
                    || !transform.rotation.to_array().iter().all(|value| value.is_finite())
                    || !transform.scale.to_array().iter().all(|value| value.is_finite())
            })
            .count();
        if entities.is_empty() || transformed_entities == 0
            || invalid_transform_entities > 0 || pending.gltf_mesh_count == 0 {
            eprintln!(
                "CRAI_BEVY_SCENE_SPAWN_FAILED: entities={} transformed_entities={} invalid_transform_entities={} gltf_meshes={} animation_clips={}",
                entities.len(),
                transformed_entities,
                invalid_transform_entities,
                pending.gltf_mesh_count,
                pending.animation_clip_count
            );
            std::process::exit(1);
        }
        println!(
            "CRAI_BEVY_SCENE_SPAWN_OK entities={} transformed_entities={} invalid_transform_entities={} gltf_meshes={} animation_clips={}",
            entities.len(),
            transformed_entities,
            invalid_transform_entities,
            pending.gltf_mesh_count,
            pending.animation_clip_count
        );
        std::process::exit(0);
    }

    if pending.started.elapsed() > Duration::from_secs(120) {
        eprintln!("CRAI_BEvy_SCENE_SPAWN_TIMEOUT: scene instance did not become ready");
        std::process::exit(2);
    }
}

fn main() {
    let asset_path = std::env::args()
        .nth(1)
        .expect("Usage: crai_asset_reload_check <asset-relative-path>");

    App::new()
        .insert_resource(TargetAsset(asset_path))
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: None,
                    ..default()
                })
                .set(ScheduleRunnerPlugin::run_loop(Duration::from_millis(16))),
        )
        .add_systems(Startup, begin_load)
        .add_systems(Update, (verify_load, verify_scene).chain())
        .run();
}
