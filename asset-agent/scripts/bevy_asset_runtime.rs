use bevy::prelude::*;
use std::collections::HashMap;

#[derive(Component, Clone, Debug)]
pub struct CraiLodMember {
    pub group: String,
    pub level: u8,
    pub min_distance: f32,
}

pub struct CraiAssetRuntimePlugin;

impl Plugin for CraiAssetRuntimePlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (register_crai_lod_members, update_crai_lod_visibility).chain());
    }
}

fn register_crai_lod_members(
    mut commands: Commands,
    query: Query<(Entity, &Name), Without<CraiLodMember>>,
) {
    for (entity, name) in &query {
        let Some(rest) = name.as_str().strip_prefix("CRAI_LOD") else { continue; };
        let Some((level_distance, group)) = rest.split_once("__") else { continue; };
        let Some((level_text, distance_text)) = level_distance.split_once("_D") else { continue; };
        let Ok(level) = level_text.parse::<u8>() else { continue; };
        let Ok(min_distance) = distance_text.parse::<f32>() else { continue; };
        if !min_distance.is_finite() || min_distance < 0.0 { continue; }
        commands.entity(entity).insert(CraiLodMember {
            group: group.to_string(),
            level,
            min_distance,
        });
    }
}

fn update_crai_lod_visibility(
    cameras: Query<&GlobalTransform, With<Camera3d>>,
    mut members: Query<(&CraiLodMember, &GlobalTransform, &mut Visibility)>,
) {
    let Some(camera) = cameras.iter().next() else { return; };
    let camera_position = camera.translation();
    let mut group_origins: HashMap<String, Vec3> = HashMap::new();
    for (member, transform, _) in &mut members {
        group_origins.entry(member.group.clone()).or_insert_with(|| transform.translation());
    }
    let mut selected_levels: HashMap<String, u8> = HashMap::new();
    for (group, origin) in group_origins {
        let distance = camera_position.distance(origin);
        let level = match distance {
            d if d >= 60.0 => 3,
            d if d >= 35.0 => 2,
            d if d >= 15.0 => 1,
            _ => 0,
        };
        selected_levels.insert(group, level);
    }
    for (member, _, mut visibility) in &mut members {
        let selected = selected_levels.get(&member.group).copied().unwrap_or(0);
        *visibility = if member.level == selected {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}
