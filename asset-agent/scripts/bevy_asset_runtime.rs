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

pub fn register_crai_lod_members(
    mut commands: Commands,
    query: Query<(Entity, &Name), Without<CraiLodMember>>,
) {
    for (entity, name) in &query {
        let Some(rest) = name.as_str().strip_prefix("CRAI_LOD") else { continue; };
        let Some((level_distance, group)) = rest.split_once("__") else { continue; };
        let Some((level_text, distance_text)) = level_distance.split_once("_D") else { continue; };
        let Ok(level) = level_text.parse::<u8>() else { continue; };
        let Ok(encoded_distance) = distance_text.parse::<f32>() else { continue; };
        let min_distance = encoded_distance / 100.0;
        if !min_distance.is_finite() || min_distance < 0.0 { continue; }
        commands.entity(entity).insert(CraiLodMember {
            group: group.to_string(),
            level,
            min_distance,
        });
    }
}

pub fn update_crai_lod_visibility(
    cameras: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut members: Query<(&CraiLodMember, &GlobalTransform, &mut Visibility)>,
) {
    let Some((camera, _)) = cameras.iter().find(|(_, camera)| camera.is_active) else { return; };
    let camera_position = camera.translation();
    let mut group_levels: HashMap<String, Vec<(u8, f32, Vec3)>> = HashMap::new();
    for (member, transform, _) in &mut members {
        group_levels.entry(member.group.clone()).or_default()
            .push((member.level, member.min_distance, transform.translation()));
    }
    let mut selected_levels: HashMap<String, u8> = HashMap::new();
    for (group, levels) in group_levels {
        let origin = levels.first().map(|entry| entry.2).unwrap_or(Vec3::ZERO);
        let distance = camera_position.distance(origin);
        let selected = levels.iter()
            .filter(|(_, min_distance, _)| distance >= *min_distance)
            .max_by_key(|(level, _, _)| *level)
            .map(|(level, _, _)| *level)
            .unwrap_or(0);
        selected_levels.insert(group, selected);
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
