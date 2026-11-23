use bevy::{app::ScheduleRunnerPlugin, gltf::Gltf, prelude::*};
use std::time::{Duration, Instant};

#[derive(Resource)]
struct TargetAsset(String);

#[derive(Resource)]
struct PendingGltf {
    handle: Handle<Gltf>,
    started: Instant,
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

fn verify_load(asset_server: Res<AssetServer>, pending: Res<PendingGltf>) {
    if let Some(LoadState::Failed(error)) = asset_server.get_load_state(pending.handle.id()) {
        eprintln!("CRAI_BEvy_RELOAD_FAILED: {error}");
        std::process::exit(1);
    }

    if asset_server.is_loaded_with_dependencies(pending.handle.id()) {
        println!("CRAI_BEvy_RELOAD_OK");
        std::process::exit(0);
    }

    if pending.started.elapsed() > Duration::from_secs(120) {
        eprintln!("CRAI_BEvy_RELOAD_TIMEOUT");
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
        .add_systems(Update, verify_load)
        .run();
}
