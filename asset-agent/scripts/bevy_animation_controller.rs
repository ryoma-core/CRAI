use bevy::{gltf::Gltf, prelude::*};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CraiAnimationState {
    #[default]
    Idle,
    Walk,
    Run,
    Jump,
    Attack,
    Hit,
    Death,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CraiHitDirection {
    Front,
    Back,
    Left,
    Right,
}

#[derive(Component, Clone)]
pub struct CraiAnimationClips {
    pub idle: AnimationNodeIndex,
    pub walk: AnimationNodeIndex,
    pub run: AnimationNodeIndex,
    pub jump: AnimationNodeIndex,
    pub attack_default: Option<AnimationNodeIndex>,
    pub attacks: [Option<AnimationNodeIndex>; 3],
    pub hit_default: Option<AnimationNodeIndex>,
    pub hits: [Option<AnimationNodeIndex>; 4],
    pub death: Option<AnimationNodeIndex>,
}

impl CraiAnimationClips {
    pub fn build_from_gltf(
        gltf: &Gltf,
        graphs: &mut Assets<AnimationGraph>,
    ) -> Option<(Handle<AnimationGraph>, Self)> {
        let mut graph = AnimationGraph::new();
        let idle = graph.add_clip(gltf.named_animations.get("Idle")?.clone(), 1.0, graph.root);
        let walk = graph.add_clip(gltf.named_animations.get("Walk")?.clone(), 1.0, graph.root);
        let run = graph.add_clip(gltf.named_animations.get("Run")?.clone(), 1.0, graph.root);
        let jump = graph.add_clip(gltf.named_animations.get("Jump")?.clone(), 1.0, graph.root);
        let attack_default = gltf.named_animations.get("Attack")
            .map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root));
        let attacks = [
            gltf.named_animations.get("Attack_1").map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root)),
            gltf.named_animations.get("Attack_2").map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root)),
            gltf.named_animations.get("Attack_3").map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root)),
        ];
        let hit_default = gltf.named_animations.get("Hit")
            .map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root));
        let hits = [
            gltf.named_animations.get("Hit_Front").map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root)),
            gltf.named_animations.get("Hit_Back").map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root)),
            gltf.named_animations.get("Hit_Left").map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root)),
            gltf.named_animations.get("Hit_Right").map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root)),
        ];
        let death = gltf.named_animations.get("Death")
            .map(|clip| graph.add_clip(clip.clone(), 1.0, graph.root));
        let clips = Self {
            idle, walk, run, jump, attack_default, attacks, hit_default, hits, death,
        };
        Some((graphs.add(graph), clips))
    }
}

#[derive(Component)]
pub struct CraiAnimationInput {
    pub move_speed: f32,
    pub run_threshold: f32,
    pub grounded: bool,
    pub attack_pressed: bool,
    pub hit_direction: Option<CraiHitDirection>,
    pub dead: bool,
    pub attack_duration: f32,
    pub hit_duration: f32,
}

impl Default for CraiAnimationInput {
    fn default() -> Self {
        Self {
            move_speed: 0.0,
            run_threshold: 5.0,
            grounded: true,
            attack_pressed: false,
            hit_direction: None,
            dead: false,
            attack_duration: 0.65,
            hit_duration: 0.40,
        }
    }
}

#[derive(Component)]
pub struct CraiAnimationController {
    pub state: CraiAnimationState,
    pub combo_index: usize,
    action_remaining: f32,
    initialized: bool,
}

impl Default for CraiAnimationController {
    fn default() -> Self {
        Self {
            state: CraiAnimationState::Idle,
            combo_index: 2,
            action_remaining: 0.0,
            initialized: false,
        }
    }
}

pub struct CraiAnimationControllerPlugin;

impl Plugin for CraiAnimationControllerPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, update_crai_animation_controller);
    }
}

fn update_crai_animation_controller(
    time: Res<Time>,
    mut query: Query<(
        &mut AnimationPlayer,
        &mut AnimationTransitions,
        &CraiAnimationClips,
        &mut CraiAnimationInput,
        &mut CraiAnimationController,
    )>,
) {
    let delta = time.delta().as_secs_f32();
    for (mut player, mut transitions, clips, mut input, mut controller) in &mut query {
        if controller.state == CraiAnimationState::Death {
            continue;
        }
        if input.dead {
            transition_to(
                &mut player, &mut transitions, clips, &mut controller,
                CraiAnimationState::Death, clips.death, 0.12, false, 0.0,
            );
            continue;
        }
        if let Some(direction) = input.hit_direction.take() {
            let index = match direction {
                CraiHitDirection::Front => 0,
                CraiHitDirection::Back => 1,
                CraiHitDirection::Left => 2,
                CraiHitDirection::Right => 3,
            };
            let node = clips.hits[index].or(clips.hit_default);
            transition_to(
                &mut player, &mut transitions, clips, &mut controller,
                CraiAnimationState::Hit, node, 0.08, false, input.hit_duration.max(0.05),
            );
            continue;
        }
        if input.attack_pressed {
            input.attack_pressed = false;
            controller.combo_index = (controller.combo_index + 1) % 3;
            let node = clips.attacks[controller.combo_index].or(clips.attack_default);
            if node.is_some() {
                transition_to(
                    &mut player, &mut transitions, clips, &mut controller,
                    CraiAnimationState::Attack, node, 0.08, false, input.attack_duration.max(0.05),
                );
                continue;
            }
        }
        if matches!(controller.state, CraiAnimationState::Attack | CraiAnimationState::Hit) {
            controller.action_remaining = (controller.action_remaining - delta).max(0.0);
            if controller.action_remaining > 0.0 {
                continue;
            }
        }
        let next = if !input.grounded {
            CraiAnimationState::Jump
        } else if input.move_speed >= input.run_threshold {
            CraiAnimationState::Run
        } else if input.move_speed > 0.1 {
            CraiAnimationState::Walk
        } else {
            CraiAnimationState::Idle
        };
        let node = match next {
            CraiAnimationState::Idle => Some(clips.idle),
            CraiAnimationState::Walk => Some(clips.walk),
            CraiAnimationState::Run => Some(clips.run),
            CraiAnimationState::Jump => Some(clips.jump),
            _ => None,
        };
        transition_to(
            &mut player, &mut transitions, clips, &mut controller,
            next, node, if next == CraiAnimationState::Jump { 0.10 } else { 0.18 },
            matches!(next, CraiAnimationState::Idle | CraiAnimationState::Walk | CraiAnimationState::Run | CraiAnimationState::Jump),
            0.0,
        );
    }
}

fn transition_to(
    player: &mut AnimationPlayer,
    transitions: &mut AnimationTransitions,
    _clips: &CraiAnimationClips,
    controller: &mut CraiAnimationController,
    next: CraiAnimationState,
    node: Option<AnimationNodeIndex>,
    blend_seconds: f32,
    repeat: bool,
    action_duration: f32,
) {
    let Some(node) = node else { return; };
    if controller.initialized && controller.state == next && !matches!(next, CraiAnimationState::Attack | CraiAnimationState::Hit) {
        return;
    }
    let active = transitions.play(
        player,
        node,
        Duration::from_secs_f32(blend_seconds.max(0.0)),
    );
    if repeat {
        active.repeat();
    }
    controller.state = next;
    controller.action_remaining = action_duration;
    controller.initialized = true;
}
