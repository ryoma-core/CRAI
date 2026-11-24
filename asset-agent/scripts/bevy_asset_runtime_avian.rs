use bevy::prelude::*;
use avian3d::prelude::{Collider, PhysicsPlugins, RigidBody};

#[derive(Clone, Debug)]
pub struct CraiBoxColliderSpec {
    pub name: String,
    pub center: Vec3,
    pub half_extents: Vec3,
}

pub struct CraiPhysicsRuntimePlugin;

impl Plugin for CraiPhysicsRuntimePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(PhysicsPlugins::default());
    }
}

pub fn spawn_crai_avian_colliders(
    commands: &mut Commands<'_, '_>,
    specs: &[CraiBoxColliderSpec],
) -> Vec<Entity> {
    specs.iter().map(|spec| {
        commands.spawn((
            Name::new(spec.name.clone()),
            RigidBody::Static,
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
