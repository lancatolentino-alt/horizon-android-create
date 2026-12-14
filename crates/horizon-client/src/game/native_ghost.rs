//! A see-through copy of a block, drawn for one frame where a mod asks (a placement preview): the
//! mod calls `native_set_ghost` from its `native_visuals`, the frame draws it with the other mod
//! block entities (`native_ghost_geometry`).

use super::Game;
use glam::{DVec3, Mat4};
use horizon_client::{block_entity_render::vertex_light, mesher::Vertex};
use horizon_world::registry::BlockStateId;
use std::sync::Mutex;

static GHOST: Mutex<Option<([i32; 3], BlockStateId)>> = Mutex::new(None);

/// How solid the copy is, 0 to 255.
const GHOST_ALPHA: u32 = 120;

#[allow(dead_code)]
impl Game<'_> {
    /// Asks for `block` (properties as `native_draw_block`'s) to be drawn see-through at `pos` this frame.
    /// False for an unknown block or property.
    pub(super) fn native_set_ghost(&self, pos: [i32; 3], block: &str, properties: &[(&str, &str)]) -> bool {
        let registry = &self.pack.assets.registry;
        let Some(mut state) = registry
            .default_state(block)
            .and_then(|id| registry.state(id))
            .cloned()
        else {
            return false;
        };
        for (key, value) in properties {
            match state.properties.get_mut(*key) {
                Some(v) => *v = (*value).to_owned(),
                None => return false,
            }
        }
        let Some(id) = registry.id(&state) else {
            return false;
        };
        if let Ok(mut g) = GHOST.lock() {
            *g = Some((pos, id));
        }
        true
    }

    /// The frame's ghost, camera-relative, into `out` (the entity vertices).
    pub(super) fn native_ghost_geometry(&self, camera: DVec3, out: &mut Vec<Vertex>) {
        let Some((pos, id)) = GHOST.lock().ok().and_then(|mut g| g.take()) else {
            return;
        };
        let corner = DVec3::new(f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
        if (corner + 0.5).distance_squared(camera) >= 32.0 * 32.0 {
            return;
        }
        let origin = (corner - camera).as_vec3();
        let light = vertex_light(self.world.light(pos[0], pos[1], pos[2]));
        let start = out.len();
        self.block_model_vertices(id, 42, Mat4::from_translation(origin), light, true, out);
        for v in &mut out[start..] {
            v.layer = (v.layer & !0xffff) | horizon_client::gfx::TRANSLUCENT_ITEM_OVERLAY;
            v.color = (v.color & 0x00ff_ffff) | (GHOST_ALPHA << 24);
        }
        self.cull_entity_vertices(out, start);
    }
}
