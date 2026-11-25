use bevy::prelude::*;
use std::collections::HashMap;

/// Maps exported glTF morph-target names to their zero-based target indices.
/// Indices are emitted by CRAI's Facial Animation QA report.
#[derive(Component, Clone, Debug, Default)]
pub struct CraiFacialMorphMap {
    pub indices: HashMap<String, usize>,
}

impl CraiFacialMorphMap {
    pub fn from_pairs<I, S>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (S, usize)>,
        S: Into<String>,
    {
        Self {
            indices: pairs.into_iter().map(|(name, index)| (name.into(), index)).collect(),
        }
    }
}

/// Set expression weights by exported Shape Key name. Values are clamped to [0, 1].
#[derive(Component, Clone, Debug, Default)]
pub struct CraiFacialExpressionInput {
    pub weights: HashMap<String, f32>,
}

impl CraiFacialExpressionInput {
    pub fn set(&mut self, expression: impl Into<String>, weight: f32) {
        self.weights.insert(expression.into(), if weight.is_finite() { weight.clamp(0.0, 1.0) } else { 0.0 });
    }

    /// Fade every currently overridden expression back to neutral.
    pub fn clear(&mut self) {
        for weight in self.weights.values_mut() {
            *weight = 0.0;
        }
    }

    /// Remove a manual override and return that morph target to glTF animation control.
    pub fn release(&mut self, expression: &str) {
        self.weights.remove(expression);
    }
}

#[derive(Component, Clone, Debug)]
pub struct CraiFacialBlendState {
    pub blend_speed: f32,
    current: HashMap<String, f32>,
}

impl Default for CraiFacialBlendState {
    fn default() -> Self {
        Self {
            blend_speed: 12.0,
            current: HashMap::new(),
        }
    }
}

pub struct CraiFacialRuntimePlugin;

impl Plugin for CraiFacialRuntimePlugin {
    fn build(&self, app: &mut App) {
        // Run after animation evaluation so direct facial controls can coexist
        // with body AnimationPlayer clips in the same frame.
        app.add_systems(Last, update_crai_facial_morph_weights);
    }
}

fn update_crai_facial_morph_weights(
    time: Res<Time>,
    mut query: Query<(
        &CraiFacialMorphMap,
        &CraiFacialExpressionInput,
        &mut CraiFacialBlendState,
        &mut MorphWeights,
    )>,
) {
    let delta = time.delta_secs();
    for (map, input, mut state, mut morph_weights) in &mut query {
        let blend = if !state.blend_speed.is_finite() || state.blend_speed <= 0.0 {
            1.0
        } else {
            1.0 - (-state.blend_speed * delta).exp()
        };
        for (name, index) in &map.indices {
            let Some(current_weight) = morph_weights.weights_mut().get_mut(*index) else {
                continue;
            };
            let Some(requested) = input.weights.get(name).copied() else {
                // No manual override means the glTF facial AnimationPlayer remains authoritative.
                state.current.remove(name);
                continue;
            };
            let target = if requested.is_finite() { requested.clamp(0.0, 1.0) } else { 0.0 };
            let current = state.current.entry(name.clone()).or_insert(*current_weight);
            *current += (target - *current) * blend;
            *current_weight = (*current).clamp(0.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expression_input_clamps_values() {
        let mut input = CraiFacialExpressionInput::default();
        input.set("Smile", 1.5);
        input.set("Angry", -0.5);
        assert_eq!(input.weights["Smile"], 1.0);
        assert_eq!(input.weights["Angry"], 0.0);
    }

    #[test]
    fn morph_map_keeps_explicit_export_indices() {
        let map = CraiFacialMorphMap::from_pairs([("Blink_L", 0), ("Smile", 2)]);
        assert_eq!(map.indices.get("Blink_L"), Some(&0));
        assert_eq!(map.indices.get("Smile"), Some(&2));
    }
}
