use bevy::prelude::*;
use bevy_rapier3d::prelude::{Collider, NoUserData, RapierPhysicsPlugin, RigidBody};

#[derive(Clone, Debug)]
pub struct CraiBoxColliderSpec {
    pub name: String,
    pub center: Vec3,
    pub half_extents: Vec3,
    pub rotation: Quat,
}

impl CraiBoxColliderSpec {
    pub fn from_blender(name: impl Into<String>, center_xyz: Vec3, half_extents_xyz: Vec3, rotation_wxyz: [f32; 4]) -> Self {
        let basis = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        let blender_rotation = Quat::from_xyzw(rotation_wxyz[1], rotation_wxyz[2], rotation_wxyz[3], rotation_wxyz[0]);
        Self {
            name: name.into(),
            center: Vec3::new(center_xyz.x, center_xyz.z, -center_xyz.y),
            half_extents: Vec3::new(half_extents_xyz.x, half_extents_xyz.z, half_extents_xyz.y),
            rotation: basis * blender_rotation * basis.inverse(),
        }
    }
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
            Transform { translation: spec.center, rotation: spec.rotation, ..default() },
            GlobalTransform::default(),
        )).id()
    }).collect()
}
