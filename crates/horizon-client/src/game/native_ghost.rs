//! A see-through copy of a block, drawn for one frame where a mod asks (a placement preview): the
//! mod calls `native_set_ghost` (and `native_add_ghost_part` for pieces its block entity draws on
//! top, a drill's bit) from its `native_visuals`; the frame draws them with the other mod block
//! entities (`native_ghost_geometry`).

use super::Game;
use glam::{DVec3, Mat4};
use horizon_client::{block_entity_render::vertex_light, mesher::Vertex};
use horizon_world::registry::BlockStateId;
use std::sync::Mutex;
use std::time::{Duration, Instant};

type Ghost = ([i32; 3], Vec<BlockStateId>);

static LOGGED: Mutex<Option<([i32; 3], Vec<BlockStateId>)>> = Mutex::new(None);
static GHOST: Mutex<Option<Ghost>> = Mutex::new(None);

/// A solid straight stick (the outline of a glue box): from, to, rgb, width, shown until.
type Line = ([f64; 3], [f64; 3], [f32; 3], f32, Instant);
static LINES: Mutex<Vec<Line>> = Mutex::new(Vec::new());

/// How long a stick stays after it was last asked for: a little over two ticks, so a mod that asks every tick
/// shows it steadily.
const LINE_LIFE: Duration = Duration::from_millis(140);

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

    /// A solid stick along one axis from `from` to `to`, `width` thick, in colour `rgb` (0 to 1). Ask again every
    /// tick to keep it on show; it goes by itself shortly after the asking stops.
    pub(super) fn native_add_line(&self, from: [f64; 3], to: [f64; 3], rgb: [f32; 3], width: f32) {
        if let Ok(mut l) = LINES.lock() {
            let now = Instant::now();
            l.retain(|e| e.4 > now);
            if let Some(e) = l.iter_mut().find(|e| e.0 == from && e.1 == to && e.2 == rgb) {
                e.4 = now + LINE_LIFE;
                return;
            }
            if l.len() < 600 {
                l.push((from, to, rgb, width, now + LINE_LIFE));
            }
        }
    }

    fn native_line_geometry(&self, camera: DVec3, out: &mut Vec<Vertex>) {
        let lines: Vec<Line> = match LINES.lock() {
            Ok(mut l) => {
                let now = Instant::now();
                l.retain(|e| e.4 > now);
                l.clone()
            }
            Err(_) => return,
        };
        if lines.is_empty() {
            return;
        }
        let Some(id) = self.ghost_state("create:glue_line_part", &[]) else {
            return;
        };
        for (from, to, rgb, width, _) in lines {
            let w = f64::from(width);
            let lo = DVec3::new(from[0].min(to[0]), from[1].min(to[1]), from[2].min(to[2])) - w * 0.5;
            let size = DVec3::new(
                (from[0] - to[0]).abs(),
                (from[1] - to[1]).abs(),
                (from[2] - to[2]).abs(),
            ) + w;
            if (lo + size * 0.5).distance_squared(camera) >= 64.0 * 64.0 {
                continue;
            }
            let origin = (lo - camera).as_vec3();
            let cell = [lo.x.floor() as i32, lo.y.floor() as i32, lo.z.floor() as i32];
            let light = vertex_light(self.world.light(cell[0], cell[1], cell[2]));
            let start = out.len();
            let m = Mat4::from_translation(origin) * Mat4::from_scale(size.as_vec3());
            self.block_model_vertices(id, 43, m, light, true, out);
            let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u32;
            let color = 0xff00_0000 | (c(rgb[2]) << 16) | (c(rgb[1]) << 8) | c(rgb[0]);
            for v in &mut out[start..] {
                v.layer = (v.layer & !0xffff) | horizon_client::gfx::TRANSLUCENT_ITEM_OVERLAY;
                v.color = color;
            }
        }
    }

    /// The frame's ghost, camera-relative, into `out` (the entity vertices).
    pub(super) fn native_ghost_geometry(&self, camera: DVec3, out: &mut Vec<Vertex>) {
        self.native_line_geometry(camera, out);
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
