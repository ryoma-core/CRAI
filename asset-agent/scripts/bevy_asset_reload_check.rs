use bevy::{app::ScheduleRunnerPlugin, gltf::Gltf, prelude::*};
use bevy::scene::{InstanceId, SceneSpawner};
use std::{collections::{HashMap, HashSet}, time::{Duration, Instant}};

mod crai_asset_runtime;
mod crai_animation_controller;
// CRAI_FACIAL_MODULE

#[derive(Resource)]
struct TargetAsset {
    path: String,
    require_animation: bool,
    required_animation_names: Vec<String>,
    require_lod: bool,
    require_facial: bool,
    facial_morph_index: Option<usize>,
}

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
    gltf_animation_count: usize,
    require_animation: bool,
    require_lod: bool,
    animation_graph: Option<Handle<AnimationGraph>>,
    animation_nodes: Option<Vec<AnimationNodeIndex>>,
    animation_clip_names: Vec<String>,
}

#[derive(Component)]
struct CraiLodProbeCamera;

#[derive(Resource)]
struct PendingLodProbe {
    camera: Entity,
    stage: usize,
    distances: Vec<f32>,
    origin: Option<Vec3>,
    started: Instant,
}

#[derive(Resource)]
struct PendingFacialProbe {
    entity: Entity,
    morph_index: usize,
    started: Instant,
    verified: bool,
}

#[derive(Resource)]
struct PendingPlayback {
    player: Entity,
    animation_nodes: Vec<AnimationNodeIndex>,
    animation_clip_names: Vec<String>,
    current_index: usize,
    previous_node: Option<AnimationNodeIndex>,
    transition_checked: bool,
    started: Instant,
}

fn begin_load(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    target: Res<TargetAsset>,
) {
    let handle = asset_server.load::<Gltf>(target.path.clone());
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
    mut animation_graphs: ResMut<Assets<AnimationGraph>>,
    pending: Res<PendingGltf>,
    target: Res<TargetAsset>,
    pending_scene: Option<Res<PendingScene>>,
) {
    if pending_scene.is_some() {
        return;
    }
    if let Some(LoadState::Failed(error)) = asset_server.get_load_state(pending.handle.id()) {
        eprintln!("CRAI_BEVY_RELOAD_FAILED: {error}");
        std::process::exit(1);
    }

    if asset_server.is_loaded_with_dependencies(pending.handle.id()) {
        let Some(gltf) = gltfs.get(&pending.handle) else {
            eprintln!("CRAI_BEvy_RELOAD_FAILED: GLB load completed without a Gltf asset");
            std::process::exit(1);
        };
        let gltf_mesh_count = gltf.meshes.len();
        let gltf_animation_count = gltf.animations.len();
        let mut animation_names = gltf.named_animations.keys().cloned().collect::<Vec<_>>();
        animation_names.sort();
        if gltf_mesh_count == 0 {
            eprintln!("CRAI_BEVY_RELOAD_FAILED: GLB contains no mesh assets");
            std::process::exit(1);
        }
        if target.require_animation && gltf_animation_count == 0 {
            eprintln!("CRAI_BEVY_ANIMATION_IMPORT_FAILED: GLB has no importable animation clips");
            std::process::exit(1);
        }
        let scene_handle = gltf.default_scene.clone()
            .or_else(|| gltf.scenes.first().cloned());
        let Some(scene_handle) = scene_handle else {
            eprintln!("CRAI_BEVY_RELOAD_FAILED: GLB contains no spawnable scene");
            std::process::exit(1);
        };
        let (animation_graph, animation_nodes, animation_clip_names) = if target.require_animation {
            const DEFAULT_REQUIRED_CLIPS: [&str; 7] = [
                "Idle", "Walk", "Run", "Jump", "Attack", "Hit", "Death",
            ];
            const OPTIONAL_COMBAT_CLIPS: [&str; 7] = [
                "Attack_1", "Attack_2", "Attack_3", "Hit_Front", "Hit_Back", "Hit_Left", "Hit_Right",
            ];
            let required_names = if target.required_animation_names.is_empty() {
                DEFAULT_REQUIRED_CLIPS.iter().map(|name| (*name).to_string()).collect::<Vec<_>>()
            } else {
                target.required_animation_names.clone()
            };
            let missing = required_names.iter()
                .filter(|name| !gltf.named_animations.contains_key(name.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                eprintln!(
                    "CRAI_BEVY_ANIMATION_IMPORT_FAILED: missing required clips {:?}; imported={:?}",
                    missing, animation_names
                );
                std::process::exit(1);
            }
            let mut clip_names = required_names;
            for name in OPTIONAL_COMBAT_CLIPS {
                if gltf.named_animations.contains_key(name) && !clip_names.iter().any(|value| value == name) {
                    clip_names.push(name.to_string());
                }
            }
            let mut graph = AnimationGraph::new();
            let mut nodes = Vec::with_capacity(clip_names.len());
            for name in &clip_names {
                let Some(clip) = gltf.named_animations.get(name).cloned() else {
                    eprintln!("CRAI_BEVY_ANIMATION_PLAYBACK_FAILED: clip {name} has no imported handle");
                    std::process::exit(1);
                };
                nodes.push(graph.add_clip(clip, 1.0, graph.root));
            }
            (Some(animation_graphs.add(graph)), Some(nodes), clip_names)
        } else {
            (None, None, Vec::new())
        };
        let instance = scene_spawner.spawn(scene_handle);
        commands.insert_resource(PendingScene {
            instance,
            started: Instant::now(),
            gltf_mesh_count,
            gltf_animation_count,
            require_animation: target.require_animation,
            require_lod: target.require_lod,
            animation_graph,
            animation_nodes,
            animation_clip_names,
        });
        if target.require_animation {
            println!("CRAI_BEVY_ANIMATION_CLIPS_IMPORTED names={:?}", animation_names);
        }
        return;
    }

    if pending.started.elapsed() > Duration::from_secs(120) {
        eprintln!("CRAI_BEVY_RELOAD_TIMEOUT: GLB dependency loading timed out");
        std::process::exit(2);
    }
}

fn verify_scene(
    mut commands: Commands,
    scene_spawner: Res<SceneSpawner>,
    pending: Option<Res<PendingScene>>,
    pending_playback: Option<Res<PendingPlayback>>,
    facial_probe: Option<Res<PendingFacialProbe>>,
    target_asset: Res<TargetAsset>,
    mut morphs: Query<(Entity, &MorphWeights)>,
    transforms: Query<&Transform>,
    mut players: Query<(Entity, &mut AnimationPlayer)>,
    names: Query<(Entity, &Name)>,
) {
    if pending_playback.is_some() {
        return;
    }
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
            || invalid_transform_entities > 0 || pending.gltf_mesh_count == 0
            || (pending.require_animation && pending.gltf_animation_count == 0) {
            eprintln!(
                "CRAI_BEVY_SCENE_SPAWN_FAILED: entities={} transformed_entities={} invalid_transform_entities={} gltf_meshes={} gltf_animations={} require_animation={}",
                entities.len(),
                transformed_entities,
                invalid_transform_entities,
                pending.gltf_mesh_count,
                pending.gltf_animation_count,
                pending.require_animation
            );
            std::process::exit(1);
        }
        if target_asset.require_facial && facial_probe.is_none() {
            let Some(index) = target_asset.facial_morph_index else {
                eprintln!("CRAI_BEVY_FACIAL_FAILED: facial morph index was not provided");
                std::process::exit(1);
            };
            let Some((entity, weights)) = morphs.iter_mut().find(|(_, weights)| index < weights.weights().len()) else {
                eprintln!("CRAI_BEVY_FACIAL_FAILED: no imported MorphWeights component contains the expected target index");
                std::process::exit(1);
            };
            let mut input = crai_facial_runtime::CraiFacialExpressionInput::default();
            input.set("__crai_probe", 0.75);
            commands.entity(entity).insert((
                crai_facial_runtime::CraiFacialMorphMap::from_pairs([("__crai_probe", index)]),
                input,
                crai_facial_runtime::CraiFacialBlendState { blend_speed: 0.0, ..default() },
            ));
            commands.insert_resource(PendingFacialProbe { entity, morph_index: index, started: Instant::now(), verified: false });
            println!("CRAI_BEVY_FACIAL_PROBE_STARTED entity={entity:?} morph_index={index}");
        }
        if pending.require_animation {
            let Some(graph) = pending.animation_graph.clone() else {
                eprintln!("CRAI_BEVY_ANIMATION_PLAYBACK_FAILED: animation graph was not created");
                std::process::exit(1);
            };
            let Some(nodes) = pending.animation_nodes.clone() else {
                eprintln!("CRAI_BEVY_ANIMATION_PLAYBACK_FAILED: animation graph nodes are missing");
                std::process::exit(1);
            };
            let Some(first_node) = nodes.first().copied() else {
                eprintln!("CRAI_BEVY_ANIMATION_PLAYBACK_FAILED: animation graph is empty");
                std::process::exit(1);
            };
            let mut started_player = None;
            for (entity, mut player) in players.iter_mut() {
                let mut transitions = AnimationTransitions::new();
                transitions.play(&mut player, first_node, Duration::ZERO).repeat();
                commands.entity(entity).insert((AnimationGraphHandle(graph.clone()), transitions));
                started_player = Some(entity);
                break;
            }
            let Some(player) = started_player else {
                eprintln!("CRAI_BEVY_ANIMATION_PLAYBACK_FAILED: spawned scene has no AnimationPlayer");
                std::process::exit(1);
            };
            let has_locomotion = ["Idle", "Walk", "Run", "Jump"].iter()
                .all(|name| pending.animation_clip_names.iter().any(|candidate| candidate == name));
            let mut sequence_names = if has_locomotion {
                vec![
                    "Idle".to_string(), "Walk".to_string(), "Run".to_string(),
                    "Jump".to_string(), "Walk".to_string(), "Idle".to_string(),
                ]
            } else {
                pending.animation_clip_names.clone()
            };
            if has_locomotion {
                for name in &pending.animation_clip_names {
                    if !matches!(name.as_str(), "Idle" | "Walk" | "Run" | "Jump") {
                        sequence_names.push(name.clone());
                    }
                }
            }
            let sequence_nodes = sequence_names.iter().map(|name| {
                let index = pending.animation_clip_names.iter().position(|candidate| candidate == name)
                    .expect("sequence clip was checked during graph creation");
                nodes[index]
            }).collect::<Vec<_>>();
            commands.insert_resource(PendingPlayback {
                player,
                animation_nodes: sequence_nodes,
                animation_clip_names: sequence_names,
                current_index: 0,
                previous_node: None,
                transition_checked: true,
                started: Instant::now(),
            });
            println!(
                "CRAI_BEVY_ANIMATION_PLAYBACK_STARTED player={player:?} clips={}",
                pending.gltf_animation_count
            );
            return;
        }
        if pending.require_lod {
            let lod_names = entities.iter()
                .filter_map(|entity| names.get(*entity).ok().map(|(_, name)| name.as_str().to_string()))
                .filter(|name| name.starts_with("CRAI_LOD"))
                .collect::<Vec<_>>();
            let groups = lod_names.iter()
                .filter_map(|name| name.split_once("__").map(|(_, group)| group.to_string()))
                .collect::<HashSet<_>>();
            let mut thresholds = lod_names.iter().filter_map(|name| {
                let (level_distance, _) = name.strip_prefix("CRAI_LOD")?.split_once("__")?;
                let (_, encoded) = level_distance.split_once("_D")?;
                encoded.parse::<f32>().ok().map(|value| value / 100.0)
            }).filter(|value| value.is_finite() && *value >= 0.0).collect::<Vec<_>>();
            thresholds.sort_by(f32::total_cmp);
            thresholds.dedup_by(|left, right| (*left - *right).abs() < 0.001);
            let mut probe_distances = vec![0.0];
            for threshold in thresholds.iter().copied().filter(|value| *value > 0.0) {
                probe_distances.push((threshold - 0.5).max(0.0));
                probe_distances.push(threshold + 0.5);
            }
            probe_distances.sort_by(f32::total_cmp);
            probe_distances.dedup_by(|left, right| (*left - *right).abs() < 0.001);
            if lod_names.len() < 2 || groups.is_empty() || thresholds.len() < 2 {
                eprintln!("CRAI_BEVY_LOD_IMPORT_FAILED: expected at least two named LOD meshes and one group, found {:?}", lod_names);
                std::process::exit(1);
            }
            let camera = commands.spawn((
                Camera3d::default(),
                Transform::from_xyz(5.0, 0.0, 0.0),
                GlobalTransform::from_translation(Vec3::new(5.0, 0.0, 0.0)),
                CraiLodProbeCamera,
            )).id();
            commands.insert_resource(PendingLodProbe { camera, stage: 0, distances: probe_distances, origin: None, started: Instant::now() });
            println!("CRAI_BEVY_LOD_PROBE_STARTED meshes={} groups={}", lod_names.len(), groups.len());
            return;
        }
        println!(
            "CRAI_BEVY_SCENE_SPAWN_OK entities={} transformed_entities={} invalid_transform_entities={} gltf_meshes={} gltf_animations={} playback=not_requested",
            entities.len(),
            transformed_entities,
            invalid_transform_entities,
            pending.gltf_mesh_count,
            pending.gltf_animation_count
        );
        std::process::exit(0);
    }

    if pending.started.elapsed() > Duration::from_secs(120) {
        eprintln!("CRAI_BEvy_SCENE_SPAWN_TIMEOUT: scene instance did not become ready");
        std::process::exit(2);
    }
}

fn verify_lod_runtime(
    mut probe: Option<ResMut<PendingLodProbe>>,
    mut cameras: Query<(&mut Transform, &mut GlobalTransform), With<CraiLodProbeCamera>>,
    members: Query<(&crai_asset_runtime::CraiLodMember, &GlobalTransform, &Visibility)>,
) {
    let Some(mut probe) = probe else { return; };
    let Ok((mut camera_transform, mut camera_global)) = cameras.get_mut(probe.camera) else {
        eprintln!("CRAI_BEVY_LOD_FAILED: probe camera disappeared");
        std::process::exit(1);
    };
    if probe.stage == 0 {
        let Some((_, origin, _)) = members.iter().next() else {
            if probe.started.elapsed() > Duration::from_secs(30) {
                eprintln!("CRAI_BEVY_LOD_FAILED: no LOD members were registered from GLB node names");
                std::process::exit(2);
            }
            return;
        };
        probe.origin = Some(origin.translation());
        camera_transform.translation = probe.origin.unwrap_or(Vec3::ZERO) + Vec3::new(probe.distances[0], 0.0, 0.0);
        *camera_global = GlobalTransform::from_translation(camera_transform.translation);
        probe.stage = 1;
        probe.started = Instant::now();
        return;
    }
    if probe.started.elapsed() < Duration::from_millis(60) {
        return;
    }
    let camera_position = camera_global.translation();
    let mut groups: HashMap<String, Vec<(u8, f32, Vec3, bool)>> = HashMap::new();
    for (member, transform, visibility) in &members {
        groups.entry(member.group.clone()).or_default().push((
            member.level,
            member.min_distance,
            transform.translation(),
            *visibility == Visibility::Visible,
        ));
    }
    if groups.is_empty() {
        if probe.started.elapsed() > Duration::from_secs(30) {
            eprintln!("CRAI_BEVY_LOD_FAILED: no LOD members were registered from GLB node names");
            std::process::exit(2);
        }
        return;
    }
    let mut verified_groups = 0usize;
    for (group, entries) in &groups {
        let origin = entries.first().map(|entry| entry.2).unwrap_or(Vec3::ZERO);
        let distance = camera_position.distance(origin);
        let expected = entries.iter()
            .filter(|(_, threshold, _, _)| distance >= *threshold)
            .max_by_key(|(level, _, _, _)| *level)
            .map(|(level, _, _, _)| *level)
            .unwrap_or(0);
        let visible = entries.iter().filter(|entry| entry.3).map(|entry| entry.0).collect::<Vec<_>>();
        if visible != vec![expected] {
            eprintln!(
                "CRAI_BEVY_LOD_FAILED: group={group} distance={distance:.2} expected_level={expected} visible_levels={visible:?}"
            );
            std::process::exit(1);
        }
        verified_groups += 1;
    }
    println!(
        "CRAI_BEVY_LOD_STAGE_OK distance={} groups={verified_groups}",
        probe.distances[probe.stage - 1]
    );
    if probe.stage >= probe.distances.len() {
        println!("CRAI_BEVY_LOD_RUNTIME_OK groups={verified_groups} distances={:?}", probe.distances);
        std::process::exit(0);
    }
    camera_transform.translation = probe.origin.unwrap_or(Vec3::ZERO) + Vec3::new(probe.distances[probe.stage], 0.0, 0.0);
    *camera_global = GlobalTransform::from_translation(camera_transform.translation);
    probe.stage += 1;
    probe.started = Instant::now();
}

fn verify_facial_runtime(
    mut probe: Option<ResMut<PendingFacialProbe>>,
    morphs: Query<&MorphWeights>,
) {
    let Some(mut probe) = probe else { return; };
    if probe.verified { return; }
    let Ok(weights) = morphs.get(probe.entity) else {
        eprintln!("CRAI_BEVY_FACIAL_FAILED: facial MorphWeights component disappeared");
        std::process::exit(1);
    };
    let Some(value) = weights.weights().get(probe.morph_index) else {
        eprintln!("CRAI_BEVY_FACIAL_FAILED: morph target index is outside imported weights");
        std::process::exit(1);
    };
    if *value >= 0.70 {
        println!("CRAI_BEVY_FACIAL_RUNTIME_OK entity={:?} index={} weight={:.3}", probe.entity, probe.morph_index, value);
        probe.verified = true;
        return;
    }
    if probe.started.elapsed() > Duration::from_secs(5) {
        eprintln!("CRAI_BEVY_FACIAL_FAILED: requested morph weight did not reach the runtime component");
        std::process::exit(1);
    }
}

fn verify_animation_playback(
    mut players: Query<(&mut AnimationPlayer, &mut AnimationTransitions)>,
    mut pending: Option<ResMut<PendingPlayback>>,
) {
    let Some(mut pending) = pending else { return; };
    let Ok((mut player, mut transitions)) = players.get_mut(pending.player) else {
        eprintln!("CRAI_BEVY_ANIMATION_PLAYBACK_FAILED: AnimationPlayer or AnimationTransitions component disappeared");
        std::process::exit(1);
    };
    let node = pending.animation_nodes[pending.current_index];
    if let Some(previous) = pending.previous_node {
        if !pending.transition_checked && pending.started.elapsed() >= Duration::from_millis(60) {
            let previous_active = player.animation(previous).is_some();
            let current_active = player.animation(node).is_some();
            if !previous_active || !current_active {
                eprintln!("CRAI_BEVY_ANIMATION_BLEND_FAILED: old and new locomotion clips did not overlap during the transition");
                std::process::exit(1);
            }
            pending.transition_checked = true;
            println!(
                "CRAI_BEVY_ANIMATION_BLEND_OK from={:?} to={:?} overlap_ms=60",
                previous, node
            );
        }
    }
    let advanced = player.animation(node).is_some_and(|animation| {
        animation.elapsed() >= 0.5 && animation.seek_time() >= 0.1
    });
    if advanced && pending.transition_checked {
        let clip_name = &pending.animation_clip_names[pending.current_index];
        println!("CRAI_BEVY_ANIMATION_CLIP_PLAYED name={clip_name}");
        let next_index = pending.current_index + 1;
        if next_index >= pending.animation_nodes.len() {
            println!(
                "CRAI_BEVY_ANIMATION_STATE_MACHINE_OK clips_verified={} transitions_verified={} names={:?} player={:?}",
                pending.animation_nodes.len(),
                pending.animation_nodes.len().saturating_sub(1),
                pending.animation_clip_names,
                pending.player
            );
            std::process::exit(0);
        }
        let next_node = pending.animation_nodes[next_index];
        transitions.play(&mut player, next_node, Duration::from_millis(250)).repeat();
        pending.previous_node = Some(node);
        pending.current_index = next_index;
        pending.transition_checked = false;
        pending.started = Instant::now();
    }
    if pending.started.elapsed() > Duration::from_secs(30) {
        let clip_name = &pending.animation_clip_names[pending.current_index];
        eprintln!("CRAI_BEVY_ANIMATION_PLAYBACK_TIMEOUT: clip {clip_name} did not advance within 30 seconds");
        std::process::exit(2);
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let asset_path = args.next()
        .expect("Usage: crai_asset_reload_check <asset-relative-path> [--require-animation] [--required-clips a,b,c]");
    let mut require_animation = false;
    let mut require_lod = false;
    let mut require_facial = false;
    let mut facial_morph_index = None;
    let mut required_animation_names = Vec::new();
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--require-animation" => require_animation = true,
            "--require-lod" => require_lod = true,
            "--require-facial" => require_facial = true,
            "--facial-morph-index" => {
                facial_morph_index = Some(args.next().expect("--facial-morph-index requires an integer").parse::<usize>().expect("invalid facial morph index"));
                require_facial = true;
            },
            "--required-clips" => {
                let raw = args.next().expect("--required-clips requires a comma-separated list");
                required_animation_names = raw.split(',').filter(|name| !name.is_empty()).map(str::to_string).collect();
                require_animation = true;
            }
            _ => {}
        }
    }

    App::new()
        .insert_resource(TargetAsset { path: asset_path, require_animation, required_animation_names, require_lod, require_facial, facial_morph_index })
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: None,
                    ..default()
                })
                .set(ScheduleRunnerPlugin::run_loop(Duration::from_millis(16))),
        )
        // CRAI_FACIAL_PLUGIN
        .add_systems(Startup, begin_load)
        .add_systems(Update, (
            crai_asset_runtime::register_crai_lod_members,
            crai_asset_runtime::update_crai_lod_visibility,
            verify_load,
            verify_scene,
            verify_facial_runtime,
            verify_animation_playback,
            verify_lod_runtime,
        ).chain())
        .run();
}
