use bevy::prelude::*;
use bevy_rapier3d::prelude::{Collider, NoUserData, RapierPhysicsPlugin, RigidBody};

#[derive(Clone, Debug)]
pub struct CraiBoxColliderSpec {
    pub name: String,
    pub center: Vec3,
    pub half_extents: Vec3,
}

pub struct CraiPhysicsRuntimePlugin;

impl Plugin for CraiPhysicsRuntimePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(RapierPhysicsPlugin::<NoUserData>::default());
    }
}

pub fn spawn_crai_rapier_colliders(
    commands: &mut Commands<'_, '_>,
    specs: &[CraiBoxColliderSpec],
) -> Vec<Entity> {
    specs.iter().map(|spec| {
        commands.spawn((
            Name::new(spec.name.clone()),
            RigidBody::Fixed,
            Collider::cuboid(
                spec.half_extents.x,
                spec.half_extents.y,
                spec.half_extents.z,
            ),
            Transform::from_translation(spec.center),
            GlobalTransform::default(),
        )).id()
    }).collect()
}
