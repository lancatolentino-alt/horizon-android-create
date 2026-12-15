//! A see-through copy of a block, drawn for one frame where a mod asks (a placement preview): the
//! mod calls `native_set_ghost` (and `native_add_ghost_part` for pieces its block entity draws on
//! top, a drill's bit) from its `native_visuals`; the frame draws them with the other mod block
//! entities (`native_ghost_geometry`).

use super::Game;
use glam::{DVec3, Mat4};
use horizon_client::{block_entity_render::vertex_light, mesher::Vertex};
use horizon_world::registry::BlockStateId;
use std::sync::Mutex;

type Ghost = ([i32; 3], Vec<BlockStateId>);

static LOGGED: Mutex<Option<([i32; 3], Vec<BlockStateId>)>> = Mutex::new(None);
static GHOST: Mutex<Option<Ghost>> = Mutex::new(None);

/// How solid the copy is, 0 to 255.
const GHOST_ALPHA: u32 = 120;

#[allow(dead_code)]
impl Game<'_> {
    fn ghost_state(&self, block: &str, properties: &[(&str, &str)]) -> Option<BlockStateId> {
        let registry = &self.pack.assets.registry;
        let found = registry
            .default_state(block)
            .and_then(|id| registry.state(id))
            .cloned();
        let Some(mut state) = found else {
            log::warn!("create: ghost: no block {block}");
            return None;
        };
        for (key, value) in properties {
            match state.properties.get_mut(*key) {
                Some(v) => *v = (*value).to_owned(),
                None => {
                    log::warn!("create: ghost: {block} has no property {key}");
                    return None;
                }
            }
        }
        let id = registry.id(&state);
        if id.is_none() {
            log::warn!("create: ghost: no state for {block} {properties:?}");
        }
        id
    }

    /// Asks for `block` (properties as `native_draw_block`'s) to be drawn see-through at `pos` this frame.
    /// False for an unknown block or property.
    pub(super) fn native_set_ghost(&self, pos: [i32; 3], block: &str, properties: &[(&str, &str)]) -> bool {
        let Some(id) = self.ghost_state(block, properties) else {
            return false;
        };
        if let Ok(mut g) = GHOST.lock() {
            *g = Some((pos, vec![id]));
        }
        true
    }

    /// Another block drawn at the same spot as this frame's ghost (after `native_set_ghost`).
    pub(super) fn native_add_ghost_part(&self, block: &str, properties: &[(&str, &str)]) -> bool {
        let Some(id) = self.ghost_state(block, properties) else {
            return false;
        };
        if let Ok(mut g) = GHOST.lock()
            && let Some((_, parts)) = g.as_mut()
        {
            parts.push(id);
            return true;
        }
        false
    }

    /// The frame's ghost, camera-relative, into `out` (the entity vertices).
    pub(super) fn native_ghost_geometry(&self, camera: DVec3, out: &mut Vec<Vertex>) {
        let Some((pos, parts)) = GHOST.lock().ok().and_then(|mut g| g.take()) else {
            return;
        };
        let corner = DVec3::new(f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
        if (corner + 0.5).distance_squared(camera) >= 32.0 * 32.0 {
            return;
        }
        let origin = (corner - camera).as_vec3();
        let light = vertex_light(self.world.light(pos[0], pos[1], pos[2]));
        let start = out.len();
        for id in &parts {
            self.block_model_vertices(*id, 42, Mat4::from_translation(origin), light, true, out);
        }
        for v in &mut out[start..] {
            v.layer = (v.layer & !0xffff) | horizon_client::gfx::TRANSLUCENT_ITEM_OVERLAY;
            v.color = (v.color & 0x00ff_ffff) | (GHOST_ALPHA << 24);
        }
        let made = out.len() - start;
        self.cull_entity_vertices(out, start);
        let kept = out.len() - start;
        // one line per new ghost: how many vertices it made and kept
        if let Ok(mut l) = LOGGED.lock()
            && l.as_ref() != Some(&(pos, parts.clone()))
        {
            log::info!(
                "create: ghost drawn at {pos:?}: {} parts, {made} vertices made, {kept} kept",
                parts.len()
            );
            *l = Some((pos, parts));
        }
    }
}
